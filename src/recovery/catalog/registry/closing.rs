//! Survey and publish the permanent removal of a regular session.
//!
//! A close is planned in two phases. [`Registry::close_survey`] reads the
//! session, its rows, and peer activity under the registry lock and then
//! releases the lock so that the user can answer prompts. The initiating
//! window later submits a [`CloseBatch`] that names exactly the rows, scratch
//! revisions and warned viewers it examined. [`Registry::prepare_close`]
//! rechecks every one of those facts under the lock before a single catalog
//! generation removes the session, either retiring its scratches or moving
//! them to an existing destination.

use super::{
    KeptId, Placement, Records, Registry, ScratchCheckpoint, Session, Tab, TabAuthority, TabUpdate,
    Update, instance_is_live, invalid, placement::session_groups, tabs,
};
use crate::recovery::{
    Id, View,
    catalog::{TabKind, groups::DisplayOrder},
};
use std::{
    collections::{HashMap, HashSet},
    error, fmt, io,
};

/// A Move All refusal that choosing a destination again can fix.
///
/// It is carried inside an [`io::Error`] so the initiating window can keep its
/// plan and destination chooser open without matching on the message text.
#[derive(Debug)]
pub(crate) struct ChooseAgain(String);

impl ChooseAgain {
    fn error(message: String) -> io::Error {
        io::Error::other(Self(message))
    }

    /// Whether `error` refused only the chosen Move All destination.
    pub(crate) fn matches(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|inner| inner.is::<Self>())
    }
}

impl fmt::Display for ChooseAgain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for ChooseAgain {}

/// Why a tab stays open although it was to be closed: another window has work in
/// it, or text that no other window has.
///
/// It is carried inside an [`io::Error`] as [`ChooseAgain`] is, so that a close
/// of several tabs can go on with the others.
#[derive(Debug)]
pub(crate) struct KeptElsewhere(String);

impl KeptElsewhere {
    pub(super) fn error(message: impl Into<String>) -> io::Error {
        io::Error::new(io::ErrorKind::WouldBlock, Self(message.into()))
    }

    /// Whether `error` says that another window keeps the tab.
    pub(crate) fn matches(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|inner| inner.is::<Self>())
    }
}

impl fmt::Display for KeptElsewhere {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for KeptElsewhere {}

/// Why a tab stays open although it was to be closed: its row has kept edits that
/// the user does not know of. They can have come from a window that has just ended.
///
/// It is carried inside an [`io::Error`] as [`ChooseAgain`] is, with the row, so
/// that the user can be asked about them.
#[derive(Debug)]
pub(crate) struct OtherKept(Box<Tab>);

impl OtherKept {
    pub(super) fn error(row: &Tab) -> io::Error {
        io::Error::new(io::ErrorKind::WouldBlock, Self(Box::new(row.clone())))
    }

    /// The row, when `error` says this about it.
    pub(crate) fn row(error: &io::Error) -> Option<&Tab> {
        let inner = error.get_ref()?.downcast_ref::<Self>()?;
        Some(&inner.0)
    }
}

impl fmt::Display for OtherKept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("There are other unsaved edits to this file by now. Close the tab again.")
    }
}

impl error::Error for OtherKept {}

/// What the initiating window must show before it asks for consent.
#[derive(Clone, Debug)]
pub(crate) struct CloseSurvey {
    /// The session record, including the membership revision that binds the plan.
    pub(crate) session: Session,
    /// Every row of the session in catalog order, including retained scratches.
    pub(crate) tabs: Vec<Tab>,
    /// Live peer instances currently viewing the session. They switch to `default`.
    pub(crate) viewers: Vec<Id>,
    /// Work elsewhere that must be resolved in its own window before close.
    pub(crate) blockers: Vec<String>,
}

/// Why the tab of a stream, a followed file or a URL stays while the window that
/// opened it runs: only that window has what was read.
pub(super) fn read_elsewhere(label: &str) -> String {
    format!("Another window has the text of {label}. Close it in that window.")
}

/// A row of the session that the user agreed to close.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Approved {
    pub(crate) at: TabAuthority,
    /// The content revision of a scratch.
    pub(crate) content: Option<u64>,
    /// The kept edits that go with it.
    pub(crate) kept: Option<KeptId>,
}

