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
//!
//! The opened folder itself is never renamed, however an entry's path
//! reaches it ([`holds_root`]): a link to a folder above the root makes the
//! panel list the root, and the folders holding it, as entries.
//!
//! What is asked for on a server goes on in
//! [`servers::entries`](super::super::servers::entries), which never waits for the
//! server and shares the rules and the last steps with this module.

use super::*;
use crate::recovery::{
    catalog::registry::{Renamed, Spellings, rebase},
    profile::{settle_first, transact_request},
};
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
    /// The server that the folder is on. `None` is this computer.
    pub(crate) server: Option<Server>,
    /// Where the folder that receives the new entry, or holds the renamed
    /// one, resolved (links followed) when the user reviewed the action.
    /// If a link in its path has changed since, the request is refused
    /// rather than acting somewhere the user was not shown.
    pub(crate) location: Option<PathBuf>,
}

/// The answer to a request for a server. It can take so long that nobody waits
/// for it any more.
#[derive(Clone, Debug)]
pub(crate) struct ServerAnswer {
    /// The request's number.
    pub(crate) id: u64,
    /// The new entry's absolute path, or why nothing changed.
    pub(crate) result: Result<PathBuf, String>,
    /// What became of it, for the status row.
    pub(crate) told: String,
    /// The user was told that the connection ended before the answer.
    pub(crate) was_lost: bool,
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
pub(in crate::editor) fn shown(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

/// Why the opened folder keeps its name.
pub(in crate::editor) const ROOT_STAYS: &str = "The folder root cannot be renamed.";

/// Why an entry is not renamed by a path that goes through itself.
pub(in crate::editor) fn leads_back(name: &OsStr) -> String {
    format!(
        "{} cannot be renamed through a link that leads back to it.",
        shown(name)
    )
}

pub(in crate::editor) fn wait_for_save(name: &str) -> String {
    format!("Wait for {name} to finish saving.")
}

/// Why the tabs could not follow a rename of `from` to `to`, which was not
/// done or was undone.
pub(in crate::editor) fn not_followed(error: &io::Error, from: &OsStr, to: &OsStr) -> String {
    match error.kind() {
        io::ErrorKind::WouldBlock => wait_for_save(&shown(from)),
        io::ErrorKind::AlreadyExists => format!("A tab for {} is already open.", shown(to)),
        _ => error.to_string(),
    }
}

/// The rename was done, and neither could the tabs follow it nor could it be
/// undone.
pub(in crate::editor) fn left_behind(error: &io::Error) -> String {
    format!("Renamed, but open tabs could not follow: {error}. Rename it back to keep editing.")
}

/// A short reason for a failed create or rename of `name` in `folder`;
/// `from` is the entry a rename moves.
fn reason(error: &io::Error, folder: &Path, name: &OsStr, from: Option<&Path>) -> String {
    if error.raw_os_error() == Some(libc::ENAMETOOLONG) {
        return too_long_in(folder, name, from).message().into();
    }
    match error.kind() {
        io::ErrorKind::AlreadyExists => format!("{} already exists.", shown(name)),
        io::ErrorKind::PermissionDenied => "Permission denied.".into(),
        io::ErrorKind::ReadOnlyFilesystem => "The file system is read-only.".into(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "The disk is full.".into(),
        io::ErrorKind::NotFound => "The folder no longer exists.".into(),
        _ => error.to_string(),
    }
}

/// Which limit a name refused with `ENAMETOOLONG` ran into. The error is
/// the same for both, so the folder's limits tell them apart for the
/// message; the file system has already decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TooLong {
    /// The name alone is longer than the folder's `NAME_MAX`.
    Name,
    /// The whole path is longer than the folder's `PATH_MAX` allows.
    Path,
    /// Both, or neither by the limits the folder reports (a limit it does
    /// not report, or one counted in other units than bytes).
    Either,
}

impl TooLong {
    /// The line shown under the name field; the first two fit a top-level
    /// row of the panel at its default width on an 80-column terminal.
    fn message(self) -> &'static str {
        match self {
            Self::Name => "Name too long.",
            Self::Path => "Path too long.",
            Self::Either => "Name or path too long.",
        }
    }
}

/// A limit as `pathconf` reports it: `Ok(None)` for none.
type Limit = nix::Result<Option<libc::c_long>>;

/// Which limit a refused name of `name` bytes, making a path of `path`
/// bytes, exceeds, from the folder's `NAME_MAX` and `PATH_MAX`.
///
/// `PATH_MAX` counts the terminating NUL, so a path reaches it at
/// `path_max` bytes; `NAME_MAX` does not. A limit the folder does not
/// report is never the one exceeded. A folder whose own path is too long
/// to look up (`ENAMETOOLONG` from either lookup) is what ran into the
/// path limit; glibc answers `PATH_MAX` without looking at the path, so
/// there it is the `NAME_MAX` lookup that fails.
///
/// macOS counts a path after following the links in it, so a path through
/// a link can be refused below `PATH_MAX`; that is `Either`.
fn too_long(name: usize, path: usize, name_max: Limit, path_max: Limit) -> TooLong {
    use nix::errno::Errno;
    if matches!(name_max, Err(Errno::ENAMETOOLONG)) || matches!(path_max, Err(Errno::ENAMETOOLONG))
    {
        return TooLong::Path;
    }
    let known = |limit: Limit| {
        limit
            .ok()
            .flatten()
            .and_then(|limit| usize::try_from(limit).ok())
    };
    let name_over = known(name_max).is_some_and(|max| name > max);
    let path_over = known(path_max).is_some_and(|max| path >= max);
    match (name_over, path_over) {
        (true, false) => TooLong::Name,
        (false, true) => TooLong::Path,
        _ => TooLong::Either,
    }
}

/// Which limit of `folder` the name `name` ran into, for a create or a
/// rename the file system refused with `ENAMETOOLONG`.
///
/// A rename passes both paths, so the longer of the new path and `from`
/// (the entry being renamed) is the one measured: an entry whose own path
/// is too long cannot be renamed by it, even to a short name.
fn too_long_in(folder: &Path, name: &OsStr, from: Option<&Path>) -> TooLong {
    use nix::unistd::{PathconfVar, pathconf};
    let path = folder.join(name).as_os_str().len();
    too_long(
        name.len(),
        from.map_or(path, |from| path.max(from.as_os_str().len())),
        pathconf(folder, PathconfVar::NAME_MAX),
        pathconf(folder, PathconfVar::PATH_MAX),
    )
}

/// A name the panel may send: one non-empty component.
pub(in crate::editor) fn single_component(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && name != "."
        && name != ".."
        && !bytes.contains(&b'/')
        && !bytes.contains(&0)
}

/// Whether `path` is a symbolic link itself (its target is not looked at).
/// A path that cannot be examined counts as a link: nothing is assumed
/// about where it leads.
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).map_or(true, |meta| meta.file_type().is_symlink())
}

