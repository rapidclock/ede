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
    Reader, Record, Registry, ScratchCheckpoint, Session, SessionUpdate, Tab, TabAuthority,
    TabUpdate, Update, instance_is_live, invalid, tabs,
};
use crate::{
    document::Cancellation,
    recovery::{Id, View, catalog::TabKind, lock_file},
};
use std::{error, fmt, io, path::Path};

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

/// Bound the rows a single close examines in memory, including retained scratches.
const MAX_CLOSE_ROWS: usize = 4096;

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

/// The exact state the user approved. Any difference at commit refuses the close.
pub(crate) struct CloseBatch {
    /// Session identity and the membership revision observed by the survey.
    pub(crate) session: (Id, u64),
    /// Peer instances included in the viewer warning.
    pub(crate) viewers: Vec<Id>,
    /// Every row with its membership authority and, for scratches, content revision.
    pub(crate) tabs: Vec<(TabAuthority, Option<u64>)>,
    /// **Move All** destination and its observed membership revision.
    pub(crate) destination: Option<(Id, u64)>,
    /// Newly prepared objects for scratches whose local text was not yet durable.
    pub(crate) checkpoints: Vec<(Id, ScratchCheckpoint, View)>,
}

impl Registry {
    /// Read the target and peer activity without reserving anything.
    pub(crate) fn close_survey(&self, id: Id) -> io::Result<CloseSurvey> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let session = tabs::require_session(&path, id)?;
        if session.ordinal == 0 {
            return Err(invalid("The default session cannot be closed"));
        }
        let rows = session_rows(&path, id)?;
        let mut viewers = Vec::new();
        let mut blockers = Vec::new();
        let mut attaching = false;
        let mut dirty = 0usize;
        let mut saving = 0usize;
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
                if rows.iter().any(|row| row.id == claim.at.id) {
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
                blockers.push(format!(
                    "Another window is capturing {label}. Stop it in that window."
                ));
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
        path: &Path,
        generation: u64,
        batch: CloseBatch,
    ) -> io::Result<Update> {
        let (id, membership) = batch.session;
        let session = tabs::require_session(path, id)?;
        if session.ordinal == 0 {
            return Err(invalid("The default session cannot be closed"));
        }
        if session.membership != membership {
            return Err(changed());
        }
        let rows = session_rows(path, id)?;
        if rows.len() != batch.tabs.len()
            || rows.iter().zip(&batch.tabs).any(|(row, (at, content))| {
                TabAuthority::from(row) != *at || scratch_content(row) != *content
            })
        {
            return Err(changed());
        }
        let instances = self.options.root.join("instances");
        for row in &rows {
            if self
                .state
                .claims
                .get(&row.id)
                .is_some_and(|claim| claim.transition.is_some())
            {
                return Err(io::Error::other("Finish saving before closing the session"));
            }
            self.check_peer_work(row.id, true)?;
            if let TabKind::Stream { owner, .. } = row.kind
                && owner != self.instance
                && instance_is_live(&instances, owner)?
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Another window is capturing a stream in this session",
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
        let mut checkpoints = batch.checkpoints;
        let moving: Vec<_> = rows
            .iter()
            .filter(|row| matches!(row.kind, TabKind::Scratch { .. }))
            .collect();
        if checkpoints
            .iter()
            .any(|(tab, ..)| !moving.iter().any(|row| row.id == *tab))
        {
            return Err(invalid("Checkpoint does not belong to a moving scratch"));
        }
        if let Some((destination, expected)) = batch.destination {
            let mut target = tabs::require_session(path, destination)?;
            if target.id == id {
                return Err(invalid("Choose another session"));
            }
            if target.membership != expected {
                return Err(ChooseAgain::error(
                    "Destination changed. Choose the destination again.".into(),
                ));
            }
            let mut order = 0u64;
            let mut ordinary = 0usize;
            let mut first = None;
            for row in session_rows(path, destination)? {
                order = order.max(
                    row.order
                        .checked_add(1)
                        .ok_or_else(|| invalid("Tab ordering limit reached"))?,
                );
                if !matches!(row.kind, TabKind::Scratch { recovery: true, .. }) {
                    ordinary += 1;
                    first = first.or(Some(row.id));
                }
            }
            // Retained scratches also count: they may be restored after the move.
            if ordinary + moving.len() > crate::TAB_LIMIT {
                return Err(ChooseAgain::error(format!(
                    "{} has room for {} more tabs; {} scratches need to move",
                    target.label(),
                    crate::TAB_LIMIT.saturating_sub(ordinary),
                    moving.len()
                )));
            }
            for (index, row) in moving.iter().enumerate() {
                let mut tab = (*row).clone();
                if let Some(position) = checkpoints.iter().position(|(id, ..)| *id == tab.id) {
                    let (_, object, view) = checkpoints.swap_remove(position);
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
                tab.order = order
                    .checked_add(index as u64)
                    .ok_or_else(|| invalid("Tab ordering limit reached"))?;
                if first.is_none() && !matches!(tab.kind, TabKind::Scratch { recovery: true, .. }) {
                    first = Some(tab.id);
                }
                tabs_update.push(TabUpdate {
                    replaces: Some(tab.id),
                    replacement: Some(tab),
                });
            }
            target.focus = target.focus.or(first);
            target.membership = generation;
            sessions.push(SessionUpdate {
                replaces: Some(target.id),
                session: target,
            });
        } else if !checkpoints.is_empty() {
            return Err(invalid("Discarded scratches need no checkpoint"));
        }
        for row in &rows {
            if !tabs_update
                .iter()
                .any(|update| update.replaces == Some(row.id))
            {
                tabs_update.push(TabUpdate {
                    replaces: Some(row.id),
                    replacement: None,
                });
            }
        }
        Ok(Update {
            sessions,
            tabs: tabs_update,
            removed: Some(id),
        })
    }

    /// Drop local claims and presence that named the closed session.
    pub(crate) fn finish_close(&mut self, session: Id) -> io::Result<()> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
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
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        if tabs::require_session(&path, session).is_ok() {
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

/// Every row of one session, sorted by its stable order.
fn session_rows(path: &Path, session: Id) -> io::Result<Vec<Tab>> {
    let mut rows = Vec::new();
    for row in Reader::open(path)? {
        if let Record::Tab(tab) = row?
            && tab.session == session
        {
            if rows.len() == MAX_CLOSE_ROWS {
                return Err(invalid("Session has too many rows to close at once"));
            }
            rows.push(tab);
        }
    }
    rows.sort_unstable_by_key(|tab| (tab.order, tab.id));
    Ok(rows)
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
mod tests {
    use super::*;
    use crate::recovery::{
        Options,
        catalog::{
            publish,
            registry::{Change, ChangeStatus, NewTab, TabChange, Work},
        },
        profile::{transact, transact_request, transact_tab},
    };
    use std::fs;

    fn options(directory: &Path) -> Options {
        Options {
            root: directory.join("state"),
            reserve_bytes: 0,
            ..Options::default()
        }
    }

    fn create(registry: &mut Registry, name: &str) -> Session {
        let generation = transact(
            registry,
            Change::Create {
                name: name.into(),
                folder: None,
            },
        )
        .unwrap();
        let id = registry.created_at(generation).unwrap();
        tabs::require_session(&registry.path(), id).unwrap()
    }

    fn scratch(registry: &mut Registry, session: Id, text: &str) -> Tab {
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

    fn named(registry: &mut Registry, session: Id, path: &Path) -> Tab {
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
    fn retain(options: &Options, id: Id, diagnostic: &str) {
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

    fn batch(survey: &CloseSurvey, destination: Option<&Session>) -> Change {
        Change::Close(CloseBatch {
            session: (survey.session.id, survey.session.membership),
            viewers: survey.viewers.clone(),
            tabs: survey
                .tabs
                .iter()
                .map(|tab| (TabAuthority::from(tab), scratch_content(tab)))
                .collect(),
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

    /// Leaving a session saves the views of rows that are still as the window
    /// saw them. A row that moved, closed or changed content keeps what the
    /// catalog has, and a focus outside the session is dropped.
    #[test]
    fn leaving_saves_views_only_on_unchanged_rows() {
        use crate::recovery::catalog::{
            Binding, NamedVersion, SavedView, registry::tabs::ViewBatch,
        };
        let fixture = tempfile::tempdir().unwrap();
        let mut owner = Registry::open(options(fixture.path())).unwrap();
        let session = create(&mut owner, "Left").id;
        let elsewhere = create(&mut owner, "Other").id;
        let file = named(&mut owner, session, &fixture.path().join("file"));
        let same = scratch(&mut owner, session, "same");
        let edited = scratch(&mut owner, session, "edited");
        let moved = scratch(&mut owner, session, "moved");
        let closed = named(&mut owner, session, &fixture.path().join("closed"));
        let other = named(&mut owner, elsewhere, &fixture.path().join("other"));
        transact(
            &mut owner,
            Change::Tab(TabChange::Remove {
                at: TabAuthority::from(&closed),
                content: None,
            }),
        )
        .unwrap();
        let view = View {
            caret: 3,
            ..View::default()
        };
        let version = NamedVersion {
            device: 1,
            inode: 2,
            len: 3,
            modified: (4, 5),
            changed: (6, 7),
        };
        let saved = |tab: &Tab, stale: u64| {
            let binding = match scratch_content(tab) {
                Some(content) => Binding::Scratch(content + stale),
                None => Binding::Named(version),
            };
            (TabAuthority::from(tab), SavedView { binding, view })
        };
        let mut left = saved(&moved, 0);
        left.0.membership += 1;
        let batch = |focus| ViewBatch {
            session,
            focus,
            views: vec![
                saved(&file, 0),
                saved(&same, 0),
                saved(&edited, 1),
                left,
                saved(&closed, 0),
            ],
        };
        for (focus, kept) in [(same.id, Some(same.id)), (other.id, None)] {
            transact(&mut owner, Change::Views(batch(Some(focus)))).unwrap();
            let after = owner.snapshot(Some(session), None).unwrap().unwrap();
            assert_eq!(after.session.focus, kept);
            let views: Vec<_> = after.tabs.iter().map(|tab| (tab.id, tab.view)).collect();
            assert_eq!(
                views,
                [
                    (file.id, Some(saved(&file, 0).1)),
                    (same.id, Some(saved(&same, 0).1)),
                    (edited.id, edited.view),
                    (moved.id, moved.view),
                ]
            );
        }
        let mut gone = batch(None);
        gone.session = Id::fresh().unwrap();
        let error = transact(&mut owner, Change::Views(gone)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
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
        for n in 0..crate::TAB_LIMIT - 2 {
            named(
                &mut owner,
                destination.id,
                &fixture.path().join(format!("d{n}")),
            );
        }
        let full = tabs::require_session(&owner.path(), destination.id).unwrap();
        let survey = owner.close_survey(source.id).unwrap();
        let before = fs::read(options.root.join("catalog")).unwrap();
        let error = transact(&mut owner, batch(&survey, Some(&full))).unwrap_err();
        assert!(error.to_string().contains("room for 2"), "{error}");
        assert!(ChooseAgain::matches(&error), "a full destination is typed");
        assert_eq!(fs::read(options.root.join("catalog")).unwrap(), before);
        let removed = owner
            .snapshot(Some(destination.id), None)
            .unwrap()
            .unwrap()
            .tabs[0]
            .clone();
        transact(
            &mut owner,
            Change::Tab(TabChange::Remove {
                at: TabAuthority::from(&removed),
                content: None,
            }),
        )
        .unwrap();
        let roomy = tabs::require_session(&owner.path(), destination.id).unwrap();
        // An uncertain acknowledgement resolves to the single published close.
        let mut interrupted = Registry::open(Options {
            faults: Some(std::sync::Arc::new(FailSync::default())),
            ..options.clone()
        })
        .unwrap();
        let request = Id::fresh().unwrap();
        let survey = interrupted.close_survey(source.id).unwrap();
        let status = interrupted
            .change(request, batch(&survey, Some(&roomy)))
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
            transact_request(&mut owner, request, batch(&survey, Some(&roomy))).is_err(),
            "a stale replay cannot close anything else"
        );
    }

    /// Fail only the directory sync that follows a catalog rename.
    #[derive(Debug, Default)]
    struct FailSync(std::sync::atomic::AtomicBool);

    impl crate::recovery::FaultInjector for FailSync {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            use std::sync::atomic::Ordering;
            match point {
                crate::document::IoPoint::Publish => self.0.store(true, Ordering::Release),
                crate::document::IoPoint::DirectorySync if self.0.swap(false, Ordering::AcqRel) => {
                    return Err(io::Error::other("injected directory sync failure"));
                }
                _ => {}
            }
            Ok(())
        }
    }
}
