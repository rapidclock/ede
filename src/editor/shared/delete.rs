//! Deleting files and folders from a folder session's side panel.
//!
//! The panel confirms a delete in two steps (see `app::folder::delete`):
//! first the entry and, for a folder, how much it holds, which the panel
//! counts with [`count`]; then, when open tabs hold unsaved edits for files
//! inside it, those tabs. The coordinator answers each [`DeleteRequest`]
//! with [`Event::FolderDelete`](super::super::Event::FolderDelete):
//!
//! - [`DeleteReply::Unsaved`] when tabs in any window or session of the
//!   profile have unsaved edits inside the target that the user has not yet
//!   confirmed losing;
//! - [`DeleteReply::Refused`] when a save of an affected file is in progress,
//!   the entry is no longer the one the user confirmed, or the entry is the
//!   opened folder itself or a folder holding it (reached through a link);
//! - otherwise [`DeleteReply::Started`], then [`DeleteReply::Progress`]
//!   for long deletions, and finally [`DeleteReply::Done`].
//!
//! The deletion itself runs on its own thread so neither the input thread
//! nor the coordinator waits on the file system. The coordinator polls it
//! ([`Coordinator::poll_deletions`]) and reports progress and the result in
//! the status line, which it owns. It walks the tree through
//! directory descriptors opened with `O_NOFOLLOW`, classifying entries with
//! `lstat` semantics, so a symlink is always removed itself and never
//! followed: nothing outside the target can be deleted, even if the tree
//! changes while it is being removed. Deletion cannot be cancelled once
//! started. It stops at the first error and leaves the rest on disk.
//!
//! An entry of a server takes other ways: see
//! [`servers::removals`](crate::editor::servers). What is checked before, and
//! how the user hears of it, is the same.
//!
//! Open tabs are not touched: their files are simply gone. Clean tabs show
//! the ordinary missing-file error when viewed; tabs with unsaved edits keep
//! them, and Save reports the usual conflict instead of recreating the file.

use super::*;
use crate::{
    editor::{noted::Noted, session::is_same_computer},
    recovery::catalog::registry::Resolved,
};
use nix::{
    dir::{Dir, Type},
    errno::Errno,
    fcntl::{AtFlags, OFlag},
    sys::stat::{FileStat, Mode, SFlag, fstatat},
    unistd::{UnlinkatFlags, unlinkat},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsStr},
    fs,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// The most entries [`count`] visits before it gives up.
pub(crate) const COUNT_LIMIT: usize = 100_000;

/// How often a running deletion reports progress, and how long it runs
/// before the first report: short deletions show no progress at all.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Unsaved tabs listed by name in the second confirmation.
pub(crate) const UNSAVED_SHOWN: usize = 5;

/// What the user confirmed deleting: the entry as `lstat` saw it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Identity {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    /// The entry is a symbolic link (removing it never touches its target).
    pub(crate) link: bool,
    /// The entry is a real folder, not a link to one.
    pub(crate) folder: bool,
}

impl Identity {
    // `st_dev` and `st_ino` are `u64` on Linux but `i32` and `u64` on macOS.
    #[allow(clippy::unnecessary_cast)]
    fn of(stat: &FileStat) -> Self {
        let kind = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
        Self {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
            link: kind == SFlag::S_IFLNK,
            folder: kind == SFlag::S_IFDIR,
        }
    }
}

/// The identity of the entry at `path`, without following a final symlink.
pub(crate) fn identify(path: &Path) -> io::Result<Identity> {
    let metadata = fs::symlink_metadata(path)?;
    let kind = metadata.file_type();
    Ok(Identity {
        dev: metadata.dev(),
        ino: metadata.ino(),
        link: kind.is_symlink(),
        folder: kind.is_dir(),
    })
}

/// What the user confirmed deleting.
#[derive(Clone, Debug)]
pub(crate) enum Confirmed {
    /// An entry of this computer.
    Here(Identity),
    /// An entry of a server, with the list of all that is in it.
    There(Server, Arc<Noted>),
}

/// What a folder holds, as far as [`count`] got.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Count {
    /// Files, symlinks and other non-folders.
    pub(crate) files: usize,
    /// Folders inside the target, not counting the target.
    pub(crate) folders: usize,
    /// Counting stopped at [`COUNT_LIMIT`] entries.
    pub(crate) over: bool,
    /// Some folder inside could not be read; its contents are not counted.
    pub(crate) unreadable: bool,
}

const DIRECTORY: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);

/// Open the folder `name` in `parent` for listing, refusing a symlink.
fn open_folder(parent: impl AsFd, name: &CString) -> nix::Result<Dir> {
    Dir::openat(parent, name.as_c_str(), DIRECTORY, Mode::empty())
}

/// The entries of `dir` other than `.` and `..`, each with whether it is a
/// real folder (never following a symlink).
fn children(dir: &mut Dir) -> nix::Result<Vec<(CString, bool)>> {
    let mut names = Vec::new();
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        names.push((name.to_owned(), entry.file_type()));
    }
    names
        .into_iter()
        .map(|(name, kind)| {
            let folder = match kind {
                Some(kind) => kind == Type::Directory,
                None => {
                    let stat = fstatat(dir.as_fd(), name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW)?;
                    Identity::of(&stat).folder
                }
            };
            Ok((name, folder))
        })
        .collect()
}

/// Open the parent of `path` and return it with the final component.
fn parent_of(path: &Path) -> io::Result<(OwnedFd, CString)> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other(ROOT_NOT_DELETED));
    };
    let parent = nix::fcntl::open(
        parent,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
        Mode::empty(),
    )?;
    Ok((parent, CString::new(name.as_bytes())?))
}

/// Count the files and folders inside the folder at `path` without
/// following symlinks. `update` sees the running count every few hundred
/// entries; `stop` ends the count early. The walk is depth-first and holds
/// one open folder per level, so wide folders cannot exhaust descriptors.
pub(crate) fn count(path: &Path, stop: &AtomicBool, mut update: impl FnMut(&Count)) -> Count {
    let mut total = Count::default();
    match parent_of(path).and_then(|(parent, name)| Ok(open_folder(&parent, &name)?)) {
        Ok(mut root) => {
            count_in(&mut root, &mut total, stop, &mut update);
        }
        Err(_) => total.unreadable = true,
    }
    total
}