/// Whether the entry at `path` is the opened folder `root` or a folder that
/// holds it, under any spelling.
///
/// The panel lists what a link to a folder above the root leads to, so the
/// root can appear as an entry of its own tree: with `root/to_parent -> ..`
/// the row `to_parent/root` is the root, and with `root/up -> ../..` the row
/// `up/NAME` can be the folder the root lives in. Rename and Delete are
/// unavailable for the root, however it is reached. A symbolic link is never
/// such an entry: renaming or deleting the link leaves what it points to.
pub(crate) fn holds_root(path: &Path, root: &Path) -> bool {
    if path == root {
        return true;
    }
    if is_link(path) {
        return false;
    }
    match (fs::canonicalize(path), fs::canonicalize(root)) {
        (Ok(entry), Ok(root)) => root.starts_with(entry),
        _ => false,
    }
}

/// Whether the path `from` leads through the entry it names: a folder
/// above it in the path resolves to the entry or to somewhere inside it
/// (`sub/out/root/sub` when `sub/out -> ../..`).
///
/// Renaming such an entry by this path cannot be followed: the new path is
/// built from the same folders, so it would lead through the old name,
/// which no longer exists. A symbolic link is renamed as itself and never
/// counts.
fn reached_through_itself(from: &Path) -> bool {
    if is_link(from) {
        return false;
    }
    let Ok(entry) = fs::canonicalize(from) else {
        return false;
    };
    from.ancestors()
        .skip(1)
        .any(|above| fs::canonicalize(above).is_ok_and(|above| above.starts_with(&entry)))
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
    rename_by_link(from, to)
}

/// The no-replace rename for a file system without one: link the new name,
/// which fails if it exists, then unlink the old one. A folder cannot be
/// linked, and a plain rename could replace an existing folder, so it is
/// refused.
fn rename_by_link(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(from)?.is_dir() {
        return Err(io::Error::other(
            "This file system cannot rename a folder without risking an overwrite.",
        ));
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// Whether the folder holding `path` lists an entry spelled exactly like
/// `path`'s name. An unreadable folder counts as listing it.
fn listed_exactly(path: &Path) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return true;
    };
    fs::read_dir(parent).map_or(true, |mut entries| {
        entries.any(|entry| entry.map_or(true, |entry| entry.file_name() == name))
    })
}

