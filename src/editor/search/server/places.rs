//! Where the files are that the server picked, and in which order a walk of the
//! opened folder comes to them.
//!
//! The server walks folders without following links, and names the links. What
//! is worked out here is the rest: which other folders have to be walked,
//! because links lead there, and by which path a walk that follows links comes
//! to each file first. Such a walk goes through each folder once, however many
//! links lead to it.

use super::{PATH_BYTES, leaves_out};
use crate::{
    app::folder::tree,
    editor::search::folder::is_in_git,
    ssh::find::{Spot, Target},
};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::{Component, Path, PathBuf},
};

/// The most that the paths of folders have together that are walked with one
/// command. A program gets no more than about 128 KiB on some systems.
const ARGUMENTS: usize = 32 << 10;

/// The folders that are known, by their full paths.
pub(super) struct Places {
    /// The first one is `/`.
    folders: Vec<Folder>,
    show_hidden: bool,
    /// The full path of the opened folder.
    opened: PathBuf,
    /// The folders that have to be walked, each with the lowest one above it
    /// that can not be listed.
    waiting: BTreeMap<PathBuf, Option<PathBuf>>,
}

#[derive(Default)]
struct Folder {
    /// The number of the folder that it is in, and its name there.
    parent: usize,
    name: OsString,
    entries: HashMap<OsString, Entry>,
    /// A walk of the server starts here.
    is_start: bool,
    /// The walk of [`InOrder`] has been here.
    is_done: bool,
}

struct Entry {
    kind: Kind,
    /// A walk of the folder comes to it. Otherwise it is only on the way to
    /// another folder.
    is_met: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Kind {
    /// A file that can hold the text, or a link to one.
    File,
    Folder(usize),
    /// A link to this folder.
    Link(usize),
}

/// The names in a full path.
fn names(path: &Path) -> impl Iterator<Item = OsString> {
    path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_owned()),
        _ => None,
    })
}

impl Places {
    pub(super) fn new(opened: &Path, show_hidden: bool) -> Self {
        Self {
            folders: vec![Folder::default()],
            show_hidden,
            opened: opened.to_owned(),
            waiting: BTreeMap::from([(opened.to_owned(), None)]),
        }
    }

    /// The folders to walk next, some at a time. None when all is known.
    pub(super) fn next(&mut self) -> Vec<PathBuf> {
        let mut next = Vec::new();
        let mut bytes = 0;
        // One that holds others comes before these.
        while bytes < ARGUMENTS
            && let Some((path, closed)) = self.waiting.pop_first()
        {
            if !self.is_walked(&path, closed.as_deref()) {
                let folder = self.folder(&path);
                self.folders[folder].is_start = true;
                bytes += path.as_os_str().len();
                next.push(path);
            }
        }
        next
    }

    /// Whether a walk comes to the folder with this full path that has started
    /// already. It does not get past the folder `closed`.
    fn is_walked(&self, path: &Path, closed: Option<&Path>) -> bool {
        let mut folder = Some(0);
        let mut is_walked = self.folders[0].is_start;
        let mut above = PathBuf::from("/");
        for name in names(path) {
            is_walked &= closed != Some(&above) && !leaves_out(&name, self.show_hidden);
            folder =
                folder.and_then(
                    |folder| match self.folders[folder].entries.get(&name)?.kind {
                        Kind::Folder(folder) => Some(folder),
                        _ => None,
                    },
                );
            is_walked |= folder.is_some_and(|folder| self.folders[folder].is_start);
            above.push(name);
        }
        is_walked
    }

    /// The number of the folder with this full path.
    fn folder(&mut self, path: &Path) -> usize {
        names(path).fold(0, |folder, name| self.folder_in(folder, name, false))
    }

    /// The number of the folder with this name in another one.
    fn folder_in(&mut self, parent: usize, name: OsString, is_met: bool) -> usize {
        let next = self.folders.len();
        let entry = self.folders[parent].entries.entry(name.clone());
        let entry = entry.or_insert(Entry {
            kind: Kind::Folder(next),
            is_met: false,
        });
        entry.is_met |= is_met;
        if let Kind::Folder(folder) = entry.kind
            && folder != next
        {
            return folder;
        }
        // It was something else a moment ago, or was not known.
        entry.kind = Kind::Folder(next);
        self.folders.push(Folder {
            parent,
            name,
            ..Folder::default()
        });
        next
    }

