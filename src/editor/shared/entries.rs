//! Creating and renaming files and folders from a folder session's side panel.
//!
//! The panel validates names and sends an [`EntryRequest`]; the coordinator
//! does the file-system work here and answers with
//! [`Event::FolderEntry`](super::super::Event::FolderEntry).
//!
//! A rename moves an entry within its folder without ever replacing another
//! entry, and then retargets every named tab in the profile that pointed at
//! the old path (or inside a renamed folder): the catalog rows in one
//! generation, and this window's tabs and save baselines at once. Other
//! windows follow when they next observe the catalog (see
//! [`Coordinator::reconcile_existing`]).

use super::*;
use crate::recovery::catalog::registry::{Renamed, rebase};
use nix::libc;
use std::{
    ffi::{CString, OsStr, OsString},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

/// One panel request; `id` matches the answer to the request.
#[derive(Clone, Debug)]
pub(crate) struct EntryRequest {
    pub(crate) id: u64,
    pub(crate) kind: EntryKind,
    /// Where the folder that receives the new entry, or holds the renamed
    /// one, resolved (links followed) when the user reviewed the action.
    /// If a link in its path has changed since, the request is refused
    /// rather than acting somewhere the user was not shown.
    pub(crate) location: Option<PathBuf>,
}

/// The answer to a request whose folder now resolves somewhere else.
pub(crate) const MOVED: &str =
    "The folder changed while the name was edited; press Enter to review it.";

/// What the panel asked for. Names are single, already validated components.
#[derive(Clone, Debug)]
pub(crate) enum EntryKind {
    /// Create an empty file (opened in a tab) or a folder in `folder`.
    Create {
        folder: PathBuf,
        name: OsString,
        directory: bool,
    },
    /// Rename the entry at `from` to `name` in the same folder.
    Rename { from: PathBuf, name: OsString },
}

/// A user-visible name: lossy UTF-8 with control characters replaced.
pub(super) fn shown(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

/// A short reason for a failed create or rename of `name`.
fn reason(error: &io::Error, name: &OsStr) -> String {
    match error.kind() {
        io::ErrorKind::AlreadyExists => format!("{} already exists.", shown(name)),
        io::ErrorKind::PermissionDenied => "Permission denied.".into(),
        io::ErrorKind::ReadOnlyFilesystem => "The file system is read-only.".into(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "The disk is full.".into(),
        io::ErrorKind::NotFound => "The folder no longer exists.".into(),
        _ => error.to_string(),
    }
}

/// A name the panel may send: one non-empty component.
fn single_component(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && name != "."
        && name != ".."
        && !bytes.contains(&b'/')
        && !bytes.contains(&0)
}

/// Rename `from` to `to` without replacing an existing `to`.
///
/// Uses `renameat2(RENAME_NOREPLACE)` on Linux and `renamex_np(RENAME_EXCL)`
/// on macOS. Where the file system does not support those, a file is moved
/// by linking the new name (which fails if it exists) and unlinking the old
/// one; a folder cannot be moved safely and the rename is refused.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let old = CString::new(from.as_os_str().as_bytes())?;
    let new = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    // SAFETY: both arguments are valid NUL-terminated paths for the call.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: both arguments are valid NUL-terminated paths for the call.
    let result = unsafe { libc::renamex_np(old.as_ptr(), new.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    let unsupported = matches!(
        error.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
    );
    if !unsupported {
        return Err(error);
    }
    if fs::symlink_metadata(from)?.is_dir() {
        return Err(io::Error::other(
            "This file system cannot rename a folder without risking an overwrite.",
        ));
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// Rename allowing a change of letter case only: on a case-insensitive file
/// system `to` already names `from`, so the no-replace rename reports that
/// it exists. When both names are the same object, the plain rename only
/// changes the stored case and cannot replace anything else.
fn rename_entry(from: &Path, to: &Path) -> io::Result<()> {
    match rename_no_replace(from, to) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let same_name = from
                .file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
                == to
                    .file_name()
                    .map(|name| name.to_string_lossy().to_lowercase());
            let (Ok(old), Ok(new)) = (fs::symlink_metadata(from), fs::symlink_metadata(to)) else {
                return Err(error);
            };
            if same_name && old.dev() == new.dev() && old.ino() == new.ino() {
                fs::rename(from, to)
            } else {
                Err(error)
            }
        }
        result => result,
    }
}

impl Coordinator {
    /// Do a panel request and answer it with its result: the new entry's
    /// absolute path, or a message to show under the name field.
    pub(in crate::editor) fn folder_entry(&mut self, request: EntryRequest) {
        let folder = match &request.kind {
            EntryKind::Create { folder, .. } => Some(folder.as_path()),
            EntryKind::Rename { from, .. } => from.parent(),
        };
        if let Some(expected) = &request.location
            && folder
                .and_then(|folder| fs::canonicalize(folder).ok())
                .as_ref()
                != Some(expected)
        {
            self.event(Event::FolderEntry(request.id, Err(MOVED.into())));
            return;
        }
        let result = match request.kind {
            EntryKind::Create {
                folder,
                name,
                directory,
            } => self.create_entry(&folder, &name, directory),
            EntryKind::Rename { from, name } => self.rename_entry(&from, &name),
        };
        self.event(Event::FolderEntry(request.id, result));
    }

    fn create_entry(
        &mut self,
        folder: &Path,
        name: &OsStr,
        directory: bool,
    ) -> Result<PathBuf, String> {
        if !single_component(name) {
            return Err("Invalid name.".into());
        }
        let path = folder.join(name);
        // New File promises a tab: refuse before creating the file when the
        // session has none free, so the name is not taken for nothing.
        if !directory && self.tab_slots_used() >= crate::TAB_LIMIT {
            return Err(format!(
                "Close a tab first: {} tabs are open.",
                crate::TAB_LIMIT
            ));
        }
        // The new file's (device, inode), so a cleanup removes only it.
        let created = if directory {
            fs::create_dir(&path).map(|()| None)
        } else {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|file| file.metadata())
                .map(|meta| Some((meta.dev(), meta.ino())))
        };
        let created = created.map_err(|error| reason(&error, name))?;
        if !directory {
            // The file exists now; a failure to open it is reported like any
            // other open failure, in its tab.
            match self.add_named(&path, true) {
                Ok(()) => {
                    if self.tab.screen.loading
                        && let Some(tab) = self.tab.screen.tab
                    {
                        self.active_open_admission = Some((tab, self.active_sequence));
                    }
                }
                Err(error) => {
                    // No tab could be admitted (for example, out of memory
                    // for its history): take back the empty file this call
                    // just made, unless something has written to it or
                    // replaced it since.
                    if fs::symlink_metadata(&path).is_ok_and(|meta| {
                        meta.is_file()
                            && meta.len() == 0
                            && created == Some((meta.dev(), meta.ino()))
                    }) {
                        let _ = fs::remove_file(&path);
                    }
                    return Err(format!("Cannot open {}: {error}", shown(name)));
                }
            }
        }
        Ok(path)
    }

    /// The path tab `id` saves to, from its document or its catalog row.
    pub(super) fn tab_path(&self, id: TabId) -> Option<PathBuf> {
        if let Some(path) = self.state(id).and_then(|state| state.screen.path.clone()) {
            return Some(path);
        }
        let entry = self.tabs.iter().find(|tab| tab.id == id)?;
        match &entry.shared.as_ref()?.row.kind {
            TabKind::Named { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    fn rename_entry(&mut self, from: &Path, name: &OsStr) -> Result<PathBuf, String> {
        if !single_component(name) {
            return Err("Invalid name.".into());
        }
        let parent = from.parent().ok_or("The root cannot be renamed.")?;
        let old_name = from.file_name().ok_or("The root cannot be renamed.")?;
        let to = parent.join(name);
        if to == from {
            return Ok(to);
        }
        // This window's tabs, under whichever spelling of `from` each uses:
        // nothing affected may be saving or opening.
        let renamed = Renamed::new(from);
        let affected: Vec<(TabId, (PathBuf, PathBuf))> = self
            .tabs
            .iter()
            .filter_map(|tab| Some((tab.id, renamed.spelling(&self.tab_path(tab.id)?, &to)?)))
            .collect();
        for &(id, _) in &affected {
            let label = self
                .tabs
                .iter()
                .find(|tab| tab.id == id)
                .map_or_else(|| shown(old_name), |tab| tab.label.to_string());
            let state = self.state(id);
            if self.saving_for(id)
                || self.queued_for(id)
                || state.is_some_and(|state| {
                    state.uncertain.is_some() || state.pending_shared_save.is_some()
                })
            {
                return Err(format!("Wait for {label} to finish saving."));
            }
            if state.is_none_or(|state| state.screen.loading) {
                return Err(format!("Wait for {label} to finish opening."));
            }
        }
        // A Save As or save in this window writing into the entry, under
        // any spelling: a scratch saving into the folder has no path yet.
        if self
            .save_destinations()
            .iter()
            .any(|path| renamed.reaches(path))
        {
            return Err(format!("Wait for {} to finish saving.", shown(old_name)));
        }
        let busy = |error: io::Error| match error.kind() {
            io::ErrorKind::WouldBlock => format!("Wait for {} to finish saving.", shown(old_name)),
            io::ErrorKind::AlreadyExists => {
                format!("A tab for {} is already open.", shown(name))
            }
            _ => error.to_string(),
        };
        // Saves in every window publish under this lock. Holding it from the
        // check of other windows through the catalog update (or the undo of
        // the rename) means no save is part way through, and none that
        // starts meanwhile can publish under the old name or the new one
        // until the tabs agree with the disk.
        let lock = self
            .shared
            .as_ref()
            .map(|shared| crate::recovery::open_file_save_lock(&shared.root))
            .transpose()
            .map_err(|error| error.to_string())?;
        let guard = lock
            .as_ref()
            .map(|file| crate::recovery::lock_file(file, &Cancellation::default()))
            .transpose()
            .map_err(|error| error.to_string())?;
        // Other windows: no affected save in progress, no duplicate tabs.
        let mut spellings = if let Some(shared) = &self.shared {
            let (check, check_to) = (renamed.clone(), to.clone());
            shared
                .profile
                .call(move |registry| registry.check_retarget(&check, &check_to))
                .map_err(busy)?
        } else {
            vec![(renamed.from().to_path_buf(), to.clone())]
        };
        for (_, spelling) in &affected {
            if !spellings.contains(spelling) {
                spellings.push(spelling.clone());
            }
        }
        rename_entry(from, &to).map_err(|error| reason(&error, name))?;
        #[cfg(test)]
        if let Some(hook) = &mut self.after_disk_rename {
            hook();
        }
        if let Some(shared) = &mut self.shared {
            let change = Change::RetargetPaths { spellings };
            if let Err(error) = shared
                .profile
                .call(move |registry| transact(registry, change))
            {
                // Put the entry back so the tabs still match the disk.
                let restored = rename_no_replace(&to, from);
                return Err(match restored {
                    Ok(()) => busy(error),
                    Err(_) => format!(
                        "Renamed, but open tabs could not follow: {error}. Rename it back to keep editing."
                    ),
                });
            }
            shared.refresh_after_publication();
        }
        drop(guard);
        for (id, (from, to)) in affected {
            self.retarget_tab(id, &from, &to);
        }
        self.search.invalidate_documents();
        Ok(to)
    }

    /// Point tab `id` at its path under `to` after `from` was renamed: its
    /// catalog row copy, its document's save baseline, its label, and the
    /// file monitor's state. Unsaved edits, history and caret are untouched.
    pub(in crate::editor) fn retarget_tab(&mut self, id: TabId, from: &Path, to: &Path) {
        if let Some(entry) = self.tabs.iter_mut().find(|tab| tab.id == id)
            && let Some(attached) = entry.shared.as_mut()
            && let TabKind::Named { path, .. } = &mut attached.row.kind
            && let Some(rebased) = rebase(path, from, to)
        {
            *path = rebased;
        }
        let document = self.state(id).and_then(|state| state.screen.document);
        if let Some(document) = document {
            match self.call(Request::Retarget {
                document,
                from: from.to_path_buf(),
                to: to.to_path_buf(),
            }) {
                Ok(Response::Info(info)) => {
                    let config = self.syntax.config();
                    if let Some(state) = self.state_mut(id) {
                        state.apply_info(info);
                        state.resolve_syntax(&config);
                    }
                }
                Ok(_) | Err(_) => {
                    if let Some(state) = self.state_mut(id) {
                        state.screen.message =
                            "The file was renamed; Save may report a conflict".into();
                    }
                }
            }
        }
        let path = self.tab_path(id);
        if let Some(state) = self.state_mut(id) {
            if let Some(warning) = state.watch.warning.take()
                && state.screen.message == warning
            {
                state.screen.message.clear();
            }
            state.watch = Watch::default();
        }
        if let Some(path) = path {
            self.rename_tab_path(id, &path);
        }
    }
}

#[cfg(test)]
pub(in crate::editor::shared) mod tests {
    use super::*;
    use crate::{
        command::Command,
        editor::{
            Action,
            shared::tests::{settle, window},
            tests::{SaveGate, contents, coordinator_with_profile, saved},
        },
    };

    use std::os::unix::fs::symlink;

    fn options(root: &Path) -> Options {
        Options {
            root: root.join("state"),
            ..Default::default()
        }
    }

    /// C4: renaming a folder retargets tabs with unsaved edits in this window
    /// and in a peer window, and a tab in another session. Edits, undo
    /// history and the save baseline survive: Save writes the new path
    /// without a conflict.
    #[test]
    fn rename_retargets_tabs_in_every_window_and_session() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        let old = project.join("src/a.txt");
        fs::write(&old, "base").unwrap();
        let new = project.join("lib/a.txt");

        let mut local = window(&options);
        local.open_and_switch(&old).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("local ".into())).unwrap();
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(old.as_path()) && !peer.tab.screen.loading
        });
        peer.action(Action::Insert("peer ".into())).unwrap();
        let mut other = window(&options);
        other.create_session("Second".into()).unwrap();
        other.open_and_switch(&old).unwrap();
        settle(&mut other, |other| !other.tab.screen.loading);

        assert_eq!(
            local.rename_entry(&project.join("src"), OsStr::new("lib")),
            Ok(project.join("lib"))
        );
        assert!(!project.join("src").exists());
        assert_eq!(local.tab.screen.path.as_deref(), Some(new.as_path()));
        assert!(local.tab.screen.modified);
        let tab = local.tab.screen.tab.unwrap();
        let label = &local
            .tabs
            .iter()
            .find(|entry| entry.id == tab)
            .unwrap()
            .label;
        assert_eq!(&**label, "a.txt");

        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(new.as_path())
        });
        assert!(peer.tab.screen.modified, "the peer keeps its edits");
        assert_eq!(contents(&mut peer), "peer base");
        settle(&mut other, |other| {
            other.tab.screen.path.as_deref() == Some(new.as_path())
        });

        // Undo history survives the retarget.
        local.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut local), "base");
        local.action(Action::Command(Command::Redo)).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
        assert_eq!(fs::read_to_string(&new).unwrap(), "local base");
        assert!(!old.exists());

        // Renaming the file itself changes its ctime; the baseline follows.
        let renamed = project.join("lib/b.txt");
        assert_eq!(
            local.rename_entry(&new, OsStr::new("b.txt")),
            Ok(renamed.clone())
        );
        local.action(Action::Insert("again ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
        assert_eq!(fs::read_to_string(&renamed).unwrap(), "local again base");
    }

    /// A tab that reaches the renamed entry through another spelling (a
    /// symlinked folder, a `..` component) follows it like any other, in
    /// this window, a peer window and another session; Save then writes the
    /// new name without a conflict.
    #[test]
    fn rename_retargets_tabs_opened_through_another_path() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("src/a.txt"), "base").unwrap();
        let alias = root.path().join("alias");
        symlink(&project, &alias).unwrap();
        let through_link = alias.join("src/a.txt");
        let dotted = project.join("src/../src/a.txt");

        let mut local = window(&options);
        local.open_and_switch(&through_link).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("local ".into())).unwrap();
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(through_link.as_path())
                && !peer.tab.screen.loading
        });
        let mut other = window(&options);
        other.create_session("Second".into()).unwrap();
        other.open_and_switch(&dotted).unwrap();
        settle(&mut other, |other| !other.tab.screen.loading);
        other.action(Action::Insert("other ".into())).unwrap();

        // Renaming the file: the alias spelling keeps its folder part.
        let file = project.join("src/b.txt");
        assert_eq!(
            local.rename_entry(&project.join("src/a.txt"), OsStr::new("b.txt")),
            Ok(file.clone())
        );
        assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
        assert!(local.tab.screen.modified);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(file.as_path())
        });
        settle(&mut other, |other| {
            other.tab.screen.path.as_deref() == Some(file.as_path())
        });
        assert!(
            other.tab.screen.modified,
            "the other session keeps its edits"
        );

        // Renaming the folder moves them again.
        let moved = project.join("lib/b.txt");
        assert_eq!(
            local.rename_entry(&project.join("src"), OsStr::new("lib")),
            Ok(project.join("lib"))
        );
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        settle(&mut other, |other| {
            other.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "local base");
        assert!(!project.join("src").exists());
    }

    /// A folder session opened at or inside a renamed folder follows it: its
    /// root moves, so it can still be switched to, and its tabs move too.
    #[test]
    fn rename_moves_folder_sessions_opened_inside_it() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("src/deep")).unwrap();
        fs::write(project.join("src/deep/a.txt"), "a").unwrap();
        let mut local = window(&options);
        local
            .action(Action::OpenFolder(project.join("src/deep")))
            .unwrap();
        let inner = local.session_row().unwrap();
        local
            .open_and_switch(&project.join("src/deep/a.txt"))
            .unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::OpenFolder(project.clone())).unwrap();

        assert_eq!(
            local.rename_entry(&project.join("src"), OsStr::new("lib")),
            Ok(project.join("lib"))
        );
        local.action(Action::SelectSession(inner.id)).unwrap();
        let moved = local.session_row().unwrap();
        assert_eq!(moved.id, inner.id);
        assert_eq!(
            moved.folder.as_deref(),
            Some(project.join("lib/deep").as_path())
        );
        assert_eq!(moved.folder_error, None);
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(
            local.tab.screen.path.as_deref(),
            Some(project.join("lib/deep/a.txt").as_path())
        );
    }

    /// Two tabs in one session that reach the entry through different
    /// spellings would both become the new path: the rename is refused and
    /// nothing moves.
    #[test]
    fn rename_refuses_two_spellings_in_one_session() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("a.txt"), "a").unwrap();
        let link = root.path().join("link");
        symlink(&real, &link).unwrap();
        let mut local = window(&options);
        local.open_and_switch(&real.join("a.txt")).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.open_and_switch(&link.join("a.txt")).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let paths: Vec<_> = local
            .tabs
            .iter()
            .filter_map(|tab| local.tab_path(tab.id))
            .collect();
        assert!(paths.contains(&real.join("a.txt")), "{paths:?}");
        assert!(paths.contains(&link.join("a.txt")), "{paths:?}");
        assert_eq!(
            local.rename_entry(&real, OsStr::new("moved")),
            Err("A tab for moved is already open.".into())
        );
        assert!(real.exists());
        assert_eq!(
            local.tab.screen.path.as_deref(),
            Some(link.join("a.txt").as_path())
        );
    }

    /// Renaming a symlink moves only tabs opened through the link itself;
    /// a tab on what it points to stays. A tab reached through another
    /// spelling still blocks the rename while it saves.
    #[test]
    fn rename_of_a_link_leaves_its_target_and_aliases_wait_for_saves() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let target = root.path().join("a.txt");
        fs::write(&target, "a").unwrap();
        let link = root.path().join("link.txt");
        symlink(&target, &link).unwrap();
        let mut local = window(&options);
        local.open_and_switch(&target).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(
            local.rename_entry(&link, OsStr::new("other.txt")),
            Ok(root.path().join("other.txt"))
        );
        assert_eq!(local.tab.screen.path.as_deref(), Some(target.as_path()));

        let folder = root.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("c.txt");
        fs::write(&file, "c").unwrap();
        let alias = root.path().join("alias");
        symlink(&folder, &alias).unwrap();
        local.open_and_switch(&alias.join("c.txt")).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("y".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert!(local.saving.is_some() || !local.saves.is_empty());
        assert_eq!(
            local.rename_entry(&file, OsStr::new("d.txt")),
            Err("Wait for c.txt to finish saving.".into())
        );
        assert!(file.exists());
        saved(&mut local);
    }

    /// A rename never replaces an existing entry, and a refused rename
    /// leaves the disk and the tabs unchanged.
    #[test]
    fn rename_onto_an_existing_name_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&a).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(
            local.rename_entry(&a, OsStr::new("b.txt")),
            Err("b.txt already exists.".into())
        );
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        assert_eq!(local.tab.screen.path.as_deref(), Some(a.as_path()));
    }

    /// New File creates an empty file and opens it; an existing name is
    /// refused without touching it.
    #[test]
    fn create_makes_files_and_folders_once() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        let file = root.path().join("new.txt");
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("new.txt"), false),
            Ok(file.clone())
        );
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
        assert_eq!(fs::read(&file).unwrap(), b"");
        fs::write(&file, "kept").unwrap();
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("new.txt"), false),
            Err("new.txt already exists.".into())
        );
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("new.txt"), true),
            Err("new.txt already exists.".into())
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "kept");
        let folder = root.path().join("docs");
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("docs"), true),
            Ok(folder.clone())
        );
        assert!(folder.is_dir());
    }

    /// F15: with no free tab, New File refuses before creating anything, so
    /// the name stays free for a retry once a tab is closed.
    #[test]
    fn create_refuses_a_file_without_a_free_tab() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        while local.tab_slots_used() < crate::TAB_LIMIT {
            local.add_new().unwrap();
        }
        let file = root.path().join("extra.txt");
        let tabs = local.tabs.len();
        let refused = local.create_entry(root.path(), OsStr::new("extra.txt"), false);
        assert_eq!(
            refused,
            Err(format!(
                "Close a tab first: {} tabs are open.",
                crate::TAB_LIMIT
            ))
        );
        assert!(!file.exists(), "nothing was created");
        assert_eq!(local.tabs.len(), tabs);
        // A folder needs no tab.
        assert!(
            local
                .create_entry(root.path(), OsStr::new("dir"), true)
                .is_ok()
        );
        let last = local.tabs.last().unwrap().id;
        local.action(Action::RemoveTab(last)).unwrap();
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("extra.txt"), false),
            Ok(file.clone())
        );
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
    }

    /// A tab with a save in progress blocks the rename.
    #[test]
    fn rename_waits_for_a_queued_save() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let a = root.path().join("a.txt");
        fs::write(&a, "a").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&a).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert!(local.saving.is_some() || !local.saves.is_empty());
        assert_eq!(
            local.rename_entry(&a, OsStr::new("b.txt")),
            Err("Wait for a.txt to finish saving.".into())
        );
        assert!(a.exists());
        saved(&mut local);
    }

    /// A window whose saves pause at `gate`, attached to the shared state
    /// at `options` and publishing under its file-save lock.
    pub(in crate::editor::shared) fn gated_window(
        options: &Options,
        gate: &std::sync::Arc<SaveGate>,
    ) -> Coordinator {
        let mut local = coordinator_with_profile(
            crate::editor::OpenOptions {
                faults: Some(gate.clone()),
                ..Default::default()
            },
            Some(&options.root),
        );
        local.shared = Some(super::super::Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local
    }

    /// A folder `docs` holding `a.txt`, open in a peer window whose saves
    /// pause at `gate` and in a plain local window.
    pub(in crate::editor::shared) fn docs_open_in_two_windows(
        root: &Path,
        gate: &std::sync::Arc<SaveGate>,
    ) -> (Coordinator, Coordinator, PathBuf) {
        let options = options(root);
        let docs = root.join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let mut peer = gated_window(&options, gate);
        peer.open_and_switch(&file).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        let mut local = window(&options);
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
        (peer, local, docs)
    }

    /// A4c: renaming the folder above a file whose save is still writing,
    /// or whose save is queued behind another file's, is refused and
    /// nothing moves. Once the saves land the rename goes ahead, the tab
    /// follows, and the next Save writes the new path without recreating
    /// the old folder.
    #[test]
    fn folder_rename_waits_for_a_save_in_flight_or_queued() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let other = root.path().join("other.txt");
        fs::write(&other, "other").unwrap();
        let gate = SaveGate::pause_publication();
        let mut local = gated_window(&options, &gate);
        local.open_and_switch(&other).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let id = local.tab.screen.tab.unwrap();
        let refused = Err("Wait for a.txt to finish saving.".to_owned());

        // Writing.
        local.action(Action::Insert("one ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        assert!(local.saving_for(id));
        assert_eq!(local.rename_entry(&docs, OsStr::new("notes")), refused);
        gate.release();
        saved(&mut local);

        // Queued behind a save of a file outside the folder. The gate pauses
        // one publication, so a fresh window takes over the same tabs.
        let gate = SaveGate::pause_publication();
        drop(local);
        let mut local = gated_window(&options, &gate);
        let tab_for = |local: &Coordinator, path: &Path| {
            local
                .tabs
                .iter()
                .map(|tab| tab.id)
                .find(|&tab| local.tab_path(tab).as_deref() == Some(path))
        };
        settle(&mut local, |local| {
            tab_for(local, &file).is_some() && tab_for(local, &other).is_some()
        });
        let (id, other_id) = (
            tab_for(&local, &file).unwrap(),
            tab_for(&local, &other).unwrap(),
        );
        local.action(Action::Switch(other_id)).unwrap();
        settle(&mut local, |local| {
            local.tab.screen.tab == Some(other_id) && !local.tab.screen.loading
        });
        local.action(Action::Insert("more ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        local.action(Action::Switch(id)).unwrap();
        settle(&mut local, |local| {
            local.tab.screen.tab == Some(id) && !local.tab.screen.loading
        });
        local.action(Action::Insert("two ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert!(local.queued_for(id) && !local.saving_for(id));
        assert_eq!(local.rename_entry(&docs, OsStr::new("notes")), refused);
        assert!(file.exists() && !root.path().join("notes").exists());

        gate.release();
        saved(&mut local);
        settle(&mut local, |local| !local.queued_for(id));
        saved(&mut local);
        // The fresh window's caret starts at the top: "two " lands first.
        assert_eq!(fs::read_to_string(&file).unwrap(), "two one base");

        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        let moved = notes.join("a.txt");
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        local.action(Action::Insert("three ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "two three one base");
        assert!(!docs.exists(), "the save recreated the old folder");
    }

    /// A4c across windows: a peer's Save As reserved inside the folder
    /// refuses the rename, and nothing moves.
    #[test]
    fn folder_rename_waits_for_a_peer_save_as_into_it() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_publication();
        let (mut peer, mut local, docs) = docs_open_in_two_windows(root.path(), &gate);
        peer.action(Action::New).unwrap();
        peer.action(Action::Insert("draft".into())).unwrap();
        let draft = docs.join("draft.txt");
        peer.action(Action::Save(Some(draft.clone()))).unwrap();
        gate.wait_until_blocked();
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for docs to finish saving.".into())
        );
        assert!(docs.exists() && !root.path().join("notes").exists());
        gate.release();
        saved(&mut peer);
        assert_eq!(fs::read_to_string(&draft).unwrap(), "draft");
    }

    /// F04: a tab opened through a file link elsewhere that leads into a
    /// renamed folder would be left on a dangling link: it follows the file
    /// to its new real path, in this window and a peer, keeping unsaved
    /// edits and history, and Save writes the new path.
    #[test]
    fn rename_moves_tabs_opened_through_a_file_link_into_it() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("foo")).unwrap();
        fs::write(project.join("foo/real.txt"), "base").unwrap();
        symlink("foo/real.txt", project.join("alias.txt")).unwrap();
        let alias = project.join("alias.txt");
        let mut local = window(&options);
        local.open_and_switch(&alias).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edit ".into())).unwrap();
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(alias.as_path()) && !peer.tab.screen.loading
        });
        assert_eq!(
            local.rename_entry(&project.join("foo"), OsStr::new("bar")),
            Ok(project.join("bar"))
        );
        let moved = project.join("bar/real.txt");
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        assert!(local.tab.screen.modified);
        assert_eq!(contents(&mut local), "edit base");
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        local.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut local), "base");
        local.action(Action::Command(Command::Redo)).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "edit base");
        assert!(!local.tab.screen.modified);
    }

    /// F01: a request bound to where its folder resolved is refused if a
    /// link in the path changed after the user reviewed it; nothing on
    /// either side of the link changes.
    #[test]
    fn entry_requests_are_bound_to_the_reviewed_location() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        let inside = project.join("inside");
        let outside = root.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("notes.txt"), "inside").unwrap();
        fs::write(outside.join("notes.txt"), "outside").unwrap();
        symlink("inside", project.join("alias")).unwrap();
        let reviewed = fs::canonicalize(&inside).unwrap();
        fs::remove_file(project.join("alias")).unwrap();
        symlink("../outside", project.join("alias")).unwrap();
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        let mut local = window(&options);
        local.events = sender;
        for kind in [
            EntryKind::Rename {
                from: project.join("alias/notes.txt"),
                name: "renamed.txt".into(),
            },
            EntryKind::Create {
                folder: project.join("alias"),
                name: "extra.txt".into(),
                directory: false,
            },
        ] {
            local.folder_entry(EntryRequest {
                id: 7,
                kind,
                location: Some(reviewed.clone()),
            });
            let answer = events
                .try_iter()
                .find_map(|event| match event {
                    Event::FolderEntry(7, result) => Some(result),
                    _ => None,
                })
                .unwrap();
            assert_eq!(answer, Err(MOVED.into()));
        }
        let names = |dir: &Path| {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&inside), ["notes.txt"]);
        assert_eq!(names(&outside), ["notes.txt"]);
    }

    /// F25 / T05: a pending Save As into the folder blocks its rename when
    /// it comes from a scratch in this window, which no tab path shows, and
    /// when a peer's destination reaches the folder through a link that no
    /// tab or session record uses. After the save, the rename goes ahead
    /// and the saved tab follows.
    #[test]
    fn folder_rename_waits_for_save_as_destinations_under_any_spelling() {
        // This window: a scratch saving into docs.
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let gate = SaveGate::pause_publication();
        let mut local = gated_window(&options, &gate);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("draft".into())).unwrap();
        let draft = docs.join("draft.txt");
        local.action(Action::Save(Some(draft.clone()))).unwrap();
        gate.wait_until_blocked();
        let refused = local.rename_entry(&docs, OsStr::new("notes"));
        assert_eq!(refused, Err("Wait for docs to finish saving.".into()));
        assert!(docs.exists() && !root.path().join("notes").exists());
        gate.release();
        saved(&mut local);
        assert_eq!(fs::read_to_string(&draft).unwrap(), "draft");
        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        assert_eq!(local.tab.screen.path, Some(notes.join("draft.txt")));
        local.action(Action::Insert(" more".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert_eq!(
            fs::read_to_string(notes.join("draft.txt")).unwrap(),
            "draft more"
        );

        // A peer: a scratch saving to alias/draft.txt, alias -> docs.
        let root = tempfile::tempdir().unwrap();
        let options = self::options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        symlink("docs", root.path().join("alias")).unwrap();
        let gate = SaveGate::pause_publication();
        let mut peer = gated_window(&options, &gate);
        let mut local = window(&options);
        peer.action(Action::New).unwrap();
        peer.action(Action::Insert("draft".into())).unwrap();
        let draft = root.path().join("alias/draft.txt");
        peer.action(Action::Save(Some(draft.clone()))).unwrap();
        gate.wait_until_blocked();
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for docs to finish saving.".into())
        );
        assert!(docs.exists() && !root.path().join("notes").exists());
        assert!(root.path().join("alias").exists());
        gate.release();
        saved(&mut peer);
        assert_eq!(fs::read_to_string(docs.join("draft.txt")).unwrap(), "draft");
    }

    /// A4c across windows: a rename waits for a peer save that has
    /// published and still holds the file-save lock, then finds the save
    /// still advertised until the peer sees it complete, and is refused.
    /// After that the rename goes ahead and the peer's tab follows.
    #[test]
    fn folder_rename_waits_for_a_peer_save_until_it_completes() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_directory_sync();
        let (mut peer, local, docs) = docs_open_in_two_windows(root.path(), &gate);
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        assert_eq!(fs::read_to_string(docs.join("a.txt")).unwrap(), "peer base");
        let (sender, receiver) = std::sync::mpsc::channel();
        let rename = {
            let (docs, mut local) = (docs.clone(), local);
            std::thread::spawn(move || {
                let result = local.rename_entry(&docs, OsStr::new("notes"));
                sender.send(()).unwrap();
                (local, result)
            })
        };
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the rename went ahead while a save held the lock"
        );
        gate.release();
        let (mut local, result) = rename.join().unwrap();
        assert_eq!(result, Err("Wait for docs to finish saving.".into()));
        saved(&mut peer);
        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        let moved = notes.join("a.txt");
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "peer base");
    }

    /// The rename itself runs under the profile's file-save lock, so it
    /// waits for any save publishing in another process, whatever that
    /// process advertised.
    #[test]
    fn folder_rename_waits_for_the_file_save_lock() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let mut local = window(&options);
        let lock = crate::recovery::open_file_save_lock(&options.root).unwrap();
        let guard = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();

        let (sender, receiver) = std::sync::mpsc::channel();
        let rename = {
            let docs = docs.clone();
            std::thread::spawn(move || {
                let result = local.rename_entry(&docs, OsStr::new("notes"));
                sender.send(()).unwrap();
                result
            })
        };
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the rename went ahead while a save held the lock"
        );
        assert!(docs.exists());
        drop(guard);
        assert_eq!(rename.join().unwrap(), Ok(root.path().join("notes")));
        assert!(!docs.exists());
    }

    /// O03 / T02: a Save that must wait for the profile's file-save lock
    /// (held by a peer's save or rename) does not stall the window: typing
    /// and switching tabs are acknowledged meanwhile. The save writes the
    /// text as it was at Ctrl+S once the lock is free; newer text stays
    /// unsaved.
    #[test]
    fn a_save_waiting_for_the_lock_keeps_the_window_responsive() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let file = root.path().join("a.txt");
        let other = root.path().join("b.txt");
        fs::write(&file, "original").unwrap();
        fs::write(&other, "other").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&other).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let second = local.tab.screen.tab.unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let first = local.tab.screen.tab.unwrap();
        local.action(Action::Insert("pre-".into())).unwrap();
        let lock = crate::recovery::open_file_save_lock(&options.root).unwrap();
        let guard = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();

        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            local.action(Action::Save(None)).unwrap();
            local.action(Action::Insert("post-".into())).unwrap();
            local.switch_tab(second).unwrap();
            local.switch_tab(first).unwrap();
            sender.send(contents(&mut local)).unwrap();
            local
        });
        let shown = receiver.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(
            shown.as_deref(),
            Ok("pre-post-original"),
            "edits waited for the lock"
        );
        let mut local = worker.join().unwrap();
        for _ in 0..20 {
            local.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        drop(guard);
        settle(&mut local, |local| {
            local.saves.is_empty() && local.saving.is_none()
        });
        saved(&mut local);
        assert_eq!(fs::read_to_string(&file).unwrap(), "pre-original");
        assert_eq!(contents(&mut local), "pre-post-original");
        assert!(local.tab.screen.modified, "the newer edit is unsaved");

        // Saving again while a save waits (as Quit's Save does) saves the
        // latest text, not the revision the first Save captured.
        let guard = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
        local.action(Action::Insert("again-".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        local.action(Action::Insert("more-".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert_eq!(local.saves.len(), 1, "one waiting save");
        drop(guard);
        settle(&mut local, |local| {
            local.saves.is_empty() && local.saving.is_none()
        });
        saved(&mut local);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "pre-post-again-more-original"
        );
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
    }

    /// A4c across windows (F11): a peer's in-place save of a file in the
    /// folder, paused before it takes the file-save lock, refuses the
    /// rename and nothing moves. After the save lands the rename goes
    /// ahead, the peer's tab follows, and its next Save writes the new path.
    #[test]
    fn folder_rename_waits_for_a_peer_save_in_place() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_publication();
        let (mut peer, mut local, docs) = docs_open_in_two_windows(root.path(), &gate);
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for docs to finish saving.".into())
        );
        assert!(docs.exists() && !notes.exists());

        gate.release();
        saved(&mut peer);
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(docs.join("a.txt")).unwrap(), "peer base");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        let moved = notes.join("a.txt");
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        peer.action(Action::Insert("again ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        saved(&mut peer);
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "peer again base");
        assert!(!docs.exists());
    }

    /// A save started while a rename is between the disk rename and the
    /// catalog update waits for the rename's file-save lock instead of
    /// failing on the half-moved folder. The rename then completes and the
    /// save is refused as renamed, with no Save As advice; after the
    /// peer's tab follows, Save writes the new path.
    ///
    /// T01: the save's first lock attempt is observed directly (the save
    /// is left waiting, not blocked), while the catalog still names `docs`;
    /// no timing is assumed.
    #[test]
    fn a_save_started_mid_rename_waits_and_is_refused_as_renamed() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_directory_sync();
        let (mut peer, mut local, docs) = docs_open_in_two_windows(root.path(), &gate);
        gate.release();
        let (moved_tx, moved_rx) = std::sync::mpsc::channel::<()>();
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let proceed_rx = std::sync::Mutex::new(proceed_rx);
        local.after_disk_rename = Some(Box::new(move || {
            moved_tx.send(()).unwrap();
            proceed_rx.lock().unwrap().recv().unwrap();
        }));
        let rename = {
            let docs = docs.clone();
            std::thread::spawn(move || local.rename_entry(&docs, OsStr::new("notes")))
        };
        moved_rx.recv().unwrap();
        assert!(!docs.exists(), "the entry has moved on disk");
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        // The save tried the lock, found the rename holding it, and waits:
        // nothing completed or failed on the missing folder.
        assert!(peer.saving.is_none() && peer.saves.len() == 1);
        assert_eq!(
            peer.tab.screen.message,
            "Waiting for another save to finish"
        );
        for _ in 0..10 {
            peer.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            peer.saving.is_none() && peer.saves.len() == 1,
            "still waiting"
        );
        assert_eq!(
            peer.tab.screen.path.as_deref(),
            Some(docs.join("a.txt").as_path()),
            "the catalog still names docs"
        );
        proceed_tx.send(()).unwrap();
        let notes = root.path().join("notes");
        assert_eq!(rename.join().unwrap(), Ok(notes.clone()));
        settle(&mut peer, |peer| {
            peer.saves.is_empty() && peer.saving.is_none()
        });
        saved(&mut peer);
        assert_eq!(
            peer.tab.screen.message,
            "Save failed: The file was renamed in another window; save again."
        );
        assert!(peer.tab.screen.modified, "the edits stay in the tab");
        assert!(!docs.exists(), "the save recreated the old folder");
        let moved = notes.join("a.txt");
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        peer.action(Action::Save(None)).unwrap();
        saved(&mut peer);
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "peer base");
    }

    /// T04: an in-place save that fails or is cancelled before publication
    /// stops advertising its path, so a peer's rename or delete of the
    /// folder, deferred while it ran, goes ahead afterwards. When releasing
    /// the advertisement itself fails, the status says so and the next Save
    /// clears it.
    #[test]
    fn a_failed_or_cancelled_save_releases_its_folder() {
        for cancel in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = options(root.path());
            let docs = root.path().join("docs");
            fs::create_dir(&docs).unwrap();
            let file = docs.join("a.txt");
            fs::write(&file, "base").unwrap();
            let gate = SaveGate::fail_publication();
            let mut local = gated_window(&options, &gate);
            local.open_and_switch(&file).unwrap();
            settle(&mut local, |local| !local.tab.screen.loading);
            local.action(Action::Insert("edit ".into())).unwrap();
            let mut peer = window(&options);
            settle(&mut peer, |peer| {
                peer.tab.screen.path.as_deref() == Some(file.as_path()) && !peer.tab.screen.loading
            });
            local.action(Action::Save(None)).unwrap();
            gate.wait_until_blocked();
            assert_eq!(
                peer.rename_entry(&docs, OsStr::new("notes")),
                Err("Wait for docs to finish saving.".into())
            );
            let (sender, events) = std::sync::mpsc::sync_channel(16);
            peer.events = sender;
            peer.folder_delete(super::super::DeleteRequest {
                id: 3,
                path: docs.clone(),
                root: root.path().to_path_buf(),
                identity: super::super::identify(&docs).unwrap(),
                confirmed: None,
            });
            assert!(
                events.try_iter().any(|event| matches!(
                    event,
                    Event::FolderDelete(3, super::super::DeleteReply::Refused(ref reason))
                        if reason == "Wait for a.txt to finish saving."
                )),
                "the delete waits"
            );
            if cancel {
                local.saving.as_ref().unwrap().job.cancellation().cancel();
            }
            gate.release();
            saved(&mut local);
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                "base",
                "cancel {cancel}"
            );
            assert!(local.tab.screen.modified);
            assert!(
                !local.tab.screen.message.contains("release pending"),
                "{}",
                local.tab.screen.message
            );
            assert_eq!(
                peer.rename_entry(&docs, OsStr::new("notes")),
                Ok(root.path().join("notes")),
                "cancel {cancel}"
            );
            let moved = root.path().join("notes/a.txt");
            settle(&mut local, |local| {
                local.tab.screen.path.as_deref() == Some(moved.as_path())
            });
            // The tab follows with its edit (this window's gate fails every
            // later save, so it is not saved again here).
            assert!(local.tab.screen.modified);
            assert_eq!(contents(&mut local), "edit base");
        }

        // Releasing the advertisement fails once: the status says so, and
        // the retried Save clears it so the rename can go ahead.
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let gate = SaveGate::pause_publication();
        let mut local = gated_window(&options, &gate);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edit ".into())).unwrap();
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(file.as_path()) && !peer.tab.screen.loading
        });
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        let instances: Vec<PathBuf> = fs::read_dir(options.root.join("instances"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        let mode = |mode| {
            use std::os::unix::fs::PermissionsExt;
            for directory in &instances {
                fs::set_permissions(directory, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        mode(0o500);
        gate.release();
        saved(&mut local);
        mode(0o700);
        assert!(
            local
                .tab
                .screen
                .message
                .contains("Save reservation release pending"),
            "{}",
            local.tab.screen.message
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "edit base");
        assert_eq!(
            peer.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for docs to finish saving.".into()),
            "the advertisement is still there"
        );
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(
            !local.tab.screen.message.contains("pending"),
            "{}",
            local.tab.screen.message
        );
        assert_eq!(
            peer.rename_entry(&docs, OsStr::new("notes")),
            Ok(root.path().join("notes"))
        );
    }

    /// Fails the next catalog publication once armed.
    #[derive(Debug, Default)]
    struct FailCatalogOnce(std::sync::atomic::AtomicBool);

    impl crate::document::FaultInjector for FailCatalogOnce {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            if point == crate::document::IoPoint::Publish
                && self.0.swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                return Err(io::Error::other("injected catalog failure"));
            }
            Ok(())
        }
    }

    /// T03: when the catalog update after the disk rename fails, the rename
    /// is undone on disk before a peer's waiting save can take the
    /// file-save lock. Tabs and the catalog keep `docs`, the peer's save
    /// writes its captured text there with newer edits kept, and a later
    /// rename succeeds.
    #[test]
    fn a_failed_catalog_update_rolls_the_rename_back_before_a_waiting_save() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let mut peer = window(&options);
        peer.open_and_switch(&file).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        let fault = std::sync::Arc::new(FailCatalogOnce::default());
        let mut local = window(&Options {
            faults: Some(fault.clone()),
            ..options.clone()
        });
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
        let (moved_tx, moved_rx) = std::sync::mpsc::channel::<()>();
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let proceed_rx = std::sync::Mutex::new(proceed_rx);
        let arm = fault.clone();
        local.after_disk_rename = Some(Box::new(move || {
            arm.0.store(true, std::sync::atomic::Ordering::Release);
            moved_tx.send(()).unwrap();
            proceed_rx.lock().unwrap().recv().unwrap();
        }));
        let rename = {
            let docs = docs.clone();
            std::thread::spawn(move || {
                let result = local.rename_entry(&docs, OsStr::new("notes"));
                (local, result)
            })
        };
        moved_rx.recv().unwrap();
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        assert!(
            peer.saving.is_none() && peer.saves.len() == 1,
            "the save waits"
        );
        peer.action(Action::Insert("newer ".into())).unwrap();
        proceed_tx.send(()).unwrap();
        let (mut local, result) = rename.join().unwrap();
        let error = result.unwrap_err();
        assert!(error.contains("injected catalog failure"), "{error}");
        assert!(docs.exists() && !root.path().join("notes").exists());
        assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
        settle(&mut peer, |peer| {
            peer.saves.is_empty() && peer.saving.is_none()
        });
        saved(&mut peer);
        assert_eq!(fs::read_to_string(&file).unwrap(), "peer base");
        assert_eq!(peer.tab.screen.path.as_deref(), Some(file.as_path()));
        assert!(peer.tab.screen.modified, "the newer edit is kept");
        assert_eq!(contents(&mut peer), "peer newer base");
        // A later rename goes ahead.
        local.after_disk_rename = None;
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(root.path().join("notes"))
        );
        let moved = root.path().join("notes/a.txt");
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
    }

    /// Undoing back to the saved text while a peer's save is still writing
    /// releases the tab's dirty claim but not the save's: the rename still
    /// waits.
    #[test]
    fn a_clean_tab_keeps_its_save_advertised_until_the_save_ends() {
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_publication();
        let (mut peer, mut local, docs) = docs_open_in_two_windows(root.path(), &gate);
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        peer.action(Action::Command(Command::Undo)).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.modified);
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for docs to finish saving.".into())
        );
        gate.release();
        saved(&mut peer);
    }

    #[test]
    fn no_replace_rename_refuses_an_existing_name() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let error = rename_no_replace(&a, &b).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        let c = root.path().join("c.txt");
        rename_no_replace(&a, &c).unwrap();
        assert_eq!(fs::read_to_string(&c).unwrap(), "a");
        assert!(!a.exists());
    }

    #[test]
    fn case_only_rename_works_on_either_kind_of_volume() {
        let root = tempfile::tempdir().unwrap();
        let lower = root.path().join("readme");
        let upper = root.path().join("README");
        fs::write(&lower, "x").unwrap();
        rename_entry(&lower, &upper).unwrap();
        let names: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsString::from("README")]);
    }

    /// When New File creates the file but cannot give it a tab (here the
    /// path is reserved by a waiting Save As), it takes back the empty file
    /// it made and reports why.
    #[test]
    fn new_file_without_a_tab_takes_back_its_empty_file() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let file = root.path().join("a.txt");
        fs::write(&file, "a").unwrap();
        let target = root.path().join("new.txt");
        let mut local = window(&options);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        let lock = crate::recovery::open_file_save_lock(&options.root).unwrap();
        let guard = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
        local.queue_save(tab, Some(target.clone())).unwrap();
        assert!(local.reserved(&target), "the Save As waits for the lock");
        let result = local.create_entry(root.path(), OsStr::new("new.txt"), false);
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.starts_with("Cannot open new.txt")),
            "{result:?}"
        );
        assert!(!target.exists(), "the empty file was taken back");
        drop(guard);
    }

    /// A file link named like its target (`mirror/a.txt -> ../foo/a.txt`)
    /// does not make its folder a spelling of `foo`: renaming `foo` moves
    /// only the link's tab, to `bar/a.txt`; a dirty `mirror/other.txt`
    /// keeps its row, and survives a relaunch there.
    #[test]
    fn a_same_named_link_does_not_retarget_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("foo")).unwrap();
        fs::create_dir_all(project.join("mirror")).unwrap();
        fs::write(project.join("foo/a.txt"), "a").unwrap();
        fs::write(project.join("mirror/other.txt"), "other").unwrap();
        symlink("../foo/a.txt", project.join("mirror/a.txt")).unwrap();
        let other = project.join("mirror/other.txt");
        let mut local = window(&options);
        local
            .open_and_switch(&project.join("mirror/a.txt"))
            .unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.open_and_switch(&other).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edit ".into())).unwrap();
        assert_eq!(
            local.rename_entry(&project.join("foo"), OsStr::new("bar")),
            Ok(project.join("bar"))
        );
        let fresh = window(&options);
        let rows: Vec<PathBuf> = fresh
            .tabs
            .iter()
            .filter_map(|tab| match &tab.shared.as_ref()?.row.kind {
                TabKind::Named { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        assert!(
            rows.contains(&other),
            "the unrenamed file's row moved: {rows:?}"
        );
        assert!(
            rows.contains(&project.join("bar/a.txt")),
            "the link's tab follows its target: {rows:?}"
        );
    }

    /// A folder session at `mirror` stays there when `foo` is renamed, even
    /// though a tab in it opens `mirror/a.txt -> ../foo/a.txt`.
    #[test]
    fn a_same_named_link_does_not_move_its_folder_session() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("foo")).unwrap();
        fs::create_dir_all(project.join("mirror")).unwrap();
        fs::write(project.join("foo/a.txt"), "a").unwrap();
        symlink("../foo/a.txt", project.join("mirror/a.txt")).unwrap();
        let mut local = window(&options);
        local
            .action(Action::OpenFolder(project.join("mirror")))
            .unwrap();
        let mirror = local.session_row().unwrap();
        local
            .open_and_switch(&project.join("mirror/a.txt"))
            .unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::OpenFolder(project.clone())).unwrap();
        assert_eq!(
            local.rename_entry(&project.join("foo"), OsStr::new("bar")),
            Ok(project.join("bar"))
        );
        local.action(Action::SelectSession(mirror.id)).unwrap();
        let after = local.session_row().unwrap();
        assert_eq!(
            after.folder.as_deref(),
            Some(project.join("mirror").as_path())
        );
    }
}
