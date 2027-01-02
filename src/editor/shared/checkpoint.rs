//! Local scratch claims and immutable checkpoint preparation, including conflict copies.

use super::*;
use crate::recovery::profile::transact_protected_tab;

#[derive(Clone, Copy)]
pub(super) enum CheckpointKind {
    Publish,
    KeepSeparate(Id),
    Promote,
}

/// A published object awaiting durability acknowledgement for this exact local revision.
#[derive(Clone, Copy)]
pub(super) struct PendingAcknowledgement {
    pub(super) tab: TabId,
    authority: TabAuthority,
    /// The scratch content this checkpoint replaced, which the registry checked.
    base: u64,
    mark: ContentMark,
    kind: CheckpointKind,
    request: Id,
}

impl Coordinator {
    /// The first mutation must agree with current catalog authority, even before a poll.
    pub(in crate::editor) fn admit_shared_edit(&mut self, id: TabId) -> Result<(), Error> {
        let Some(attached) = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref()) else {
            return Ok(());
        };
        if attached.claim {
            if self.shared.as_ref().is_some_and(|shared| {
                shared.checkpoint.as_ref().is_some_and(|checkpoint| {
                    checkpoint.tab == id
                        && matches!(checkpoint.kind, CheckpointKind::KeepSeparate(_))
                }) || shared.checkpoint_ack.is_some_and(|checkpoint| {
                    checkpoint.tab == id
                        && matches!(checkpoint.kind, CheckpointKind::KeepSeparate(_))
                })
            }) {
                return Err(Error::Busy);
            }
            return Ok(());
        }
        if attached.loaded != Some(attached.authority()) {
            return Err(Error::Busy);
        }
        let at = TabAuthority::from(&attached.row);
        let content = attached.content();
        let shared = self.shared.as_mut().expect("attached tab has a profile");
        let result = shared
            .profile
            .call(move |registry| registry.claim(at, content, Work::Dirty));
        if let Err(error) = result {
            shared.due = Instant::now();
            shared.generation = None;
            return Err(error.into());
        }
        if let Some(tab) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        {
            tab.claim = true;
        }
        Ok(())
    }

    /// Give back the claims of those `tabs` that hold no text of their own any
    /// more.
    fn release_clean_claims(&mut self, tabs: &[TabId]) -> Result<(), Error> {
        let released: Vec<_> = tabs
            .iter()
            .filter_map(|id| self.tabs.with_id(*id))
            .filter_map(|tab| {
                let attached = tab
                    .shared
                    .as_ref()
                    .filter(|attached| attached.claim && !attached.conflicted)?;
                let state = self.state_of(tab)?;
                if state.pending_edit.is_some()
                    || state.uncertain.is_some()
                    || self.saving_for(tab.id)
                    || self.queued_for(tab.id)
                    || self
                        .shared
                        .as_ref()?
                        .checkpoint
                        .as_ref()
                        .is_some_and(|checkpoint| checkpoint.tab == tab.id)
                {
                    return None;
                }
                let clean = if attached.is_scratch() {
                    self.is_stored(tab.id)
                } else {
                    !state.screen.modified
                };
                clean.then_some((tab.id, TabAuthority::from(&attached.row)))
            })
            .collect();
        for (id, at) in released {
            self.release_shared_dirty(id, at)?;
        }
        Ok(())
    }

    /// Whether the catalog has the text that this scratch has now. The claim can
    /// stay on for all that: a Save As that nobody has confirmed holds it, and so
    /// does an edit that waits for its caret.
    pub(in crate::editor) fn is_stored(&self, id: TabId) -> bool {
        let stored = self
            .tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref()?.acknowledged);
        self.state(id)
            .is_some_and(|state| state.pending_edit.as_ref().is_none_or(|edit| edit.known))
            && stored
                .zip(self.shared_mark(id))
                .is_some_and(|(stored, now)| stored.same_content(now))
    }

    /// Whether tab `id` is a scratch whose text the catalog does not have yet,
    /// or is just getting.
    pub(in crate::editor) fn awaits_checkpoint(&self, id: TabId) -> bool {
        let Some(shared) = &self.shared else {
            return self
                .state(id)
                .is_some_and(|state| self.retention.is_some() && state.scratch.is_some());
        };
        self.shared_scratch(id)
            && (!self.is_stored(id)
                || shared
                    .checkpoint
                    .as_ref()
                    .is_some_and(|work| work.tab == id)
                || shared.checkpoint_ack.is_some_and(|work| work.tab == id))
    }

    pub(super) fn release_shared_dirty(
        &mut self,
        id: TabId,
        at: TabAuthority,
    ) -> Result<(), Error> {
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        shared
            .profile
            .call(move |registry| registry.release(at, Work::Dirty))?;
        let mut scratch = false;
        if let Some(tab) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        {
            tab.claim = false;
            scratch = tab.is_scratch();
        }
        if scratch && let Some(state) = self.state_mut(id) {
            state.screen.modified = false;
        }
        Ok(())
    }

    pub(in crate::editor) fn shared_scratch(&self, id: TabId) -> bool {
        self.tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref())
            .is_some_and(AttachedTab::is_scratch)
    }

    /// Quit retains authority for all parked and active buffers until their bytes are durable.
    pub(in crate::editor) fn begin_shared_quit(&mut self, sequence: u64) {
        if let Some(shared) = &mut self.shared {
            shared.quitting = Some(sequence);
            shared.checkpoint_due = Instant::now();
        }
    }

    pub(in crate::editor) fn cancel_shared_quit(&mut self) {
        if let Some(shared) = &mut self.shared {
            shared.quitting = None;
        }
        self.go_on_after_quit();
    }

    pub(in crate::editor) fn set_shared_interval(&mut self, interval: Duration) {
        if let Some(shared) = &mut self.shared
            && shared.checkpoint_interval != interval
        {
            shared.checkpoint_due = shared.checkpoint_due - shared.checkpoint_interval + interval;
            shared.checkpoint_interval = interval;
            self.backups.hurry();
        }
    }

    /// Store the scratches that have changed now and not when their time comes:
    /// a search waits for them to sleep. After a failure the time stays.
    pub(in crate::editor) fn hasten_checkpoints(&mut self) {
        if let Some(shared) = &mut self.shared
            && shared.checkpoint_ack.is_none()
            && !shared.checkpoint_waits
        {
            shared.checkpoint_due = Instant::now();
        }
    }

    /// Store all scratches that have changed, and wait for that. ede ends then.
    pub(in crate::editor) fn last_checkpoints(&mut self) {
        self.hasten_checkpoints();
        while !self.stop.load(Ordering::Acquire) {
            let Ok(has_changed) = self.poll_checkpoints() else {
                return;
            };
            let is_done = self.shared.as_ref().is_none_or(|shared| {
                shared.checkpoint.is_none() && Instant::now() < shared.checkpoint_due
            });
            if is_done && !has_changed {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub(in crate::editor) fn cancel_shared_checkpoint(&mut self, id: TabId) {
        if let Some(checkpoint) = self
            .shared
            .as_ref()
            .and_then(|shared| shared.checkpoint.as_ref())
            .filter(|checkpoint| checkpoint.tab == id)
        {
            checkpoint.cancel.cancel();
        }
    }

    pub(super) fn poll_checkpoints(&mut self) -> Result<bool, Error> {
        let Some(shared) = &mut self.shared else {
            return Ok(false);
        };
        if let Some(acknowledgement) = shared.checkpoint_ack {
            if Instant::now() < shared.checkpoint_due {
                return Ok(false);
            }
            let request = acknowledgement.request;
            let result = shared.profile.call(move |registry| {
                let row = registry
                    .resolve(request)
                    .and_then(|_| registry.published_tab(request));
                Ok((row, registry.pending() == Some(request)))
            });
            let (row, uncertain) = result.unwrap_or_else(|error| (Err(error), true));
            if !uncertain {
                shared.checkpoint_ack = None;
            }
            match row {
                Ok(row) => self.apply_checkpoint(acknowledgement, row)?,
                // When the disk did not keep it, the text is still to be stored.
                Err(error) => self.checkpoint_failed(acknowledgement, error, uncertain),
            }
            return Ok(true);
        }
        if shared
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.worker.is_finished())
        {
            let checkpoint = shared.checkpoint.take().expect("completed checkpoint");
            self.finish_checkpoint(checkpoint)?;
            return Ok(true);
        }
        let in_use = self.tabs_in_use();
        self.release_clean_claims(&in_use)?;
        let shared = self.shared.as_ref().expect("shared profile");
        if shared.checkpoint.is_none()
            && let Some(id) = in_use.into_iter().find(|id| {
                let state = self.state(*id);
                let Some((state, live)) =
                    state.and_then(|state| Some((state, state.live.as_ref()?)))
                else {
                    return false;
                };
                live.adoption.is_some()
                    && state
                        .screen
                        .stream
                        .as_ref()
                        .is_some_and(|stream| !stream.retry)
            })
        {
            self.finish_stream(id)?;
            return Ok(true);
        }
        if shared.checkpoint.is_some() || Instant::now() < shared.checkpoint_due {
            return Ok(false);
        }
        let quitting = shared.quitting;
        if let Some(shared) = &mut self.shared {
            shared.checkpoint_waits = false;
        }
        // From here on every tab is looked at, which is not done on every turn.
        // One that is no longer in use can have a claim: its text was lost.
        let all: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
        self.release_clean_claims(&all)?;
        let conflicted = |tab: &crate::editor::session::Tab| {
            tab.shared.as_ref().is_some_and(|tab| tab.conflicted)
        };
        if quitting.is_some()
            && let Some(id) = self
                .tabs
                .iter()
                .find(|tab| conflicted(tab))
                .map(|tab| tab.id)
        {
            self.scratch_conflict(id);
            return Ok(true);
        }
        let last = self
            .shared
            .as_ref()
            .and_then(|shared| shared.checkpoint_turn);
        let last = last.and_then(|last| self.tabs.place(last));
        let (before, after) = self.tabs.split_at(last.map_or(0, |index| index + 1));
        if let Some(id) = after
            .iter()
            .chain(before)
            .find(|tab| {
                tab.shared.as_ref().is_some_and(|attached| {
                    attached.is_scratch()
                        && attached.claim
                        && !attached.conflicted
                        && !self.is_stored(tab.id)
                        && self
                            .state_of(tab)
                            .is_some_and(|state| !state.screen.loading)
                        // A save can wait for its server for ever.
                        && (!self.queued_for(tab.id) || self.waits_for_server(tab.id))
                })
            })
            .map(|tab| tab.id)
        {
            self.shared
                .as_mut()
                .expect("shared profile")
                .checkpoint_turn = Some(id);
            self.start_checkpoint(id, CheckpointKind::Publish)?;
            return Ok(true);
        }
        if let Some(sequence) = quitting {
            // A confirmed deletion cannot be stopped part way: Quit waits
            // for it, so its result is reported and nothing is left half
            // deleted by the process exiting.
            if let Some(deletion) = self.deletions.first() {
                let message = format!(
                    "Waiting for the delete of {} to finish before quitting",
                    deletion.name()
                );
                if self.tab.screen.message != message {
                    self.tab.screen.message = message;
                    return Ok(true);
                }
                return Ok(false);
            }
            // The same for a rename on a server: the tabs have to follow it.
            if let Some(what) = self.servers.unfinished() {
                let message = format!("Waiting for {what} to finish before quitting");
                let is_new = self.tab.screen.message != message;
                self.tab.screen.message = message;
                return Ok(is_new);
            }
            self.finish_shared_quit(sequence)?;
            return Ok(true);
        }
        let shared = self.shared.as_mut().expect("shared profile");
        shared.checkpoint_due = Instant::now() + shared.checkpoint_interval;
        Ok(false)
    }

    fn start_checkpoint(&mut self, id: TabId, kind: CheckpointKind) -> Result<(), Error> {
        // The mark has to be that of the text which is stored.
        let pending = self.state(id).filter(|state| state.pending_edit.is_some());
        if let Some(document) = pending.and_then(|state| state.screen.document) {
            self.refresh_tab(id, document)?;
        }
        let mark = self.shared_mark(id).ok_or(Error::Busy)?;
        let tab = self
            .tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref())
            .ok_or(Error::StaleRevision)?;
        let authority = TabAuthority::from(&tab.row);
        let (base, snapshot) = if matches!(kind, CheckpointKind::Promote) {
            let snapshot = self
                .state(id)
                .and_then(|state| state.live.as_ref())
                .and_then(|live| live.snapshot.as_ref());
            (0, snapshot.map(Snapshot::duplicate_live).transpose()?)
        } else {
            (
                tab.content().ok_or(Error::StaleRevision)?,
                Some(self.snapshot_of(mark.document)?),
            )
        };
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        if shared.checkpoint.is_some() || shared.checkpoint_ack.is_some() {
            return Err(Error::Busy);
        }
        let writer = shared.profile.objects.clone();
        let cancel = Cancellation::default();
        let worker_cancel = cancel.clone();
        let worker = thread::Builder::new()
            .name("ede-scratch-object".into())
            .spawn(move || writer.prepare(snapshot.as_ref(), &worker_cancel))?;
        shared.checkpoint = Some(Checkpoint {
            tab: id,
            authority,
            base,
            mark,
            worker,
            cancel,
            kind,
        });
        Ok(())
    }

    pub(in crate::editor) fn prepare_stream_promotion(&mut self, id: TabId) -> Result<bool, Error> {
        let Some(shared) = &self.shared else {
            return Ok(false);
        };
        let is_stream = self
            .tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref())
            .is_some_and(|attached| matches!(attached.row.kind, TabKind::Stream { .. }));
        if is_stream && shared.checkpoint.is_none() {
            self.start_checkpoint(id, CheckpointKind::Promote)?;
        }
        Ok(is_stream)
    }

    fn finish_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), Error> {
        let Checkpoint {
            tab,
            authority,
            base,
            mark,
            worker,
            cancel,
            kind,
        } = checkpoint;
        let stage = worker
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Scratch preparation stopped")));
        if cancel.is_cancelled() {
            return Ok(());
        }
        let at = self
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .map(|attached| TabAuthority::from(&attached.row));
        if at != Some(authority) {
            return Ok(());
        }
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let request = Id::fresh()?;
        let acknowledgement = PendingAcknowledgement {
            tab,
            authority,
            base,
            mark,
            kind,
            request,
        };
        let result = stage.and_then(|object| {
            shared.profile.call(move |registry| {
                let change = match kind {
                    CheckpointKind::Publish => TabChange::Checkpoint {
                        at: authority,
                        base,
                        object: Some(object),
                        view: mark.view,
                    },
                    CheckpointKind::KeepSeparate(id) => TabChange::Add {
                        session: authority.session,
                        id,
                        kind: NewTab::Scratch(object, mark.view),
                    },
                    CheckpointKind::Promote => TabChange::Convert {
                        at: authority,
                        kind: NewTab::Scratch(object, mark.view),
                    },
                };
                let result = transact_protected_tab(registry, request, change);
                Ok((result, registry.pending() == Some(request)))
            })
        });
        let (result, uncertain) = result.unwrap_or_else(|error| (Err(error), false));
        if uncertain {
            shared.checkpoint_ack = Some(acknowledgement);
        }
        let row = match result {
            Ok(row) => row,
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && matches!(kind, CheckpointKind::Publish) =>
            {
                self.scratch_conflict(tab);
                return Ok(());
            }
            Err(error) => {
                self.checkpoint_failed(acknowledgement, error, uncertain);
                return Ok(());
            }
        };
        self.apply_checkpoint(acknowledgement, row)
    }

    fn checkpoint_failed(
        &mut self,
        work: PendingAcknowledgement,
        error: io::Error,
        uncertain: bool,
    ) {
        let shared = self.shared.as_mut().expect("shared profile");
        shared.checkpoint_due = Instant::now() + shared.checkpoint_interval;
        shared.checkpoint_waits = true;
        let quitting = shared.quitting.take();
        let message = if uncertain {
            format!("Scratch checkpoint acknowledgement pending: {error}")
        } else {
            format!("Scratch checkpoint failed: {error}")
        };
        if let Some(state) = self.state_mut(work.tab) {
            state.screen.message.clone_from(&message);
            state.attention = true;
            if matches!(work.kind, CheckpointKind::Promote)
                && let Some(stream) = &mut state.screen.stream
            {
                stream.retry = true;
                stream.stopped = true;
                stream.phase = "Finish failed";
                stream.detail = Some(message.clone());
            }
        }
        if quitting.is_some() {
            self.event(Event::PersistenceFailed(work.tab, After::Quit, message));
        } else if !uncertain && matches!(work.kind, CheckpointKind::KeepSeparate(_)) {
            self.show_scratch_conflict(work.tab, &message);
        }
    }

    fn apply_checkpoint(
        &mut self,
        work: PendingAcknowledgement,
        row: CatalogTab,
    ) -> Result<(), Error> {
        let PendingAcknowledgement {
            tab,
            authority,
            base,
            mark,
            kind,
            ..
        } = work;
        if matches!(kind, CheckpointKind::Publish) {
            self.follow_own_checkpoint(base, &row);
        }
        self.adopt_own_row(tab, |attached| {
            attached.row = row;
            attached.acknowledged = Some(mark);
            attached.loaded = Some(attached.authority());
            attached.conflicted = false;
        });
        if matches!(kind, CheckpointKind::KeepSeparate(_)) {
            self.release_shared_dirty(tab, authority)?;
            // The private document stays tied to the local tab and its undo history.
            // A later edit after the captured revision must protect the new row.
            if self
                .shared_mark(tab)
                .is_some_and(|current| current.revision != mark.revision)
            {
                self.admit_shared_edit(tab)?;
                if let Some(state) = self.state_mut(tab) {
                    state.screen.modified = true;
                }
            }
        }
        // That a save waits is told only once, and one that runs says so.
        let is_told = self.waits_for_server(tab) || self.saving_for(tab);
        if let Some(state) = self.state_mut(tab) {
            state.attention = false;
            if !is_told {
                state.screen.report_routine("Scratch checkpoint retained");
            }
        }
        let shared = self.shared.as_mut().expect("shared profile");
        shared.refresh_after_publication();
        if matches!(kind, CheckpointKind::Promote) {
            self.finish_stream(tab)?;
        }
        self.release_clean_claims(&[tab])?;
        Ok(())
    }

    fn scratch_conflict(&mut self, id: TabId) {
        let tab = self.tabs.with_id(id);
        let name = tab.map_or("Scratch", |tab| &tab.label);
        let text = format!("{name} changed in another window. Your edits are still in this Tab.");
        self.show_scratch_conflict(id, &text);
    }

    fn show_scratch_conflict(&mut self, id: TabId, message: &str) {
        if let Some(shared) = &mut self.shared {
            shared.quitting = None;
        }
        if let Some(attached) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        {
            attached.conflicted = true;
        }
        if let Some(state) = self.state_mut(id) {
            state.attention = true;
            state.screen.message = message.into();
        }
        if let Some(mark) = self.shared_mark(id) {
            self.event(Event::ScratchConflict(
                NamedConflict {
                    tab: id,
                    document: mark.document,
                    revision: mark.revision,
                    warning: 0,
                },
                message.into(),
            ));
        }
    }

    pub(in crate::editor) fn keep_separate_scratch(
        &mut self,
        conflict: NamedConflict,
    ) -> Result<(), Error> {
        self.focus_conflict_tab(conflict.tab)?;
        self.authorize_scratch_conflict(conflict)?;
        self.start_checkpoint(conflict.tab, CheckpointKind::KeepSeparate(Id::fresh()?))
    }

    pub(in crate::editor) fn resolve_scratch_copy(
        &mut self,
        tab: TabId,
        at: TabAuthority,
    ) -> Result<(), Error> {
        self.release_shared_dirty(tab, at)?;
        if let Some(attached) = self
            .tabs
            .with_id_mut(tab)
            .and_then(|entry| entry.shared.as_mut())
        {
            attached.conflicted = false;
        }
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared.generation = None;
        shared.due = Instant::now();
        Ok(())
    }

    pub(in crate::editor) fn authorize_scratch_conflict(
        &self,
        conflict: NamedConflict,
    ) -> Result<TabAuthority, Error> {
        let mark = self.shared_mark(conflict.tab).ok_or(Error::StaleRevision)?;
        if mark.document != conflict.document || mark.revision != conflict.revision {
            return Err(Error::StaleRevision);
        }
        self.tabs
            .with_id(conflict.tab)
            .and_then(|entry| entry.shared.as_ref())
            .filter(|attached| attached.conflicted && attached.is_scratch())
            .map(|attached| TabAuthority::from(&attached.row))
            .ok_or(Error::StaleRevision)
    }

    pub(in crate::editor) fn shared_conflict_target(&self, tab: TabId) -> Option<NamedConflict> {
        let attached = self.tabs.with_id(tab)?.shared.as_ref()?;
        if !attached.conflicted {
            return None;
        }
        let mark = self.shared_mark(tab)?;
        Some(NamedConflict {
            tab,
            document: mark.document,
            revision: mark.revision,
            warning: 0,
        })
    }

    pub(in crate::editor) fn finish_shared_quit(&mut self, sequence: u64) -> Result<(), Error> {
        let Some(session) = self.session_scope() else {
            return Err(Error::Closed);
        };
        let parked: Vec<_> = self
            .shared
            .as_ref()
            .ok_or(Error::Closed)?
            .focus
            .iter()
            .filter(|(id, _)| **id != session)
            .map(|(id, tab)| (*id, *tab))
            .collect();
        for (parked, tab) in parked {
            match self.publish_session_view(parked, tab) {
                // Another window may have closed a parked session since the
                // last observation. Skip it once the catalog confirms that.
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                    let shared = self.shared.as_ref().ok_or(Error::Closed)?;
                    let (absent, rows) = shared
                        .profile
                        .call(move |registry| registry.departed(&[parked], &[]))?;
                    if absent.is_empty() {
                        return Err(Error::Io(error));
                    }
                    self.release_departed(&absent, rows)?;
                }
                result => result?,
            }
        }
        self.publish_session_view(session, self.tab.screen.tab)?;
        self.save_all_collapsed();
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared
            .profile
            .call(move |registry| registry.presence(None, None))?;
        shared.quitting = None;
        // Nothing can fail any more, so all that was discarded goes now.
        self.end_edits_at_quit();
        self.quit_ready = true;
        self.event(Event::QuitReady(sequence));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{FaultInjector, IoPoint};
    use crate::editor::shared::closing::tests::{profile, window};
    use crate::editor::tests::contents;
    use crate::test_support::ForgetfulDisk;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
        mpsc::Receiver,
    };

    /// Run background work, with checkpoints due at once, until `done`.
    fn pump(local: &mut Coordinator, mut done: impl FnMut(&mut Coordinator) -> bool) {
        let deadline = crate::test_support::deadline();
        while !done(local) {
            assert!(
                Instant::now() < deadline,
                "did not settle: {}",
                local.tab.screen.message
            );
            if let Some(shared) = local.shared.as_mut() {
                shared.checkpoint_due = Instant::now();
            }
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Poll without forcing checkpoints until `until` matches an event,
    /// returning every event seen. A test that asserts something did not
    /// happen waits for the event that shows the window made its decision.
    fn events_until(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        mut until: impl FnMut(&Event) -> bool,
    ) -> Vec<Event> {
        let deadline = crate::test_support::deadline();
        let mut events: Vec<Event> = inbox.try_iter().collect();
        while !events.iter().any(&mut until) {
            assert!(Instant::now() < deadline, "no matching event: {events:?}");
            local.poll_background();
            events.extend(inbox.try_iter());
            thread::sleep(Duration::from_millis(2));
        }
        events
    }

    fn attached(local: &Coordinator, tab: TabId) -> &AttachedTab {
        local
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .expect("an attached tab")
    }

    /// The tab's checkpoint was published and its claim released.
    fn checkpointed(local: &mut Coordinator, tab: TabId) {
        pump(local, |local| {
            !attached(local, tab).claim
                && local.shared.as_ref().is_some_and(|shared| {
                    shared.checkpoint.is_none() && shared.checkpoint_ack.is_none()
                })
        });
    }

    /// The disk refuses twice in a row to confirm that a scratch was closed. The
    /// catalog has it all the same, so the tab goes and the user hears what is
    /// open. A later scratch is stored, and Quit ends.
    #[test]
    fn a_close_that_stays_uncertain_holds_up_nothing() {
        use crate::editor::shared::tests::FailSync;
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("discarded".into())).unwrap();
        let closed = local.tab.screen.tab.unwrap();
        let entry = local.tabs.with_id(closed);
        let label = entry.unwrap().label.clone();
        inbox.try_iter().count();
        fail.arm();
        local.action(Action::RemoveTab(closed)).unwrap();
        assert!(fail.is_over());
        assert!(local.tabs.iter().all(|entry| entry.id != closed));
        let told: Vec<_> = inbox
            .try_iter()
            .filter_map(|event| match event {
                Event::Notice(message) => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(told, [format!("Closed {label}. {}", FailSync::OPEN)]);

        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let kept = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, kept);
        local.action(Action::FinishQuit).unwrap();
        pump(&mut local, |local| local.quit_ready);
        drop(local);
        let (mut next, _inbox) = window(&options, false);
        pump(&mut next, |next| next.tab.screen.document.is_some());
        assert_eq!(contents(&mut next), "kept");
        let rows = next.tabs.iter().filter(|entry| entry.shared.is_some());
        assert_eq!(rows.count(), 1, "the closed one is gone");
    }

    /// The disk refuses twice in a row to confirm the tab of a Save As. The file
    /// is there and the catalog has the tab, so it is saved, and the user hears
    /// what is open. A later scratch is stored, and Quit ends.
    #[test]
    fn a_save_as_that_stays_uncertain_holds_up_nothing() {
        use crate::editor::{SaveResult, shared::tests::FailSync, tests::saved};
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, tab);
        let path = root.path().join("saved.txt");
        inbox.try_iter().count();
        fail.arm();
        local.action(Action::Save(Some(path.clone()))).unwrap();
        saved(&mut local);
        assert!(fail.is_over());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "text");
        let expected = format!(
            "Saved {}. Not confirmed on disk yet that the session has it: \
             injected directory sync failure",
            path.display()
        );
        assert_eq!(local.tab.screen.message, expected);
        assert!(
            inbox
                .try_iter()
                .any(|event| matches!(event, Event::Saved(id, SaveResult::Saved, _) if id == tab))
        );

        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let kept = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, kept);
        local.switch_tab(tab).unwrap();
        local.action(Action::Insert(" and more".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "text and more");
        local.action(Action::FinishQuit).unwrap();
        pump(&mut local, |local| local.quit_ready);
        drop(local);
        let (mut next, _inbox) = window(&options, false);
        let mut found = Vec::new();
        let rows = next.tabs.iter().filter(|entry| entry.shared.is_some());
        for id in rows.map(|entry| entry.id).collect::<Vec<_>>() {
            next.switch_tab(id).unwrap();
            pump(&mut next, |next| {
                next.tab.screen.document.is_some() && !next.tab.screen.loading
            });
            found.push((next.tab.screen.path.clone(), contents(&mut next)));
        }
        let expected = [(Some(path), "text and more".into()), (None, "kept".into())];
        assert_eq!(found, expected);
    }

    /// The disk does not confirm the file that a scratch is saved as. The text of
    /// the scratch is stored once and not again and again, and Quit ends once the
    /// user has given up that save.
    #[test]
    fn a_scratch_with_an_uncertain_save_as_is_stored_once() {
        use crate::{
            document::OpenOptions,
            editor::{
                shared::tests::FailSync,
                tests::{coordinator, saved},
            },
        };
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let fail = Arc::new(FailSync::default());
        let mut local = coordinator(OpenOptions {
            faults: Some(fail.clone()),
            ..OpenOptions::default()
        });
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        local.events = events;
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        fail.arm();
        let path = root.path().join("saved.txt");
        local.action(Action::Save(Some(path))).unwrap();
        saved(&mut local);
        let job = local.tab.uncertain.expect("an uncertain save");

        pump(&mut local, |local| local.is_stored(tab));
        let stored = attached(&local, tab).content();
        for _ in 0..50 {
            local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
            local.poll_background();
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(attached(&local, tab).content(), stored);

        let after = After::QuitTab(tab);
        inbox.try_iter().count();
        local.action(Action::Guard(after)).unwrap();
        local.action(Action::Discard(after, None)).unwrap();
        local.action(Action::Discard(after, Some(job))).unwrap();
        let answers: Vec<_> = inbox.try_iter().collect();
        assert!(
            matches!(
                answers[..],
                [
                    Event::Guard(_, _, true),
                    Event::Uncertain(..),
                    Event::Proceed(..)
                ]
            ),
            "{answers:?}"
        );
        local.action(Action::FinishQuit).unwrap();
        pump(&mut local, |local| local.quit_ready);
    }

    /// An edit is made, but where its caret goes could not be read. The new text
    /// is stored all the same, and Quit ends, whichever tab is shown.
    #[test]
    fn an_edit_without_its_caret_is_stored() {
        use crate::{document::TextRange, editor::CommittedEdit};
        for (parked, looked) in [(false, false), (false, true), (true, false), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let options = profile(&root);
            let (mut local, _inbox) = window(&options, false);
            local.action(Action::New).unwrap();
            let other = local.tab.screen.tab.unwrap();
            local.action(Action::New).unwrap();
            local.action(Action::Insert("text".into())).unwrap();
            let tab = local.tab.screen.tab.unwrap();
            pump(&mut local, |local| local.is_stored(tab));
            let row = attached(&local, tab).row.id;
            let stored = attached(&local, tab).content();

            local.admit_shared_edit(tab).unwrap();
            let edit = Request::Replace {
                document: local.document().unwrap(),
                expected: local.tab.info.as_ref().unwrap().revision,
                range: TextRange::new(0, 0).unwrap(),
                text: "X".into(),
            };
            local.call(edit).unwrap();
            local.tab.pending_edit = Some(CommittedEdit {
                known: false,
                before: local.tab.screen.position.into(),
                endpoints: vec![1],
                primary: 0,
                history_pruned: 0,
            });
            if looked {
                local.cancel.cancel();
                local.reconcile_edit().unwrap_err();
                local.begin();
            }
            if parked {
                local.action(Action::Switch(other)).unwrap();
            }
            pump(&mut local, |local| attached(local, tab).content() != stored);
            local.action(Action::FinishQuit).unwrap();
            pump(&mut local, |local| local.quit_ready);
            assert!(local.state(tab).unwrap().pending_edit.is_some());
            drop(local);

            let (mut next, _inbox) = window(&options, false);
            let loaded = |next: &mut Coordinator| {
                next.tab.screen.document.is_some() && !next.tab.screen.loading
            };
            pump(&mut next, loaded);
            let edited = next.tabs.iter().find(|entry| {
                let attached = entry.shared.as_ref();
                attached.is_some_and(|attached| attached.row.id == row)
            });
            let edited = edited.unwrap().id;
            next.action(Action::Switch(edited)).unwrap();
            pump(&mut next, loaded);
            assert_eq!(contents(&mut next), "Xtext");
        }
    }

    /// Typing on while the file is saved takes nothing from what is said about
    /// the disk.
    #[test]
    fn a_save_as_that_stays_uncertain_says_so_after_typing() {
        use crate::editor::shared::tests::FailSync;
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, tab);
        let path = root.path().join("saved.txt");
        fail.arm();
        local.action(Action::Save(Some(path.clone()))).unwrap();
        local.action(Action::Insert(" and more".into())).unwrap();
        // What was typed is not stored before that is through: the disk would refuse it, and
        // not the tab of the new file.
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);
        let until = crate::test_support::deadline();
        while local.saving.is_some() || !local.completed_saves.is_empty() {
            assert!(Instant::now() < until, "{}", local.tab.screen.message);
            local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
        assert!(fail.is_over());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "text");
        assert_eq!(contents(&mut local), "text and more");
        assert_eq!(
            local.tab.screen.message,
            "Saved captured revision; newer edits unsaved. Not confirmed on disk yet \
             that the session has it: injected directory sync failure"
        );
    }

    /// After the catalog has taken a change, the window's own state file is not
    /// writable: a directory is in its place.
    #[derive(Debug, Default)]
    struct BlockState {
        armed: AtomicBool,
        state: std::sync::OnceLock<PathBuf>,
    }

    impl BlockState {
        /// The disk works again.
        fn end(&self) {
            assert!(!self.armed.load(Ordering::Acquire), "it was in the way");
            let state = self.state.get().unwrap();
            std::fs::remove_dir(state).unwrap();
            std::fs::rename(state.with_extension("kept"), state).unwrap();
        }
    }

    impl FaultInjector for BlockState {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::JournalSync && self.armed.swap(false, Ordering::AcqRel) {
                let state = self.state.get().unwrap();
                std::fs::rename(state, state.with_extension("kept"))?;
                std::fs::create_dir(state)?;
            }
            Ok(())
        }
    }

    /// A close takes the row from the catalog and then the claim from the
    /// window's own state file. When the second step fails, the tab is closed all
    /// the same: a tab without a row could never be closed, and Quit not end.
    #[test]
    fn a_close_does_not_depend_on_the_windows_state_file() {
        let root = tempfile::tempdir().unwrap();
        let block = Arc::new(BlockState::default());
        let options = Options {
            faults: Some(block.clone()),
            ..profile(&root)
        };
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("discarded".into())).unwrap();
        let closed = local.tab.screen.tab.unwrap();
        assert!(attached(&local, closed).claim);
        let instances = std::fs::read_dir(options.root.join("instances")).unwrap();
        let states: Vec<_> = instances
            .map(|entry| entry.unwrap().path().join("state"))
            .filter(|state| state.exists())
            .collect();
        let [state] = &states[..] else {
            panic!("one window: {states:?}");
        };
        block.state.set(state.clone()).unwrap();
        block.armed.store(true, Ordering::Release);
        local.action(Action::RemoveTab(closed)).unwrap();
        assert!(local.tabs.iter().all(|entry| entry.id != closed));
        block.end();

        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let kept = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, kept);
        local.action(Action::FinishQuit).unwrap();
        pump(&mut local, |local| local.quit_ready);
        drop(local);
        let (mut next, _inbox) = window(&options, false);
        pump(&mut next, |next| next.tab.screen.document.is_some());
        assert_eq!(contents(&mut next), "kept");
        let rows = next.tabs.iter().filter(|entry| entry.shared.is_some());
        assert_eq!(rows.count(), 1, "the closed one is gone");
    }

    /// Checkpoints take turns. A scratch that can't be stored does not keep the
    /// others from it, and has its own turn also while they are typed in.
    #[test]
    fn a_failing_checkpoint_lets_the_others_go_on() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, _inbox) = window(&profile(&root), false);
        hold_checkpoints(&mut local);
        let mut scratch = |text: &str| {
            local.action(Action::New).unwrap();
            local.action(Action::Insert(text.into())).unwrap();
            local.tab.screen.tab.unwrap()
        };
        let (failing, kept) = (scratch("failing"), scratch("kept"));
        // Its row is gone, and the window does not know.
        let LoadAuthority(at, content) = attached(&local, failing).authority();
        let profile = &local.shared.as_ref().unwrap().profile;
        profile
            .call(move |registry| {
                transact(
                    registry,
                    Change::Tab(TabChange::Remove {
                        at,
                        content,
                        kept: Vec::new(),
                    }),
                )
            })
            .unwrap();
        checkpointed(&mut local, kept);
        assert!(attached(&local, failing).claim);

        let message = |local: &Coordinator| local.state(failing).unwrap().screen.message.clone();
        for _ in 0..3 {
            local.state_mut(failing).unwrap().screen.message.clear();
            pump(&mut local, |local| {
                if !attached(local, kept).claim {
                    local.action(Action::Insert("x".into())).unwrap();
                }
                message(local).starts_with("Scratch checkpoint failed: ")
            });
        }
        // A search that waits for it has it tried again no sooner.
        let due = |local: &Coordinator| local.shared.as_ref().unwrap().checkpoint_due;
        let next = due(&local);
        local.hasten_checkpoints();
        assert_eq!(due(&local), next);
    }

    /// Hold scratch checkpoints far in the future so the test decides when they run.
    fn hold_checkpoints(local: &mut Coordinator) {
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);
    }

    /// Window A holds a checkpointed scratch "base"; window B shows it.
    fn shared_base(
        options: &Options,
    ) -> (
        Coordinator,
        Receiver<Event>,
        TabId,
        Coordinator,
        Receiver<Event>,
        TabId,
    ) {
        let (mut a, ia) = window(options, false);
        a.action(Action::New).unwrap();
        a.action(Action::Insert("base".into())).unwrap();
        let atab = a.tab.screen.tab.unwrap();
        checkpointed(&mut a, atab);
        let (mut b, ib) = window(options, false);
        pump(&mut b, |b| {
            b.tab.screen.document.is_some() && !b.tab.screen.loading && contents(b) == "base"
        });
        let btab = b.tab.screen.tab.unwrap();
        (a, ia, atab, b, ib, btab)
    }

    /// Both windows edit the same base; A checkpoints first, so B is conflicted.
    fn conflicted(
        options: &Options,
    ) -> (
        Coordinator,
        Receiver<Event>,
        TabId,
        Coordinator,
        Receiver<Event>,
        TabId,
        NamedConflict,
    ) {
        let (mut a, ia, atab, mut b, ib, btab) = shared_base(options);
        hold_checkpoints(&mut a);
        hold_checkpoints(&mut b);
        a.action(Action::Insert("-a".into())).unwrap();
        b.action(Action::Insert("-b".into())).unwrap();
        checkpointed(&mut a, atab);
        pump(&mut b, |b| attached(b, btab).conflicted);
        let conflict = ib
            .try_iter()
            .find_map(|event| match event {
                Event::ScratchConflict(conflict, _) => Some(conflict),
                _ => None,
            })
            .expect("a scratch conflict event");
        (a, ia, atab, b, ib, btab, conflict)
    }

    /// F1: Quit with a dismissed scratch conflict shows the conflict again
    /// and does not quit, so the window's edits are not lost.
    #[test]
    fn quit_with_unresolved_scratch_conflict_reshows_it() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (_a, _ia, _atab, mut b, ib, btab, _) = conflicted(&options);
        b.action(Action::FinishQuit).unwrap();
        // Quit either shows the conflict again or reports QuitReady.
        let events = events_until(&mut b, &ib, |event| {
            matches!(event, Event::QuitReady(_))
                || matches!(event, Event::ScratchConflict(conflict, _) if conflict.tab == btab)
        });
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::QuitReady(_))),
            "quit with an unresolved conflict"
        );
        let told = events.iter().find_map(|event| match event {
            Event::ScratchConflict(conflict, text) if conflict.tab == btab => Some(text.as_str()),
            _ => None,
        });
        // It can come up over another tab, so it names the one that it is about.
        let expected = "Untitled 2 changed in another window. Your edits are still in this Tab.";
        assert_eq!(&*b.tabs.with_id(btab).unwrap().label, "Untitled 2");
        assert_eq!(told, Some(expected), "the conflict was not shown again");
        assert!(b.shared.as_ref().unwrap().quitting.is_none());
        assert!(attached(&b, btab).conflicted);
        assert_eq!(contents(&mut b), "base-b");
    }

    /// Fails `point` once after it is armed; later checks pass.
    #[derive(Debug, Default)]
    struct FailOnce {
        point: Option<IoPoint>,
        armed: AtomicBool,
        failures: AtomicUsize,
    }

    impl FailOnce {
        fn at(point: IoPoint) -> Arc<Self> {
            Arc::new(Self {
                point: Some(point),
                ..Self::default()
            })
        }
    }

    impl FaultInjector for FailOnce {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if Some(point) == self.point && self.armed.swap(false, Ordering::AcqRel) {
                self.failures.fetch_add(1, Ordering::AcqRel);
                return Err(io::Error::other(format!("injected {point:?} failure")));
            }
            Ok(())
        }
    }

    /// Lets the disk confirm nothing after an armed catalog change until
    /// released, so the publication is in place but unconfirmed.
    #[derive(Debug, Default)]
    struct UnconfirmedSync {
        armed: AtomicBool,
        renamed: AtomicBool,
        release: AtomicBool,
    }

    impl FaultInjector for UnconfirmedSync {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            match point {
                IoPoint::Publish if self.armed.load(Ordering::Acquire) => {
                    self.renamed.store(true, Ordering::Release);
                }
                _ if point.confirms_catalog()
                    && self.renamed.load(Ordering::Acquire)
                    && !self.release.load(Ordering::Acquire) =>
                {
                    return Err(io::Error::other("injected directory sync failure"));
                }
                _ => {}
            }
            Ok(())
        }
    }

    /// Holds scratch object preparation at its sync until released.
    #[derive(Debug, Default)]
    struct HoldPrepare {
        armed: AtomicBool,
        held: AtomicBool,
        release: AtomicBool,
    }

    impl FaultInjector for HoldPrepare {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Sync && self.armed.swap(false, Ordering::AcqRel) {
                self.held.store(true, Ordering::Release);
                let deadline = crate::test_support::deadline();
                while !self.release.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "prepare was never released");
                    thread::sleep(Duration::from_millis(2));
                }
            }
            Ok(())
        }
    }

    fn with_faults(root: &tempfile::TempDir, faults: Arc<dyn FaultInjector>) -> Options {
        Options {
            faults: Some(faults),
            ..profile(root)
        }
    }

    /// F4: the first keystroke on a scratch that a peer has checkpointed
    /// since this window last looked is refused before it changes the
    /// text, and the window then shows the peer's text without a conflict.
    #[test]
    fn first_edit_after_peer_checkpoint_is_refused_and_refreshes() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut a, _ia, atab, mut b, ib, btab) = shared_base(&options);
        a.action(Action::Insert("-a".into())).unwrap();
        checkpointed(&mut a, atab);
        // B has not polled since A's checkpoint.
        let error = b.action(Action::Insert("-b".into())).unwrap_err();
        assert!(
            matches!(&error, Error::Io(error) if error.kind() == io::ErrorKind::AlreadyExists),
            "{error:?}"
        );
        assert_eq!(contents(&mut b), "base");
        assert!(!attached(&b, btab).claim);
        pump(&mut b, |b| contents(b) == "base-a");
        // Pending events only: without a claim B has nothing to checkpoint.
        let events: Vec<_> = ib.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::ScratchConflict(..))),
            "a refused first edit raised a conflict"
        );
        assert!(!attached(&b, btab).conflicted);
    }

    /// F3a: a checkpoint whose catalog publication is in place but whose
    /// directory sync failed keeps its receipt protected: the tab says so,
    /// other catalog changes wait, and the next successful sync resolves it.
    #[test]
    fn uncertain_checkpoint_ack_resolves_after_sync_recovers() {
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(UnconfirmedSync::default());
        let options = with_faults(&root, gate.clone());
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("uncertain".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        gate.armed.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_some()
        });
        let state = local.state(tab).unwrap();
        assert!(
            state
                .screen
                .message
                .starts_with("Scratch checkpoint acknowledgement pending: "),
            "{}",
            state.screen.message
        );
        assert!(state.attention);
        // Another catalog change waits for the protected receipt.
        let error = local.action(Action::New).unwrap_err();
        assert!(
            matches!(&error, Error::Io(error) if error.kind() == io::ErrorKind::WouldBlock
                && error.to_string().contains("Awaiting acknowledgement")),
            "{error:?}"
        );
        gate.release.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_none()
        });
        let state = local.state(tab).unwrap();
        assert_eq!(state.screen.message, "Scratch checkpoint retained");
        assert_eq!(state.screen.routine, state.screen.message);
        assert!(!state.attention);
        // The text is durable for a fresh window.
        let (mut fresh, _) = window(&options, false);
        pump(&mut fresh, |fresh| {
            fresh.tab.screen.document.is_some() && !fresh.tab.screen.loading
        });
        assert_eq!(contents(&mut fresh), "uncertain");
    }

    /// A tab that was opened goes again when the disk did not keep that, and
    /// one that was closed comes back. The user is told why.
    #[test]
    fn a_tab_that_the_disk_did_not_keep_goes_with_a_notice() {
        let root = tempfile::tempdir().unwrap();
        let disk = Arc::new(ForgetfulDisk::new(profile(&root).root.join("catalog")));
        let options = with_faults(&root, disk.clone());
        let (mut local, inbox) = window(&options, false);
        for opens in [true, false] {
            let before = local.tabs.len();
            disk.armed.store(true, Ordering::Release);
            let done = if opens {
                local.action(Action::New).unwrap();
                assert_eq!(local.tabs.len(), before + 1);
                "Opened a tab".into()
            } else {
                let tab = local.tab.screen.tab.unwrap();
                let name = local.shared_name(tab);
                local.action(Action::RemoveTab(tab)).unwrap();
                assert_eq!(local.tabs.len(), before - 1);
                format!("Closed {name}")
            };
            pump(&mut local, |local| {
                disk.forgot() && local.tabs.len() == before
            });
            let notices = inbox.try_iter().filter_map(|event| match event {
                Event::Notice(text) => Some(text),
                _ => None,
            });
            assert_eq!(
                notices.collect::<Vec<_>>(),
                [
                    &format!("{done}. Not confirmed on disk yet: injected disk failure"),
                    "The disk did not keep the last change to Tabs or Sessions",
                ]
            );
            local.action(Action::New).unwrap();
            assert_eq!(local.tabs.len(), before + 1);
        }
    }

    /// A checkpoint that the disk did not keep was not made: the tab says so,
    /// keeps its text, and stores it with the next one.
    #[test]
    fn a_checkpoint_that_the_disk_did_not_keep_is_made_again() {
        let root = tempfile::tempdir().unwrap();
        let disk = Arc::new(ForgetfulDisk::new(profile(&root).root.join("catalog")));
        let options = with_faults(&root, disk.clone());
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        disk.armed.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_some()
        });
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_none()
        });
        assert!(disk.forgot());
        let state = local.state(tab).unwrap();
        assert_eq!(
            state.screen.message,
            "Scratch checkpoint failed: The disk did not keep the change"
        );
        assert!(state.attention);
        assert_eq!(contents(&mut local), "kept");
        pump(&mut local, |local| !local.state(tab).unwrap().attention);
        let (mut fresh, _) = window(&options, false);
        pump(&mut fresh, |fresh| {
            fresh.tab.screen.document.is_some() && !fresh.tab.screen.loading
        });
        assert_eq!(contents(&mut fresh), "kept");
    }

    /// Stage 02 of tab grouping: the row an old publication returns once it is
    /// confirmed does not take back a pin that another window made since.
    #[test]
    fn a_late_acknowledgement_keeps_a_newer_placement() {
        use crate::recovery::catalog::Placement;
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(UnconfirmedSync::default());
        let options = with_faults(&root, gate.clone());
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        gate.armed.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_some()
        });

        let (mut peer, told) = window(&profile(&root), false);
        let request = PlacementRequest::TogglePin(peer.tab.screen.tab.unwrap());
        peer.action(Action::Placement(request)).unwrap();
        let mut told = told.try_iter();
        assert!(told.any(
            |event| matches!(event, Event::Notice(message) if message.starts_with("Pinned "))
        ));

        gate.release.store(true, Ordering::Release);
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);
        let deadline = crate::test_support::deadline();
        while attached(&local, tab).row.placement != Placement::Pinned {
            assert!(Instant::now() < deadline, "the pin was never observed");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        let shared = local.shared.as_mut().unwrap();
        assert!(shared.checkpoint_ack.is_some());
        shared.checkpoint_due = Instant::now();
        pump(&mut local, |local| {
            let shared = local.shared.as_ref().unwrap();
            shared.checkpoint_ack.is_none() && shared.generation.is_some()
        });
        assert_eq!(attached(&local, tab).row.placement, Placement::Pinned);
    }

    /// F3b: an unconfirmed checkpoint during Quit cancels the quit and
    /// reports it; nothing quits once the acknowledgement resolves.
    #[test]
    fn an_unconfirmed_checkpoint_cancels_quit() {
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(UnconfirmedSync::default());
        let options = with_faults(&root, gate.clone());
        let (mut local, inbox) = window(&options, true);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("quitting".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        gate.armed.store(true, Ordering::Release);
        local.action(Action::FinishQuit).unwrap();
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_some()
        });
        let events: Vec<_> = inbox.try_iter().collect();
        assert!(
            events.iter().any(|event| matches!(event,
                Event::PersistenceFailed(id, After::Quit, message)
                    if *id == tab && message.contains("acknowledgement pending"))),
            "quit was not stopped: {events:?}"
        );
        assert!(local.shared.as_ref().unwrap().quitting.is_none());
        gate.release.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint_ack.is_none()
        });
        // A resumed quit would report from the poll that resolved the receipt.
        local.poll_background();
        let events: Vec<_> = inbox.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::QuitReady(_))),
            "quit resumed by itself"
        );
        assert!(!local.quit_ready);
    }

    /// F3c: a checkpoint that fails before publication reports it, keeps
    /// the claim, and the next checkpoint publishes the text.
    #[test]
    fn failed_checkpoint_reports_and_retries() {
        let root = tempfile::tempdir().unwrap();
        let fail = FailOnce::at(IoPoint::Sync);
        let options = with_faults(&root, fail.clone());
        let (mut local, _inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("retry me".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        fail.armed.store(true, Ordering::Release);
        pump(&mut local, |local| {
            fail.failures.load(Ordering::Acquire) == 1
                && local.shared.as_ref().unwrap().checkpoint.is_none()
        });
        let state = local.state(tab).unwrap();
        assert!(
            state
                .screen
                .message
                .starts_with("Scratch checkpoint failed: "),
            "{}",
            state.screen.message
        );
        assert!(state.attention);
        assert!(attached(&local, tab).claim, "the claim was released");
        checkpointed(&mut local, tab);
        assert_eq!(
            local.state(tab).unwrap().screen.message,
            "Scratch checkpoint retained"
        );
        let (mut fresh, _) = window(&options, false);
        pump(&mut fresh, |fresh| {
            fresh.tab.screen.document.is_some() && !fresh.tab.screen.loading
        });
        assert_eq!(contents(&mut fresh), "retry me");
    }

    /// F3d: a failed stream promotion marks the stream "Finish failed"
    /// with Retry, and Retry then makes it an editable scratch.
    #[test]
    fn a_failed_stream_promotion_offers_retry() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let fail = FailOnce::at(IoPoint::Sync);
        let options = with_faults(&root, fail.clone());
        let (mut local, _inbox) = window(&options, true);
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = std::fs::File::from(write);
        local
            .add_stream(crate::stream::Source::Stdin(read.into()), true)
            .unwrap();
        let tab = local.tab.screen.tab.unwrap();
        writer.write_all(b"streamed").unwrap();
        fail.armed.store(true, Ordering::Release);
        drop(writer);
        pump(&mut local, |local| {
            local
                .state(tab)
                .and_then(|state| state.screen.stream.as_ref())
                .is_some_and(|stream| stream.retry)
        });
        let stream = local.state(tab).unwrap().screen.stream.clone().unwrap();
        assert_eq!(stream.phase, "Finish failed");
        assert!(stream.stopped);
        assert!(
            stream
                .detail
                .as_deref()
                .is_some_and(|detail| detail.starts_with("Scratch checkpoint failed")),
            "{:?}",
            stream.detail
        );
        local.action(Action::RetryFinish(tab)).unwrap();
        pump(&mut local, |local| {
            local
                .state(tab)
                .is_some_and(|state| state.screen.stream.is_none())
        });
        assert_eq!(local.state(tab).unwrap().screen.message, "Editable scratch");
        assert_eq!(contents(&mut local), "streamed");
    }

    /// F6: Discard in the scratch conflict drops this window's edits,
    /// shows the winner, and Quit then proceeds with one scratch row.
    #[test]
    fn discard_scratch_edits_reloads_winner() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (_a, _ia, _atab, mut b, ib, btab, conflict) = conflicted(&options);
        // Several carets in the text that is about to be replaced.
        let other = |offset| Position {
            caret: offset,
            anchor: offset,
        };
        b.tab.screen.extra = Arc::from([other(1), other(3)]);
        b.action(Action::DiscardScratchEdits(conflict)).unwrap();
        pump(&mut b, |b| contents(b) == "base-a");
        assert!(
            b.tab.screen.extra.is_empty(),
            "the winner's text: one caret"
        );
        assert!(!attached(&b, btab).conflicted);
        assert!(!attached(&b, btab).claim);
        assert!(!b.tab.screen.modified);
        b.action(Action::FinishQuit).unwrap();
        let mut quit = false;
        pump(&mut b, |b| {
            quit |= ib
                .try_iter()
                .any(|event| matches!(event, Event::QuitReady(_)));
            quit || b.quit_ready
        });
        let view = b
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.snapshot(None, None))
            .unwrap()
            .unwrap();
        let scratches: Vec<_> = view
            .tabs
            .iter()
            .filter(|row| matches!(row.kind, TabKind::Scratch { .. }))
            .collect();
        assert_eq!(scratches.len(), 1, "{scratches:?}");
    }

    /// F6: a conflict answered after a later edit is refused as stale and
    /// keeps the edits.
    #[test]
    fn stale_conflict_token_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (_a, _ia, _atab, mut b, _ib, btab, conflict) = conflicted(&options);
        b.action(Action::Insert("!".into())).unwrap();
        let error = b.action(Action::DiscardScratchEdits(conflict)).unwrap_err();
        assert!(matches!(error, Error::StaleRevision), "{error:?}");
        assert_eq!(contents(&mut b), "base-b!");
        assert!(attached(&b, btab).conflicted);
        let error = b.action(Action::KeepSeparateScratch(conflict)).unwrap_err();
        assert!(matches!(error, Error::StaleRevision), "{error:?}");
    }

    /// F6: while Keep as Separate is writing the copy, an edit waits; an
    /// edit after it completes protects the new row.
    #[test]
    fn keep_separate_with_later_edit_keeps_protection() {
        let root = tempfile::tempdir().unwrap();
        let hold = Arc::new(HoldPrepare::default());
        let options = with_faults(&root, hold.clone());
        let (_a, _ia, _atab, mut b, _ib, btab, conflict) = conflicted(&options);
        let original = attached(&b, btab).row.id;
        hold.armed.store(true, Ordering::Release);
        b.action(Action::KeepSeparateScratch(conflict)).unwrap();
        let deadline = crate::test_support::deadline();
        while !hold.held.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the copy never started");
            thread::sleep(Duration::from_millis(2));
        }
        let error = b.action(Action::Insert("?".into())).unwrap_err();
        assert!(matches!(error, Error::Busy), "{error:?}");
        assert_eq!(contents(&mut b), "base-b");
        hold.release.store(true, Ordering::Release);
        pump(&mut b, |b| {
            !attached(b, btab).conflicted && b.shared.as_ref().unwrap().checkpoint.is_none()
        });
        assert_ne!(attached(&b, btab).row.id, original, "the copy is a new row");
        assert!(!attached(&b, btab).claim);
        b.action(Action::Insert("+".into())).unwrap();
        assert!(attached(&b, btab).claim, "a later edit is not protected");
        assert!(b.state(btab).unwrap().screen.modified);
        assert_eq!(contents(&mut b), "base-b+");
    }

    /// F6: Save Copy for a scratch conflict writes this window's text to
    /// the chosen file, reloads the winner in the tab, and opens the copy.
    #[test]
    fn save_copy_of_a_scratch_conflict_reloads_the_winner() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (_a, _ia, _atab, mut b, _ib, btab, conflict) = conflicted(&options);
        let copy = root.path().join("mine.txt");
        b.action(Action::SaveConflictCopy(conflict, copy.clone()))
            .unwrap();
        pump(&mut b, |b| {
            std::fs::read(&copy).is_ok_and(|bytes| bytes == b"base-b")
                && !attached(b, btab).conflicted
                && b.tabs.iter().any(|tab| {
                    tab.id != btab && b.tab_path(tab.id).as_deref() == Some(copy.as_path())
                })
        });
        b.switch_tab(btab).unwrap();
        pump(&mut b, |b| contents(b) == "base-a");
        assert!(!attached(&b, btab).claim);
    }

    /// Start a held checkpoint of a new scratch "held" in `local` and wait
    /// until its object preparation is blocked.
    fn held_checkpoint(local: &mut Coordinator, hold: &HoldPrepare) -> TabId {
        local.action(Action::New).unwrap();
        local.action(Action::Insert("held".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        hold.armed.store(true, Ordering::Release);
        pump(local, |_| hold.held.load(Ordering::Acquire));
        tab
    }

    /// The catalog text of scratch row `tab` as seen through `local`'s profile.
    fn published(local: &Coordinator, tab: TabId) -> Option<u64> {
        let id = attached(local, tab).row.id;
        let view = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.snapshot(None, None))
            .unwrap()?;
        view.tabs
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|row| match row.kind {
                TabKind::Scratch { content, .. } => Some(content),
                _ => None,
            })
    }

    /// No checkpoint failure was reported to `inbox` or on the window.
    fn assert_no_failure(local: &Coordinator, inbox: &Receiver<Event>) {
        let events: Vec<_> = inbox.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::PersistenceFailed(..))),
            "{events:?}"
        );
        assert!(
            !local
                .tab
                .screen
                .message
                .starts_with("Scratch checkpoint failed")
                && !local
                    .tab
                    .screen
                    .message
                    .starts_with("Scratch checkpoint acknowledgement pending"),
            "{}",
            local.tab.screen.message
        );
        assert!(
            local
                .tabs
                .iter()
                .all(|entry| { local.state(entry.id).is_none_or(|state| !state.attention) })
        );
    }

    /// F9 (M4): a tab closed while its checkpoint is being prepared drops
    /// the prepared object without a failure report, the row stays
    /// removed, and quit is not cancelled.
    #[test]
    fn a_checkpoint_of_a_closed_tab_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let hold = Arc::new(HoldPrepare::default());
        let options = with_faults(&root, hold.clone());
        let (mut local, inbox) = window(&options, false);
        let tab = held_checkpoint(&mut local, &hold);
        let row = attached(&local, tab).row.id;
        local
            .action(Action::Discard(After::Close(tab), None))
            .unwrap();
        local.action(Action::RemoveTab(tab)).unwrap();
        // Quit waits for the running checkpoint; its dropped result must
        // not cancel the quit.
        local.action(Action::FinishQuit).unwrap();
        hold.release.store(true, Ordering::Release);
        let mut quit = false;
        pump(&mut local, |local| {
            for event in inbox.try_iter() {
                assert!(!matches!(event, Event::PersistenceFailed(..)), "{event:?}");
                quit |= matches!(event, Event::QuitReady(_));
            }
            quit || local.quit_ready
        });
        assert!(local.shared.as_ref().unwrap().checkpoint.is_none());
        assert_no_failure(&local, &inbox);
        let view = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.snapshot(None, None))
            .unwrap()
            .unwrap();
        assert!(
            view.tabs.iter().all(|entry| entry.id != row),
            "{:?}",
            view.tabs
        );
    }

    /// F9 (M5): a checkpoint cancelled while its object is prepared (as
    /// compaction does) publishes nothing and reports nothing; the claim
    /// stays and the next checkpoint publishes the text.
    #[test]
    fn a_cancelled_checkpoint_publishes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let hold = Arc::new(HoldPrepare::default());
        let options = with_faults(&root, hold.clone());
        let (mut local, inbox) = window(&options, false);
        let tab = held_checkpoint(&mut local, &hold);
        let before = published(&local, tab);
        local.cancel_shared_checkpoint(tab);
        hold.release.store(true, Ordering::Release);
        pump(&mut local, |local| {
            local.shared.as_ref().unwrap().checkpoint.is_none()
        });
        assert_eq!(
            published(&local, tab),
            before,
            "a cancelled checkpoint published"
        );
        assert!(local.shared.as_ref().unwrap().checkpoint_ack.is_none());
        assert!(attached(&local, tab).claim);
        assert_no_failure(&local, &inbox);
        checkpointed(&mut local, tab);
        assert_ne!(published(&local, tab), before);
        assert_eq!(contents(&mut local), "held");
    }

    /// F9 (M10): an edit undone while its checkpoint runs leaves the tab
    /// clean, but the claim is kept until that checkpoint settles.
    #[test]
    fn a_claim_is_kept_while_its_checkpoint_runs() {
        let root = tempfile::tempdir().unwrap();
        let hold = Arc::new(HoldPrepare::default());
        let options = with_faults(&root, hold.clone());
        let (mut local, inbox) = window(&options, false);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        checkpointed(&mut local, tab);
        hold_checkpoints(&mut local);
        local.action(Action::Insert("+".into())).unwrap();
        assert!(attached(&local, tab).claim);
        hold.armed.store(true, Ordering::Release);
        pump(&mut local, |_| hold.held.load(Ordering::Acquire));
        local
            .action(Action::Command(crate::editor::Command::Undo))
            .unwrap();
        assert_eq!(contents(&mut local), "base");
        hold_checkpoints(&mut local);
        // The checkpoint is still held, so this poll only releases clean claims.
        local.poll_checkpoints().unwrap();
        assert!(
            attached(&local, tab).claim,
            "the claim was released under a running checkpoint"
        );
        hold.release.store(true, Ordering::Release);
        checkpointed(&mut local, tab);
        assert_no_failure(&local, &inbox);
        assert_eq!(contents(&mut local), "base");
    }

    /// F9: shutting down during a held checkpoint leaves no staged object.
    #[test]
    fn shutdown_during_a_checkpoint_leaves_no_stage() {
        let root = tempfile::tempdir().unwrap();
        let hold = Arc::new(HoldPrepare::default());
        let options = with_faults(&root, hold.clone());
        let (mut local, _inbox) = window(&options, false);
        held_checkpoint(&mut local, &hold);
        let stages = |root: &Path| {
            std::fs::read_dir(root.join("objects"))
                .unwrap()
                .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
                .filter(|name| name.starts_with("session-object-stage-"))
                .count()
        };
        assert_eq!(stages(&options.root), 1, "the held stage exists");
        let cancel = local
            .shared
            .as_ref()
            .unwrap()
            .checkpoint
            .as_ref()
            .unwrap()
            .cancel
            .clone();
        let release = {
            let hold = hold.clone();
            thread::spawn(move || {
                let deadline = crate::test_support::deadline();
                while !cancel.is_cancelled() {
                    assert!(Instant::now() < deadline, "shutdown never cancelled");
                    thread::sleep(Duration::from_millis(2));
                }
                hold.release.store(true, Ordering::Release);
            })
        };
        local.shared.take().unwrap().shutdown();
        release.join().unwrap();
        assert_eq!(stages(&options.root), 0);
    }
}
