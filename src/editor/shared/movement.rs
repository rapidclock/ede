//! Move loaded documents without reopening files or rebuilding history.

use super::*;
use crate::recovery::{
    catalog::registry::{MoveBatch, MoveItem, MovedGroup, PlacementError},
    profile::transact_request,
};

/// Decides between a dialog's Cancel and the worker's final admission of the
/// request the dialog sent.
#[derive(Debug, Default)]
pub(crate) struct RequestGate {
    decided: AtomicBool,
    cancel: Cancellation,
}

impl RequestGate {
    /// Once publication starts the user must wait for the receipt.
    pub(crate) fn dismiss(&self) -> bool {
        if self.decided.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.cancel.cancel();
        true
    }

    /// Whether the worker may go on. Afterwards the user can only wait.
    pub(crate) fn admit(&self) -> bool {
        !self.decided.swap(true, Ordering::AcqRel)
    }
}

/// The chooser freezes its stable selection before submitting to the coordinator.
#[derive(Debug, Clone)]
pub(crate) struct MoveRequest {
    pub(crate) source: (Id, u64),
    pub(crate) destination: (Id, u64),
    pub(crate) tabs: Vec<TabId>,
    /// The group that moves as a whole, with `tabs` as the user saw them in it.
    pub(crate) group: Option<Id>,
    pub(crate) gate: Arc<RequestGate>,
}