/// Rename allowing a change of letter case only: on a case-insensitive file
/// system `to` already names `from`, so the no-replace rename reports that
/// it exists. When both names are the same directory entry, the plain
/// rename only changes the stored case and cannot replace anything else.
///
/// The same file under both names is not enough to tell: on a
/// case-sensitive volume two hard links (`readme` and `README`) are one
/// file with two entries, and renaming one onto the other does nothing
/// while reporting success. So a file with several links is renamed only
/// when its folder does not list the new spelling as an entry of its own.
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
            let same_object = same_name && old.dev() == new.dev() && old.ino() == new.ino();
            // A folder has one name; so has a file with a single link.
            let other_entry = !old.is_dir() && old.nlink() > 1 && listed_exactly(to);
            if same_object && !other_entry {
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
        if request.server.is_some() {
            return self.entry_on_server(request);
        }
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
        let created = created.map_err(|error| reason(&error, folder, name, None))?;
        if !directory {
            // The file exists now; a failure to open it is reported like any
            // other open failure, in its tab.
            match self.open_and_show(&path) {
                Ok(()) => {}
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
    pub(in crate::editor) fn tab_path(&self, id: TabId) -> Option<PathBuf> {
        if let Some(path) = self.state(id).and_then(|state| state.screen.path.clone()) {
            return Some(path);
        }
        let entry = self.tabs.with_id(id)?;
        match &entry.shared.as_ref()?.row.kind {
            TabKind::Named { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    /// [`Self::tab_path`] of a tab whose file is on this computer.
    pub(super) fn local_path(&self, tab: &super::super::session::Tab) -> Option<PathBuf> {
        self.path_on(tab, None)
    }

    /// [`Self::tab_path`] of a tab whose file is on `server`, or on this
    /// computer.
    pub(in crate::editor) fn path_on(
        &self,
        tab: &super::super::session::Tab,
        server: Option<&Server>,
    ) -> Option<PathBuf> {
        let is_there = match (tab.server.as_deref(), server) {
            (Some(own), Some(server)) => own.has_same_login(server),
            (own, server) => own.is_none() && server.is_none(),
        };
        self.tab_path(tab.id).filter(|_| is_there)
    }

    pub(in crate::editor) fn rename_entry(
        &mut self,
        from: &Path,
        name: &OsStr,
    ) -> Result<PathBuf, String> {
        if !single_component(name) {
            return Err("Invalid name.".into());
        }
        let parent = from.parent().ok_or("The root cannot be renamed.")?;
        let old_name = from.file_name().ok_or("The root cannot be renamed.")?;
        let to = parent.join(name);
        // The opened folder, or a folder holding it, listed below a link
        // that leads above the root.
        if self
            .session_row()
            .and_then(|row| row.folder)
            .is_some_and(|root| holds_root(from, &root))
        {
            return Err(ROOT_STAYS.into());
        }
        if to == from {
            return Ok(to);
        }
        if reached_through_itself(from) {
            return Err(leads_back(old_name));
        }
        // This window's tabs, under whichever spelling of `from` each uses:
        // nothing affected may be saving or opening.
        let renamed = Renamed::new(from);
        let affected: Vec<(TabId, (PathBuf, PathBuf))> = self
            .tabs
            .iter()
            .filter_map(|tab| Some((tab.id, renamed.spelling(&self.local_path(tab)?, &to)?)))
            .collect();
        self.check_tabs_rest(affected.iter().map(|&(id, _)| id), old_name)?;
        // A Save As or save in this window writing into the entry, under
        // any spelling: a scratch saving into the folder has no path yet.
        if self
            .save_destinations(None)
            .iter()
            .any(|path| renamed.reaches(path))
        {
            return Err(wait_for_save(&shown(old_name)));
        }
        let busy = |error| not_followed(&error, old_name, name);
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
                .call(move |registry| {
                    // The paths have to be those that an earlier rename left.
                    settle_first(registry)?;
                    registry.check_retarget(&check, &check_to)
                })
                .map_err(busy)?
        } else {
            vec![(renamed.from().to_path_buf(), to.clone())]
        };
        for (_, spelling) in &affected {
            if !spellings.contains(spelling) {
                spellings.push(spelling.clone());
            }
        }
        rename_entry(from, &to).map_err(|error| reason(&error, parent, name, Some(from)))?;
        #[cfg(test)]
        if let Some(hook) = &mut self.after_disk_rename {
            hook();
        }
        let unconfirmed = match self.publish_rename(spellings, None) {
            Ok(unconfirmed) => unconfirmed,
            Err(error) => {
                // Put the entry back so the tabs still match the disk.
                return Err(match rename_no_replace(&to, from) {
                    Ok(()) => busy(error),
                    Err(_) => left_behind(&error),
                });
            }
        };
        drop(guard);
        self.follow_rename(affected, unconfirmed);
        Ok(to)
    }

    /// Nothing may be saving or opening in the tabs `affected` by a rename of
    /// the entry `name`.
    pub(in crate::editor) fn check_tabs_rest(
        &self,
        affected: impl IntoIterator<Item = TabId>,
        name: &OsStr,
    ) -> Result<(), String> {
        for id in affected {
            let label = self
                .tabs
                .with_id(id)
                .map_or_else(|| shown(name), |tab| tab.label.to_string());
            let state = self.state(id);
            if self.saving_for(id)
                || self.queued_for(id)
                || state.is_some_and(|state| {
                    state.uncertain.is_some() || state.pending_shared_save.is_some()
                })
            {
                return Err(wait_for_save(&label));
            }
            if state.is_none_or(|state| state.screen.loading) {
                return Err(format!("Wait for {label} to finish opening."));
            }
        }
        Ok(())
    }

    /// Have the catalog name the new paths after a rename on `server`, or on
    /// this computer. Returns the error when the catalog names them and could
    /// not confirm it. After any other error the rename has to be undone.
    pub(in crate::editor) fn publish_rename(
        &mut self,
        spellings: Spellings,
        server: Option<Server>,
    ) -> io::Result<Option<io::Error>> {
        let Some(shared) = &mut self.shared else {
            return Ok(None);
        };
        let stands = spellings.clone();
        let change = Change::RetargetPaths {
            spellings,
            server: server.clone(),
        };
        // The error of a failed update, and whether the update was
        // published all the same: the catalog was replaced and only
        // its confirmation (a directory sync) failed.
        let outcome = shared.profile.call(move |registry| {
            let request = Id::fresh()?;
            let made = transact_request(registry, request, change).map(drop);
            Ok(made.map_err(|error| {
                let open = registry.pending() == Some(request);
                if open {
                    registry.stand_by_rename(stands, server);
                }
                (error, open)
            }))
        });
        let unconfirmed = match outcome.unwrap_or_else(|error| Err((error, false))) {
            Ok(()) => None,
            // Every window reads the new paths from the catalog now.
            // Undoing the rename on disk would leave them all pointing
            // at names that do not exist, so the rename stands. The next
            // observation confirms the publication, or makes it again if
            // the disk did not keep it.
            Err((error, true)) => Some(error),
            Err((error, false)) => return Err(error),
        };
        shared.refresh_after_publication();
        Ok(unconfirmed)
    }

    /// Point the tabs of this window at the new paths, which the catalog has.
    pub(in crate::editor) fn follow_rename(
        &mut self,
        affected: Vec<(TabId, (PathBuf, PathBuf))>,
        unconfirmed: Option<io::Error>,
    ) {
        for (id, (from, to)) in affected {
            self.retarget_tab(id, &from, &to);
        }
        self.search.invalidate_documents();
        if let Some(error) = unconfirmed {
            self.event(Event::Notice(format!(
                "Renamed. The session update is not yet confirmed: {error}"
            )));
        }
    }

    /// Point tab `id` at its path under `to` after `from` was renamed: its
    /// catalog row copy, its document's save baseline (or, for a tab that
    /// failed to open and has no document, the path it retries), its label,
    /// and the file monitor's state. Unsaved edits, history and caret are
    /// untouched.
    pub(in crate::editor) fn retarget_tab(&mut self, id: TabId, from: &Path, to: &Path) {
        if let Some(entry) = self.tabs.with_id_mut(id)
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
        } else if let Some(state) = self.state_mut(id)
            && let Some(path) = &mut state.screen.path
            && let Some(rebased) = rebase(path, from, to)
        {
            // A tab that failed to open has no document to report its
            // path: move the path it shows, and that Retry opens, here.
            *path = rebased;
        }
        let path = self.tab_path(id);
        if let Some(state) = self.state_mut(id) {
            if let Some(warning) = state.watch.warning.take()
                && state.screen.message == warning
            {
                state.screen.message = READY.into();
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

    use crate::test_support::{FailsAt, ForgetfulDisk};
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
        let label = &local.tabs.with_id(tab).unwrap().label;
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

    /// The warning about a file on disk goes with the file's old name. An empty
    /// row in its place would be news, and end a notice of the window.
    #[test]
    fn a_rename_ends_the_disk_warning_quietly() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let file = root.path().join("a.txt");
        fs::write(&file, "a").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let warning = "Changed on disk; local edits preserved";
        local.tab.watch.warning = Some(warning.into());
        local.tab.screen.message = warning.into();
        local.rename_entry(&file, OsStr::new("b.txt")).unwrap();
        assert!(local.tab.watch.warning.is_none());
        assert!(local.tab.screen.is_ready());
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
        assert_eq!(local.tab.screen.message, "Saving");
        assert_eq!(local.tab.screen.routine, "Saving");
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

    /// New File works however many tabs the session has.
    #[test]
    fn create_opens_a_file_beside_many_tabs() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        for _ in 0..160 {
            local.add_new().unwrap();
        }
        let tabs = local.tabs.len();
        let file = root.path().join("extra.txt");
        assert_eq!(
            local.create_entry(root.path(), OsStr::new("extra.txt"), false),
            Ok(file.clone())
        );
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
        assert_eq!(local.tabs.len(), tabs + 1);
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
        window_with_faults(options, gate.clone())
    }

    /// A window whose document service consults `faults`, attached to the
    /// shared state at `options` and publishing under its file-save lock.
    fn window_with_faults(
        options: &Options,
        faults: std::sync::Arc<dyn crate::document::FaultInjector>,
    ) -> Coordinator {
        let mut local = coordinator_with_profile(
            crate::editor::OpenOptions {
                faults: Some(faults),
                ..Default::default()
            },
            Some(&options.root),
        );
        local.shared = Some(super::super::Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local
    }

    /// Holds the next read of a document open, once armed, until released:
    /// the open has its file descriptor and has not finished loading.
    #[derive(Debug)]
    struct OpenGate {
        armed: std::sync::atomic::AtomicBool,
        entered: std::sync::mpsc::SyncSender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl OpenGate {
        /// The gate, the signal that an open is held, and its release.
        #[allow(clippy::type_complexity)] // A one-off test fixture.
        fn armed() -> (
            std::sync::Arc<Self>,
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::SyncSender<()>,
        ) {
            let (entered, held) = std::sync::mpsc::sync_channel(1);
            let (resume, release) = std::sync::mpsc::sync_channel(1);
            let gate = std::sync::Arc::new(Self {
                armed: std::sync::atomic::AtomicBool::new(true),
                entered,
                release: std::sync::Mutex::new(release),
            });
            (gate, held, resume)
        }
    }

    impl crate::document::FaultInjector for OpenGate {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            if point == crate::document::IoPoint::Read
                && std::thread::current().name() == Some("ede-open")
                && self.armed.swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.entered.send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(crate::test_support::timeout())
                    .map_err(io::Error::other)?;
            }
            Ok(())
        }
    }

    /// Poll `local` until the gated open is held at its first read.
    fn wait_until_held(local: &mut Coordinator, held: &std::sync::mpsc::Receiver<()>) {
        let deadline = crate::test_support::deadline();
        while held.try_recv().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the open never reached its first read"
            );
            local.poll_background();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// The catalog row path this window holds for tab `id`.
    fn row_path(local: &Coordinator, id: TabId) -> Option<PathBuf> {
        let entry = local.tabs.with_id(id)?;
        match &entry.shared.as_ref()?.row.kind {
            TabKind::Named { path, .. } => Some(path.clone()),
            _ => None,
        }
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
                server: None,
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
        let shown = receiver.recv_timeout(crate::test_support::timeout());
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
    /// save is refused as renamed, with no Save As advice; the refusal
    /// moves the peer's tab, so saving again writes the new path.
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
        // The refusal moved the tab to its row's path: saving again works
        // whether or not the peer has observed the catalog since.
        let moved = notes.join("a.txt");
        assert_eq!(peer.tab.screen.path.as_deref(), Some(moved.as_path()));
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
                entry: super::super::Confirmed::Here(super::super::identify(&docs).unwrap()),
                confirmed: None,
                cancel: crate::document::Cancellation::default(),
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
        // No window can replace its claims file while a folder has its
        // name. Unlike a read-only mode, this stops every user, root too.
        let block = |blocked: bool| {
            for directory in &instances {
                let (state, kept) = (directory.join("state"), directory.join("state.kept"));
                if blocked {
                    let _ = fs::rename(&state, &kept);
                    fs::create_dir(&state).unwrap();
                } else {
                    fs::remove_dir(&state).unwrap();
                    let _ = fs::rename(&kept, &state);
                }
            }
        };
        block(true);
        gate.release();
        saved(&mut local);
        block(false);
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
        // Only a window that publishes under the file-save lock waits for it.
        let mut local = window_with_faults(&options, std::sync::Arc::new(FailsAt::default()));
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        let lock = crate::recovery::open_file_save_lock(&options.root).unwrap();
        let guard = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
        local.queue_save(tab, Some(target.clone())).unwrap();
        assert!(
            local.reserved(None, &target),
            "the Save As waits for the lock"
        );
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

    /// C-1: the row `to_parent/root` below a link `root/to_parent -> ..` is
    /// the opened folder under another spelling, and `up/outer` below
    /// `root/up -> ../..` is a folder that holds it. Neither is renamed:
    /// nothing moves on disk, in the tabs or in the session. The links
    /// themselves are ordinary entries and can still be renamed.
    #[test]
    fn the_root_cannot_be_renamed_through_a_link() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(fixture.path()).unwrap();
        let options = options(&base);
        let root = base.join("outer/root");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");
        fs::write(&file, "base").unwrap();
        symlink("..", root.join("to_parent")).unwrap();
        symlink("../..", root.join("up")).unwrap();
        let mut local = window(&options);
        local.action(Action::OpenFolder(root.clone())).unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edit ".into())).unwrap();

        for alias in [root.join("to_parent/root"), root.join("up/outer")] {
            assert_eq!(
                local.rename_entry(&alias, OsStr::new("new")),
                Err("The folder root cannot be renamed.".into()),
                "{}",
                alias.display()
            );
            assert!(file.exists(), "the folder moved");
            assert!(!base.join("outer/new").exists() && !base.join("new").exists());
            assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
            assert_eq!(
                local.session_row().unwrap().folder.as_deref(),
                Some(root.as_path())
            );
        }
        // The root itself, asked for directly, is refused the same way.
        assert_eq!(
            local.rename_entry(&root, OsStr::new("new")),
            Err("The folder root cannot be renamed.".into())
        );
        assert!(file.exists());

        // The link is renamed as itself; what it points to stays.
        assert_eq!(
            local.rename_entry(&root.join("to_parent"), OsStr::new("parent")),
            Ok(root.join("parent"))
        );
        assert!(
            fs::symlink_metadata(root.join("parent"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(file.exists());
        assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert_eq!(fs::read_to_string(&file).unwrap(), "edit base");
    }

    /// C-1: a folder inside the opened folder reached through a path that
    /// leads back through it (`sub/out/root/sub` when `sub/out -> ../..`)
    /// is not renamed there: the new path, built from the same folders,
    /// would point nowhere and every tab below it would follow. Its own row
    /// renames it as usual.
    #[test]
    fn an_entry_is_not_renamed_through_a_path_that_leads_back_to_it() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(fixture.path()).unwrap();
        let options = options(&base);
        let root = base.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        let file = root.join("sub/a.txt");
        fs::write(&file, "base").unwrap();
        symlink("../..", root.join("sub/out")).unwrap();
        let mut local = window(&options);
        local.action(Action::OpenFolder(root.clone())).unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);

        assert_eq!(
            local.rename_entry(&root.join("sub/out/root/sub"), OsStr::new("new")),
            Err("sub cannot be renamed through a link that leads back to it.".into())
        );
        assert!(file.exists() && !root.join("new").exists());
        assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
        // Its own row renames it, and the tab follows.
        assert_eq!(
            local.rename_entry(&root.join("sub"), OsStr::new("new")),
            Ok(root.join("new"))
        );
        assert_eq!(
            local.tab.screen.path.as_deref(),
            Some(root.join("new/a.txt").as_path())
        );
        // A file reached through the same folders does not hold them: it
        // is renamed, and the tab takes the path the rename was asked by.
        let renamed = root.join("new/out/root/new/b.txt");
        assert_eq!(
            local.rename_entry(&root.join("new/out/root/new/a.txt"), OsStr::new("b.txt")),
            Ok(renamed.clone())
        );
        assert_eq!(local.tab.screen.path.as_deref(), Some(renamed.as_path()));
        assert_eq!(
            fs::canonicalize(&renamed).unwrap(),
            root.join("new/b.txt"),
            "the tab's path leads to the renamed file"
        );
    }

    /// C-2: a tab that failed to open (`!`, no document) follows a rename
    /// made in its own window: its path and label move with its catalog
    /// row, and Retry opens the new path.
    #[test]
    fn rename_moves_a_tab_that_failed_to_open() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir_all(project.join("docs")).unwrap();
        let blob = project.join("docs/blob.bin");
        fs::write(&blob, b"\0\x01binary\0").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&blob).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        assert!(local.tab.screen.document.is_none(), "the open failed");

        assert_eq!(
            local.rename_entry(&project.join("docs"), OsStr::new("docz")),
            Ok(project.join("docz"))
        );
        let moved = project.join("docz/blob.bin");
        assert_eq!(row_path(&local, tab).as_deref(), Some(moved.as_path()));
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        assert_eq!(local.tab_path(tab).as_deref(), Some(moved.as_path()));

        // The file becomes loadable: Retry reads it at its new path.
        fs::write(&moved, "text now").unwrap();
        local.action(Action::RetryRefresh(tab)).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert!(
            local.tab.screen.document.is_some(),
            "{}",
            local.tab.screen.message
        );
        assert_eq!(contents(&mut local), "text now");
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        assert!(!project.join("docs").exists());
    }

    /// Two windows on `project/src/a.txt`; the peer edits it and then
    /// switches to a new session, parking the dirty tab. Returns the
    /// renaming window, the peer, the parked tab and `project`.
    fn parked_dirty_tab(root: &Path) -> (Coordinator, Coordinator, TabId, PathBuf) {
        let options = options(root);
        let project = root.join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        let old = project.join("src/a.txt");
        fs::write(&old, "base").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&old).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(old.as_path()) && !peer.tab.screen.loading
        });
        let first = peer.session_scope();
        peer.action(Action::Insert("peer ".into())).unwrap();
        let tab = peer.tab.screen.tab.unwrap();
        peer.create_session("Second".into()).unwrap();
        assert_ne!(peer.session_scope(), first, "the tab's session is parked");
        (local, peer, tab, project)
    }

    /// C-3: a dirty tab in a session its window has parked follows a rename
    /// made in another window when the window next observes the catalog.
    /// Save (as Quit's Save does without attaching the session) then writes
    /// the new path and does not recreate the old folder.
    #[test]
    fn a_parked_dirty_tab_follows_a_peer_rename() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, mut peer, tab, project) = parked_dirty_tab(root.path());
        let new = project.join("lib/a.txt");
        assert_eq!(
            local.rename_entry(&project.join("src"), OsStr::new("lib")),
            Ok(project.join("lib"))
        );
        settle(&mut peer, |peer| {
            peer.tab_path(tab).as_deref() == Some(new.as_path())
        });
        assert_eq!(row_path(&peer, tab).as_deref(), Some(new.as_path()));
        peer.queue_save(tab, None).unwrap();
        saved(&mut peer);
        let state = peer.state(tab).unwrap();
        assert!(!state.screen.modified, "{}", state.screen.message);
        assert_eq!(fs::read_to_string(&new).unwrap(), "peer base");
        assert!(!project.join("src").exists(), "the save recreated src");
    }

    /// C-3: a Save that reaches the catalog before its window has observed
    /// a peer's rename is refused and writes nothing under the old name,
    /// but it leaves the tab on the row's new path, so saving again (as the
    /// message says) writes the renamed file.
    #[test]
    fn a_save_refused_as_renamed_retargets_its_tab_for_the_next_save() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, mut peer, tab, project) = parked_dirty_tab(root.path());
        let new = project.join("lib/a.txt");
        assert_eq!(
            local.rename_entry(&project.join("src"), OsStr::new("lib")),
            Ok(project.join("lib"))
        );
        // No poll in the peer: it still names src/a.txt.
        assert_eq!(
            peer.tab_path(tab).as_deref(),
            Some(project.join("src/a.txt").as_path())
        );
        peer.queue_save(tab, None).unwrap();
        saved(&mut peer);
        let state = peer.state(tab).unwrap();
        assert!(
            state
                .screen
                .message
                .ends_with("Save failed: The file was renamed in another window; save again."),
            "{}",
            state.screen.message
        );
        assert!(state.screen.modified, "the edits stay in the tab");
        assert!(!project.join("src").exists(), "the save recreated src");
        assert_eq!(fs::read_to_string(&new).unwrap(), "base");
        assert_eq!(peer.tab_path(tab).as_deref(), Some(new.as_path()));
        assert_eq!(row_path(&peer, tab).as_deref(), Some(new.as_path()));

        peer.queue_save(tab, None).unwrap();
        saved(&mut peer);
        let state = peer.state(tab).unwrap();
        assert!(!state.screen.modified, "{}", state.screen.message);
        assert_eq!(fs::read_to_string(&new).unwrap(), "peer base");
        assert!(!project.join("src").exists(), "the save recreated src");
    }

    /// C-5: two different files whose names differ only in letter case (a
    /// case-sensitive volume) are never merged: the rename is refused and
    /// both keep their contents.
    #[test]
    fn case_differing_names_of_two_files_are_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let lower = root.path().join("readme");
        let upper = root.path().join("README");
        fs::write(&lower, "lower").unwrap();
        fs::write(&upper, "upper").unwrap();
        if fs::read_to_string(&lower).unwrap() != "lower" {
            // A case-insensitive volume: one file, nothing to check.
            return;
        }
        let error = rename_entry(&lower, &upper).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&lower).unwrap(), "lower");
        assert_eq!(fs::read_to_string(&upper).unwrap(), "upper");
    }

    /// C-9: two hard links to one file whose names differ only in letter
    /// case (a case-sensitive volume) are two entries: renaming one onto
    /// the other would do nothing, so it is refused instead of reported as
    /// done.
    #[test]
    fn case_rename_between_two_hard_links_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let lower = root.path().join("readme");
        let upper = root.path().join("README");
        fs::write(&lower, "x").unwrap();
        if fs::hard_link(&lower, &upper).is_err() {
            // A case-insensitive volume: `README` already names `readme`.
            return;
        }
        let error = rename_entry(&lower, &upper).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(lower.exists() && upper.exists());
    }

    /// C-9: a file with another hard link elsewhere still changes case on
    /// either kind of volume; the other link is untouched.
    #[test]
    fn case_only_rename_of_a_hard_linked_file_works() {
        let root = tempfile::tempdir().unwrap();
        let lower = root.path().join("readme");
        let upper = root.path().join("README");
        let other = root.path().join("other");
        fs::write(&lower, "x").unwrap();
        fs::hard_link(&lower, &other).unwrap();
        rename_entry(&lower, &upper).unwrap();
        let mut names: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, [OsString::from("README"), OsString::from("other")]);
        assert_eq!(fs::read_to_string(&other).unwrap(), "x");
    }

    /// C-6: a session that already has a tab at the new name (here a tab
    /// with unsaved edits whose file is gone) refuses the rename before
    /// anything moves, so one session never holds two tabs for one path.
    #[test]
    fn rename_onto_a_path_with_a_tab_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&b).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("kept ".into())).unwrap();
        local.open_and_switch(&a).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        fs::remove_file(&b).unwrap();
        assert_eq!(
            local.rename_entry(&a, OsStr::new("b.txt")),
            Err("A tab for b.txt is already open.".into())
        );
        assert!(a.exists() && !b.exists());
        assert_eq!(local.tab.screen.path.as_deref(), Some(a.as_path()));
    }

    /// C-12: a tab opened through a link that has the new name is a tab at
    /// the new name: the refusal says so.
    #[test]
    fn rename_onto_a_link_with_a_tab_says_the_tab_is_open() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        fs::write(&a, "a").unwrap();
        symlink("a.txt", &b).unwrap();
        let mut local = window(&options);
        local.open_and_switch(&b).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(
            local.rename_entry(&a, OsStr::new("b.txt")),
            Err("A tab for b.txt is already open.".into())
        );
        assert!(a.exists());
        assert!(fs::symlink_metadata(&b).unwrap().file_type().is_symlink());
        assert_eq!(local.tab.screen.path.as_deref(), Some(b.as_path()));
    }

    /// C-7: a tab that is still opening blocks a rename above it, and
    /// nothing moves: it has no document to carry the new path yet. Once
    /// it has loaded, the rename goes ahead and the tab follows.
    #[test]
    fn rename_waits_for_a_tab_that_is_still_opening() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let (gate, held, resume) = OpenGate::armed();
        let mut local = window_with_faults(&options, gate);
        local.add_named(&file, true).unwrap();
        wait_until_held(&mut local, &held);
        let tab = local.tab.screen.tab.unwrap();
        assert!(local.tab.screen.loading);
        assert_eq!(local.tab_path(tab).as_deref(), Some(file.as_path()));

        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Err("Wait for a.txt to finish opening.".into())
        );
        assert!(docs.exists() && !notes.exists());
        assert_eq!(local.tab_path(tab).as_deref(), Some(file.as_path()));
        assert_eq!(row_path(&local, tab).as_deref(), Some(file.as_path()));

        resume.send(()).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(contents(&mut local), "base");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        assert_eq!(
            local.tab.screen.path.as_deref(),
            Some(notes.join("a.txt").as_path())
        );
    }

    /// C-10: a rename that lands while a peer's open of the old path is
    /// still reading fails that open (the path no longer leads to the
    /// file), and the peer loads the tab again at its new path; Save then
    /// writes the renamed file.
    #[test]
    fn a_peer_tab_opening_during_a_rename_loads_the_new_path() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let (gate, held, resume) = OpenGate::armed();
        let mut peer = window_with_faults(&options, gate);
        wait_until_held(&mut peer, &held);
        let tab = peer.tab.screen.tab.unwrap();

        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        let moved = notes.join("a.txt");
        // The peer observes the rename while its open is still held.
        settle(&mut peer, |peer| {
            row_path(peer, tab).as_deref() == Some(moved.as_path())
        });
        resume.send(()).unwrap();
        settle(&mut peer, |peer| {
            peer.tab.screen.document.is_some() && !peer.tab.screen.loading
        });
        assert_eq!(peer.tab.screen.path.as_deref(), Some(moved.as_path()));
        assert_eq!(contents(&mut peer), "base");
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        saved(&mut peer);
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "peer base");
        assert!(!docs.exists(), "the save recreated docs");
    }

    /// C-10: an open of the old path that finished just before a rename,
    /// and is received only after its window observed the rename, does not
    /// leave the tab on the old path: the tab ends on its row's path and
    /// Save writes the renamed file.
    #[test]
    fn an_open_finished_before_a_rename_does_not_restore_the_old_path() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let mut peer = crate::editor::tests::coordinator(crate::editor::OpenOptions::default());
        peer.load_wait = Duration::ZERO;
        peer.shared = Some(super::super::Shared::new(options.clone()).unwrap());
        peer.attach_startup(false, None).unwrap();
        let tab = peer.tab.screen.tab.unwrap();
        // The peer's open of docs/a.txt runs to its end, unreceived.
        peer.poll_opens().unwrap();
        assert!(peer.opening.is_some(), "the open started");
        let deadline = crate::test_support::deadline();
        let completion = loop {
            if let Some(completion) = peer.service.try_recv().unwrap() {
                peer.route_completion(completion);
            }
            if let Some(finished) = peer.completed_open.take() {
                break finished;
            }
            assert!(std::time::Instant::now() < deadline, "the open never ended");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let notes = root.path().join("notes");
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        let moved = notes.join("a.txt");
        // The peer observes the rename, then receives the finished open.
        let deadline = crate::test_support::deadline();
        while row_path(&peer, tab).as_deref() != Some(moved.as_path()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the rename never arrived"
            );
            peer.poll_shared().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        peer.route_completion(completion);
        peer.settle_completions().unwrap();
        assert!(peer.tab.screen.document.is_some(), "the open installed");
        assert_eq!(peer.tab.screen.path.as_deref(), Some(moved.as_path()));
        // A load the row still owes reads the new path too.
        peer.poll_opens().unwrap();
        settle(&mut peer, |peer| {
            !peer.tab.screen.loading && peer.opening.is_none()
        });
        assert_eq!(peer.tab.screen.path.as_deref(), Some(moved.as_path()));
        assert!(
            !peer.tab.screen.message.contains("Could not open"),
            "{}",
            peer.tab.screen.message
        );
        assert_eq!(contents(&mut peer), "base");
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        saved(&mut peer);
        assert!(!peer.tab.screen.modified, "{}", peer.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "peer base");
        assert!(!docs.exists(), "the save recreated docs");
    }

    /// Fails the directory syncs that follow the next catalog publication,
    /// once armed: the catalog is renamed into place but neither the
    /// publication nor its recheck can confirm it.
    #[derive(Debug, Default)]
    struct FailSyncsAfterPublish {
        armed: std::sync::atomic::AtomicBool,
        failing: std::sync::atomic::AtomicUsize,
    }

    impl crate::document::FaultInjector for FailSyncsAfterPublish {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            use std::sync::atomic::Ordering;
            match point {
                crate::document::IoPoint::Publish if self.armed.swap(false, Ordering::AcqRel) => {
                    self.failing.store(2, Ordering::Release);
                }
                crate::document::IoPoint::JournalSync
                    if self.failing.load(Ordering::Acquire) > 0 =>
                {
                    return Err(io::Error::other("injected journal sync failure"));
                }
                crate::document::IoPoint::DirectorySync
                    if self
                        .failing
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                            left.checked_sub(1)
                        })
                        .is_ok() =>
                {
                    return Err(io::Error::other("injected directory sync failure"));
                }
                _ => {}
            }
            Ok(())
        }
    }

    /// C-11: when the catalog update after the disk rename was published
    /// but could not be confirmed (its directory sync failed, twice), the
    /// catalog already names the new path: the rename is kept, not rolled
    /// back, so the disk, the catalog and the tabs of every window agree.
    #[test]
    fn an_unconfirmed_catalog_update_keeps_the_rename() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let file = docs.join("a.txt");
        fs::write(&file, "base").unwrap();
        let mut peer = window(&options);
        peer.open_and_switch(&file).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        let fault = std::sync::Arc::new(FailSyncsAfterPublish::default());
        let mut local = window(&Options {
            faults: Some(fault.clone()),
            ..options.clone()
        });
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(file.as_path()) && !local.tab.screen.loading
        });
        local.action(Action::Insert("local ".into())).unwrap();
        let arm = fault.clone();
        local.after_disk_rename = Some(Box::new(move || {
            arm.armed.store(true, std::sync::atomic::Ordering::Release);
        }));

        let notes = root.path().join("notes");
        let moved = notes.join("a.txt");
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        local.events = events;
        assert_eq!(
            local.rename_entry(&docs, OsStr::new("notes")),
            Ok(notes.clone())
        );
        assert_eq!(
            fault.failing.load(std::sync::atomic::Ordering::Acquire),
            0,
            "both directory syncs failed"
        );
        assert!(notes.exists() && !docs.exists(), "the rename was undone");
        assert_eq!(local.tab.screen.path.as_deref(), Some(moved.as_path()));
        let told: Vec<_> = inbox.try_iter().collect();
        assert!(
            matches!(&told[..], [Event::Notice(text)] if text.contains("not yet confirmed")),
            "{told:?}"
        );
        // The catalog names the new path: a peer and a new window follow.
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(moved.as_path())
        });
        let fresh = window(&options);
        assert!(
            fresh
                .tabs
                .iter()
                .any(|tab| row_path(&fresh, tab.id).as_deref() == Some(moved.as_path())),
            "the catalog kept the old path"
        );
        // The window keeps working: Save writes the new path, and a later
        // rename confirms the earlier publication first.
        local.after_disk_rename = None;
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
        assert_eq!(fs::read_to_string(&moved).unwrap(), "local base");
        assert_eq!(
            local.rename_entry(&notes, OsStr::new("final")),
            Ok(root.path().join("final"))
        );
    }

    /// C-11: when the disk does not even keep the catalog update in the end,
    /// the rename stands, and the update is made again without being asked
    /// for: before the next rename too, which needs the paths of the first.
    #[test]
    fn a_rename_that_the_disk_did_not_keep_is_told_again() {
        for at_once in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = options(root.path());
            let docs = root.path().join("docs");
            fs::create_dir(&docs).unwrap();
            let file = docs.join("a.txt");
            fs::write(&file, "base").unwrap();
            let mut peer = window(&options);
            peer.open_and_switch(&file).unwrap();
            settle(&mut peer, |peer| !peer.tab.screen.loading);
            let disk = std::sync::Arc::new(ForgetfulDisk::new(options.root.join("catalog")));
            let mut local = window(&Options {
                faults: Some(disk.clone()),
                ..options.clone()
            });
            settle(&mut local, |local| {
                local.tab.screen.path.as_deref() == Some(file.as_path())
                    && !local.tab.screen.loading
            });
            local.action(Action::Insert("local ".into())).unwrap();
            let arm = disk.clone();
            local.after_disk_rename = Some(Box::new(move || {
                arm.armed.store(true, std::sync::atomic::Ordering::Release);
            }));
            let notes = root.path().join("notes");
            let (events, inbox) = std::sync::mpsc::sync_channel(256);
            local.events = events;
            assert_eq!(
                local.rename_entry(&docs, OsStr::new("notes")),
                Ok(notes.clone())
            );
            local.after_disk_rename = None;
            assert!(!disk.forgot(), "the disk still refuses it");
            let mut folder = notes;
            if at_once {
                // The first try meets the disk's last refusal.
                local
                    .rename_entry(&folder, OsStr::new("final"))
                    .unwrap_err();
                assert!(disk.forgot());
                let last = root.path().join("final");
                assert_eq!(
                    local.rename_entry(&folder, OsStr::new("final")),
                    Ok(last.clone())
                );
                folder = last;
            }
            let moved = folder.join("a.txt");
            // It has looked at the catalog since, which comes after the repeat.
            settle(&mut local, |local| {
                disk.forgot() && local.shared.as_ref().unwrap().generation.is_some()
            });
            let tab = local.tab.screen.tab.unwrap();
            assert_eq!(row_path(&local, tab), Some(moved.clone()));
            let fresh = window(&options);
            settle(&mut peer, |peer| {
                peer.tab.screen.path.as_deref() == Some(moved.as_path())
            });
            assert!(
                fresh
                    .tabs
                    .iter()
                    .any(|tab| row_path(&fresh, tab.id).as_deref() == Some(moved.as_path()))
            );
            local.action(Action::Save(None)).unwrap();
            saved(&mut local);
            assert_eq!(fs::read_to_string(&moved).unwrap(), "local base");
            let told: Vec<_> = inbox.try_iter().collect();
            assert!(
                !told.iter().any(
                    |event| matches!(event, Event::Notice(text) if text.starts_with("The disk did not keep"))
                ),
                "{told:?}"
            );
        }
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

    /// Which limit a refused name ran into, from the folder's limits: the
    /// name's bytes against `NAME_MAX`, and the whole path with its NUL
    /// against `PATH_MAX`. An unknown limit is never the one exceeded.
    #[test]
    fn a_too_long_refusal_names_the_limit_it_ran_into() {
        use TooLong::{Either, Name, Path};
        use nix::errno::Errno;
        let (n255, p4096) = (Ok(Some(255)), Ok(Some(4096)));
        assert_eq!(too_long(256, 300, n255, p4096), Name);
        assert_eq!(too_long(255, 4096, n255, p4096), Path);
        assert_eq!(too_long(255, 4095, n255, p4096), Either);
        assert_eq!(too_long(256, 4096, n255, p4096), Either);
        // A limit not reported, unreadable or out of range is not exceeded.
        assert_eq!(too_long(256, 300, Ok(None), p4096), Either);
        assert_eq!(too_long(256, 300, Err(Errno::EACCES), p4096), Either);
        assert_eq!(too_long(256, 300, Ok(Some(-1)), p4096), Either);
        assert_eq!(too_long(10, 5000, n255, Ok(None)), Either);
        assert_eq!(too_long(10, 5000, n255, Err(Errno::EIO)), Either);
        assert_eq!(too_long(10, 20, Ok(None), Ok(None)), Either);
        // A folder too long to look up is a path too long, whichever
        // lookup says so.
        assert_eq!(too_long(10, 5000, Err(Errno::ENAMETOOLONG), p4096), Path);
        assert_eq!(too_long(10, 5000, n255, Err(Errno::ENAMETOOLONG)), Path);
        assert_eq!(
            too_long(300, 5000, Err(Errno::ENAMETOOLONG), Ok(None)),
            Path
        );
        assert_eq!(Name.message(), "Name too long.");
        assert_eq!(Path.message(), "Path too long.");
        assert_eq!(Either.message(), "Name or path too long.");
    }

    /// The limits `pathconf` reports for `folder`.
    fn limits(folder: &Path) -> (usize, usize) {
        use nix::unistd::{PathconfVar, pathconf};
        let limit = |var| usize::try_from(pathconf(folder, var).unwrap().unwrap()).unwrap();
        (limit(PathconfVar::NAME_MAX), limit(PathconfVar::PATH_MAX))
    }

    /// The file system judges a name's length. A name at its limit is
    /// created; one byte more is refused with the limit it ran into, for a
    /// file, a folder and a rename, and nothing changes on disk or in the
    /// tabs.
    #[test]
    fn a_name_the_file_system_finds_too_long_is_refused_inline() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let (name_max, _) = limits(root.path());
        let mut local = window(&options);
        let longest = root.path().join("a".repeat(name_max));
        assert_eq!(
            local.create_entry(root.path(), longest.file_name().unwrap(), true),
            Ok(longest.clone())
        );
        let over = OsString::from("b".repeat(name_max + 1));
        let message = Err("Name too long.".to_string());
        assert_eq!(local.create_entry(root.path(), &over, false), message);
        assert_eq!(local.create_entry(root.path(), &over, true), message);
        let file = root.path().join("a.txt");
        fs::write(&file, "a").unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tabs = local.tabs.len();
        assert_eq!(local.rename_entry(&file, &over), message);
        assert_eq!(local.rename_entry(&longest, &over), message);
        assert_eq!(fs::read_to_string(&file).unwrap(), "a");
        assert!(longest.is_dir());
        assert!(!root.path().join(&over).exists());
        assert_eq!(local.tabs.len(), tabs, "no tab opened for a refused name");
        assert_eq!(local.tab.screen.path.as_deref(), Some(file.as_path()));
        // The name at the limit is also accepted as a rename.
        let renamed = root.path().join("c".repeat(name_max));
        assert_eq!(
            local.rename_entry(&file, renamed.file_name().unwrap()),
            Ok(renamed.clone())
        );
        assert_eq!(fs::read_to_string(&renamed).unwrap(), "a");
    }

    /// Linux counts a name's limit in bytes, so a name of multi-byte
    /// characters reaches it in fewer characters. Other systems may count
    /// differently; ede does not count for them.
    #[cfg(target_os = "linux")]
    #[test]
    fn multi_byte_names_reach_the_limit_in_bytes_on_linux() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        let (name_max, _) = limits(root.path());
        // Two bytes a character: the limit in bytes, in half the characters.
        let fits = format!("{}{}", "é".repeat(name_max / 2), "a".repeat(name_max % 2));
        assert_eq!(fits.len(), name_max);
        assert!(
            local
                .create_entry(root.path(), OsStr::new(&fits), true)
                .is_ok()
        );
        let over = "é".repeat(name_max / 2 + 1);
        assert!(over.chars().count() < name_max);
        assert_eq!(
            local.create_entry(root.path(), OsStr::new(&over), true),
            Err("Name too long.".into())
        );
    }

    /// A name within the name limit whose full path exceeds the path
    /// limit is refused as a path that would be too long, for a create and
    /// a rename. The file system decides; nothing is checked beforehand.
    #[test]
    fn a_path_the_file_system_finds_too_long_is_refused_inline() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        let (_, path_max) = limits(root.path());
        // Folders of 100-byte names until one more name of 100 to 200
        // bytes, well within the name limit, reaches the path limit. The
        // path is canonical: macOS counts a path after following its links
        // (the temporary folder is below `/var -> private/var`).
        let mut deep = fs::canonicalize(root.path()).unwrap();
        while deep.as_os_str().len() + 1 + 101 + 100 < path_max {
            deep.push("d".repeat(100));
        }
        fs::create_dir_all(&deep).unwrap();
        let file = deep.join("a.txt");
        fs::write(&file, "a").unwrap();
        // With the NUL, the path is one byte over the limit.
        let over = "n".repeat(path_max - deep.as_os_str().len() - 1);
        assert!((100..=201).contains(&over.len()), "{}", over.len());
        let message = Err("Path too long.".to_string());
        assert_eq!(local.create_entry(&deep, OsStr::new(&over), false), message);
        assert_eq!(local.create_entry(&deep, OsStr::new(&over), true), message);
        assert_eq!(local.rename_entry(&file, OsStr::new(&over)), message);
        assert_eq!(fs::read_to_string(&file).unwrap(), "a");
        // One byte shorter fits.
        let fits = &over[1..];
        assert_eq!(
            local.rename_entry(&file, OsStr::new(fits)),
            Ok(deep.join(fits))
        );
    }

    /// A folder whose own path is longer than the path limit cannot be
    /// asked for its limits; the path is what is too long. Such a folder
    /// is made through directory handles, as no path can reach it.
    #[test]
    fn a_folder_past_the_path_limit_is_reported_as_a_long_path() {
        use nix::{
            fcntl::{OFlag, openat},
            sys::stat::{Mode, mkdirat},
        };
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        let (_, path_max) = limits(root.path());
        let component = "d".repeat(200);
        let mut deep = root.path().to_path_buf();
        let mut handle = fs::File::open(root.path()).unwrap().into();
        while deep.as_os_str().len() <= path_max {
            mkdirat(&handle, component.as_str(), Mode::S_IRWXU).unwrap();
            handle = openat(
                &handle,
                component.as_str(),
                OFlag::O_RDONLY | OFlag::O_DIRECTORY,
                Mode::empty(),
            )
            .unwrap();
            deep.push(&component);
        }
        for directory in [false, true] {
            assert_eq!(
                local.create_entry(&deep, OsStr::new("a.txt"), directory),
                Err("Path too long.".into())
            );
        }
    }

    /// An entry whose own path reaches the path limit (made through a
    /// folder handle, as no path can reach it) cannot be renamed by its
    /// path, even to a short name: that is the path being too long.
    #[test]
    fn renaming_an_entry_past_the_path_limit_is_a_long_path() {
        use nix::{
            fcntl::{OFlag, openat},
            sys::stat::Mode,
        };
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut local = window(&options);
        let (_, path_max) = limits(root.path());
        let mut deep = fs::canonicalize(root.path()).unwrap();
        while deep.as_os_str().len() + 1 + 101 + 100 < path_max {
            deep.push("d".repeat(100));
        }
        fs::create_dir_all(&deep).unwrap();
        // With the NUL, this entry's path is one byte over the limit.
        let name = "f".repeat(path_max - deep.as_os_str().len() - 1);
        let folder = fs::File::open(&deep).unwrap();
        drop(
            openat(
                &folder,
                name.as_str(),
                OFlag::O_CREAT | OFlag::O_WRONLY | OFlag::O_EXCL,
                Mode::S_IRUSR | Mode::S_IWUSR,
            )
            .unwrap(),
        );
        let from = deep.join(&name);
        assert_eq!(
            local.rename_entry(&from, OsStr::new("x")),
            Err("Path too long.".into())
        );
        assert!(!deep.join("x").exists());
    }

    /// The rename used where the file system has no no-replace rename moves
    /// a file by link and unlink, never replaces an existing name, and
    /// refuses a folder, leaving everything as it was.
    #[test]
    fn the_link_fallback_moves_files_and_never_replaces_or_moves_folders() {
        let root = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            root.path().join("a.txt"),
            root.path().join("b.txt"),
            root.path().join("c.txt"),
        );
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        rename_by_link(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&c).unwrap(), "a");
        assert_eq!(fs::metadata(&c).unwrap().nlink(), 1, "the old name is gone");
        let refused = rename_by_link(&c, &b).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        assert_eq!(fs::read_to_string(&c).unwrap(), "a");
        let folder = root.path().join("dir");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside"), "x").unwrap();
        let refused = rename_by_link(&folder, &root.path().join("moved")).unwrap_err();
        assert!(
            refused.to_string().contains("cannot rename a folder"),
            "{refused}"
        );
        assert!(folder.join("inside").exists());
        assert!(!root.path().join("moved").exists());
    }
}