/// Add what `dir` holds to `total`. Returns `false` once counting must
/// stop (asked to, or at the limit).
fn count_in(
    dir: &mut Dir,
    total: &mut Count,
    stop: &AtomicBool,
    update: &mut dyn FnMut(&Count),
) -> bool {
    if stop.load(Ordering::Relaxed) {
        return false;
    }
    let Ok(entries) = children(dir) else {
        total.unreadable = true;
        return true;
    };
    for (name, folder) in entries {
        if total.files + total.folders >= COUNT_LIMIT {
            total.over = true;
            return false;
        }
        if folder {
            total.folders += 1;
        } else {
            total.files += 1;
        }
        if (total.files + total.folders).is_multiple_of(256) {
            update(total);
        }
        if folder {
            match open_folder(&*dir, &name) {
                Ok(mut child) => {
                    if !count_in(&mut child, total, stop, update) {
                        return false;
                    }
                }
                Err(_) => total.unreadable = true,
            }
        }
    }
    true
}

/// Why a deletion stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Stopped {
    /// The entry is no longer the one that was confirmed; nothing was deleted.
    Changed,
    /// Deleting `path` (shown relative to the target's folder) failed after
    /// `deleted` entries were removed.
    Failed {
        path: PathBuf,
        reason: String,
        deleted: usize,
    },
}

/// Deletes one confirmed entry, counting what it removes.
struct Remover<'a> {
    deleted: usize,
    progress: &'a mut dyn FnMut(usize),
}

impl Remover<'_> {
    fn removed(&mut self) {
        self.deleted += 1;
        (self.progress)(self.deleted);
    }

    fn failed(&self, path: PathBuf, error: Errno) -> Stopped {
        Stopped::Failed {
            path,
            reason: error.desc().to_owned(),
            deleted: self.deleted,
        }
    }

    /// Empty the folder `name` in `parent` depth-first, never following a
    /// link. `shown` is its path for messages. With `confirmed`, the opened
    /// folder must still be that entry.
    fn empty(
        &mut self,
        parent: impl AsFd,
        name: &CString,
        shown: &Path,
        confirmed: Option<Identity>,
    ) -> Result<(), Stopped> {
        let mut dir =
            open_folder(parent, name).map_err(|error| self.failed(shown.into(), error))?;
        // The confirmed folder's identity was checked by name before this
        // open; check the opened folder too, so a folder renamed into its
        // place in between is never emptied.
        if let Some(confirmed) = confirmed
            && nix::sys::stat::fstat(&dir).map(|stat| Identity::of(&stat)) != Ok(confirmed)
        {
            return Err(Stopped::Changed);
        }
        let entries = children(&mut dir).map_err(|error| self.failed(shown.into(), error))?;
        for (child, folder) in entries {
            let path = shown.join(OsStr::from_bytes(child.as_bytes()));
            if folder {
                self.empty(&dir, &child, &path, None)?;
            }
            let flag = if folder {
                UnlinkatFlags::RemoveDir
            } else {
                UnlinkatFlags::NoRemoveDir
            };
            unlinkat(&dir, child.as_c_str(), flag).map_err(|error| self.failed(path, error))?;
            self.removed();
        }
        Ok(())
    }
}

/// Delete the entry at `path` if it is still `confirmed`: a file or link
/// is unlinked, a folder is emptied depth-first and removed. Symlinks are
/// removed, never followed. Returns how many entries were removed.
/// `progress` sees the running total after each one.
pub(crate) fn delete(
    path: &Path,
    confirmed: Identity,
    progress: &mut dyn FnMut(usize),
) -> Result<usize, Stopped> {
    let shown = PathBuf::from(path.file_name().unwrap_or_default());
    let mut remover = Remover {
        deleted: 0,
        progress,
    };
    let (parent, name) = parent_of(path).map_err(|error| Stopped::Failed {
        path: shown.clone(),
        reason: error.to_string(),
        deleted: 0,
    })?;
    let current = match fstatat(&parent, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => Identity::of(&stat),
        Err(_) => return Err(Stopped::Changed),
    };
    if current != confirmed {
        return Err(Stopped::Changed);
    }
    if current.folder {
        remover.empty(&parent, &name, &shown, Some(confirmed))?;
    }
    let flag = if current.folder {
        UnlinkatFlags::RemoveDir
    } else {
        UnlinkatFlags::NoRemoveDir
    };
    unlinkat(&parent, name.as_c_str(), flag).map_err(|error| remover.failed(shown, error))?;
    remover.removed();
    Ok(remover.deleted)
}

/// Why the opened folder stays, and every folder that holds it.
pub(crate) const ROOT_NOT_DELETED: &str = "The folder root cannot be deleted.";

/// What the user reads when the entry `name` is gone.
pub(crate) fn deleted_message(name: &str, server: Option<&Server>) -> String {
    match server {
        Some(server) => format!("Deleted {name} on {}.", server.name),
        None => format!("Deleted {name}."),
    }
}

/// The refusal of a delete while the file at `path` is being saved.
fn wait_for_file(path: &Path) -> String {
    super::entries::wait_for_save(&super::entries::shown(path.file_name().unwrap_or_default()))
}

/// A delete target, matched by its path and, for a real file or folder,
/// by where that path resolves, so tabs and saves that reach it through
/// another path (a symlinked folder, another root spelling) match too. A
/// symlink is matched as the link entry itself, wherever its folder is
/// spelled (`/tmp/p/link` and `/private/tmp/p/link`), never by its target.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    path: PathBuf,
    resolved: Option<PathBuf>,
    /// For a symlink: the link entry with its folder resolved.
    link: Option<PathBuf>,
    /// What says where a path leads to.
    paths: Resolved,
}

impl Target {
    /// The target at `path`. A symlink is matched by its own path only:
    /// removing it leaves what it points to.
    pub(crate) fn new(path: &Path, identity: Identity) -> Self {
        Self::with(path, identity.link, Resolved::Here)
    }

    /// The same for an entry of a server, with where the paths that may lead
    /// into it lead to.
    pub(in crate::editor) fn with(path: &Path, is_link: bool, paths: Resolved) -> Self {
        let mut target = Self {
            path: path.to_path_buf(),
            resolved: None,
            link: None,
            paths,
        };
        if is_link {
            target.link = target.locate(path);
        } else {
            target.resolved = target.resolve(path);
        }
        target
    }

    /// The server that has the target. `None` is this computer.
    pub(crate) fn server(&self) -> Option<&Server> {
        self.paths.server()
    }

    /// `path` with its folder resolved and its last component kept as is, so
    /// a symlink is located without being followed.
    fn locate(&self, path: &Path) -> Option<PathBuf> {
        Some(self.paths.real(path.parent()?)?.join(path.file_name()?))
    }