    /// Note something that a walk came to. False when that is known already.
    fn meet(&mut self, spot: Spot, kind: Kind) -> bool {
        let start = self.folder(spot.root);
        let above = spot.name.parent().unwrap_or(Path::new(""));
        let folder = names(above).fold(start, |at, name| self.folder_in(at, name, true));
        let Some(name) = spot.name.file_name() else {
            return false;
        };
        let entry = Entry { kind, is_met: true };
        let before = self.folders[folder].entries.insert(name.to_owned(), entry);
        before.is_none_or(|before| before.kind != kind)
    }

    /// Whether this file is known already.
    pub(super) fn has_file(&mut self, spot: Spot) -> bool {
        let folder = self.folder(&spot.root.join(spot.name.parent().unwrap_or(Path::new(""))));
        let name = spot.name.file_name();
        name.and_then(|name| self.folders[folder].entries.get(name))
            .is_some_and(|entry| entry.kind == Kind::File && entry.is_met)
    }

    /// Note a file, or a link to one. False when it is known already.
    pub(super) fn add_file(&mut self, spot: Spot) -> bool {
        self.meet(spot, Kind::File)
    }

    /// Note a link to a folder. False when it is known already.
    pub(super) fn add_link(&mut self, spot: Spot, target: Target) -> bool {
        if is_in_git(target.real, Some(&self.opened)) {
            return false;
        }
        let folder = self.folder(target.real);
        if !self.is_walked(target.real, target.closed) {
            let closed = target.closed.map(Path::to_owned);
            self.waiting.insert(target.real.to_owned(), closed);
        }
        self.meet(spot, Kind::Link(folder))
    }

    /// The files, as a walk of the opened folder comes to them that follows
    /// links. The path of the opened folder can be another one here, with
    /// links on the way.
    pub(super) fn in_order(mut self, opened: &Path) -> InOrder {
        // A slash comes between the two.
        let room = PATH_BYTES.saturating_sub(opened.as_os_str().len() + 1);
        let opened = self.folder(&self.opened.clone());
        let mut files = InOrder {
            room,
            folders: self.folders,
            levels: Vec::new(),
        };
        files.enter(opened, PathBuf::new());
        files
    }
}

/// See [`Places::in_order`].
pub(super) struct InOrder {
    folders: Vec<Folder>,
    /// The folders that the walk is in.
    levels: Vec<Level>,
    /// How long the way to a folder can be.
    room: usize,
}

struct Level {
    folder: usize,
    /// Its path in the opened folder.
    relative: PathBuf,
    entries: std::vec::IntoIter<(OsString, Kind)>,
}

/// What the walk came to.
pub(super) struct Reached {
    /// Its path in the opened folder.
    pub(super) relative: PathBuf,
    /// The full path of a file, without links on the way. Nothing for a folder
    /// that is not entered because the way there is too long.
    pub(super) path: Option<PathBuf>,
}

impl InOrder {
    fn enter(&mut self, at: usize, relative: PathBuf) {
        let folder = &mut self.folders[at];
        folder.is_done = true;
        let entries = std::mem::take(&mut folder.entries).into_iter();
        let met = entries.filter_map(|(name, entry)| entry.is_met.then_some((name, entry.kind)));
        let mut entries: Vec<_> = met.collect();
        entries.sort_by_cached_key(|(name, kind)| tree::sort_key(*kind != Kind::File, name));
        self.levels.push(Level {
            folder: at,
            relative,
            entries: entries.into_iter(),
        });
    }

    fn full_path(&self, mut folder: usize) -> PathBuf {
        let mut names = Vec::new();
        while folder != 0 {
            names.push(&self.folders[folder].name);
            folder = self.folders[folder].parent;
        }
        let mut path = PathBuf::from("/");
        path.extend(names.into_iter().rev());
        path
    }
}

impl Iterator for InOrder {
    type Item = Reached;

    fn next(&mut self) -> Option<Reached> {
        loop {
            let level = self.levels.last_mut()?;
            let Some((name, kind)) = level.entries.next() else {
                self.levels.pop();
                continue;
            };
            let relative = level.relative.join(&name);
            let folder = level.folder;
            let path = match kind {
                Kind::File => Some(self.full_path(folder).join(name)),
                Kind::Folder(next) | Kind::Link(next) if self.folders[next].is_done => continue,
                Kind::Folder(next) | Kind::Link(next) => {
                    if relative.as_os_str().len() < self.room {
                        self.enter(next, relative);
                        continue;
                    }
                    None
                }
            };
            return Some(Reached { relative, path });
        }
    }
}
