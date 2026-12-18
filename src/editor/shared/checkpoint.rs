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
        let Some(attached) = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.shared.as_ref())
        else {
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
            .iter_mut()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.shared.as_mut())
        {
            tab.claim = true;
        }
        Ok(())
    }

    fn release_clean_claims(&mut self) -> Result<(), Error> {
        if self.shared.is_none() {
            return Ok(());
        }
        let released: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let attached = tab
                    .shared
                    .as_ref()
                    .filter(|attached| attached.claim && !attached.conflicted)?;
                let state = self.state(tab.id)?;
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
                    let mark = self.shared_mark(tab.id)?;
                    attached
                        .acknowledged
                        .is_some_and(|ack| ack.same_content(mark))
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
            .iter_mut()
            .find(|tab| tab.id == id)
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
            .iter()
            .find(|tab| tab.id == id)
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
    }

    pub(in crate::editor) fn set_shared_interval(&mut self, interval: Duration) {
        if let Some(shared) = &mut self.shared
            && shared.checkpoint_interval != interval
        {
            shared.checkpoint_due = shared.checkpoint_due - shared.checkpoint_interval + interval;
            shared.checkpoint_interval = interval;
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
            match shared.profile.call(move |registry| {
                registry.resolve(request)?;
                registry.published_tab(request)
            }) {
                Ok(row) => {
                    shared.checkpoint_ack = None;
                    self.apply_checkpoint(acknowledgement, row)?;
                }
                Err(error) => self.checkpoint_failed(acknowledgement, error, true),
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
        self.release_clean_claims()?;
        let shared = self.shared.as_ref().expect("shared profile");
        if shared.checkpoint.is_none()
            && let Some(id) = self.tabs.iter().find_map(|tab| {
                let state = self.state(tab.id)?;
                let live = state.live.as_ref()?;
                (live.adoption.is_some()
                    && state
                        .screen
                        .stream
                        .as_ref()
                        .is_some_and(|stream| !stream.retry))
                .then_some(tab.id)
            })
        {
            self.finish_stream(id)?;
            return Ok(true);
        }
        if shared.checkpoint.is_some() || Instant::now() < shared.checkpoint_due {
            return Ok(false);
        }
        let quitting = shared.quitting;
        if let Some(id) = self
            .tabs
            .iter()
            .find(|tab| {
                tab.shared
                    .as_ref()
                    .is_some_and(|attached| attached.conflicted)
            })
            .map(|tab| tab.id)
            && quitting.is_some()
        {
            self.scratch_conflict(id);
            return Ok(true);
        }
        if let Some(id) = self
            .tabs
            .iter()
            .find(|tab| {
                tab.shared.as_ref().is_some_and(|attached| {
                    attached.is_scratch()
                        && attached.claim
                        && !attached.conflicted
                        && self
                            .state(tab.id)
                            .is_some_and(|state| !state.screen.loading)
                        && !self.saving_for(tab.id)
                        && !self.queued_for(tab.id)
                })
            })
            .map(|tab| tab.id)
        {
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
            self.finish_shared_quit(sequence)?;
            return Ok(true);
        }
        let shared = self.shared.as_mut().expect("shared profile");
        shared.checkpoint_due = Instant::now() + shared.checkpoint_interval;
        Ok(false)
    }

    fn start_checkpoint(&mut self, id: TabId, kind: CheckpointKind) -> Result<(), Error> {
        let mark = self.shared_mark(id).ok_or(Error::Busy)?;
        let tab = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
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
            .iter()
            .find(|tab| tab.id == id)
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
            .iter()
            .find(|entry| entry.id == tab)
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
        if let Some(attached) = self
            .tabs
            .iter_mut()
            .find(|entry| entry.id == tab)
            .and_then(|entry| entry.shared.as_mut())
        {
            attached.row = row;
            attached.acknowledged = Some(mark);
            attached.loaded = Some(attached.authority());
            attached.conflicted = false;
        }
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
        if let Some(state) = self.state_mut(tab) {
            state.attention = false;
            state.screen.message = "Scratch checkpoint retained".into();
        }
        let shared = self.shared.as_mut().expect("shared profile");
        shared.refresh_after_publication();
        if matches!(kind, CheckpointKind::Promote) {
            self.finish_stream(tab)?;
        }
        self.release_clean_claims()?;
        Ok(())
    }

    fn scratch_conflict(&mut self, id: TabId) {
        self.show_scratch_conflict(
            id,
            "Scratch changed in another window. Your edits are still in this tab.",
        );
    }

    fn show_scratch_conflict(&mut self, id: TabId, message: &str) {
        if let Some(shared) = &mut self.shared {
            shared.quitting = None;
        }
        if let Some(attached) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == id)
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
            .iter_mut()
            .find(|entry| entry.id == tab)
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
            .iter()
            .find(|tab| tab.id == conflict.tab)
            .and_then(|entry| entry.shared.as_ref())
            .filter(|attached| attached.conflicted && attached.is_scratch())
            .map(|attached| TabAuthority::from(&attached.row))
            .ok_or(Error::StaleRevision)
    }

    pub(in crate::editor) fn shared_conflict_target(&self, tab: TabId) -> Option<NamedConflict> {
        let attached = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab)?
            .shared
            .as_ref()?;
        if !attached.conflicted {
            return None;
        }
        let mark = self.shared_mark(tab)?;
        Some(NamedConflict {
            tab,
            document: mark.document,
            revision: mark.revision,
        })
    }

    fn finish_shared_quit(&mut self, sequence: u64) -> Result<(), Error> {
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
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared
            .profile
            .call(move |registry| registry.presence(None, None))?;
        shared.quitting = None;
        self.quit_ready = true;
        self.event(Event::QuitReady(sequence));
        Ok(())
    }
}