    /// Where `path` resolves to, following symlinks; for a path that does not
    /// exist yet, where its parent resolves to, joined with its name.
    fn resolve(&self, path: &Path) -> Option<PathBuf> {
        self.paths.real(path).or_else(|| self.locate(path))
    }

    /// Whether `path`, of the same computer, is the target or lies inside it.
    pub(crate) fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.path)
            || self.resolved.as_ref().is_some_and(|target| {
                self.resolve(path)
                    .is_some_and(|path| path.starts_with(target))
            })
            || self.link.as_ref().is_some_and(|link| {
                // The link entry, or a path through it (a linked folder).
                let name = link.file_name();
                path.ancestors()
                    .filter(|ancestor| ancestor.file_name() == name)
                    .any(|ancestor| self.locate(ancestor).as_ref() == Some(link))
            })
    }
}

/// A delete step from the panel; `id` matches the answers to it.
#[derive(Clone, Debug)]
pub(crate) struct DeleteRequest {
    pub(crate) id: u64,
    /// The absolute path of the entry.
    pub(crate) path: PathBuf,
    /// The folder session's root, for naming unsaved files.
    pub(crate) root: PathBuf,
    /// The entry as the confirmation saw it.
    pub(crate) entry: Confirmed,
    /// The unsaved files the user agreed to lose, once asked: the paths of
    /// the [`DeleteReply::Unsaved`] files.
    pub(crate) confirmed: Option<Vec<PathBuf>>,
    /// Set when the user no longer wants it. On a server it takes a while
    /// before anything is deleted, and that can last. An entry of this computer
    /// is deleted at once.
    pub(crate) cancel: Cancellation,
}

/// A file with unsaved edits that a delete would remove: a tab's path for
/// it and its label (`NAME in FOLDER`). Distinct files can share a label
/// (control characters and invalid bytes are shown as `�`), so the
/// confirmation is matched by path, never by label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UnsavedFile {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
}

/// The coordinator's answers to a [`DeleteRequest`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeleteReply {
    /// Ask again: these files have unsaved edits.
    Unsaved(Vec<UnsavedFile>),
    /// Nothing was deleted, for this reason.
    Refused(String),
    /// The deletion is running.
    Started,
    /// Entries removed so far, for a long deletion.
    Progress(usize),
    /// The deletion finished: how many entries were removed, or why it
    /// stopped.
    Done(Result<usize, String>),
}

/// `NAME in FOLDER` for an unsaved file at `path`, with its folder relative
/// to the session `root` (or the root's own name for a file in the root).
fn unsaved_label(path: &Path, root: &Path) -> String {
    let name = super::entries::shown(path.file_name().unwrap_or_default());
    let parent = path.parent().unwrap_or(Path::new(""));
    let folder = match parent.strip_prefix(root) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            super::entries::shown(relative.as_os_str())
        }
        Ok(_) => crate::recovery::catalog::folder::base_name(root),
        Err(_) => super::entries::shown(parent.as_os_str()),
    };
    format!("{name} in {folder}")
}

/// The message for a deletion that stopped.
fn stopped_message(stopped: Stopped, name: &str) -> String {
    match stopped {
        Stopped::Changed => format!("{name} changed. Review Delete again."),
        Stopped::Failed {
            path,
            reason,
            deleted,
        } => failed_message(&path, &reason, deleted),
    }
}

/// The message for a deletion that ended at `path` after `deleted` entries.
pub(in crate::editor) fn failed_message(path: &Path, reason: &str, deleted: usize) -> String {
    let path = super::entries::shown(path.as_os_str());
    let deleted = match deleted {
        0 => "Nothing was deleted.".to_owned(),
        1 => "1 item was deleted.".to_owned(),
        n => format!("{n} items were deleted."),
    };
    format!("Could not delete {path}: {reason}. {deleted}")
}

impl Coordinator {
    /// Check a confirmed delete and start it, or say why not.
    pub(in crate::editor) fn folder_delete(&mut self, request: DeleteRequest) {
        let id = request.id;
        let reply = match request.entry {
            Confirmed::Here(_) => self.start_delete(request),
            // This one goes on in steps.
            Confirmed::There(..) => match self.delete_on_server(request) {
                Ok(()) => return,
                Err(reason) => DeleteReply::Refused(reason),
            },
        };
        self.event(Event::FolderDelete(id, reply));
    }

    fn start_delete(&mut self, request: DeleteRequest) -> DeleteReply {
        let DeleteRequest {
            id,
            path,
            root,
            entry,
            confirmed,
            cancel: _,
        } = request;
        let Confirmed::Here(identity) = entry else {
            return DeleteReply::Refused("The entry is on a server.".into());
        };
        let name = super::entries::shown(path.file_name().unwrap_or_default());
        // The opened folder, or a folder holding it, listed below a link
        // that leads above the root, is the root under another spelling.
        if path.parent().is_none() || super::entries::holds_root(&path, &root) {
            return DeleteReply::Refused(ROOT_NOT_DELETED.into());
        }
        // Tabs at or under the path, by any spelling, including tabs opened
        // through a symlinked folder: removing the link removes their paths.
        let target = Target::new(&path, identity);
        let unsaved = match self.unsaved_in(&target) {
            Ok(unsaved) => unsaved,
            Err(reason) => return DeleteReply::Refused(reason),
        };
        let lock_root = self.shared.as_ref().map(|shared| shared.root.clone());
        let lock = match lock_root
            .as_deref()
            .map(crate::recovery::open_file_save_lock)
            .transpose()
        {
            Ok(lock) => lock,
            Err(error) => return DeleteReply::Refused(error.to_string()),
        };
        // Saves in every window publish under this lock, so none is part
        // way through while other windows are surveyed and the deletion
        // starts.
        let _guard = match lock
            .as_ref()
            .map(|file| crate::recovery::lock_file(file, &Cancellation::default()))
            .transpose()
        {
            Ok(guard) => guard,
            Err(error) => return DeleteReply::Refused(error.to_string()),
        };
        if let Err(reply) = self.check_delete(&target, unsaved, &root, confirmed.as_deref()) {
            return reply;
        }
        match identify(&path) {
            Ok(current) if current == identity => {}
            _ => return DeleteReply::Refused(format!("{name} changed. Review Delete again.")),
        }
        let shown = name.clone();
        self.run_delete(id, name, target, move |progress| {
            delete(&path, identity, progress).map_err(|stopped| stopped_message(stopped, &shown))
        })
    }

