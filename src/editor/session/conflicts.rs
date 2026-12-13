//! Local saved-version comparisons and create-only resolution of named conflicts.

use super::*;

/// Why a newly prepared named document should replace an existing view.
#[derive(Clone)]
pub(super) enum Reopen {
    Comparison,
    ResolvedConflict(NamedConflict, Arc<Path>),
}

impl Coordinator {
    fn conflict_path(&self, conflict: NamedConflict) -> Result<PathBuf, Error> {
        let state = self.state(conflict.tab).ok_or(Error::StaleRevision)?;
        if state.screen.document != Some(conflict.document)
            || !state.screen.modified
            || state.info.as_ref().map(|info| info.revision) != Some(conflict.revision)
        {
            return Err(Error::StaleRevision);
        }
        state.screen.path.clone().ok_or(Error::StaleRevision)
    }

    /// Prepare a read-only copy of the disk version using the normal named-open worker.
    pub(in crate::editor) fn open_saved_version(
        &mut self,
        conflict: NamedConflict,
    ) -> Result<(), Error> {
        self.focus_conflict_tab(conflict.tab)?;
        let path = self.conflict_path(conflict)?;
        let scope = self
            .tabs
            .iter()
            .find(|tab| tab.id == conflict.tab)
            .ok_or(Error::StaleRevision)?
            .scope;
        // Reuse a comparison only for the same file in the same session: Save
        // As or a move keeps the source tab ID but changes either one.
        let stale: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.comparison_of == Some(conflict.tab))
            .filter(|tab| {
                tab.scope != scope
                    || self
                        .state(tab.id)
                        .and_then(|state| state.screen.path.as_deref())
                        != Some(path.as_path())
            })
            .map(|tab| tab.id)
            .collect();
        for id in stale {
            self.remove_tab(id)?;
        }
        let existing = self
            .tabs
            .iter()
            .find(|tab| tab.comparison_of == Some(conflict.tab));
        let id = if let Some(tab) = existing {
            let id = tab.id;
            let state = self.state_mut(id).ok_or(Error::Closed)?;
            if !state.screen.loading {
                state.reopen = Some(Reopen::Comparison);
                state.screen.loading = true;
            }
            id
        } else {
            let id = self.admit_tab(Some(path.clone()))?;
            let tab = self.tabs.last_mut().expect("new comparison tab");
            tab.comparison_of = Some(conflict.tab);
            tab.label = format!("Saved version — {}", path_label(&path)).into();
            let state = tab.state.as_mut().expect("new comparison tab state");
            state.capability = crate::search::Capability::ReadOnly;
            state.input.read_only.store(true, Ordering::Release);
            id
        };
        self.search.cancel(true);
        self.switch_tab(id)
    }

    /// Queue a create-only copy of the private revision that the user chose to preserve.
    pub(in crate::editor) fn save_conflict_copy(
        &mut self,
        conflict: NamedConflict,
        destination: PathBuf,
    ) -> Result<(), Error> {
        self.focus_conflict_tab(conflict.tab)?;
        if self.shared_scratch(conflict.tab) {
            self.authorize_scratch_conflict(conflict)?;
        } else {
            self.conflict_path(conflict)?;
        }
        self.queue_save_intent(conflict.tab, Some(destination), Some(conflict), None)
    }

    pub(super) fn finish_conflict_copy(&mut self, conflict: NamedConflict, path: &Path) -> String {
        let mut message = format!(
            "Saved copy to {}",
            crate::text::safe(&path.to_string_lossy())
        );
        if let Ok(at) = self.authorize_scratch_conflict(conflict)
            && let Err(error) = self.resolve_scratch_copy(conflict.tab, at)
        {
            message.push_str(&format!(". Could not reload original: {error}"));
        }
        if self.conflict_path(conflict).is_ok()
            && let Some(state) = self.state_mut(conflict.tab)
        {
            state.reopen = Some(Reopen::ResolvedConflict(conflict, Arc::from(path)));
        }
        let scope = self
            .tabs
            .iter()
            .find(|tab| tab.id == conflict.tab)
            .and_then(|tab| tab.scope);
        if let Err(error) = self.add_named_in_scope(path, false, scope) {
            message.push_str(&format!(". Could not open copy: {error}"));
        }
        message
    }

    pub(super) fn finish_reopen(
        &mut self,
        id: TabId,
        reopen: Reopen,
        completion: document::Completion,
    ) -> Result<(), Error> {
        let document = completion.document;
        let Some(state) = self.state_mut(id) else {
            self.service.close(document);
            return Ok(());
        };
        let old = state.screen.document;
        state.screen.loading = false;
        state.screen.preview = None;
        let prepared = completion.result.and_then(|response| {
            if matches!(response, Response::Ready { document: ready, .. } if ready == document) {
                self.read_info(document)
            } else {
                Err(Error::CorruptStorage)
            }
        });
        let info = match prepared {
            Ok(info) => info,
            Err(error) => {
                self.service.close(document);
                let message = match reopen {
                    Reopen::Comparison => format!("Could not refresh saved version: {error}"),
                    Reopen::ResolvedConflict(_, path) => {
                        format!(
                            "Saved copy to {}. Could not reload original: {error}",
                            crate::text::safe(&path.to_string_lossy())
                        )
                    }
                };
                self.event(Event::OpenFailed(message));
                return Ok(());
            }
        };
        if let Reopen::ResolvedConflict(conflict, path) = &reopen
            && (self.conflict_path(*conflict).is_err()
                || self
                    .state(id)
                    .is_some_and(|state| state.input.pending.load(Ordering::Acquire) != 0)
                || self.view_cancel.receiving_for(id))
        {
            self.service.close(document);
            if let Some(state) = self.state_mut(id) {
                state.screen.message = format!(
                    "Saved copy to {}. Later local work is still in this tab.",
                    crate::text::safe(&path.to_string_lossy())
                );
            }
            return Ok(());
        }
        if let Some(old) = old {
            self.service.close(old);
        }
        let Some(state) = self.state_mut(id) else {
            return Err(Error::Closed);
        };
        state.input.value.fetch_add(2, Ordering::AcqRel);
        state.screen.document = Some(document);
        state.screen.position = Position::default();
        state.screen.pointer_press = None;
        state.screen.view = None;
        state.undo_views.clear();
        state.redo_views.clear();
        state.parked_cursor = Some((0, 0));
        state.top = 0;
        state.left = 0;
        state.preferred = None;
        state.attention = false;
        state.watch = Watch::default();
        state.apply_info(info);
        state.screen.message = match reopen {
            Reopen::Comparison => "Saved version (read-only)",
            Reopen::ResolvedConflict(..) => "Copy saved; original reloaded",
        }
        .into();
        self.search.invalidate_documents();
        if self.tab.screen.tab == Some(id) {
            self.cache = Checkpoints::default();
            self.render_refreshed();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::tests::{contents, coordinator, saved};
    use std::{
        fs,
        sync::mpsc::{Receiver, sync_channel},
        thread,
    };

    /// Poll `local` until `done` holds, failing after ten seconds.
    fn settle(local: &mut Coordinator, mut done: impl FnMut(&Coordinator) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(local) {
            assert!(Instant::now() < deadline, "the window did not settle");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Edit the active named tab, replace its file on disk with `disk`, and
    /// return the conflict that the next Save reports.
    fn conflict(local: &mut Coordinator, inbox: &Receiver<Event>, disk: &[u8]) -> NamedConflict {
        let path = local.tab.screen.path.clone().unwrap();
        local.action(Action::Insert("local ".into())).unwrap();
        fs::write(&path, disk).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(local);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            while let Ok(event) = inbox.try_recv() {
                if let Event::Saved(_, SaveResult::Conflict(conflict), _) = event {
                    return conflict;
                }
            }
            assert!(Instant::now() < deadline, "no save conflict");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Open Saved Version shows the tab's current file after Save As moved
    /// it, not the file an earlier comparison was opened for.
    #[test]
    fn saved_version_follows_the_tab_after_save_as() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.txt");
        let second = root.path().join("second.txt");
        fs::write(&first, b"base").unwrap();
        let mut local = coordinator(OpenOptions::default());
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.open_and_switch(&first).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let source = local.tab.screen.tab.unwrap();

        let earlier = conflict(&mut local, &inbox, b"first");
        local.action(Action::OpenSavedVersion(earlier)).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(contents(&mut local), "first");
        local.switch_tab(source).unwrap();
        local.action(Action::Save(Some(second.clone()))).unwrap();
        saved(&mut local);
        assert_eq!(local.tab.screen.path.as_deref(), Some(second.as_path()));

        let later = conflict(&mut local, &inbox, b"second");
        local.action(Action::OpenSavedVersion(later)).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(local.tab.screen.path.as_deref(), Some(second.as_path()));
        assert_eq!(contents(&mut local), "second");
        let comparisons = local
            .tabs
            .iter()
            .filter(|tab| tab.comparison_of == Some(source))
            .count();
        assert_eq!(comparisons, 1, "the stale comparison is replaced");
    }
}