impl Coordinator {
    /// The ordered coordinator keeps all local buffers reserved until the worker replies.
    pub(in crate::editor) fn move_tabs(&mut self, request: &MoveRequest) -> Result<(), Error> {
        if self.session_scope() != Some(request.source.0) || self.search.busy() {
            return Err(Error::Busy);
        }
        self.check_session_folder(request.destination.0)?;
        let mut captures = Vec::new();
        for &id in &request.tabs {
            let entry = self
                .tabs
                .with_id(id)
                .filter(|t| t.scope == Some(request.source.0))
                .ok_or_else(|| self.tab_left(request))?;
            let attached = entry
                .shared
                .as_ref()
                .ok_or_else(|| io::Error::other("Cannot move a private comparison"))?;
            let state = self.state(id).ok_or(Error::StaleRevision)?;
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            // An address stays with this window, which has its connection.
            let is_address = matches!(&attached.row.kind,
                TabKind::Stream { owner, remote: Some(_), .. }
                    if *owner == shared.profile.instance);
            let is_stream = matches!(attached.row.kind, TabKind::Stream { .. });
            if (state.live.is_some() || is_stream) && !is_address {
                return Err(io::Error::other("Cannot move a live stream").into());
            }
            if attached.conflicted || state.attention || state.uncertain.is_some() {
                return Err(io::Error::other("Resolve tab errors before moving").into());
            }
            // A tab that rests moves as it is. One that is not loaded has no
            // text here, and the text of one that is asleep is in the catalog
            // or in its file, or stays with it as unsaved edits.
            let resting = state.rest != crate::editor::session::Rest::Awake;
            // Neither has a text that the catalog could have another one of.
            let is_loaded = !resting && !is_address;
            if (is_loaded
                && (attached.loaded != Some(attached.authority()) || attached.pending_load))
                || state.pending_edit.is_some()
                || state.pending_shared_save.is_some()
                || state.screen.loading
                || self.saving_for(id)
                || self.queued_for(id)
                || self.export.as_ref().is_some_and(|export| export.tab == id)
                || self.view_cancel.receiving_for(id)
                || shared.checkpoint.as_ref().is_some_and(|c| c.tab == id)
                || shared.checkpoint_ack.is_some_and(|c| c.tab == id)
            {
                return Err(io::Error::other("Tab busy. Retry Move when ready.").into());
            }
            let mark = self.shared_mark(id);
            if mark.is_none() && is_loaded {
                return Err(Error::Busy);
            }
            let item = MoveItem {
                at: TabAuthority::from(&attached.row),
                base: attached.content(),
                checkpoint: None,
            };
            // Never the text of a resting scratch: another window may have stored
            // a newer one, which this would replace.
            let changed = mark.filter(|mark| {
                !resting
                    && attached.is_scratch()
                    && !attached
                        .acknowledged
                        .is_some_and(|ack| ack.same_content(*mark))
            });
            let snapshot = if let Some(mark) = changed {
                let snapshot = self.snapshot_of(mark.document)?;
                if snapshot.revision() != mark.revision {
                    return Err(Error::StaleRevision);
                }
                Some((snapshot, mark.view))
            } else {
                None
            };
            self.yield_refresh_for_edit(id)?;
            captures.push((item, snapshot));
        }
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let gate = request.gate.clone();
        let mut batch = MoveBatch {
            source: request.source,
            destination: request.destination,
            items: Vec::with_capacity(captures.len()),
            group: request.group,
        };
        let stop = self.stop.clone();
        let events = self.events.clone();
        let result = shared.profile.call(move |registry| {
            let writer = registry.writer();
            for (mut item, snapshot) in captures {
                if let Some((snapshot, view)) = snapshot {
                    item.checkpoint = Some((writer.prepare(Some(&snapshot), &gate.cancel)?, view));
                }
                batch.items.push(item);
            }
            let request = Id::fresh()?;
            if !gate.admit() || stop.load(Ordering::Acquire) {
                return Err(io::Error::other("Move canceled"));
            }
            // Never replay a possibly published batch. Keep the old claims until the
            // receipt is durable and the new claim file has replaced the old one.
            if let Err(error) = transact_request(registry, request, Change::Move(batch))
                && registry.pending() != Some(request)
            {
                return Err(error);
            }
            let mut notified = false;
            loop {
                let mut result = Ok(());
                if registry.pending() == Some(request) {
                    result = registry.resolve(request).map(drop);
                    if result.is_err() && registry.pending().is_none() {
                        // The disk did not keep it: nothing was moved.
                        return result.map(|()| (Vec::new(), None));
                    }
                }
                let result = result.and_then(|()| registry.finish_move(request));
                if result.is_ok() || stop.load(Ordering::Acquire) {
                    return result.map(|rows| (rows, registry.moved_group(request).cloned()));
                }
                if !notified && let Err(error) = &result {
                    notified = events
                        .try_send(Event::MoveWaiting(
                            gate.clone(),
                            format!("Retrying move sync: {error}"),
                        ))
                        .is_ok();
                }
                thread::sleep(Duration::from_millis(250));
            }
        });
        shared.refresh_after_publication();
        let (rows, moved_group) = result?;
        shared.sessions_page = None;
        let dest = request.destination.0;
        let local: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.scope == Some(request.source.0))
            .map(|t| t.id)
            .collect();
        for (&id, row) in request.tabs.iter().zip(rows) {
            let mark = self.shared_mark(id);
            let entry = self.tabs.with_id_mut(id).expect("reserved tab");
            let attached = entry.shared.as_mut().expect("reserved shared row");
            entry.scope = Some(dest);
            attached.row = row;
            // What was still to be loaded still is.
            if attached.pending_load {
                continue;
            }
            attached.loaded = Some(attached.authority());
            if attached.is_scratch() {
                attached.acknowledged = mark;
                attached.claim = false;
                if let Some(state) = self.state_mut(id) {
                    state.screen.modified = false;
                }
            }
        }
        let moved: HashSet<TabId> = request.tabs.iter().copied().collect();
        self.tabs.sort_by_key(|t| moved.contains(&t.id));
        self.search.invalidate_documents();
        let visible = self.tabs.iter().filter(|tab| self.visible(tab));
        let visible: Vec<_> = visible.map(|tab| tab.id).collect();
        self.park_departing(&local, &request.tabs, &visible);
        if let Some(group) = moved_group {
            self.event(Event::Notice(report(&group)));
        }
        Ok(())
    }

    /// Why nothing moves when a tab to move is not in the session any more.
    fn tab_left(&self, request: &MoveRequest) -> Error {
        let Some(group) = request.group else {
            return Error::StaleRevision;
        };
        let groups = self.shared.as_ref().map(|shared| &shared.groups);
        let known = groups
            .and_then(|groups| groups.get(&request.source.0))
            .is_some_and(|groups| groups.collapsed(group).is_some());
        let refusal = if known {
            PlacementError::GroupChanged
        } else {
            PlacementError::GroupGone
        };
        io::Error::from(refusal).into()
    }

    /// Show the nearest `visible` tab when the active one is `departing`, and
    /// none without one. Prefer the next tab on a tie, counting only rows of
    /// this session.
    pub(super) fn park_departing(
        &mut self,
        local: &[TabId],
        departing: &[TabId],
        visible: &[TabId],
    ) {
        let active = self
            .tab
            .screen
            .tab
            .and_then(|id| local.iter().position(|t| *t == id && departing.contains(t)));
        if let Some(index) = active {
            let departing: HashSet<_> = departing.iter().collect();
            let visible: HashSet<_> = visible.iter().collect();
            let fallback = local
                .iter()
                .enumerate()
                .filter(|(_, id)| !departing.contains(id) && visible.contains(id))
                .min_by_key(|(i, _)| (i.abs_diff(index), *i < index));
            if let Some((_, &next)) = fallback {
                if let Err(error) = self.switch_tab(next) {
                    self.tab.screen.message = error.to_string();
                }
            } else {
                self.show_nothing();
            }
        }
    }
}