    /// The paths of this window's tabs in the target that have unsaved edits.
    /// An error when something in it is saving.
    pub(in crate::editor) fn unsaved_in(
        &self,
        target: &Target,
    ) -> Result<BTreeSet<PathBuf>, String> {
        let server = target.server();
        // This window's saves, of any tab, that write inside the target.
        if let Some(saving) = self
            .save_destinations(server)
            .into_iter()
            .find(|destination| target.contains(destination))
        {
            return Err(wait_for_file(&saving));
        }
        let mut unsaved = BTreeSet::new();
        // This window's tabs.
        for entry in self.tabs.iter() {
            let path = self.path_on(entry, server);
            let Some(tab) = path.filter(|tab| target.contains(tab)) else {
                continue;
            };
            let state = self.state_of(entry);
            if self.saving_for(entry.id)
                || self.queued_for(entry.id)
                || state.is_some_and(|state| {
                    state.uncertain.is_some() || state.pending_shared_save.is_some()
                })
            {
                return Err(super::entries::wait_for_save(&entry.label));
            }
            let claimed = entry.shared.as_ref().is_some_and(|shared| shared.claim);
            if claimed || state.is_some_and(|state| state.screen.modified) {
                unsaved.insert(tab);
            }
        }
        Ok(unsaved)
    }

    /// Whether nothing speaks against deleting the target. `unsaved` is what
    /// this window has in it, and the user agreed to lose `confirmed`. The lock
    /// for saves has to be held, so that no other window is part way through
    /// one.
    pub(in crate::editor) fn check_delete(
        &self,
        target: &Target,
        mut unsaved: BTreeSet<PathBuf>,
        root: &Path,
        confirmed: Option<&[PathBuf]>,
    ) -> Result<(), DeleteReply> {
        // Other windows, in any session.
        if let Some(shared) = &self.shared {
            let target = target.clone();
            let survey = shared
                .profile
                .call(move |registry| registry.delete_survey(&target))
                .map_err(|error| DeleteReply::Refused(error.to_string()))?;
            if let Some(saving) = survey.saving {
                return Err(DeleteReply::Refused(wait_for_file(&saving)));
            }
            unsaved.extend(survey.dirty);
        }
        // One entry per file, however many tabs or spellings reach it.
        let identity_of = |path: &Path| target.resolve(path).unwrap_or_else(|| path.to_path_buf());
        let mut files: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for tab in unsaved {
            files.entry(identity_of(&tab)).or_insert(tab);
        }
        let accepted = confirmed.is_some_and(|confirmed| {
            let confirmed: BTreeSet<PathBuf> =
                confirmed.iter().map(|path| identity_of(path)).collect();
            files.keys().all(|file| confirmed.contains(file))
        });
        if files.is_empty() || accepted {
            return Ok(());
        }
        let mut files: Vec<UnsavedFile> = files
            .into_values()
            .map(|path| UnsavedFile {
                label: unsaved_label(&path, root),
                path,
            })
            .collect();
        files.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.path.cmp(&b.path)));
        Err(DeleteReply::Unsaved(files))
    }

    /// Run `work`, which deletes the target, on a thread of its own. It gets
    /// what has to hear of its progress, and returns how many entries it
    /// removed, or the message for the user.
    pub(in crate::editor) fn run_delete(
        &mut self,
        id: u64,
        name: String,
        target: Target,
        work: impl FnOnce(&mut dyn FnMut(usize)) -> Result<usize, String> + Send + 'static,
    ) -> DeleteReply {
        let running = Arc::new(Running::default());
        let worker = running.clone();
        let spawned = thread::Builder::new()
            .name("ede-delete".into())
            .spawn(move || {
                let mut progress =
                    |deleted: usize| worker.deleted.store(deleted, Ordering::Relaxed);
                let result = work(&mut progress);
                if let Ok(mut slot) = worker.result.lock() {
                    *slot = Some(result);
                }
            });
        if let Err(error) = spawned {
            return DeleteReply::Refused(error.to_string());
        }
        let started = format!("Deleting {name}…");
        self.tab.screen.report_routine(started);
        self.deletions.push(Deletion {
            id,
            target,
            name,
            running,
            next: Instant::now() + PROGRESS_INTERVAL,
        });
        DeleteReply::Started
    }

    /// Whether `path`, on `server` or on this computer, lies inside a deletion
    /// that is still running.
    pub(in crate::editor) fn deleting(&self, server: Option<&Server>, path: &Path) -> bool {
        self.deletions.iter().any(|deletion| {
            is_same_computer(deletion.target.server(), server) && deletion.target.contains(path)
        })
    }

    /// Report running deletions: progress for a long one, then the result,
    /// in the status line and to the panel. Returns whether the screen
    /// changed.
    pub(in crate::editor) fn poll_deletions(&mut self) -> bool {
        let mut changed = false;
        let mut finished = false;
        let mut index = 0;
        while index < self.deletions.len() {
            let deletion = &mut self.deletions[index];
            let result = deletion
                .running
                .result
                .lock()
                .ok()
                .and_then(|mut slot| slot.take());
            let (id, reply) = match result {
                Some(result) => {
                    let deletion = self.deletions.remove(index);
                    self.tab.screen.message = match &result {
                        Ok(_) => deleted_message(&deletion.name, deletion.target.server()),
                        Err(reason) => reason.clone(),
                    };
                    finished = true;
                    // On a server it can have ended with the connection, and
                    // the panel can be gone, or the user has given it up. What is
                    // left stays in sight wherever the user is.
                    if let Err(reason) = &result
                        && deletion.target.server().is_some()
                    {
                        self.event(Event::Outcome(reason.clone()));
                    }
                    (deletion.id, DeleteReply::Done(result))
                }
                None => {
                    index += 1;
                    let now = Instant::now();
                    if now < deletion.next {
                        continue;
                    }
                    deletion.next = now + PROGRESS_INTERVAL;
                    let deleted = deletion.running.deleted.load(Ordering::Relaxed);
                    self.tab.screen.report_routine(format!(
                        "Deleting {}… {deleted} {} deleted",
                        deletion.name,
                        if deleted == 1 { "item" } else { "items" }
                    ));
                    (deletion.id, DeleteReply::Progress(deleted))
                }
            };
            self.event(Event::FolderDelete(id, reply));
            changed = true;
        }
        // Only a finished deletion changes what a search can find; progress
        // reports must not cancel an unrelated search every interval.
        if finished {
            self.search.invalidate_documents();
            // One of them can have been the last that needed its server.
            self.release_servers();
        }
        changed
    }
}