impl Approved {
    pub(crate) fn of(row: &Tab) -> Self {
        Self {
            at: TabAuthority::from(row),
            content: scratch_content(row),
            kept: row.kind.kept().map(|kept| kept.id()),
        }
    }

    /// Whether nothing is in `row` that the user did not know of. Kept edits can
    /// have been saved meanwhile.
    fn covers(&self, row: &Tab) -> bool {
        let now = Self::of(row);
        (self.at, self.content) == (now.at, now.content)
            && (now.kept.is_none() || now.kept == self.kept)
    }
}

/// The exact state the user approved. Any difference at commit refuses the close.
pub(crate) struct CloseBatch {
    /// Session identity and the membership revision observed by the survey.
    pub(crate) session: (Id, u64),
    /// Peer instances included in the viewer warning.
    pub(crate) viewers: Vec<Id>,
    /// Every row as the user saw it.
    pub(crate) tabs: Vec<Approved>,
    /// **Move All** destination and its observed membership revision.
    pub(crate) destination: Option<(Id, u64)>,
    /// Newly prepared objects for scratches whose local text was not yet durable.
    pub(crate) checkpoints: Vec<(Id, ScratchCheckpoint, View)>,
}

impl Registry {
    /// Read the target and peer activity without reserving anything.
    pub(crate) fn close_survey(&self, id: Id) -> io::Result<CloseSurvey> {
        let catalog = self.catalog.verify()?;
        let session = tabs::require_session(catalog.records(), id)?;
        if session.ordinal == 0 {
            return Err(invalid("The default session cannot be closed"));
        }
        let rows = session_rows(catalog.records(), id);
        let mut viewers = Vec::new();
        let mut blockers = Vec::new();
        let mut attaching = false;
        let mut dirty = 0usize;
        let mut saving = 0usize;
        let here: HashSet<Id> = rows.iter().map(|row| row.id).collect();
        self.scan_peers(
            |presence| {
                if presence.attaching == Some(id) {
                    attaching = true;
                } else if presence.active == Some(id) {
                    viewers.push(presence.instance);
                }
                Ok(())
            },
            |_, claim| {
                if here.contains(&claim.at.id) {
                    dirty += usize::from(claim.dirty);
                    saving += usize::from(claim.transition.is_some());
                }
                Ok(())
            },
        )?;
        if attaching {
            blockers.push("Another window is opening this session. Retry Close.".into());
        }
        if dirty > 0 {
            blockers.push(format!(
                "Another window has unsaved changes in {dirty} tab{}. Save or discard them in that window.",
                plural(dirty)
            ));
        }
        if saving > 0 {
            blockers.push("Another window is saving a tab in this session.".into());
        }
        let instances = self.options.root.join("instances");
        for row in &rows {
            if let TabKind::Stream { owner, label, .. } = &row.kind
                && *owner != self.instance
                && instance_is_live(&instances, *owner)?
            {
                blockers.push(read_elsewhere(label));
            }
        }
        Ok(CloseSurvey {
            session,
            tabs: rows,
            viewers,
            blockers,
        })
    }