/// What the status row says when a group has moved.
fn report(group: &MovedGroup) -> String {
    let MovedGroup {
        name,
        arrived,
        session,
    } = group;
    if name == arrived {
        format!("Moved group {name} to {session}")
    } else {
        format!("Moved group {name} to {session} as {arrived}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            Modal,
            tabs::{
                Button,
                tests::{current, row},
            },
        },
        editor::{
            shared::{
                placement::tests::{
                    FailSync, Window, collapse, collapsed, group, load_all, new_group, open,
                    options, place, quit, shown, tab,
                },
                tests::{settle, window},
            },
            tests::{contents, coordinator, stream},
        },
        recovery::catalog::registry::{PlaceTo, Registry, Section},
        test_support::ForgetfulDisk,
        ui::Control,
    };

    /// A queued old-source action cannot follow the tab into a new session.
    #[test]
    fn move_tabs_revokes_source_edits_and_close() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        let request = MoveRequest {
            source: (sessions[1].id, sessions[1].membership),
            destination: (sessions[0].id, sessions[0].membership),
            tabs: vec![id],
            group: None,
            gate: Arc::default(),
        };
        local.move_tabs(&request).unwrap();
        assert!(
            local
                .action(Action::ForTab(id, Box::new(Action::Insert("lost".into()))))
                .is_err(),
            "old source cannot edit"
        );
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        local.events = sender;
        local.action(Action::Guard(After::Close(id))).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::CloseSkipped(_, tab)) if tab == id));
        local.action(Action::RemoveTab(id)).unwrap();
        local.attach_session(Some(sessions[0].id)).unwrap();
        assert_eq!(contents(&mut local), "kept");
    }

    /// A move that the disk did not keep was not made: the tab is where it
    /// was, with its text, and can be moved again.
    #[test]
    fn a_move_that_the_disk_did_not_keep_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let disk = Arc::new(ForgetfulDisk::new(root.path().join("state/catalog")));
        let options = Options {
            root: root.path().join("state"),
            faults: Some(disk.clone()),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        local.events = sender;
        let id = local.tab.screen.tab.unwrap();
        let peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        let tabs = |session: usize| {
            let view = peer.snapshot(Some(sessions[session].id), None).unwrap();
            view.unwrap().tabs.len()
        };
        let request = MoveRequest {
            source: (sessions[1].id, sessions[1].membership),
            destination: (sessions[0].id, sessions[0].membership),
            tabs: vec![id],
            group: None,
            gate: Arc::default(),
        };
        disk.armed.store(true, Ordering::Release);
        let error = local.move_tabs(&request).unwrap_err();
        assert!(disk.forgot());
        assert_eq!(error.to_string(), "The disk did not keep the change");
        assert!(events.try_iter().any(|event| matches!(event,
            Event::MoveWaiting(_, note) if note == "Retrying move sync: injected disk failure")));
        assert_eq!((tabs(0), tabs(1)), (0, 1));
        assert_eq!(local.session_scope(), Some(sessions[1].id));
        assert_eq!(local.tab.screen.tab, Some(id));
        assert_eq!(contents(&mut local), "kept");
        let again = MoveRequest {
            gate: Arc::default(),
            ..request
        };
        local.move_tabs(&again).unwrap();
        assert_eq!((tabs(0), tabs(1)), (1, 0));
        local.attach_session(Some(sessions[0].id)).unwrap();
        assert_eq!(contents(&mut local), "kept");
    }

    /// F13: a folder session whose folder is missing cannot receive tabs,
    /// as it cannot be switched to; the tab stays in its session.
    #[test]
    fn move_tabs_refuses_a_folder_session_whose_folder_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        let source = local.session_scope().unwrap();
        local.open_folder(&project).unwrap();
        let folder = local.session_scope().unwrap();
        local.attach_session(Some(source)).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let id = local.tab.screen.tab.unwrap();
        std::fs::rename(&project, root.path().join("moved")).unwrap();
        let peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        let membership = |id| sessions.iter().find(|s| s.id == id).unwrap().membership;
        let request = MoveRequest {
            source: (source, membership(source)),
            destination: (folder, membership(folder)),
            tabs: vec![id],
            group: None,
            gate: Arc::default(),
        };
        let error = local.move_tabs(&request).unwrap_err().to_string();
        assert!(error.contains("Folder not found"), "{error}");
        assert_eq!(local.session_scope(), Some(source));
        assert_eq!(local.tab.screen.tab, Some(id));
        assert_eq!(contents(&mut local), "kept");
        // Restored, the folder accepts the move.
        std::fs::rename(root.path().join("moved"), &project).unwrap();
        local.move_tabs(&request).unwrap();
    }

    /// A peer adds a tab to a parked session with many before our move: the
    /// move is planned again, and then the parked session has all of them.
    #[test]
    fn move_tabs_reconciles_a_parked_destination_that_changed() {
        const TABS: usize = 160;
        use crate::recovery::{catalog::registry::NewTab, profile::transact_tab};
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        let mut peer = Registry::open(options).unwrap();
        let dest = peer.page(None).unwrap()[0].id;
        let add = |r: &mut Registry, n| {
            transact_tab(
                r,
                TabChange::Add {
                    session: dest,
                    id: Id::fresh().unwrap(),
                    kind: NewTab::Named(root.path().join(format!("file-{n}"))),
                },
            )
            .unwrap()
        };
        for i in 0..TABS - 1 {
            add(&mut peer, i);
        }
        local
            .reconcile_shared(peer.snapshot(None, None).unwrap().unwrap(), &[])
            .unwrap();
        local.create_session("Source".into()).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("mine".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        let plan = |peer: &Registry| {
            let sessions = peer.page(None).unwrap();
            MoveRequest {
                source: (sessions[1].id, sessions[1].membership),
                destination: (dest, sessions[0].membership),
                tabs: vec![tab],
                group: None,
                gate: Arc::default(),
            }
        };
        let old = plan(&peer);
        let last = add(&mut peer, TABS - 1);
        assert!(
            local
                .move_tabs(&old)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        assert_eq!(contents(&mut local), "mine");
        let canceled = plan(&peer);
        assert!(canceled.gate.dismiss());
        assert!(local.move_tabs(&canceled).is_err());
        assert_eq!(contents(&mut local), "mine");
        local.move_tabs(&plan(&peer)).unwrap();
        local.attach_session(Some(dest)).unwrap();
        let ids: Vec<_> = local
            .tabs
            .iter()
            .filter(|t| t.scope == Some(dest))
            .map(|t| t.shared.as_ref().unwrap().row.id)
            .collect();
        assert_eq!(ids.len(), TABS + 1);
        assert_eq!(ids[TABS - 1], last.id);
        local.switch_tab(tab).unwrap();
        assert_eq!(contents(&mut local), "mine");
    }

    /// Compact can reuse a descriptor index after Undo followed by a divergent edit.
    #[test]
    fn move_tabs_checkpoints_new_branch_after_compaction() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let mut peer = Registry::open(options).unwrap();
        let switch = |peer: &Registry, local: &mut Coordinator, source: usize| {
            let sessions = peer.page(None).unwrap();
            let dest = 1 - source;
            local
                .move_tabs(&MoveRequest {
                    source: (sessions[source].id, sessions[source].membership),
                    destination: (sessions[dest].id, sessions[dest].membership),
                    group: None,
                    gate: Arc::default(),
                    tabs: vec![id],
                })
                .unwrap();
            local.attach_session(Some(sessions[dest].id)).unwrap();
        };
        local.action(Action::Insert("A".into())).unwrap();
        local.action(Action::Insert("B".into())).unwrap();
        switch(&peer, &mut local, 1);
        local.action(Action::Command(Command::Undo)).unwrap();
        local.action(Action::Insert("C".into())).unwrap();
        let document = local.document().unwrap();
        local.call(Request::Compact(document)).unwrap();
        local.refresh().unwrap();
        assert_eq!(contents(&mut local), "AC");
        local.poll_checkpoints().unwrap();
        let before = peer.snapshot(None, None).unwrap().unwrap().tabs.remove(0);
        assert!(
            peer.claim(
                TabAuthority::from(&before),
                None,
                Work::Transition(Id::fresh().unwrap())
            )
            .is_err(),
            "compaction must not release dirty authority"
        );
        switch(&peer, &mut local, 0);
        let dest = peer.page(None).unwrap()[1].id;
        let tab = peer
            .snapshot(Some(dest), None)
            .unwrap()
            .unwrap()
            .tabs
            .remove(0);
        let TabKind::Scratch { content, .. } = tab.kind else {
            panic!()
        };
        let (f, _) = peer.pin_scratch(TabAuthority::from(&tab), content).unwrap();
        assert_eq!(
            std::io::read_to_string(f).unwrap(),
            "AC",
            "second move failed to checkpoint newest branch"
        );
    }
    /// A peer move while Save As is open revokes the pending close and save.
    #[test]
    fn guarded_close_skips_scratch_moved_during_save_as() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        local.events = sender;
        let after = After::Close(id);
        local.action(Action::Guard(after)).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::Guard(_, _, true))));
        local.action(Action::SaveGuard(after, None)).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::NeedGuardSaveAs(..))));
        let mut peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        let src = sessions[1].id;
        let dest = sessions[0].id;
        peer_move_scratch(&mut peer, &sessions[1], &sessions[0]);
        local
            .reconcile_shared(peer.snapshot(Some(src), None).unwrap().unwrap(), &[])
            .unwrap();
        assert!(
            local
                .tabs
                .with_id(id)
                .is_some_and(|t| t.scope == Some(dest))
        );
        let path = root.path().join("copy");
        local
            .action(Action::SaveGuard(after, Some(path.clone())))
            .unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::CloseSkipped(_, target)) if target == id));
        assert!(local.saving.is_none());
        assert!(!path.exists(), "a skipped close must not save");
        local.action(Action::Discard(after, None)).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::CloseSkipped(_, target)) if target == id));
        local.action(Action::RemoveTab(id)).unwrap();
        assert!(matches!(
            peer.snapshot(Some(dest), None).unwrap().unwrap().tabs[0].kind,
            TabKind::Scratch { .. }
        ));

        let sessions = peer.page(None).unwrap();
        peer_move_scratch(&mut peer, &sessions[0], &sessions[1]);
        local
            .reconcile_shared(peer.snapshot(Some(src), None).unwrap().unwrap(), &[])
            .unwrap();
        local.action(Action::SaveGuard(after, Some(path))).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::RemoveSkipped(tab, _)) if tab == id));
        assert!(matches!(events.try_recv(), Ok(Event::CloseSkipped(_, target)) if target == id));
        assert!(local.saving.is_none());
    }

    /// Canceling the close does not let its queued Save As follow a peer move.
    #[test]
    fn cancelled_guarded_save_stays_bound_to_its_source() {
        use crate::editor::tests::{SaveGate, saved};

        let gate = SaveGate::pause_publication();
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let named = root.path().join("named");
        std::fs::write(&named, "named").unwrap();
        local.open_and_switch(&named).unwrap();
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();

        let after = After::Close(id);
        local.action(Action::Guard(after)).unwrap();
        let copy = root.path().join("copy");
        local
            .action(Action::SaveGuard(after, Some(copy.clone())))
            .unwrap();
        assert!(local.queued_for(id));
        local.action(Action::CancelGuard).unwrap();

        let mut peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        peer_move_scratch(&mut peer, &sessions[1], &sessions[0]);
        local
            .reconcile_shared(
                peer.snapshot(Some(sessions[1].id), None).unwrap().unwrap(),
                &[],
            )
            .unwrap();
        gate.release();
        saved(&mut local);
        assert!(
            !copy.exists(),
            "a queued save must not follow the moved scratch"
        );
        assert_eq!(std::fs::read(named).unwrap(), b"edited named");
        assert!(matches!(
            peer.snapshot(Some(sessions[0].id), None)
                .unwrap()
                .unwrap()
                .tabs[0]
                .kind,
            TabKind::Scratch { .. }
        ));
    }

    fn peer_move_scratch(peer: &mut Registry, source: &Session, destination: &Session) {
        let src = source.id;
        let dest = destination.id;
        let row = peer
            .snapshot(Some(src), None)
            .unwrap()
            .unwrap()
            .tabs
            .into_iter()
            .find(|row| matches!(row.kind, TabKind::Scratch { .. }))
            .unwrap();
        let TabKind::Scratch { content, .. } = row.kind else {
            panic!()
        };
        let request = Id::fresh().unwrap();
        transact_request(
            peer,
            request,
            Change::Move(MoveBatch {
                source: (src, source.membership),
                destination: (dest, destination.membership),
                items: vec![MoveItem {
                    at: TabAuthority::from(&row),
                    base: Some(content),
                    checkpoint: None,
                }],
                group: None,
            }),
        )
        .unwrap();
        peer.finish_move(request).unwrap();
    }

    /// An obsolete queued save must not suppress the new guard's picker.
    #[test]
    fn retrying_close_after_peer_move_offers_fresh_save_as() {
        use crate::editor::tests::{SaveGate, saved};

        let gate = SaveGate::pause_publication();
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let named = root.path().join("named");
        std::fs::write(&named, "named").unwrap();
        local.open_and_switch(&named).unwrap();
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();

        let after = After::Close(id);
        local.action(Action::Guard(after)).unwrap();
        let copy = root.path().join("copy");
        local
            .action(Action::SaveGuard(after, Some(copy.clone())))
            .unwrap();
        assert!(local.queued_for(id));
        local.action(Action::CancelGuard).unwrap();

        let mut peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        peer_move_scratch(&mut peer, &sessions[1], &sessions[0]);
        local
            .reconcile_shared(
                peer.snapshot(Some(sessions[1].id), None).unwrap().unwrap(),
                &[],
            )
            .unwrap();
        let sessions = peer.page(None).unwrap();
        peer_move_scratch(&mut peer, &sessions[0], &sessions[1]);
        local
            .reconcile_shared(
                peer.snapshot(Some(sessions[1].id), None).unwrap().unwrap(),
                &[],
            )
            .unwrap();
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        local.events = sender;
        local.active_sequence = 10;
        local.action(Action::Guard(after)).unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::Guard(10, _, true))));
        local.active_sequence = 11;
        local.action(Action::SaveGuard(after, None)).unwrap();
        gate.release();
        saved(&mut local);
        assert!(!copy.exists());
        assert!(events.try_iter().any(|event| matches!(event, Event::NeedGuardSaveAs(11, target, tab) if target == after && tab == id)));
    }

    /// Quitting still completes if an obsolete queued save is skipped.
    #[test]
    fn quit_guard_rechecks_a_stale_queued_save() {
        for move_before_guard in [true, false] {
            quit_after_queued_save_moves(move_before_guard);
        }
    }

    fn quit_after_queued_save_moves(move_before_guard: bool) {
        use crate::editor::tests::{SaveGate, saved};

        let gate = SaveGate::pause_publication();
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        local.action(Action::New).unwrap();
        let id = local.tab.screen.tab.unwrap();
        let named = root.path().join("named");
        std::fs::write(&named, "named").unwrap();
        local.open_and_switch(&named).unwrap();
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();

        let after = After::Close(id);
        local.action(Action::Guard(after)).unwrap();
        let copy = root.path().join("copy");
        local
            .action(Action::SaveGuard(after, Some(copy.clone())))
            .unwrap();
        assert!(local.queued_for(id));
        local.action(Action::CancelGuard).unwrap();

        let mut peer = Registry::open(options).unwrap();
        let sessions = peer.page(None).unwrap();
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        local.events = sender;
        local.active_sequence = 11;
        if !move_before_guard {
            local.action(Action::Guard(After::QuitTab(id))).unwrap();
            assert!(events.try_recv().is_err(), "quit waits for the queued save");
        }
        peer_move_scratch(&mut peer, &sessions[1], &sessions[0]);
        local
            .reconcile_shared(
                peer.snapshot(Some(sessions[1].id), None).unwrap().unwrap(),
                &[],
            )
            .unwrap();
        if move_before_guard {
            local.action(Action::Guard(After::QuitTab(id))).unwrap();
        }
        gate.release();
        saved(&mut local);
        assert!(!copy.exists());
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::Guard(11,After::QuitTab(t),false) if t==id)),
            "quit must receive a reply"
        );
    }

    /// The viewed session after a new session Other, whose files `names` form
    /// the group `group`, was made in the window `local`.
    fn other_session(
        local: &mut Coordinator,
        root: &tempfile::TempDir,
        names: &str,
        group: &str,
    ) -> Id {
        let home = local.session_scope().unwrap();
        local.action(Action::NewSession("Other".into())).unwrap();
        let other = local.session_scope().unwrap();
        open(local, root, names);
        if !group.is_empty() {
            new_group(local, names, group);
        }
        local.action(Action::SelectSession(home)).unwrap();
        load_all(local);
        other
    }

    fn select(local: &mut Coordinator, session: Id) {
        local.action(Action::SelectSession(session)).unwrap();
        load_all(local);
    }

    /// Poll until the viewed session has the tabs `expected`.
    fn follow(local: &mut Coordinator, expected: &str) {
        let deadline = crate::test_support::deadline();
        while shown(local) != expected {
            assert!(Instant::now() < deadline, "{}", shown(local));
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn active(local: &Coordinator) -> &str {
        let tab = local.tab.screen.tab;
        let mut tabs = local.tabs.iter();
        tab.map_or("-", |id| &tabs.find(|tab| tab.id == id).unwrap().label)
    }

    /// Press the group's **Move to Session** and then **Move Here** on the
    /// first session listed. `before` runs just ahead of the move.
    fn move_from_pane(window: &mut Window, name: &str, before: impl FnMut(&mut Coordinator)) {
        window.press(name, Button::Move, |_, _| {});
        assert!(matches!(window.app.modal, Some(Modal::Sessions(_))));
        move_here(window, before);
    }

    fn move_here(window: &mut Window, mut before: impl FnMut(&mut Coordinator)) {
        window.app.focus = Some(Control::MoveHere);
        window.command(Command::Activate, |local, action| {
            assert!(matches!(action, Action::MoveTabs(_)));
            before(local);
        });
    }

    /// Why the last move was refused. The list of sessions is still open.
    fn refusal(window: &Window) -> &str {
        match &window.app.modal {
            Some(Modal::Sessions(dialog)) => dialog.error.as_deref().unwrap(),
            modal => panic!("the session list closed: {modal:?}"),
        }
    }

    /// C2, C3, C7: a group moves with its tabs, their order and their unsaved
    /// text. It gets another name where its own is taken, and the window goes
    /// on with the next tab. The same is there after a restart.
    #[test]
    fn a_group_moves_with_its_unsaved_tabs() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abcde");
        local.action(Action::New).unwrap();
        local.action(Action::Insert("scratch".into())).unwrap();
        let scratch = active(&local).to_owned();
        local.switch_tab(tab(&local, "b")).unwrap();
        local.action(Action::Insert("kept ".into())).unwrap();
        local.action(Action::Insert("text ".into())).unwrap();
        let other = other_session(&mut local, &root, "fg", "docs");
        new_group(&mut local, "abc", "Docs");
        let docs = group(&mut local, "Docs");
        let request = PlacementRequest::Place {
            session: local.session_scope().unwrap(),
            tabs: vec![(tab(&local, &scratch), Placement::Ungrouped)],
            to: PlaceTo::Group(docs.id),
            gate: None,
        };
        local.action(Action::Placement(request)).unwrap();
        let before = format!("Docs:a Docs:b Docs:c Docs:{scratch} d e");
        assert_eq!(shown(&mut local), before);

        let mut window = Window::new(local, "b");
        move_from_pane(&mut window, "Docs", |_| {});
        assert!(window.app.modal.is_none());
        assert_eq!(window.app.focus, Some(Control::Content));
        let report = "Moved group Docs to Other as Docs (2)";
        assert_eq!(window.app.status.text(), report);
        for _ in 0..20 {
            window.local.poll_background();
        }
        window.show();
        assert_eq!(window.app.status.text(), report, "it is not replaced");
        let mut local = window.local;
        assert_eq!(shown(&mut local), "d e");
        assert_eq!(active(&local), "d");
        assert!(local.tab.screen.groups.is_empty());

        select(&mut local, other);
        let moved = "docs:f docs:g Docs (2):a Docs (2):b Docs (2):c";
        let moved = format!("{moved} Docs (2):{scratch}");
        assert_eq!(shown(&mut local), moved);
        assert_ne!(
            group(&mut local, "Docs (2)").color,
            docs.color,
            "docs has it"
        );
        local.switch_tab(tab(&local, "b")).unwrap();
        assert_eq!(contents(&mut local), "kept text b\n");
        for expected in ["kept b\n", "b\n"] {
            local.action(Action::Command(Command::Undo)).unwrap();
            assert_eq!(contents(&mut local), expected);
        }
        local.action(Action::Command(Command::Redo)).unwrap();
        local.switch_tab(tab(&local, &scratch)).unwrap();
        assert_eq!(contents(&mut local), "scratch");
        local.action(Action::Insert("ed".into())).unwrap();
        quit(local);

        let mut local = self::window(&options);
        load_all(&mut local);
        assert_eq!(shown(&mut local), "d e");
        select(&mut local, other);
        assert_eq!(shown(&mut local), moved);
        local.switch_tab(tab(&local, &scratch)).unwrap();
        assert_eq!(contents(&mut local), "scratched");
    }

    /// C7: the window shows the nearest tab that is visible when the active tab
    /// leaves with its group, or none. Another active tab stays.
    #[test]
    fn a_visible_tab_is_shown_after_a_group_move() {
        for (names, collapse_text, on, next, rest) in [
            ("abcde", true, "b", "d", "Text:c d e"),
            ("abcde", false, "b", "c", "Text:c d e"),
            ("abcde", true, "e", "e", "Text:c d e"),
            ("abc", true, "a", "-", "Text:c"),
            ("ab", false, "a", "-", ""),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut local = window(&options(&root));
            open(&mut local, &root, names);
            new_group(&mut local, "ab", "Docs");
            if names.contains('c') {
                let text = new_group(&mut local, "c", "Text");
                local.switch_tab(tab(&local, on)).unwrap();
                collapse(&mut local, text, collapse_text);
            }
            let other = other_session(&mut local, &root, "", "");
            let mut window = Window::new(local, on);
            move_from_pane(&mut window, "Docs", |_| {});
            assert_eq!(window.app.status.text(), "Moved group Docs to Other");
            assert_eq!(active(&window.local), next, "{names} {on}");
            assert_eq!(shown(&mut window.local), rest);
            if names.contains('c') {
                let text = group(&mut window.local, "Text");
                assert_eq!(text.collapsed, collapse_text);
            }
            select(&mut window.local, other);
            assert_eq!(shown(&mut window.local), "Docs:a Docs:b");
        }
    }

    /// The tab that is shown next may still be loading. The message that ends
    /// its load does not replace the report.
    #[test]
    fn the_report_outlasts_a_load() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "a");
        new_group(&mut local, "a", "Docs");
        other_session(&mut local, &root, "", "");
        let path = root.path().join("b");
        std::fs::write(&path, "b\n").unwrap();
        local.load_wait = Duration::ZERO;
        local.action(Action::Open(path)).unwrap();
        let mut window = Window::new(local, "a");
        let b = tab(&window.local, "b");
        assert!(window.local.state(b).unwrap().screen.loading);
        move_from_pane(&mut window, "Docs", |_| {});
        assert_eq!(active(&window.local), "b");
        assert!(window.local.tab.screen.loading);
        load_all(&mut window.local);
        window.show();
        assert_eq!(window.app.status.text(), "Moved group Docs to Other");
    }

    /// C6: a group that another window changed since the list opened is not
    /// moved, whether this window has seen the change yet or not. The next
    /// attempt moves the group as it is by then.
    #[test]
    fn a_group_changed_meanwhile_is_not_moved() {
        type Change = fn(&mut Coordinator);
        let add: Change = |peer| {
            let docs = group(peer, "Docs").id;
            place(peer, "d", PlaceTo::Group(docs));
        };
        let remove: Change = |peer| place(peer, "b", PlaceTo::Ungrouped);
        let close: Change = |peer| {
            let tab = tab(peer, "b");
            peer.action(Action::RemoveTab(tab)).unwrap();
        };
        let dissolve: Change = |peer| {
            let request = PlacementRequest::Dissolve {
                session: peer.session_scope().unwrap(),
                section: Section::Group(group(peer, "Docs").id),
                gate: None,
            };
            peer.action(Action::Placement(request)).unwrap();
        };
        let close_all: Change = |peer| {
            for label in ["a", "b", "c"] {
                let tab = tab(peer, label);
                peer.action(Action::RemoveTab(tab)).unwrap();
            }
        };
        const CHANGED: &str = "Group changed in another window. Try again.";
        const GONE: &str = "That group no longer exists.";
        for (change, refused, now) in [
            (add, CHANGED, "Docs:a Docs:b Docs:c Docs:d e"),
            (remove, CHANGED, "Docs:a Docs:c b d e"),
            (close, CHANGED, "Docs:a Docs:c d e"),
            (dissolve, GONE, "a b c d e"),
            (close_all, GONE, "d e"),
        ] {
            for seen in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let options = options(&root);
                let mut local = window(&options);
                open(&mut local, &root, "abcde");
                new_group(&mut local, "abc", "Docs");
                let other = other_session(&mut local, &root, "f", "Text");
                let mut peer = window(&options);
                load_all(&mut peer);
                let mut window = Window::new(local, "e");
                move_from_pane(&mut window, "Docs", |local| {
                    change(&mut peer);
                    if seen {
                        follow(local, now);
                    }
                });
                assert_eq!(refusal(&window), refused, "{now} {seen}");
                follow(&mut window.local, now);
                window.show();
                move_here(&mut window, |_| {});
                if refused == GONE {
                    assert_eq!(refusal(&window), GONE);
                    assert_eq!(shown(&mut window.local), now);
                    window.command(Command::Cancel, |_, _| {});
                    let first = now.split(' ').next().unwrap();
                    assert_eq!(current(&window.app), Some(row(&window.app, first)));
                    select(&mut window.local, other);
                    assert_eq!(shown(&mut window.local), "Text:f");
                    continue;
                }
                let report = "Moved group Docs to Other";
                assert_eq!(window.app.status.text(), report);
                let (moved, stay): (Vec<_>, Vec<_>) =
                    now.split(' ').partition(|tab| tab.starts_with("Docs:"));
                assert_eq!(shown(&mut window.local), stay.join(" "));
                select(&mut window.local, other);
                let expected = format!("Text:f {}", moved.join(" "));
                assert_eq!(shown(&mut window.local), expected);
            }
        }
    }

    /// C2: when it is not certain that the move was written, the window waits
    /// for the receipt, however often that fails, and then reports the name
    /// that the group got.
    #[test]
    fn an_uncertain_group_move_is_reported() {
        for more in [0, 3] {
            let root = tempfile::tempdir().unwrap();
            let fail = Arc::new(FailSync::default());
            let options = Options {
                faults: Some(fail.clone()),
                ..options(&root)
            };
            let mut local = window(&options);
            open(&mut local, &root, "ab");
            let other = other_session(&mut local, &root, "f", "Docs");
            new_group(&mut local, "a", "Docs");
            let mut window = Window::new(local, "a");
            fail.more.store(more, Ordering::Release);
            move_from_pane(&mut window, "Docs", |_| {
                fail.armed.store(true, Ordering::Release);
            });
            assert!(!fail.armed.load(Ordering::Acquire), "it was uncertain");
            assert_eq!(fail.left.load(Ordering::Acquire), 0);
            let report = "Moved group Docs to Other as Docs (2)";
            assert_eq!(window.app.status.text(), report);
            assert_eq!(shown(&mut window.local), "b");
            select(&mut window.local, other);
            assert_eq!(shown(&mut window.local), "Docs:f Docs (2):a");
        }
    }

    /// C5: a tab that cannot move keeps its whole group where it is, until it
    /// has left the group.
    #[test]
    fn a_live_stream_keeps_its_group() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "ab");
        let (live, writer) = stream(&mut local);
        let session = local.session_scope().unwrap();
        let docs = new_group(&mut local, "ab", "Docs");
        let place_stream = |local: &mut Coordinator, from, to| {
            let request = PlacementRequest::Place {
                session,
                tabs: vec![(live, from)],
                to,
                gate: None,
            };
            local.action(Action::Placement(request)).unwrap();
        };
        place_stream(&mut local, Placement::Ungrouped, PlaceTo::Group(docs));
        let other = other_session(&mut local, &root, "", "");
        let before = shown(&mut local);
        assert_eq!(before.matches("Docs:").count(), 3, "{before}");
        let mut window = Window::new(local, "a");
        move_from_pane(&mut window, "Docs", |_| {});
        assert_eq!(refusal(&window), "Cannot move a live stream");
        assert_eq!(shown(&mut window.local), before);
        place_stream(
            &mut window.local,
            Placement::Group(docs),
            PlaceTo::Ungrouped,
        );
        window.show();
        move_here(&mut window, |_| {});
        assert_eq!(window.app.status.text(), "Moved group Docs to Other");
        assert_eq!(window.local.tab.screen.tab, Some(live));
        select(&mut window.local, other);
        assert_eq!(shown(&mut window.local), "Docs:a Docs:b");
        drop(writer);
    }

    /// C8: a window that shows the destination sees the group come in last and
    /// expanded, and its own groups stay as they are. That also goes for a
    /// group that it had collapsed before the group left and came back.
    #[test]
    fn a_group_arrives_expanded_in_another_window() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abcd");
        let docs = new_group(&mut local, "ab", "Docs");
        new_group(&mut local, "c", "Text");
        let home = local.session_scope().unwrap();
        let other = other_session(&mut local, &root, "fgh", "One");
        select(&mut local, other);
        new_group(&mut local, "g", "Two");
        assert_eq!(shown(&mut local), "One:f One:h Two:g");
        select(&mut local, home);

        // One window at the destination and one at the source.
        let mut there = window(&options);
        select(&mut there, other);
        there.switch_tab(tab(&there, "g")).unwrap();
        let one = group(&mut there, "One").id;
        collapse(&mut there, one, true);
        let mut here = window(&options);
        load_all(&mut here);
        here.switch_tab(tab(&here, "d")).unwrap();
        for local in [&mut here, &mut local] {
            local.switch_tab(tab(local, "d")).unwrap();
            collapse(local, docs, true);
            assert_eq!(collapsed(local), [true, false]);
        }

        let mut window = Window::new(local, "d");
        move_from_pane(&mut window, "Docs", |_| {});
        settle(&mut there, |there| collapsed(there).len() == 3);
        assert_eq!(shown(&mut there), "One:f One:h Two:g Docs:a Docs:b");
        assert_eq!(collapsed(&there), [true, false, false]);
        assert_eq!(active(&there), "g");

        // `here` sees only the outcome of both moves.
        select(&mut window.local, other);
        window.show();
        load_all(&mut window.local);
        move_from_pane(&mut window, "Docs", |_| {});
        assert_eq!(window.app.status.text(), "Moved group Docs to default");
        settle(&mut there, |there| collapsed(there).len() == 2);
        assert_eq!(collapsed(&there), [true, false]);
        assert_eq!(collapsed(&here), [true, false], "nothing seen yet");
        follow(&mut here, "Text:c Docs:a Docs:b d");
        assert_eq!(collapsed(&here), [false, false]);
    }
}
