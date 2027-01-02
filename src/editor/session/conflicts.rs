//! Local saved-version comparisons and create-only resolution of named conflicts.

use super::*;

/// Why a newly prepared named document should replace an existing view.
#[derive(Clone)]
pub(in crate::editor) enum Reopen {
    Comparison,
    ResolvedConflict(NamedConflict, Arc<Path>),
}

impl Coordinator {
    pub(super) fn conflict_path(&self, conflict: NamedConflict) -> Result<PathBuf, Error> {
        let state = self.state(conflict.tab).ok_or(Error::StaleRevision)?;
        if state.screen.document != Some(conflict.document)
            // Without its kept edits such a tab still has to ask.
            || !(state.screen.modified
                || state.info.as_ref().is_some_and(|info| info.changed_meanwhile))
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
            .with_id(conflict.tab)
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
                        .state_of(tab)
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
            let state = tab.state.as_deref_mut().expect("new comparison tab state");
            state.capability = crate::search::Capability::ReadOnly;
            state.input.read_only.store(true, Ordering::Release);
            id
        };
        self.search.cancel(true);
        if let Some(server) = self.file_server(id) {
            self.log_in(&server)?;
        }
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
        let tab = self.tabs.with_id(conflict.tab);
        let (scope, server) = tab.map_or((None, None), |tab| (tab.scope, tab.server.clone()));
        if let Err(error) = self.add_named_in_scope(path, false, scope, server) {
            message.push_str(&format!(". Could not open copy: {error}"));
        }
        message
    }

    /// The saved text of tab `id` did not come.
    pub(in crate::editor) fn reopen_failed(&mut self, id: TabId, reopen: &Reopen, error: &Error) {
        if let Some(state) = self.state_mut(id) {
            state.screen.loading = false;
        }
        let message = match reopen {
            Reopen::Comparison => format!("Could not refresh saved version: {error}"),
            Reopen::ResolvedConflict(_, path) => format!(
                "Saved copy to {}. Could not reload original: {error}",
                crate::text::safe(&path.to_string_lossy())
            ),
        };
        self.event(Event::OpenFailed(message));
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
                self.reopen_failed(id, &reopen, &error);
                return Ok(());
            }
        };
        if let Reopen::ResolvedConflict(conflict, path) = &reopen
            && (self.conflict_path(*conflict).is_err()
                // A save reads the document that would go.
                || self.save_in_progress(id)
                || self
                    .state(id)
                    .is_some_and(|state| state.input.pending.load(Ordering::Acquire) != 0)
                || self.view_cancel.receiving_for(id))
        {
            self.service.close(document);
            if let Some(state) = self.state_mut(id) {
                state.screen.message = format!(
                    "Saved copy to {}. Later local work is still in this Tab.",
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
        state.single();
        state.screen.position = Position::default();
        state.screen.pointer_press = None;
        state.screen.view = None;
        state.undo_views.clear();
        state.parked_cursor = Some((0, 0));
        state.top = 0;
        state.left = 0;
        state.preferred = None;
        state.attention = false;
        state.watch = Watch::default();
        state.apply_info(info);
        let is_resolved = matches!(reopen, Reopen::ResolvedConflict(..));
        state.screen.message = match reopen {
            Reopen::Comparison => "Saved version (read-only)",
            Reopen::ResolvedConflict(..) => "Copy saved; original reloaded",
        }
        .into();
        if is_resolved {
            // The edits are in the copy, and no longer in this tab.
            self.note_saved(id);
        }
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
    use crate::editor::tests::{SaveGate, contents, coordinator, saved};
    use std::{
        fs,
        sync::mpsc::{Receiver, sync_channel},
        thread,
    };

    /// Poll `local` until `done` holds, failing after ten seconds.
    fn settle(local: &mut Coordinator, mut done: impl FnMut(&Coordinator) -> bool) {
        let deadline = crate::test_support::deadline();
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
        let deadline = crate::test_support::deadline();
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

    /// A window whose events arrive in the returned inbox, with `name`
    /// containing `base` open in the active tab.
    fn window(root: &Path) -> (Coordinator, Receiver<Event>, PathBuf, TabId) {
        window_with(root, OpenOptions::default())
    }

    fn window_with(
        root: &Path,
        options: OpenOptions,
    ) -> (Coordinator, Receiver<Event>, PathBuf, TabId) {
        let path = root.join("notes.txt");
        fs::write(&path, b"base").unwrap();
        let mut local = coordinator(options);
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.open_and_switch(&path).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        (local, inbox, path, tab)
    }

    /// F3: text typed after Save Copy, while the original is being
    /// reloaded from disk, survives: the reload is abandoned and the tab
    /// says why. The copy holds the private text and the original on disk
    /// is untouched.
    #[test]
    fn later_edits_survive_conflict_copy_reload() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, inbox, path, source) = window(root.path());
        let conflict = conflict(&mut local, &inbox, b"disk");
        let copy = root.path().join("copy.txt");
        local
            .action(Action::SaveConflictCopy(conflict, copy.clone()))
            .unwrap();
        // Take only the save's completion: the copy is written and the
        // original's reload is queued, but no open is started yet.
        let deadline = crate::test_support::deadline();
        while local
            .state(source)
            .is_none_or(|state| state.reopen.is_none())
        {
            assert!(Instant::now() < deadline, "the reload was never queued");
            local.receive().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(local.tab.screen.tab, Some(source));
        local.action(Action::Insert("later ".into())).unwrap();
        settle(&mut local, |local| {
            local.opening.is_none()
                && local
                    .state(source)
                    .is_some_and(|state| state.screen.message.contains("Later local work"))
        });
        assert_eq!(
            local.tab.screen.message,
            format!(
                "Saved copy to {}. Later local work is still in this Tab.",
                copy.display()
            )
        );
        assert_eq!(contents(&mut local), "local later base");
        assert!(local.tab.screen.modified);
        assert_eq!(fs::read(&path).unwrap(), b"disk");
        assert_eq!(fs::read(&copy).unwrap(), b"local base");
    }

    /// F3: with no later edits, Save Copy reloads the original from disk
    /// and says so.
    #[test]
    fn conflict_copy_reloads_the_original_when_nothing_changed() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, inbox, path, source) = window(root.path());
        let conflict = conflict(&mut local, &inbox, b"disk");
        let copy = root.path().join("copy.txt");
        local
            .action(Action::SaveConflictCopy(conflict, copy.clone()))
            .unwrap();
        settle(&mut local, |local| {
            local.opening.is_none()
                && local
                    .state(source)
                    .is_some_and(|state| state.screen.message == "Copy saved; original reloaded")
        });
        local.switch_tab(source).unwrap();
        assert_eq!(contents(&mut local), "disk");
        assert!(!local.tab.screen.modified);
        assert_eq!(fs::read(&path).unwrap(), b"disk");
        assert_eq!(fs::read(&copy).unwrap(), b"local base");
    }

    /// F3: an edit typed while the copy is being written is kept, whether
    /// it lands before the copy finishes or before its reload does.
    #[test]
    fn an_edit_during_the_conflict_copy_cancels_the_reload() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, inbox, _path, source) = window(root.path());
        let conflict = conflict(&mut local, &inbox, b"disk");
        let copy = root.path().join("copy.txt");
        local
            .action(Action::SaveConflictCopy(conflict, copy.clone()))
            .unwrap();
        local.action(Action::Insert("more ".into())).unwrap();
        settle(&mut local, |local| {
            local.saving.is_none()
                && local.saves.is_empty()
                && local.opening.is_none()
                && copy.exists()
        });
        local.switch_tab(source).unwrap();
        assert!(
            contents(&mut local).contains("more "),
            "{}",
            contents(&mut local)
        );
        assert!(local.tab.screen.modified);
        // Whether the edit landed before the copy finished (no reload is
        // queued) or after it (the queued reload is abandoned), the tab
        // keeps it and the message names the copy.
        let saved = format!("Saved copy to {}", copy.display());
        let message = &local.tab.screen.message;
        assert!(
            *message == saved
                || *message == format!("{saved}. Later local work is still in this Tab."),
            "{message}"
        );
        assert_eq!(fs::read(&copy).unwrap(), b"local base");
    }

    /// A copy that waits for another save does not begin when something was typed since. The
    /// Save behind it is for another file, and has its turn all the same.
    #[test]
    fn a_copy_that_does_not_begin_leaves_the_save_behind_it() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_publication();
        let options = OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        };
        let (mut local, inbox, _, source) = window_with(root.path(), options);
        let conflict = conflict(&mut local, &inbox, b"disk");
        let other = root.path().join("other.txt");
        fs::write(&other, b"other").unwrap();
        local.open_and_switch(&other).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        let copy = root.path().join("copy.txt");
        local
            .action(Action::SaveConflictCopy(conflict, copy.clone()))
            .unwrap();
        local.switch_tab(source).unwrap();
        local.action(Action::Insert("more ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert_eq!(local.saves.len(), 2);
        while inbox.try_recv().is_ok() {}
        gate.release();
        saved(&mut local);
        let results = inbox.try_iter().filter_map(|event| match event {
            Event::Saved(tab, result, _) if tab == source => Some(result),
            _ => None,
        });
        let results: Vec<_> = results.collect();
        let is_right = matches!(results[..], [SaveResult::Failed, SaveResult::Conflict(_)]);
        assert!(is_right, "{results:?}");
        assert!(!copy.exists());
    }

    /// F3: Open Saved Version a second time refreshes the same comparison
    /// tab in place with the current disk text; a missing file reports
    /// that the saved version could not be refreshed.
    #[test]
    fn saved_version_refreshes_in_place() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, inbox, path, source) = window(root.path());
        let conflict = conflict(&mut local, &inbox, b"first disk");
        local.action(Action::OpenSavedVersion(conflict)).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let comparison = local.tab.screen.tab.unwrap();
        assert_ne!(comparison, source);
        assert_eq!(contents(&mut local), "first disk");
        // Several carets in the comparison: its text is about to be replaced.
        let other = |offset| Position {
            caret: offset,
            anchor: offset,
        };
        local.tab.screen.extra = Arc::from([other(2), other(6)]);
        fs::write(&path, b"second disk").unwrap();
        local.action(Action::OpenSavedVersion(conflict)).unwrap();
        settle(&mut local, |local| {
            local.opening.is_none()
                && local
                    .state(comparison)
                    .is_some_and(|state| !state.screen.loading)
        });
        assert_eq!(local.tab.screen.tab, Some(comparison));
        assert_eq!(contents(&mut local), "second disk");
        assert!(
            local.tab.screen.extra.is_empty(),
            "replaced text: one caret"
        );
        assert_eq!(local.tab.screen.message, "Saved version (read-only)");
        let comparisons = local
            .tabs
            .iter()
            .filter(|tab| tab.comparison_of == Some(source))
            .count();
        assert_eq!(comparisons, 1);
        // The file is gone: the comparison cannot be refreshed.
        while inbox.try_recv().is_ok() {}
        fs::remove_file(&path).unwrap();
        local.action(Action::OpenSavedVersion(conflict)).unwrap();
        let deadline = crate::test_support::deadline();
        let message = loop {
            if let Ok(Event::OpenFailed(message)) = inbox.try_recv() {
                break message;
            }
            assert!(Instant::now() < deadline, "no refresh failure");
            local.poll_background();
            thread::sleep(Duration::from_millis(2));
        };
        assert!(
            message.starts_with("Could not refresh saved version"),
            "{message}"
        );
        assert_eq!(contents(&mut local), "second disk", "the old view is kept");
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
