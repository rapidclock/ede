//! Move loaded documents without reopening files or rebuilding history.

use super::*;
use crate::recovery::{
    catalog::registry::{MoveBatch, MoveItem},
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
                .iter()
                .find(|t| t.id == id && t.scope == Some(request.source.0))
                .ok_or(Error::StaleRevision)?;
            let attached = entry
                .shared
                .as_ref()
                .ok_or_else(|| io::Error::other("Cannot move a private comparison"))?;
            let state = self.state(id).ok_or(Error::StaleRevision)?;
            if state.live.is_some() || matches!(attached.row.kind, TabKind::Stream { .. }) {
                return Err(io::Error::other("Cannot move a live stream").into());
            }
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            if attached.conflicted || state.attention || state.uncertain.is_some() {
                return Err(io::Error::other("Resolve tab errors before moving").into());
            }
            if attached.loaded != Some(attached.authority())
                || attached.pending_load
                || state.pending_edit.is_some()
                || state.pending_shared_save.is_some()
                || state.screen.loading
                || self.saving_for(id)
                || self.queued_for(id)
                || self.view_cancel.receiving_for(id)
                || shared.checkpoint.as_ref().is_some_and(|c| c.tab == id)
                || shared.checkpoint_ack.is_some_and(|c| c.tab == id)
            {
                return Err(io::Error::other("Tab busy. Retry Move when ready.").into());
            }
            let mark = self.shared_mark(id).ok_or(Error::Busy)?;
            let item = MoveItem {
                at: TabAuthority::from(&attached.row),
                base: attached.content(),
                checkpoint: None,
            };
            let changed = attached.is_scratch()
                && !attached
                    .acknowledged
                    .is_some_and(|ack| ack.same_content(mark));
            let snapshot = if changed {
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
                let result = if registry.pending() == Some(request) {
                    registry
                        .resolve(request)
                        .and_then(|_| registry.finish_move(request))
                } else {
                    registry.finish_move(request)
                };
                if result.is_ok() || stop.load(Ordering::Acquire) {
                    return result;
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
        let rows = result?;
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
            let entry = self
                .tabs
                .iter_mut()
                .find(|t| t.id == id)
                .expect("reserved tab");
            let attached = entry.shared.as_mut().expect("reserved shared row");
            entry.scope = Some(dest);
            attached.row = row;
            attached.loaded = Some(attached.authority());
            if attached.is_scratch() {
                attached.acknowledged = mark;
                attached.claim = false;
                if let Some(state) = self.state_mut(id) {
                    state.screen.modified = false;
                }
            }
        }
        self.tabs.sort_by_key(|t| request.tabs.contains(&t.id));
        self.search.invalidate_documents();
        let visible = self.tabs.iter().filter(|tab| self.visible(tab));
        let visible: Vec<_> = visible.map(|tab| tab.id).collect();
        self.park_departing(&local, &request.tabs, &visible);
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editor::tests::{contents, coordinator},
        recovery::catalog::registry::Registry,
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

    /// A peer replaces one of 149 cached tabs before our move. Only live slots count.
    #[test]
    fn move_tabs_rechecks_capacity_and_reconciles_parked_destination() {
        use crate::recovery::{
            catalog::registry::NewTab,
            profile::{transact, transact_tab},
        };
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
        let first = add(&mut peer, 0);
        for i in 1..crate::TAB_LIMIT - 1 {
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
                gate: Arc::default(),
            }
        };
        let old = plan(&peer);
        let last = add(&mut peer, crate::TAB_LIMIT - 1);
        assert!(
            local
                .move_tabs(&old)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        assert!(
            local
                .move_tabs(&plan(&peer))
                .unwrap_err()
                .to_string()
                .contains("Destination exceeds 150 open tabs")
        );
        assert_eq!(contents(&mut local), "mine");
        transact(
            &mut peer,
            Change::Tab(TabChange::Remove {
                at: TabAuthority::from(&first),
                content: None,
            }),
        )
        .unwrap();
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
        assert_eq!(ids.len(), crate::TAB_LIMIT);
        assert_eq!(ids[crate::TAB_LIMIT - 2], last.id);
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
                .iter()
                .any(|t| t.id == id && t.scope == Some(dest))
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
}