    /// Revalidate the approved plan and build one generation without the session.
    pub(super) fn prepare_close(
        &self,
        records: &Records,
        generation: u64,
        batch: CloseBatch,
    ) -> io::Result<Update> {
        let (id, membership) = batch.session;
        let session = tabs::require_session(records, id)?;
        if session.ordinal == 0 {
            return Err(invalid("The default session cannot be closed"));
        }
        if session.membership != membership {
            return Err(changed());
        }
        let rows = session_rows(records, id);
        // A peer that pins or groups a tab reorders the rows but changes
        // nothing the user approved, so compare them by identity.
        let approved: HashMap<_, _> = batch.tabs.iter().map(|row| (row.at.id, row)).collect();
        let is_approved = |row: &Tab| approved.get(&row.id).is_some_and(|known| known.covers(row));
        if rows.len() != batch.tabs.len() || !rows.iter().all(is_approved) {
            return Err(changed());
        }
        let instances = self.options.root.join("instances");
        let peers = self.peers(records)?;
        for row in &rows {
            if self
                .state
                .claims
                .get(&row.id)
                .is_some_and(|claim| claim.transition.is_some())
            {
                return Err(io::Error::other("Finish saving before closing the session"));
            }
            peers.check_work(row.id, true)?;
            if let TabKind::Stream { owner, label, .. } = &row.kind
                && *owner != self.instance
                && instance_is_live(&instances, *owner)?
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    read_elsewhere(label),
                ));
            }
        }
        self.scan_peers(
            |presence| {
                if presence.attaching == Some(id) {
                    Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Another window is opening this session. Retry Close.",
                    ))
                } else if presence.active == Some(id) && !batch.viewers.contains(&presence.instance)
                {
                    Err(io::Error::other(
                        "Another window started viewing this session. Review Close again.",
                    ))
                } else {
                    Ok(())
                }
            },
            |_, _| Ok(()),
        )?;
        let mut tabs_update: Vec<TabUpdate> = Vec::with_capacity(rows.len());
        let mut sessions = Vec::new();
        let checkpoints = batch.checkpoints.into_iter();
        let mut checkpoints: HashMap<Id, _> = checkpoints
            .map(|(tab, object, view)| (tab, (object, view)))
            .collect();
        // Scratches arrive in the order the user saw them in.
        let mut moving: Vec<_> = rows
            .iter()
            .filter(|row| matches!(row.kind, TabKind::Scratch { .. }))
            .collect();
        let display = DisplayOrder::new(&session_groups(records, id));
        moving.sort_by_key(|row| display.key(row.placement, row.order));
        let scratches: HashSet<Id> = moving.iter().map(|row| row.id).collect();
        if !checkpoints.keys().all(|tab| scratches.contains(tab)) {
            return Err(invalid("Checkpoint does not belong to a moving scratch"));
        }
        if let Some((destination, expected)) = batch.destination {
            let mut target = tabs::require_session(records, destination)?;
            if target.id == id {
                return Err(invalid("Choose another session"));
            }
            if target.membership != expected {
                return Err(ChooseAgain::error(
                    "Destination changed. Choose the destination again.".into(),
                ));
            }
            let mut order = 0u64;
            let mut first = None;
            let display = DisplayOrder::new(&session_groups(records, destination));
            for row in session_rows(records, destination) {
                order = order.max(tabs::order_after(row.order)?);
                if !row.kind.is_retained() {
                    let key = display.key(row.placement, row.order);
                    if first.is_none_or(|(first, _)| key < first) {
                        first = Some((key, row.id));
                    }
                }
            }
            let mut first = first.map(|(_, id)| id);
            for (index, row) in moving.iter().enumerate() {
                let mut tab = (*row).clone();
                if let Some((object, view)) = checkpoints.remove(&tab.id) {
                    let TabKind::Scratch {
                        recovery,
                        diagnostic,
                        ..
                    } = tab.kind.clone()
                    else {
                        unreachable!("moving rows are scratches")
                    };
                    let (kind, saved) =
                        self.install_kind(super::NewTab::Scratch(object, view), generation)?;
                    tab.kind = match kind {
                        TabKind::Scratch {
                            content,
                            creator,
                            object,
                            len,
                            format,
                            ..
                        } => TabKind::Scratch {
                            content,
                            creator,
                            object,
                            len,
                            format,
                            recovery,
                            diagnostic,
                        },
                        other => other,
                    };
                    tab.view = saved;
                }
                tab.session = destination;
                tab.membership = generation;
                tab.placement = Placement::Ungrouped;
                tab.order = order
                    .checked_add(index as u64)
                    .ok_or_else(|| invalid("Tab ordering limit reached"))?;
                if first.is_none() && !tab.kind.is_retained() {
                    first = Some(tab.id);
                }
                tabs_update.push(TabUpdate {
                    replaces: Some(tab.id),
                    replacement: Some(tab),
                });
            }
            target.focus = target.focus.or(first);
            target.membership = generation;
            sessions.push(target);
        } else if !checkpoints.is_empty() {
            return Err(invalid("Discarded scratches need no checkpoint"));
        }
        let moved: HashSet<_> = tabs_update.iter().map(|update| update.replaces).collect();
        for row in rows.iter().map(|row| Some(row.id)) {
            if !moved.contains(&row) {
                tabs_update.push(TabUpdate {
                    replaces: row,
                    replacement: None,
                });
            }
        }
        Ok(Update {
            sessions,
            tabs: tabs_update,
            removed: Some(id),
            ..Update::default()
        })
    }

    /// Drop local claims and presence that named the closed session.
    pub(crate) fn finish_close(&mut self, session: Id) -> io::Result<()> {
        let _guard = self.catalog.lock()?;
        let mut state = self.state.clone();
        state.claims.retain(|_, claim| claim.at.session != session);
        if state.active == Some(session) {
            state.active = None;
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// A peer that observed the close forgets its presence before attaching `default`.
    pub(crate) fn forget_session(&mut self, session: Id) -> io::Result<()> {
        let catalog = self.catalog.verify()?;
        if catalog.records().session(session).is_some() {
            return Err(invalid("Session still exists"));
        }
        let mut state = self.state.clone();
        if state.active == Some(session) {
            state.active = None;
        }
        // Claims on removed rows protect nothing and would block no one, but drop them.
        state.claims.retain(|_, claim| claim.at.session != session);
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }
}

/// Every row of one session, sorted by its catalog order, which changes when
/// tabs are pinned or grouped.
fn session_rows(records: &Records, session: Id) -> Vec<Tab> {
    let rows = records.tabs().filter(|tab| tab.session == session);
    let mut rows: Vec<_> = rows.cloned().collect();
    rows.sort_unstable_by_key(|tab| (tab.order, tab.id));
    rows
}

fn scratch_content(tab: &Tab) -> Option<u64> {
    match tab.kind {
        TabKind::Scratch { content, .. } => Some(content),
        _ => None,
    }
}

fn changed() -> io::Error {
    io::Error::other("Session changed. Review Close again.")
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        document::Cancellation,
        recovery::{
            Options,
            catalog::{
                Reader, Record, publish,
                registry::{Change, ChangeStatus, NewTab, TabChange, Work},
            },
            profile::{transact, transact_request, transact_tab},
        },
    };
    use std::{fs, path::Path};

    pub(in super::super) fn options(directory: &Path) -> Options {
        Options {
            root: directory.join("state"),
            reserve_bytes: 0,
            ..Options::default()
        }
    }

    pub(in super::super) fn create(registry: &mut Registry, name: &str) -> Session {
        let generation = transact(
            registry,
            Change::Create {
                name: name.into(),
                folder: None,
                server: None,
            },
        )
        .unwrap();
        let id = registry.created_at(generation).unwrap();
        tabs::require_session(&registry.saved(), id).unwrap()
    }

    pub(in super::super) fn scratch(registry: &mut Registry, session: Id, text: &str) -> Tab {
        use crate::document::{Document, Edit, OpenOptions, TextRange};
        let mut document = Document::new(OpenOptions::default()).unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text,
                }],
                &cancel,
            )
            .unwrap();
        let object = registry
            .writer()
            .prepare(Some(&document.snapshot().unwrap()), &cancel)
            .unwrap();
        transact_tab(
            registry,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Scratch(object, View::default()),
            },
        )
        .unwrap()
    }

    pub(in super::super) fn named(registry: &mut Registry, session: Id, path: &Path) -> Tab {
        transact_tab(
            registry,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Named(path.to_owned()),
            },
        )
        .unwrap()
    }

    /// Place a scratch in Recovery, as an overflow or unloadable row would be.
    pub(in super::super) fn retain(options: &Options, id: Id, diagnostic: &str) {
        let path = options.root.join("catalog");
        let generation = Reader::open(&path).unwrap().generation + 1;
        let rows: Vec<_> = Reader::open(&path)
            .unwrap()
            .map(|row| {
                let mut row = row.unwrap();
                if let Record::Tab(tab) = &mut row
                    && tab.id == id
                    && let TabKind::Scratch {
                        recovery,
                        diagnostic: text,
                        ..
                    } = &mut tab.kind
                {
                    *recovery = true;
                    *text = diagnostic.into();
                }
                Ok(row)
            })
            .collect();
        publish(options, generation, rows)
            .unwrap()
            .confirmed()
            .unwrap();
    }

    pub(in super::super) fn batch(survey: &CloseSurvey, destination: Option<&Session>) -> Change {
        Change::Close(CloseBatch {
            session: (survey.session.id, survey.session.membership),
            viewers: survey.viewers.clone(),
            tabs: survey.tabs.iter().map(Approved::of).collect(),
            destination: destination.map(|session| (session.id, session.membership)),
            checkpoints: Vec::new(),
        })
    }

    fn object_path(options: &Options, tab: &Tab) -> std::path::PathBuf {
        let TabKind::Scratch {
            creator, object, ..
        } = tab.kind
        else {
            panic!("expected a scratch")
        };
        options.object_path(creator, object)
    }

    /// Q1, Q2. Discard All removes rows and objects; the ordinal returns with a new ID.
    #[test]
    fn close_discards_rows_and_reuses_the_ordinal_with_a_new_identity() {
        let fixture = tempfile::tempdir().unwrap();
        let options = options(fixture.path());
        let mut owner = Registry::open(options.clone()).unwrap();
        let default = owner.page(None).unwrap()[0].clone();
        assert!(
            owner.close_survey(default.id).is_err(),
            "default is permanent"
        );
        let session = create(&mut owner, "");
        assert_eq!(session.ordinal, 1);
        let file = fixture.path().join("kept.txt");
        fs::write(&file, b"on disk").unwrap();
        named(&mut owner, session.id, &file);
        let empty = scratch(&mut owner, session.id, "");
        let text = scratch(&mut owner, session.id, "text");
        let lost = scratch(&mut owner, session.id, "lost");
        retain(&options, lost.id, "Scratch object is missing");
        let survey = owner.close_survey(session.id).unwrap();
        assert_eq!(survey.tabs.len(), 4);
        assert!(survey.blockers.is_empty() && survey.viewers.is_empty());
        let objects = [&empty, &text].map(|tab| object_path(&options, tab));
        assert!(objects.iter().all(|path| path.exists()));
        transact(&mut owner, batch(&survey, None)).unwrap();
        let sessions = owner.page(None).unwrap();
        assert_eq!(
            sessions,
            [default.clone()].map(|mut d| {
                d.membership = sessions[0].membership;
                d
            })
        );
        assert!(objects.iter().all(|path| !path.exists()), "no resurrection");
        assert_eq!(fs::read(&file).unwrap(), b"on disk");
        drop(owner);
        let mut relaunched = Registry::open(options).unwrap();
        assert_eq!(relaunched.page(None).unwrap().len(), 1);
        let reused = create(&mut relaunched, "");
        assert_eq!(reused.ordinal, 1);
        assert_ne!(reused.id, session.id, "a reused number is a new session");
        assert!(
            relaunched
                .snapshot(Some(reused.id), None)
                .unwrap()
                .unwrap()
                .tabs
                .is_empty()
        );
    }

    /// Q3. Peer work, newer checkpoints, unseen viewers and attachments refuse the close.
    #[test]
    fn close_rechecks_peer_work_viewers_and_scratch_revisions() {
        let fixture = tempfile::tempdir().unwrap();
        let options = options(fixture.path());
        let mut owner = Registry::open(options.clone()).unwrap();
        let mut peer = Registry::open(options.clone()).unwrap();
        let default = owner.page(None).unwrap()[0].id;
        let session = create(&mut owner, "Work");
        let row = scratch(&mut owner, session.id, "base");
        let at = TabAuthority::from(&row);
        let original = || fs::read(options.root.join("catalog")).unwrap();

        peer.claim(at, scratch_content(&row), Work::Dirty).unwrap();
        let survey = owner.close_survey(session.id).unwrap();
        assert_eq!(survey.blockers.len(), 1, "{:?}", survey.blockers);
        let before = original();
        assert!(transact(&mut owner, batch(&survey, None)).is_err());
        assert_eq!(original(), before, "no partial close");
        peer.release(at, Work::Dirty).unwrap();

        // A newer checkpoint than the examined revision must not be discarded.
        let examined = owner.close_survey(session.id).unwrap();
        let object = peer
            .writer()
            .prepare(None, &Cancellation::default())
            .unwrap();
        transact(
            &mut peer,
            Change::Tab(TabChange::Checkpoint {
                at,
                base: scratch_content(&row).unwrap(),
                object: Some(object),
                view: View::default(),
            }),
        )
        .unwrap();
        let error = transact(&mut owner, batch(&examined, None)).unwrap_err();
        assert!(error.to_string().contains("Review Close"), "{error}");

        // A viewer that joined after the warning requires confirmation again.
        let survey = owner.close_survey(session.id).unwrap();
        peer.presence(Some(default), Some(session.id)).unwrap();
        let busy = owner.close_survey(session.id).unwrap();
        assert!(busy.blockers.iter().any(|b| b.contains("opening")));
        let error = transact(&mut owner, batch(&survey, None)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let generation = Reader::open(&options.root.join("catalog"))
            .unwrap()
            .generation;
        peer.attach(Some(default), session.id, generation).unwrap();
        let error = transact(&mut owner, batch(&survey, None)).unwrap_err();
        assert!(error.to_string().contains("started viewing"), "{error}");
        let warned = owner.close_survey(session.id).unwrap();
        assert_eq!(warned.viewers, [peer.instance()]);
        transact(&mut owner, batch(&warned, None)).unwrap();
        assert!(peer.snapshot(Some(session.id), None).is_err());
        assert!(
            peer.claim(at, None, Work::Dirty).is_err(),
            "a late edit has no target"
        );
        peer.forget_session(session.id).unwrap();
        peer.presence(None, Some(default)).unwrap();
    }

    /// Q2. Move All keeps order, contents and Recovery placement, or nothing at all.
    #[test]
    fn move_all_is_atomic_and_preserves_order_and_recovery() {
        let fixture = tempfile::tempdir().unwrap();
        let options = options(fixture.path());
        let mut owner = Registry::open(options.clone()).unwrap();
        let destination = create(&mut owner, "Target");
        let source = create(&mut owner, "Source");
        let file = fixture.path().join("closed.txt");
        let rows = [
            scratch(&mut owner, source.id, "one"),
            scratch(&mut owner, source.id, ""),
        ];
        named(&mut owner, source.id, &file);
        let retained = scratch(&mut owner, source.id, "three");
        retain(&options, retained.id, "Cannot open scratch object: test");
        let stale = tabs::require_session(&owner.saved(), destination.id).unwrap();
        for n in 0..160 {
            named(
                &mut owner,
                destination.id,
                &fixture.path().join(format!("d{n}")),
            );
        }
        let survey = owner.close_survey(source.id).unwrap();
        let before = fs::read(options.root.join("catalog")).unwrap();
        let error = transact(&mut owner, batch(&survey, Some(&stale))).unwrap_err();
        assert!(error.to_string().contains("Destination changed"), "{error}");
        assert!(
            ChooseAgain::matches(&error),
            "a changed destination is typed"
        );
        assert_eq!(fs::read(options.root.join("catalog")).unwrap(), before);
        let target = tabs::require_session(&owner.saved(), destination.id).unwrap();
        // An uncertain acknowledgement resolves to the single published close.
        let mut interrupted = Registry::open(Options {
            faults: Some(std::sync::Arc::new(FailSync::default())),
            ..options.clone()
        })
        .unwrap();
        let request = Id::fresh().unwrap();
        let survey = interrupted.close_survey(source.id).unwrap();
        let status = interrupted
            .change(request, batch(&survey, Some(&target)))
            .unwrap();
        assert!(matches!(status, ChangeStatus::Uncertain { .. }));
        drop(interrupted);
        let view = owner.snapshot(Some(destination.id), None).unwrap().unwrap();
        let moved: Vec<_> = view.tabs.iter().rev().take(2).rev().collect();
        assert_eq!(
            moved.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [rows[0].id, rows[1].id]
        );
        let page = owner.recovery_page(destination.id, None, false).unwrap();
        assert_eq!(page.len(), 1);
        assert!(matches!(&page[0].kind,
            TabKind::Scratch { recovery: true, diagnostic, .. } if diagnostic.contains("test")));
        assert!(owner.page(None).unwrap().iter().all(|s| s.id != source.id));
        let (file, _) = owner
            .pin_scratch(
                TabAuthority::from(moved[0]),
                scratch_content(moved[0]).unwrap(),
            )
            .unwrap();
        assert_eq!(io::read_to_string(file).unwrap(), "one");
        assert!(
            transact_request(&mut owner, request, batch(&survey, Some(&target))).is_err(),
            "a stale replay cannot close anything else"
        );
    }

    /// C8: moved scratches arrive ungrouped, in the order they were shown,
    /// and a destination without a focus gets the first tab it shows.
    #[test]
    fn move_all_drops_placement_and_keeps_the_display_order() {
        use crate::recovery::catalog::registry::{
            PlaceBatch, PlaceTab, PlaceTo, placement::tests::Fixture,
        };
        for target_tabs in ["", "xyz"] {
            let mut work = Fixture::new("n");
            let source = work.session;
            let texts = ["one", "two", "three", "four"];
            let rows = texts.map(|text| scratch(&mut work.registry, source, text));
            let place = |work: &mut Fixture, row: &Tab, to| {
                let place = PlaceBatch {
                    session: source,
                    tabs: vec![PlaceTab {
                        at: TabAuthority::from(row),
                        from: Placement::Ungrouped,
                        name: String::new(),
                    }],
                    to,
                };
                work.change(Change::Place(place)).unwrap();
            };
            let docs = PlaceTo::NewGroup {
                name: "Docs".into(),
                color: 1,
            };
            let order = |work: &Fixture| {
                let rows = session_rows(&work.registry.saved(), source);
                rows.iter().map(|row| row.id).collect::<Vec<_>>()
            };
            let survey = work.registry.close_survey(source).unwrap();
            place(&mut work, &rows[2], docs);
            place(&mut work, &rows[0], PlaceTo::Pinned);
            // The first row is the named tab.
            let scratches = [1, 3, 2, 0].map(|row: usize| rows[row].id);
            assert_eq!(order(&work)[1..], scratches);

            work.session = create(&mut work.registry, "Target").id;
            for name in target_tabs.chars() {
                let path = format!("/{name}");
                named(&mut work.registry, work.session, Path::new(&path));
            }
            if !target_tabs.is_empty() {
                work.place("z", PlaceTo::Pinned).unwrap();
            }
            let target = tabs::require_session(&work.registry.saved(), work.session).unwrap();
            assert_eq!(target.focus, None);
            // The survey was taken before the tabs were placed. That reorders
            // the rows but changes nothing the user approved.
            work.change(batch(&survey, Some(&target))).unwrap();
            let view = work.registry.snapshot(Some(target.id), None).unwrap();
            let view = view.unwrap();
            let moved = &view.tabs[target_tabs.len()..];
            assert_eq!(
                moved.iter().map(|tab| tab.id).collect::<Vec<_>>(),
                [0, 2, 1, 3].map(|row: usize| rows[row].id)
            );
            assert!(
                moved
                    .iter()
                    .all(|tab| tab.placement == Placement::Ungrouped)
            );
            assert_eq!(view.session.focus, Some(view.tabs[0].id));
            assert_eq!(view.groups, []);
        }
    }

    /// Lets the disk confirm no change: neither the block that was appended nor
    /// the new file that is written when that fails.
    #[derive(Debug, Default)]
    pub(in super::super) struct FailSync(std::sync::atomic::AtomicBool);

    impl crate::recovery::FaultInjector for FailSync {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            use std::sync::atomic::Ordering;
            match point {
                crate::document::IoPoint::Publish => self.0.store(true, Ordering::Release),
                crate::document::IoPoint::JournalSync if self.0.load(Ordering::Acquire) => {
                    return Err(io::Error::other("injected journal sync failure"));
                }
                crate::document::IoPoint::DirectorySync if self.0.swap(false, Ordering::AcqRel) => {
                    return Err(io::Error::other("injected directory sync failure"));
                }
                _ => {}
            }
            Ok(())
        }
    }
}