/// What a deletion thread shares with the coordinator.
#[derive(Default)]
struct Running {
    /// Entries removed so far.
    deleted: AtomicUsize,
    /// The result, once the thread has finished: how many entries were
    /// removed, or the message for the user.
    result: Mutex<Option<Result<usize, String>>>,
}

/// A deletion running on its own thread, polled by the coordinator.
pub(crate) struct Deletion {
    id: u64,
    target: Target,
    name: String,
    running: Arc<Running>,
    /// When to report progress next.
    next: Instant,
}

impl Deletion {
    /// The display name of the entry being deleted.
    pub(in crate::editor) fn name(&self) -> &str {
        &self.name
    }

    /// The server that it is on. `None` is this computer.
    pub(in crate::editor) fn server(&self) -> Option<&Server> {
        self.target.server()
    }
}

#[cfg(test)]
impl Coordinator {
    /// Mark `folder` as being deleted, with no thread behind it, until the
    /// test clears `deletions`. Saves and copies into it then wait.
    pub(in crate::editor) fn hold_test_deletion(&mut self, folder: &Path) {
        self.deletions.push(Deletion {
            id: 9,
            target: Target::new(folder, identify(folder).unwrap()),
            name: folder.display().to_string(),
            running: Arc::new(Running::default()),
            next: Instant::now() + Duration::from_secs(3600),
        });
    }
}

#[cfg(test)]
pub(in crate::editor) mod tests {
    use super::*;
    use crate::{
        command::Command,
        editor::{
            Action,
            shared::tests::{settle, window},
            tests::{contents, saved},
        },
    };
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// The folder opened for emptying must be the confirmed one: if another
    /// folder took its name after the identity check, nothing inside it is
    /// removed.
    #[test]
    fn emptying_refuses_a_folder_swapped_in_after_the_check() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let other = root.path().join("other");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep.txt"), "keep").unwrap();
        let confirmed = Identity::of(&nix::sys::stat::stat(&target).unwrap());
        // `other` takes `target`'s place between the check and the open.
        fs::remove_dir(&target).unwrap();
        fs::rename(&other, &target).unwrap();
        let (parent, name) = parent_of(&target).unwrap();
        let mut progress = |_| {};
        let mut remover = Remover {
            deleted: 0,
            progress: &mut progress,
        };
        assert!(matches!(
            remover.empty(&parent, &name, Path::new("target"), Some(confirmed)),
            Err(Stopped::Changed)
        ));
        assert_eq!(fs::read_to_string(target.join("keep.txt")).unwrap(), "keep");
    }

    fn options(root: &Path) -> Options {
        Options {
            root: root.join("state"),
            ..Default::default()
        }
    }

    pub(in crate::editor) fn request(
        path: &Path,
        root: &Path,
        confirmed: Option<Vec<PathBuf>>,
    ) -> DeleteRequest {
        DeleteRequest {
            id: 1,
            path: path.to_path_buf(),
            root: root.to_path_buf(),
            entry: Confirmed::Here(identify(path).unwrap()),
            confirmed,
            cancel: Cancellation::default(),
        }
    }

    fn wait_gone(path: &Path) {
        let deadline = crate::test_support::deadline();
        while fs::symlink_metadata(path).is_ok() {
            assert!(
                Instant::now() < deadline,
                "{} was not deleted",
                path.display()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn never(_: usize) {}

    /// D3: links inside a folder are removed, never followed; their targets
    /// outside the folder are untouched. A symlinked folder removes only the
    /// link. The count covers what was removed.
    #[test]
    fn delete_removes_links_never_their_targets() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        fs::create_dir_all(outside.join("deep")).unwrap();
        fs::write(outside.join("deep/keep.txt"), "keep").unwrap();
        fs::write(outside.join("file.txt"), "keep").unwrap();
        let target = root.path().join("target");
        fs::create_dir_all(target.join("a/b")).unwrap();
        fs::write(target.join("a/b/x"), "").unwrap();
        fs::write(target.join("y"), "").unwrap();
        symlink(&outside, target.join("folder-link")).unwrap();
        symlink(outside.join("file.txt"), target.join("a/file-link")).unwrap();
        symlink(root.path().join("missing"), target.join("dangling")).unwrap();

        let identity = identify(&target).unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(
            count(&target, &stop, |_| {}),
            Count {
                files: 5,
                folders: 2,
                ..Count::default()
            }
        );
        let result = delete(&target, identity, &mut never);
        // Checked first: these fail when the no-follow guard is broken.
        assert_eq!(
            fs::read_to_string(outside.join("deep/keep.txt")).unwrap(),
            "keep"
        );
        assert_eq!(
            fs::read_to_string(outside.join("file.txt")).unwrap(),
            "keep"
        );
        assert_eq!(result, Ok(8));
        assert!(!target.exists());

        // A symlinked folder: only the link goes.
        let link = root.path().join("link");
        symlink(&outside, &link).unwrap();
        let identity = identify(&link).unwrap();
        assert!(identity.link && !identity.folder);
        assert_eq!(delete(&link, identity, &mut never), Ok(1));
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("deep/keep.txt")).unwrap(),
            "keep"
        );
    }

    /// D3: an entry replaced between confirmation and commit is not
    /// deleted, whether by another entry or by a symlink to it.
    #[test]
    fn a_replaced_entry_stops_the_delete() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("t");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inner"), "x").unwrap();
        let confirmed = identify(&target).unwrap();
        fs::rename(&target, root.path().join("moved")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("new"), "x").unwrap();
        assert_eq!(
            delete(&target, confirmed, &mut never),
            Err(Stopped::Changed)
        );
        assert!(target.join("new").exists());
        fs::remove_dir_all(&target).unwrap();
        symlink(root.path().join("moved"), &target).unwrap();
        assert_eq!(
            delete(&target, confirmed, &mut never),
            Err(Stopped::Changed)
        );
        assert!(root.path().join("moved/inner").exists());
        assert_eq!(
            stopped_message(Stopped::Changed, "t"),
            "t changed. Review Delete again."
        );
    }

    /// D4: a permission error part-way stops the delete, reports the path
    /// and how much was deleted, and leaves the rest. Root ignores
    /// permissions, so this check needs an ordinary user (as on CI).
    #[test]
    fn a_permission_error_stops_part_way() {
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("build");
        fs::create_dir_all(target.join("a")).unwrap();
        fs::create_dir_all(target.join("out")).unwrap();
        fs::write(target.join("a/one"), "").unwrap();
        fs::write(target.join("a/two"), "").unwrap();
        fs::write(target.join("out/o.o"), "").unwrap();
        fs::set_permissions(target.join("out"), fs::Permissions::from_mode(0o555)).unwrap();
        let identity = identify(&target).unwrap();
        let result = delete(&target, identity, &mut never);
        fs::set_permissions(target.join("out"), fs::Permissions::from_mode(0o755)).unwrap();
        let Err(Stopped::Failed {
            path,
            reason,
            deleted,
        }) = result
        else {
            panic!("expected a failure, got {result:?}");
        };
        assert_eq!(path, Path::new("build/out/o.o"));
        assert_eq!(reason, "Permission denied");
        assert!(target.join("out/o.o").exists());
        // `a` may come before or after `out` in the listing.
        assert!(deleted == 0 || deleted == 3, "{deleted}");
        assert_eq!(!target.join("a").exists(), deleted == 3);
        assert_eq!(
            stopped_message(
                Stopped::Failed {
                    path,
                    reason,
                    deleted: 12
                },
                "build"
            ),
            "Could not delete build/out/o.o: Permission denied. 12 items were deleted."
        );
    }

    /// The count stops at its limit.
    #[test]
    fn counting_stops_at_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let stop = AtomicBool::new(true);
        // A stopped count returns at once with what it saw.
        fs::create_dir_all(root.path().join("t/a")).unwrap();
        let total = count(&root.path().join("t"), &stop, |_| {});
        assert_eq!(total.files + total.folders, 0);
        assert_eq!(
            unsaved_label(&root.path().join("t/a/n.md"), root.path()),
            "n.md in t/a"
        );
        let name = crate::recovery::catalog::folder::base_name(root.path());
        assert_eq!(
            unsaved_label(&root.path().join("n.md"), root.path()),
            format!("n.md in {name}")
        );
    }

    /// F7: once a missing file is back unchanged, the status no longer says
    /// that refresh is unavailable.
    #[test]
    fn refresh_warning_clears_when_the_file_returns() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        let away = root.path().join("away");
        fs::create_dir_all(&project).unwrap();
        let file = project.join("back.txt");
        fs::write(&file, "x").unwrap();
        let mut local = window(&options);
        local.start_file_monitor().unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        fs::rename(&project, &away).unwrap();
        settle(&mut local, |local| {
            local
                .tab
                .screen
                .message
                .contains("File refresh unavailable")
        });
        fs::rename(&away, &project).unwrap();
        settle(&mut local, |local| {
            !local
                .tab
                .screen
                .message
                .contains("File refresh unavailable")
        });
        assert_eq!(local.tab.screen.message, "Ready");
    }

    /// F7: the recovery reset leaves a newer, unrelated message alone.
    #[test]
    fn refresh_recovery_keeps_a_newer_message() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        let away = root.path().join("away");
        fs::create_dir_all(&project).unwrap();
        let file = project.join("back.txt");
        fs::write(&file, "x").unwrap();
        let mut local = window(&options);
        local.start_file_monitor().unwrap();
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        fs::rename(&project, &away).unwrap();
        settle(&mut local, |local| {
            local
                .tab
                .screen
                .message
                .contains("File refresh unavailable")
        });
        local.tab.screen.message = "Copied 3 lines".into();
        fs::rename(&away, &project).unwrap();
        settle(&mut local, |local| local.tab.watch.warning.is_none());
        assert_eq!(local.tab.screen.message, "Copied 3 lines");
    }

    /// D2 and D5: unsaved edits in this window, another window and another
    /// session ask again; clean tabs do not. After the delete, tabs stay
    /// open: a dirty tab keeps its text and undo, Save does not recreate the
    /// file, and Save As works; a clean tab reports the missing file.
    #[test]
    fn unsaved_edits_anywhere_ask_again_and_tabs_survive_the_delete() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        let src = project.join("src");
        fs::create_dir_all(&src).unwrap();
        let (a, b, c) = (src.join("a.txt"), src.join("b.txt"), src.join("c.txt"));
        for file in [&a, &b, &c] {
            fs::write(file, "base").unwrap();
        }

        // A clean open file alone needs no second confirmation.
        let clean = project.join("clean");
        fs::create_dir(&clean).unwrap();
        let only = clean.join("only.txt");
        fs::write(&only, "x").unwrap();
        let mut local = window(&options);
        local.start_file_monitor().unwrap();
        local.open_and_switch(&only).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(
            local.start_delete(request(&clean, &project, None)),
            DeleteReply::Started
        );
        wait_gone(&clean);
        settle(&mut local, |local| local.deletions.is_empty());
        // The clean tab stays open and reports the missing file.
        settle(&mut local, |local| {
            local
                .tab
                .screen
                .message
                .contains("File refresh unavailable")
        });
        assert_eq!(local.tab.screen.path.as_deref(), Some(only.as_path()));

        // Unsaved edits here, in a peer window and in another session.
        local.open_and_switch(&b).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.open_and_switch(&a).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("local ".into())).unwrap();
        let mut peer = window(&options);
        settle(&mut peer, |peer| {
            peer.tabs.len() == 4 && !peer.tab.screen.loading
        });
        // The peer edits b.txt, which is clean here.
        peer.open_and_switch(&b).unwrap();
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(b.as_path()) && !peer.tab.screen.loading
        });
        peer.action(Action::Insert("peer ".into())).unwrap();
        let mut other = window(&options);
        other.create_session("Second".into()).unwrap();
        other.open_and_switch(&c).unwrap();
        settle(&mut other, |other| !other.tab.screen.loading);
        other.action(Action::Insert("other ".into())).unwrap();
        let all: Vec<UnsavedFile> = [&a, &b, &c]
            .into_iter()
            .map(|path| UnsavedFile {
                path: path.clone(),
                label: format!("{} in src", path.file_name().unwrap().to_string_lossy()),
            })
            .collect();
        let paths = |files: &[UnsavedFile]| -> Vec<PathBuf> {
            files.iter().map(|file| file.path.clone()).collect()
        };
        let deadline = crate::test_support::deadline();
        loop {
            let reply = local.start_delete(request(&src, &project, None));
            if reply == DeleteReply::Unsaved(all.clone()) {
                break;
            }
            // Peers publish their claims as they settle.
            assert!(Instant::now() < deadline, "{reply:?}");
            peer.poll_background();
            other.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        // Agreeing to lose fewer files than there are asks again.
        assert_eq!(
            local.start_delete(request(&src, &project, Some(paths(&all[..2])))),
            DeleteReply::Unsaved(all.clone())
        );
        assert!(a.exists());
        assert_eq!(
            local.start_delete(request(&src, &project, Some(paths(&all)))),
            DeleteReply::Started
        );
        assert_eq!(local.tab.screen.message, "Deleting src…");
        assert!(local.tab.screen.is_routine());
        wait_gone(&src);

        // The dirty tab keeps its text and undo history.
        assert_eq!(local.tab.screen.path.as_deref(), Some(a.as_path()));
        assert!(local.tab.screen.modified);
        assert_eq!(contents(&mut local), "local base");
        local.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut local), "base");
        local.action(Action::Command(Command::Redo)).unwrap();
        // Save does not silently recreate the deleted file.
        let _ = local.action(Action::Save(None));
        saved(&mut local);
        assert!(!a.exists(), "Save recreated the deleted file");
        assert!(local.tab.screen.modified);
        // Save As works.
        let kept = project.join("kept.txt");
        local.action(Action::Save(Some(kept.clone()))).unwrap();
        saved(&mut local);
        assert_eq!(fs::read_to_string(&kept).unwrap(), "local base");
    }

    /// D2: a save in progress for an affected file blocks the delete.
    #[test]
    fn a_save_in_progress_blocks_the_delete() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let folder = root.path().join("f");
        fs::create_dir(&folder).unwrap();
        let a = folder.join("a.txt");
        fs::write(&a, "a").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&a).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        assert!(local.saving.is_some() || !local.saves.is_empty());
        assert_eq!(
            local.start_delete(request(&folder, root.path(), None)),
            DeleteReply::Refused("Wait for a.txt to finish saving.".into())
        );
        assert!(a.exists());
        saved(&mut local);
    }

    /// F11: a peer's in-place save of a file in the folder, paused before
    /// it publishes, blocks the delete, and the saved text survives.
    #[test]
    fn a_peer_save_in_place_blocks_the_delete() {
        use crate::editor::{shared::entries::tests::docs_open_in_two_windows, tests::SaveGate};
        let root = tempfile::tempdir().unwrap();
        let gate = SaveGate::pause_publication();
        let (mut peer, mut local, docs) = docs_open_in_two_windows(root.path(), &gate);
        peer.action(Action::Insert("peer ".into())).unwrap();
        peer.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        let reply = local.start_delete(request(&docs, root.path(), None));
        assert!(
            matches!(&reply, DeleteReply::Refused(message) if message.contains("finish saving")),
            "{reply:?}"
        );
        gate.release();
        saved(&mut peer);
        assert_eq!(fs::read_to_string(docs.join("a.txt")).unwrap(), "peer base");
    }

    /// Counting a wide folder holds one descriptor per level, so it stays
    /// exact under a low descriptor limit (macOS defaults to 256).
    #[test]
    fn counting_a_wide_folder_is_exact() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("wide");
        for n in 0..600 {
            fs::create_dir_all(target.join(format!("p{n}/lib"))).unwrap();
        }
        let total = count(&target, &AtomicBool::new(false), |_| {});
        assert_eq!(
            total,
            Count {
                files: 0,
                folders: 1200,
                ..Count::default()
            }
        );
    }

    /// The editor rechecks the entry before starting: a replaced folder is
    /// refused, not deleted.
    #[test]
    fn start_delete_refuses_a_replaced_entry() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let target = root.path().join("t");
        fs::create_dir(&target).unwrap();
        let confirmed = request(&target, root.path(), None);
        fs::rename(&target, root.path().join("old")).unwrap();
        fs::create_dir(&target).unwrap();
        let mut local = window(&options);
        assert_eq!(
            local.start_delete(confirmed),
            DeleteReply::Refused("t changed. Review Delete again.".into())
        );
        assert!(target.exists());
        assert!(local.deletions.is_empty());
    }

    /// A Save As from a tab outside the target into it blocks the delete,
    /// and a save into a folder being deleted waits for the delete.
    #[test]
    fn saves_into_the_target_block_or_wait() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let folder = root.path().join("f");
        fs::create_dir(&folder).unwrap();
        let inside = folder.join("in.txt");
        fs::write(&inside, "in").unwrap();
        let outside = root.path().join("b.txt");
        fs::write(&outside, "b").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&outside).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        local
            .action(Action::Save(Some(folder.join("new.txt"))))
            .unwrap();
        assert!(local.saving.is_some() || !local.saves.is_empty());
        assert_eq!(
            local.start_delete(request(&folder, root.path(), None)),
            DeleteReply::Refused("Wait for new.txt to finish saving.".into())
        );
        saved(&mut local);
        assert!(folder.join("new.txt").exists());

        // While a deletion of the folder runs, a save into it waits.
        local.open_and_switch(&inside).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("y".into())).unwrap();
        let identity = identify(&folder).unwrap();
        local.deletions.push(Deletion {
            id: 9,
            target: Target::new(&folder, identity),
            name: "f".into(),
            running: Arc::new(Running::default()),
            next: Instant::now() + Duration::from_secs(3600),
        });
        let refused = local.action(Action::Save(None)).unwrap_err();
        assert_eq!(refused.to_string(), "Wait for the delete to finish.");
        assert!(local.saving.is_none() && local.saves.is_empty());
        // So does an export or a remote tab's local copy into it.
        let tab = local.tab.screen.tab.unwrap();
        let refused = local
            .start_export(tab, folder.join("copy.txt"), None, None)
            .unwrap_err();
        assert_eq!(refused.to_string(), "Wait for the delete to finish.");
        assert!(local.export.is_none());
        local.deletions.clear();
    }

    /// F21: Quit waits for a confirmed deletion that is still running, then
    /// finishes once its result is reported.
    #[test]
    fn quit_waits_for_a_running_deletion() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let folder = root.path().join("f");
        fs::create_dir(&folder).unwrap();
        let mut local = window(&options);
        let running = Arc::new(Running::default());
        local.deletions.push(Deletion {
            id: 9,
            target: Target::new(&folder, identify(&folder).unwrap()),
            name: "f".into(),
            running: running.clone(),
            next: Instant::now() + Duration::from_secs(3600),
        });
        local.action(Action::FinishQuit).unwrap();
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            local.poll_background();
            assert!(!local.quit_ready, "quit while the delete runs");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            local.tab.screen.message,
            "Waiting for the delete of f to finish before quitting"
        );
        *running.result.lock().unwrap() = Some(Ok(1));
        settle(&mut local, |local| local.quit_ready);
        assert!(local.deletions.is_empty());
    }

    /// Progress reports from a long deletion leave an unrelated search and
    /// its results alone; only the finished deletion invalidates them.
    #[test]
    fn delete_progress_keeps_the_search() {
        use crate::editor::search::{Operation, SearchRequest};
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let folder = root.path().join("f");
        fs::create_dir(&folder).unwrap();
        let file = root.path().join("a.txt");
        fs::write(&file, "one one").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&file).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let find = SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: crate::search::Query {
                literal: "one".into(),
                ..Default::default()
            },
            replacement: String::new(),
            all: false,
            operation: Operation::First,
            browse: true,
            expected: None,
            folder: None,
            count: None,
        };
        local.action(Action::Search(find)).unwrap();
        settle(&mut local, |local| {
            !local.search.busy() && local.search.status.rows.count == 2
        });
        let identity = identify(&folder).unwrap();
        local.deletions.push(Deletion {
            id: 9,
            target: Target::new(&folder, identity),
            name: "f".into(),
            running: Arc::new(Running::default()),
            next: Instant::now(),
        });
        assert!(local.poll_deletions(), "progress is reported");
        assert_eq!(local.tab.screen.message, "Deleting f… 0 items deleted");
        assert!(local.tab.screen.is_routine());
        assert_eq!(local.search.status.rows.count, 2, "results kept");
        assert!(!local.search.status.message.contains("Cancel"));
        local.deletions.clear();
    }

    /// F26 / T06: two dirty files whose names display alike (a newline and
    /// a literal `�` both show as `�`) are two files: the second
    /// confirmation counts both, and agreeing to lose one does not delete
    /// the other's folder when the other becomes dirty meanwhile.
    #[test]
    fn unsaved_files_with_the_same_label_are_counted_apart() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        let first = docs.join("a\n.txt");
        let second = docs.join("a\u{fffd}.txt");
        fs::write(&first, "1").unwrap();
        fs::write(&second, "2").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&first).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        let DeleteReply::Unsaved(files) = local.start_delete(request(&docs, root.path(), None))
        else {
            panic!("expected the unsaved-edits confirmation");
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].label, "a\u{fffd}.txt in docs");
        let agreed: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
        // A peer dirties the other file before Delete Anyway.
        let mut peer = window(&options);
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        peer.open_and_switch(&second).unwrap();
        settle(&mut peer, |peer| {
            peer.tab.screen.path.as_deref() == Some(second.as_path()) && !peer.tab.screen.loading
        });
        peer.action(Action::Insert("y".into())).unwrap();
        let deadline = crate::test_support::deadline();
        let files = loop {
            match local.start_delete(request(&docs, root.path(), Some(agreed.clone()))) {
                DeleteReply::Unsaved(files) => break files,
                reply => {
                    // The peer publishes its claim as it settles.
                    assert!(Instant::now() < deadline, "{reply:?}");
                    assert_ne!(reply, DeleteReply::Started, "deleted without asking");
                }
            }
            peer.poll_background();
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(first.exists() && second.exists());
        // Starting over with both dirty reports both at once.
        let DeleteReply::Unsaved(files) = local.start_delete(request(&docs, root.path(), None))
        else {
            panic!("expected the unsaved-edits confirmation");
        };
        assert_eq!(files.len(), 2);
        let all: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
        assert_eq!(
            local.start_delete(request(&docs, root.path(), Some(all))),
            DeleteReply::Started
        );
        wait_gone(&docs);
        assert!(local.tab.screen.modified, "the buffer stays in its tab");
    }

    /// F16: deleting a link asks about a dirty tab opened through the same
    /// link under another spelling of its folder.
    #[test]
    fn deleting_a_link_finds_tabs_through_another_folder_spelling() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("real.txt"), "real").unwrap();
        symlink("real.txt", project.join("alias.txt")).unwrap();
        symlink("project", root.path().join("spelled")).unwrap();
        let mut local = window(&options);
        local
            .open_and_switch(&root.path().join("spelled/alias.txt"))
            .unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        let link = project.join("alias.txt");
        let reply = local.start_delete(request(&link, &project, None));
        assert!(
            matches!(reply, DeleteReply::Unsaved(ref files) if files.len() == 1),
            "{reply:?}"
        );
        assert!(fs::symlink_metadata(&link).is_ok());
        assert!(project.join("real.txt").exists());
    }

    /// A dirty tab that reaches a file inside the target through a
    /// symlinked folder still asks for the second confirmation.
    #[test]
    fn unsaved_edits_through_another_path_ask_again() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let folder = root.path().join("f");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        let alias = root.path().join("alias");
        symlink(&folder, &alias).unwrap();
        let mut local = window(&options);
        local.open_and_switch(&alias.join("a.txt")).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("x".into())).unwrap();
        let reply = local.start_delete(request(&folder, root.path(), None));
        assert!(
            matches!(reply, DeleteReply::Unsaved(ref files) if files.len() == 1),
            "{reply:?}"
        );
        assert!(folder.join("a.txt").exists());
    }

    /// C-1: the opened folder reached through a link to its parent (the row
    /// `to_parent/root` below `root/to_parent -> ..`), a folder that holds
    /// it (`up/outer` below `root/up -> ../..`) and the root itself are
    /// never deleted: the request is refused and nothing is removed. The
    /// link is an ordinary entry: deleting it removes only the link.
    #[test]
    fn the_root_cannot_be_deleted_through_a_link() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(fixture.path()).unwrap();
        let options = options(&base);
        let root = base.join("outer/root");
        fs::create_dir_all(root.join("src")).unwrap();
        let file = root.join("src/a.txt");
        fs::write(&file, "base").unwrap();
        symlink("..", root.join("to_parent")).unwrap();
        symlink("../..", root.join("up")).unwrap();
        let mut local = window(&options);
        local.action(Action::OpenFolder(root.clone())).unwrap();
        for alias in [
            root.join("to_parent/root"),
            root.join("up/outer"),
            root.clone(),
        ] {
            assert_eq!(
                local.start_delete(request(&alias, &root, None)),
                DeleteReply::Refused("The folder root cannot be deleted.".into()),
                "{}",
                alias.display()
            );
            assert!(local.deletions.is_empty());
            assert_eq!(fs::read_to_string(&file).unwrap(), "base");
        }
        let link = root.join("to_parent");
        assert_eq!(
            local.start_delete(request(&link, &root, None)),
            DeleteReply::Started
        );
        wait_gone(&link);
        settle(&mut local, |local| local.deletions.is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), "base");
        assert!(base.join("outer").is_dir());
    }
}
