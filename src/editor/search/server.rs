//! The Current session search of the unopened files of a folder on a server.
//!
//! The rules are those of the walk of a local folder (see
//! [`folder`](super::folder)): the same files are left out, each file is read
//! once and matched by ede, and the results come in tree order. What differs is
//! how the search comes to the files, because reading one over a connection
//! takes long:
//!
//! - Where the server has a `find` and a `grep` of use, they name the files
//!   that can have a match (see [`crate::ssh::find`]), and only those are read.
//! - Otherwise the search walks the folder over file transfer and reads every
//!   file.
//!
//! Two paths lead to the same file or folder when the server gives the same
//! full path for them. It gives no number that identifies a file. A link is
//! followed however many other links it leads through, as the side panel does
//! on a server.

mod places;

use super::folder::{
    Cut, Left, Limit, Outcome, Scan, Scope, Search, Way, is_binary_start, is_in_git, lock,
    search_text, text_of,
};
use crate::{
    app::folder::tree::{self, Identity, Kind},
    document::Error,
    search::Query,
    ssh::{
        files::{self, Attributes, Files, Name, Step},
        find::{Found, Pick, Picked},
    },
};
use places::{Places, Reached};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// How many files are read at a time.
const READS: usize = 4;
/// How many files are looked at together before they are read.
const TOGETHER: usize = 128;
/// How long the walk collects files before it reads those that it has.
const COLLECT: Duration = Duration::from_millis(250);
/// How many folders are listed at a time.
const FOLDERS: usize = 16;
/// The most that the paths of the picked files can have together.
const PICKED_BYTES: usize = 8 << 20;
/// No program goes a way that is as long as this. A search does not either,
/// because the ways through links to folders have no end.
const PATH_BYTES: usize = 4096;
/// How many names in the opened folder have to show whether it is the same one
/// for the programs of the server.
const NAMES: usize = 50;
/// How often a file is read that changes meanwhile.
const TRIES: usize = 3;
/// How much is read at a time of a file whose size is not known.
const PIECE: usize = 64 << 10;

impl Scan {
    /// As [`Scan::start`], for a folder on the server that has these `files`.
    pub(super) fn on_server(
        files: Files,
        scope: Scope,
        query: &Query,
        open: Vec<PathBuf>,
        limits: super::folder::Limits,
    ) -> Result<Self, Error> {
        let literal = query.compile()?;
        let query = query.clone();
        Self::spawn(literal, limits, Way::Picking, move |search| {
            let mut far = Far {
                files,
                scope,
                query,
                open: open.into_iter().collect(),
                seen: HashSet::new(),
                root: PathBuf::new(),
                search,
            };
            match far.run() {
                // `Stopped` is what the user wants.
                Ok(()) | Err(files::Error::Stopped) => {}
                Err(files::Error::Gone) => lock(&far.search.progress).cut = Some(Cut::During),
                Err(error) => far.search.fail(&far.scope.root, &reason(&error)),
            }
        })
    }
}

/// The scan of one folder on a server, on its thread.
struct Far {
    files: Files,
    scope: Scope,
    query: Query,
    /// The files that are open in tabs, by the paths of the tabs and by the
    /// full paths that these lead to.
    open: HashSet<PathBuf>,
    /// The full paths of the files that were searched.
    seen: HashSet<PathBuf>,
    /// The full path of the opened folder.
    root: PathBuf,
    search: Search,
}

/// A file that the search has come to.
struct Candidate {
    /// Its path in the opened folder.
    relative: PathBuf,
    what: What,
}

enum What {
    /// It was named by a program of the server, by this path without links on
    /// the way.
    Named(PathBuf),
    File {
        real: PathBuf,
        size: u64,
    },
    Left(Left),
}

/// An entry of a folder that is being walked.
struct Entry {
    name: OsString,
    kind: Kind,
    size: Option<u64>,
    /// Where a link leads to.
    target: Option<Result<PathBuf, ()>>,
}

/// A folder that is being walked.
struct Level {
    relative: PathBuf,
    real: PathBuf,
    entries: std::vec::IntoIter<Entry>,
    /// It has more entries than the search can use.
    is_cut: bool,
}

/// What was read of a folder.
#[derive(Default)]
struct Listed {
    entries: Vec<Entry>,
    is_cut: bool,
}

type Listing = [Result<Listed, files::Error>];

/// The place of an entry: that of its folder, and its own in there.
type Place = (usize, usize);

fn entry(all: &mut Listing, (at, entry): Place) -> Option<&mut Entry> {
    all[at].as_mut().ok()?.entries.get_mut(entry)
}

impl Entry {
    /// The full path of what this is, in a folder with the full path `folder`.
    fn real(&self, folder: &Path) -> Result<PathBuf, ()> {
        let own = || Ok(folder.join(&self.name));
        self.target.clone().unwrap_or_else(own)
    }
}

impl Level {
    fn new((relative, real): (PathBuf, PathBuf), listed: Listed) -> Self {
        Self {
            relative,
            real,
            entries: listed.entries.into_iter(),
            is_cut: listed.is_cut,
        }
    }

    /// The full paths of the folders that the walk comes to next.
    fn folders(&self) -> impl Iterator<Item = PathBuf> {
        let entries = self.entries.as_slice().iter();
        let folders = entries.take_while(|entry| entry.kind == Kind::Folder);
        folders.filter_map(|entry| entry.real(&self.real).ok())
    }
}

/// A file of this size, if the server says how large it is.
fn file(real: PathBuf, size: Option<u64>) -> What {
    match size {
        Some(size) if size > 0 || !gives_no_answer(&real) => What::File { real, size },
        _ => What::Left(Left::Unreadable),
    }
}

/// Whether whoever reads this file, which has no bytes, can wait until something
/// happens in the system. The file transfer would answer nothing else meanwhile.
/// See also `ENDLESS` in [`crate::ssh::find`].
fn gives_no_answer(real: &Path) -> bool {
    let name = real.file_name().unwrap_or_default().as_bytes();
    name == b"kmsg"
        || name == b"revision" && real.starts_with("/sys")
        || name.starts_with(b"trace_pipe")
}

fn reason(error: &files::Error) -> String {
    match error {
        files::Error::NoSuchFile => tree::NOT_FOUND.into(),
        error => error.to_string(),
    }
}

fn kind(attributes: &Attributes) -> Kind {
    if attributes.is_folder() {
        Kind::Folder
    } else if attributes.is_file() {
        Kind::File
    } else {
        Kind::Special
    }
}

/// Whether the search has nothing to do with an entry of this name.
fn leaves_out(name: &OsStr, show_hidden: bool) -> bool {
    name == ".git" || !show_hidden && name.as_bytes().first() == Some(&b'.')
}

/// Whether an answer is about one path only, so that the search goes on.
fn is_about_one(error: &files::Error) -> bool {
    !matches!(error, files::Error::Gone | files::Error::Stopped)
}

/// How many bytes of names and paths a walk may still take. A server can name
/// more and more without end.
struct Room(Cell<usize>);

impl Room {
    /// Nothing fits any more after something that did not.
    fn takes(&self, bytes: usize) -> bool {
        let left = self.0.get().checked_sub(bytes);
        self.0.set(left.unwrap_or(0));
        left.is_some()
    }
}

impl Far {
    fn run(&mut self) -> Result<(), files::Error> {
        let cancel = self.search.cancel.clone();
        let stop = &|| cancel.is_cancelled();
        self.root = self.files.resolve(&self.scope.root, stop)?;
        if !self.files.look_through(&self.root, stop)?.is_folder() {
            self.search.fail(&self.scope.root, "Not a folder");
            return Ok(());
        }
        let open: Vec<_> = self.open.iter().cloned().collect();
        let mut resolved = |_: usize, real: Result<PathBuf, _>| self.open.extend(real);
        self.files.resolve_all(&open, &mut resolved, stop)?;

        match self.pick(stop)? {
            Some((places, limited)) => {
                lock(&self.search.progress).way = Way::Picked;
                self.search_picked(places, limited, stop)
            }
            None => {
                lock(&self.search.progress).way = Way::Every;
                self.walk(stop)
            }
        }
    }

    /// Have the server pick the files, up to a limit. Nothing when it can not.
    fn pick(&self, stop: files::Stop) -> Result<Option<(Places, Option<Limit>)>, files::Error> {
        let commands = self.files.commands();
        if !commands.can_pick(stop)? {
            return Ok(None);
        }
        let mut names = Vec::new();
        let mut take = |name: Name| {
            names.push(name.name);
            names.len() < NAMES
        };
        match self.files.list(&self.root, &mut take, stop) {
            // It is told below.
            Err(error) if is_about_one(&error) => {}
            listed => listed?,
        }
        let picker = commands.picker(&Pick {
            folder: &self.root,
            names: &names,
            show_hidden: self.scope.show_hidden,
            largest: self.search.limits.size,
            literal: &self.query.literal,
            match_case: self.query.match_case,
        });
        let Some(mut picker) = picker else {
            return Ok(None);
        };
        let most = self.search.limits.files;
        let mut places = Places::new(&self.root, self.scope.show_hidden);
        let (mut files, mut links, mut bytes) = (0, 0, 0);
        let mut limited = None;
        let mut is_part = false;
        loop {
            let folders = places.next();
            if folders.is_empty() {
                break;
            }
            let mut take = |found: Found| {
                match found {
                    Found::File(spot) if files == most || bytes > PICKED_BYTES => {
                        return places.has_file(spot);
                    }
                    Found::File(spot) => {
                        if places.add_file(spot) {
                            files += 1;
                            bytes += spot.name.as_os_str().len();
                        }
                    }
                    Found::Link(spot, target) => links += u64::from(places.add_link(spot, target)),
                }
                links <= most
            };
            match picker.walk(&folders, &mut take, stop)? {
                Picked::All => {}
                Picked::Part => {
                    is_part = true;
                    // Unless that is because the connection has ended.
                    self.files.look_through(&self.root, stop)?;
                    break;
                }
                Picked::Enough => {
                    limited = Some(Limit::Picked(files));
                    break;
                }
                Picked::Unable => return Ok(None),
                Picked::Stopped if stop() => return Err(files::Error::Stopped),
                Picked::Stopped => return Err(files::Error::Gone),
            }
        }
        let unread = picker.unread();
        if files == 0 && (unread != 0 || is_part) {
            // The opened folder can be what could not be read.
            self.files.list(&self.root, &mut |_| false, stop)?;
        }
        let mut progress = lock(&self.search.progress);
        progress.unread = unread;
        progress.is_part = is_part;
        drop(progress);
        Ok(Some((places, limited)))
    }

    fn search_picked(
        &mut self,
        places: Places,
        limited: Option<Limit>,
        stop: files::Stop,
    ) -> Result<(), files::Error> {
        let mut candidates = places
            .in_order(&self.scope.root)
            .map(|Reached { relative, path }| Candidate {
                relative,
                what: path.map_or(What::Left(Left::Unreadable), What::Named),
            });
        loop {
            let next: Vec<_> = candidates.by_ref().take(TOGETHER).collect();
            if next.is_empty() {
                self.search.complete(limited);
                return Ok(());
            }
            if !self.examine(next, stop)? {
                return Ok(());
            }
        }
    }

    /// Search these files, which come next in tree order. False when the scan
    /// has ended.
    fn examine(
        &mut self,
        mut candidates: Vec<Candidate>,
        stop: files::Stop,
    ) -> Result<bool, files::Error> {
        self.look(&mut candidates, stop)?;
        candidates.retain(|candidate| {
            let What::File { real, .. } = &candidate.what else {
                // Nothing was found there, so it has gone meanwhile.
                return !matches!(candidate.what, What::Named(_));
            };
            let path = self.scope.root.join(&candidate.relative);
            // Open in a tab, where the tab search covers it, or already
            // searched at an earlier path, or one of Git's own files.
            !self.open.contains(&path)
                && !self.open.contains(real)
                && !is_in_git(real, Some(&self.root))
                && self.seen.insert(real.clone())
        });
        let examined = lock(&self.search.progress).examined;
        let room = self.search.limits.files.saturating_sub(examined);
        let is_limited = candidates.len() as u64 > room;
        candidates.truncate(usize::try_from(room).unwrap_or(usize::MAX));
        if !self.read_all(&candidates, stop)? {
            return Ok(false);
        }
        if is_limited {
            self.search.complete(Some(Limit::Walked));
        }
        Ok(!is_limited)
    }

    /// Learn about the files that a program of the server has named.
    fn look(&self, candidates: &mut [Candidate], stop: files::Stop) -> Result<(), files::Error> {
        let named = candidates.iter().enumerate();
        let named = named.filter_map(|(at, candidate)| match &candidate.what {
            What::Named(path) => Some((at, path.clone())),
            _ => None,
        });
        let (named, paths): (Vec<_>, Vec<_>) = named.unzip();
        let mut real: Vec<_> = paths.iter().map(|_| None).collect();
        let mut resolved = |at: usize, found: Result<PathBuf, _>| real[at] = found.ok();
        self.files.resolve_all(&paths, &mut resolved, stop)?;
        let mut found = |at: usize, found: Result<Attributes, _>| {
            let what = &mut candidates[named[at]].what;
            match (found, real[at].take()) {
                (Ok(found), Some(real)) if found.is_file() => *what = file(real, found.size),
                // Something else by now.
                (Ok(_), _) => *what = What::Left(Left::Special),
                (Err(files::Error::NoSuchFile), _) => {}
                (Err(_), _) => *what = What::Left(Left::Unreadable),
            }
        };
        self.files.look_through_all(&paths, &mut found, stop)
    }

    /// Read these files, some at a time, and publish what they have in their
    /// order. False when the scan has ended.
    fn read_all(&self, candidates: &[Candidate], stop: files::Stop) -> Result<bool, files::Error> {
        let next = AtomicUsize::new(0);
        let is_over = AtomicBool::new(false);
        let cancel = &self.search.cancel;
        let stop_reading = || is_over.load(Ordering::Relaxed) || cancel.is_cancelled();
        let (to, from) = mpsc::channel();
        let work = |to: mpsc::Sender<_>| {
            while !is_over.load(Ordering::Relaxed)
                && let at = next.fetch_add(1, Ordering::Relaxed)
                && let Some(candidate) = candidates.get(at)
                && to
                    .send((at, self.read(at, candidate, &stop_reading)))
                    .is_ok()
            {}
        };
        let mut result = Ok(true);
        thread::scope(|scope| {
            for _ in 0..READS.min(candidates.len()) {
                let to = to.clone();
                scope.spawn(|| work(to));
            }
            drop(to);
            let mut early = HashMap::new();
            let mut due = 0;
            for (at, outcome) in from {
                early.insert(at, outcome);
                while result.as_ref().is_ok_and(|goes_on| *goes_on)
                    && let Some(outcome) = early.remove(&due)
                {
                    due += 1;
                    result = outcome.map(|outcome| self.search.publish(outcome));
                    if !matches!(result, Ok(true)) {
                        is_over.store(true, Ordering::Relaxed);
                    }
                }
            }
        });
        if stop() {
            return Err(files::Error::Stopped);
        }
        result
    }

    /// Read and search the file at this place among those that are read together.
    fn read(
        &self,
        at: usize,
        candidate: &Candidate,
        stop: files::Stop,
    ) -> Result<Outcome, files::Error> {
        let (real, mut size) = match &candidate.what {
            What::File { real, size } => (real, *size),
            What::Left(left) => return Ok(Outcome::Skipped(*left)),
            What::Named(_) => return Ok(Outcome::Covered),
        };
        let limits = &self.search.limits;
        for _ in 0..TRIES {
            if size > limits.size {
                return Ok(Outcome::Skipped(Left::Large));
            }
            self.files.step(Step::Search(at))?;
            let mut bytes = vec![0; usize::try_from(size).expect("a small file")];
            let (mut got, mut is_binary) = (0, false);
            let mut take = |place: u64, piece: &[u8]| {
                let place = usize::try_from(place).expect("a small file");
                bytes[place..place + piece.len()].copy_from_slice(piece);
                got += piece.len();
                is_binary = place == 0 && is_binary_start(piece);
                match is_binary {
                    // The rest of it does not have to come.
                    true => Err(io::ErrorKind::InvalidData.into()),
                    false => Ok(()),
                }
            };
            let read = self.files.read(real, size, &mut take, stop);
            if is_binary {
                return Ok(Outcome::Skipped(Left::Binary));
            }
            match read {
                Err(error) if is_about_one(&error) => {
                    return Ok(Outcome::Skipped(Left::Unreadable));
                }
                Err(error) => return Err(error),
                Ok(true) => return Ok(self.search_file(candidate, real, bytes)),
                Ok(false) => {}
            }
            let now = match self.files.look_through(real, stop) {
                Ok(found) if found.is_file() => Some(found.size.unwrap_or(u64::MAX)),
                Err(error) if !is_about_one(&error) => return Err(error),
                _ => None,
            };
            match now {
                Some(now) if now == size => return self.read_to_end(candidate, real, stop),
                // A file that has grown is searched as it was.
                _ if got as u64 == size => return Ok(self.search_file(candidate, real, bytes)),
                Some(now) => size = now,
                None => break,
            }
        }
        Ok(Outcome::Skipped(Left::Unreadable))
    }

    /// The same for a file that does not have the size that the server says, as
    /// those that a system makes while they are read.
    fn read_to_end(
        &self,
        candidate: &Candidate,
        real: &Path,
        stop: files::Stop,
    ) -> Result<Outcome, files::Error> {
        let mut bytes = Vec::new();
        let mut read = || {
            let file = self.files.open(real, stop)?;
            while bytes.len() as u64 <= self.search.limits.size {
                let (piece, _) = file.read(bytes.len() as u64, PIECE, 0, stop)?;
                if piece.is_empty() {
                    break;
                }
                bytes.extend(piece);
            }
            Ok(())
        };
        match read() {
            Err(error) if is_about_one(&error) => Ok(Outcome::Skipped(Left::Unreadable)),
            Err(error) => Err(error),
            Ok(()) if bytes.len() as u64 > self.search.limits.size => {
                Ok(Outcome::Skipped(Left::Large))
            }
            Ok(()) => Ok(self.search_file(candidate, real, bytes)),
        }
    }

    fn search_file(&self, candidate: &Candidate, real: &Path, bytes: Vec<u8>) -> Outcome {
        let search = &self.search;
        let text = match text_of(bytes) {
            Ok(text) => text,
            Err(left) => return Outcome::Skipped(left),
        };
        // The files before this one can leave less room, but no more.
        let rows = search.rows_left();
        let Some(found) = search_text(&search.literal, &text, rows, &search.cancel) else {
            return Outcome::Cancelled;
        };
        let path = self.scope.root.join(&candidate.relative);
        let identity = Identity::There(real.to_owned());
        Outcome::Searched(found.of_file(&path, &candidate.relative, identity))
    }

    /// Search what the walk has come to, and end it, because there is more than
    /// the search can use.
    fn cut(&mut self, waiting: Vec<Candidate>, stop: files::Stop) -> Result<(), files::Error> {
        if self.examine(waiting, stop)? {
            self.search.complete(Some(Limit::Names));
        }
        Ok(())
    }

    /// Walk the folder in tree order and search every file.
    fn walk(&mut self, stop: files::Stop) -> Result<(), files::Error> {
        let room = Room(Cell::new(self.search.limits.names));
        let root = (PathBuf::new(), self.root.clone());
        let mut listed = self.list(std::slice::from_ref(&root.1), &room, stop)?;
        let listed = listed.remove(0)?;
        let mut walked = HashSet::from([root.1.clone()]);
        let mut stack = vec![Level::new(root, listed)];
        // Folders that were listed before the walk came to them.
        let mut ahead = HashMap::new();
        let mut waiting = Vec::new();
        let mut since = Instant::now();
        while let Some(level) = stack.last_mut() {
            if stop() {
                return Err(files::Error::Stopped);
            }
            let is_long = since.elapsed() >= COLLECT && !waiting.is_empty();
            if (waiting.len() >= TOGETHER || is_long)
                && !self.examine(std::mem::take(&mut waiting), stop)?
            {
                return Ok(());
            }
            if waiting.is_empty() {
                since = Instant::now();
            }
            let Some(entry) = level.entries.next() else {
                if level.is_cut {
                    return self.cut(waiting, stop);
                }
                stack.pop();
                continue;
            };
            let relative = level.relative.join(&entry.name);
            let Ok(real) = entry.real(&level.real) else {
                let what = What::Left(Left::Unreadable);
                waiting.push(Candidate { relative, what });
                continue;
            };
            // The paths of the files and of the folders are kept.
            if !room.takes(real.as_os_str().len()) {
                return self.cut(waiting, stop);
            }
            match entry.kind {
                Kind::Folder => {
                    if is_in_git(&real, Some(&self.root)) || walked.contains(&real) {
                        continue;
                    }
                    let way = self.scope.root.join(&relative);
                    if way.as_os_str().len().max(real.as_os_str().len()) >= PATH_BYTES {
                        let what = What::Left(Left::Unreadable);
                        waiting.push(Candidate { relative, what });
                        continue;
                    }
                    walked.insert(real.clone());
                    if !ahead.contains_key(&real) {
                        let mut wanted = vec![real.clone()];
                        let later = stack.iter().rev().flat_map(Level::folders);
                        let later = later.filter(|real| {
                            !walked.contains(real)
                                && !ahead.contains_key(real)
                                && !is_in_git(real, Some(&self.root))
                        });
                        wanted.extend(later.take(FOLDERS - 1));
                        let listed = self.list(&wanted, &room, stop)?;
                        ahead.extend(wanted.into_iter().zip(listed));
                    }
                    match ahead.remove(&real) {
                        Some(Ok(listed)) => stack.push(Level::new((relative, real), listed)),
                        _ => lock(&self.search.progress).skipped.unreadable += 1,
                    }
                }
                Kind::File => waiting.push(Candidate {
                    relative,
                    what: file(real, entry.size),
                }),
                Kind::Special => waiting.push(Candidate {
                    relative,
                    what: What::Left(Left::Special),
                }),
            }
        }
        if self.examine(waiting, stop)? {
            self.search.complete(None);
        }
        Ok(())
    }

    /// List these folders at once, each in tree order.
    fn list(
        &self,
        folders: &[PathBuf],
        room: &Room,
        stop: files::Stop,
    ) -> Result<Vec<Result<Listed, files::Error>>, files::Error> {
        let all = folders.iter().map(|_| Ok(Listed::default()));
        let all = RefCell::new(all.collect::<Vec<_>>());
        // The entries that the listing does not tell enough of, and the links.
        let (unknown, links) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let mut each = |at: usize, name: files::Name| {
            let has_room = room.takes(name.name.len() + size_of::<Entry>());
            if has_room && leaves_out(&name.name, self.scope.show_hidden) {
                return true;
            }
            let mut all = all.borrow_mut();
            let Ok(listed) = &mut all[at] else {
                return false;
            };
            listed.is_cut = !has_room || listed.entries.len() as u64 > self.search.limits.files;
            if listed.is_cut {
                return false;
            }
            let place = (at, listed.entries.len());
            if name.attributes.mode.is_none() {
                unknown.borrow_mut().push(place);
            } else if name.attributes.is_link() {
                links.borrow_mut().push(place);
            }
            listed.entries.push(Entry {
                name: name.name,
                kind: kind(&name.attributes),
                size: name.attributes.size,
                target: None,
            });
            true
        };
        let mut done = |at: usize, ended: Result<(), files::Error>| {
            if let Err(error) = ended {
                all.borrow_mut()[at] = Err(error);
            }
        };
        self.files.list_all(folders, &mut each, &mut done, stop)?;
        let mut all = all.into_inner();
        let (mut unknown, mut links) = (unknown.into_inner(), links.into_inner());
        unknown.retain(|(at, _)| all[*at].is_ok());
        links.retain(|(at, _)| all[*at].is_ok());

        let path = |all: &mut Listing, place: &Place| {
            let entry = entry(all, *place).map(|entry| &entry.name);
            folders[place.0].join(entry.expect("only the listed ones are left"))
        };
        let paths: Vec<_> = unknown.iter().map(|it| path(&mut all, it)).collect();
        let mut found = |at: usize, found: Result<Attributes, _>| {
            let Some(entry) = entry(&mut all, unknown[at]) else {
                return;
            };
            match found {
                Ok(found) if found.is_link() => links.push(unknown[at]),
                Ok(found) => (entry.kind, entry.size) = (kind(&found), found.size),
                Err(_) => entry.target = Some(Err(())),
            }
        };
        self.files.look_all(&paths, &mut found, stop)?;

        let paths: Vec<_> = links.iter().map(|it| path(&mut all, it)).collect();
        let mut found = |at: usize, found: Result<Attributes, _>| {
            if let Some(entry) = entry(&mut all, links[at]) {
                // Until it is known where it leads.
                entry.target = Some(Err(()));
                if let Ok(found) = found {
                    (entry.kind, entry.size) = (kind(&found), found.size);
                    if entry.kind == Kind::Special {
                        // Nobody reads it, so that is all there is to know.
                        entry.target = None;
                    }
                }
            }
        };
        self.files.look_through_all(&paths, &mut found, stop)?;
        let mut resolved = |at: usize, real: Result<PathBuf, _>| {
            if let (Some(entry), Ok(real)) = (entry(&mut all, links[at]), real)
                // Nothing is there, or nothing to read.
                && entry.kind != Kind::Special
                && real.as_os_str().len() < PATH_BYTES
                && room.takes(real.as_os_str().len())
            {
                entry.target = Some(Ok(real));
            }
        };
        self.files.resolve_all(&paths, &mut resolved, stop)?;
        for listed in all.iter_mut().flatten() {
            let key = |entry: &Entry| tree::sort_key(entry.kind == Kind::Folder, &entry.name);
            listed.entries.sort_by_cached_key(key);
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::super::folder::{Hit, Limits, Progress, Skipped};
    use super::*;
    use crate::{
        ssh::{address, files::tests::Remote},
        test_support::deadline,
    };
    use std::{fs, os::unix::fs::symlink, sync::Arc};

    /// Only file transfer.
    const NO_COMMANDS: &str = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";

    /// A server with commands, one without, and one with the commands of
    /// BusyBox if that is there.
    fn each_kind() -> Option<Vec<(Remote, Way)>> {
        let commands = Remote::with_programs()?;
        let transfer = Remote::with(|_| NO_COMMANDS.into())?;
        let mut servers = vec![(commands, Way::Picked), (transfer, Way::Every)];
        if let Some(busybox) = busybox() {
            let small = Remote::with_programs()?;
            for name in ["find", "grep", "sh"] {
                small.program(name, &format!("exec {busybox} {name} \"$@\""));
            }
            servers.push((small, Way::Picked));
        }
        Some(servers)
    }

    fn busybox() -> Option<&'static str> {
        let places = ["/bin/busybox", "/usr/bin/busybox"];
        let found = places.into_iter().find(|path| fs::exists(path).unwrap());
        if found.is_none() {
            eprintln!("Skipped in part: busybox is missing");
        }
        found
    }

    fn query(literal: &str) -> Query {
        Query {
            literal: literal.into(),
            match_case: true,
            whole_word: false,
        }
    }

    /// What to search, and how.
    #[derive(Clone)]
    struct Wanted {
        root: PathBuf,
        show_hidden: bool,
        open: Vec<PathBuf>,
        limits: Limits,
    }

    impl Wanted {
        fn all_in(root: &Path) -> Self {
            Self {
                root: root.to_owned(),
                show_hidden: true,
                open: Vec::new(),
                limits: Limits::default(),
            }
        }

        fn start(&self, query: &Query, remote: Option<&Remote>) -> Scan {
            let server = remote.map(|_| address::Server::picked("web1", address::Kind::Target));
            let scope = Scope {
                root: self.root.clone(),
                show_hidden: self.show_hidden,
                server,
            };
            let (open, limits) = (self.open.clone(), self.limits.clone());
            match remote {
                Some(remote) => Scan::on_server(remote.files(), scope, query, open, limits),
                None => Scan::start(scope, query, open, limits),
            }
            .unwrap()
        }

        fn on(&self, remote: &Remote, query: &Query) -> Progress {
            finish(self.start(query, Some(remote)))
        }

        fn here(&self, query: &Query) -> Progress {
            finish(self.start(query, None))
        }
    }

    fn finish(mut scan: Scan) -> Progress {
        scan.wait();
        scan.read(|progress| Progress {
            files: progress.files.clone(),
            error: progress.error.clone(),
            ..*progress
        })
    }

    fn labels(progress: &Progress) -> Vec<&str> {
        progress.files.iter().map(|file| &*file.label).collect()
    }

    type Found = (PathBuf, Arc<str>, u64, Vec<Hit>);

    fn found(progress: &Progress) -> Vec<Found> {
        let files = progress.files.iter();
        files
            .map(|file| {
                let hits = file.hits.clone();
                (file.path.clone(), file.label.clone(), file.count, hits)
            })
            .collect()
    }

    /// The folder of the checks: something of each kind that is found and of
    /// each that is left out.
    fn make_tree(remote: &Remote) -> PathBuf {
        let root = remote.path("it's $(touch x) here");
        let write = |name: &str, text: &[u8]| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("b/inner/deep.txt", b"a needle\r\nNeedles, needle\n");
        write("b/file.txt", b"\tneedle it's $(reboot) \\ x");
        write("B2/one", b"needle\nneedle");
        write("A/x.txt", "ne\u{e9}dle N\u{c9}DLE needle".as_bytes());
        write("fold/letters", "\u{212a}\u{17f} ks KS".as_bytes());
        write("fold/only", "\u{212a}\u{17f}".as_bytes());
        write("line\nbreak", b"needle");
        write("none.txt", b"nothing");
        write(".hidden", b"needle");
        write(".config/inside", b"needle");
        write(".git/config", b"needle");
        write("sub/.git", b"gitdir: needle");
        write("sub/z", b"needle");
        write("binary", b"needle\0");
        write("late", &[b"needle".repeat(2000), vec![0]].concat());
        write("latin1", b"needle \xe9");
        write("bom.txt", "\u{feff}x needle".as_bytes());
        write("empty", b"");
        let mut large = b"needle".to_vec();
        large.resize((16 << 20) + 1, b' ');
        write("large", &large);
        let outside = remote.path("outside");
        fs::create_dir_all(outside.join(".git/hooks")).unwrap();
        fs::write(outside.join(".git/hooks/file"), "needle").unwrap();
        fs::create_dir(outside.join("far")).unwrap();
        fs::write(outside.join("far/file"), "needle").unwrap();
        for (target, link) in [
            ("..", "b/up"),
            (".", "self"),
            ("b/inner", "linked"),
            ("b", "a-first"),
            ("b/file.txt", "z-again"),
            ("../outside/.git/hooks", "vendor"),
            ("../outside/.git/hooks/file", "vendored"),
            ("../outside", "out"),
            (".config", "conf"),
            ("missing", "broken"),
            ("/dev/null", "special"),
        ] {
            symlink(target, root.join(link)).unwrap();
        }
        root
    }

    fn queries() -> Vec<Query> {
        let texts = [
            "needle",
            "NEEDLE",
            "ks",
            "\u{e9}",
            "\u{c9}D",
            "needle\n",
            "\r\nNeed",
            "e\nn",
            "\tneedle",
            "it's",
            "$(reboot)",
            "\\ x",
            "-e",
            "zzz",
        ];
        let options = [(true, false), (true, true), (false, false), (false, true)];
        let all = texts.into_iter().flat_map(|literal| {
            options.map(|(match_case, whole_word)| Query {
                literal: literal.into(),
                match_case,
                whole_word,
            })
        });
        all.collect()
    }

    /// C1, C3, C4, C5, C6: entry for entry and in order what the same tree
    /// gives on this computer.
    #[test]
    fn a_server_gives_the_results_of_this_computer() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            let mut wanted = Wanted::all_in(&make_tree(remote));
            for show_hidden in [true, false] {
                wanted.show_hidden = show_hidden;
                for query in queries() {
                    let there = wanted.on(remote, &query);
                    let here = wanted.here(&query);
                    assert_eq!(found(&there), found(&here), "{way:?} {query:?}");
                    assert!(there.complete && there.error.is_none(), "{there:?}");
                    assert!(!there.is_part && there.limited.is_none() && there.cut.is_none());
                    let is_picked = query.match_case || query.literal.is_ascii();
                    let expected = if is_picked { *way } else { Way::Every };
                    assert_eq!(there.way, expected, "{query:?}");
                    if there.way == Way::Every {
                        assert_eq!(there.skipped, here.skipped, "{query:?}");
                        assert_eq!(there.examined, here.examined, "{query:?}");
                    }
                }
            }
            let there = wanted.on(remote, &query("needle"));
            assert_eq!(
                labels(&there),
                [
                    "A/x.txt",
                    "a-first/inner/deep.txt",
                    "a-first/file.txt",
                    "B2/one",
                    "conf/inside",
                    "out/far/file",
                    "sub/z",
                    "bom.txt",
                    "line\u{fffd}break",
                ]
            );
            assert_eq!(there.skipped.binary, 2, "{way:?}");
            assert_eq!(there.skipped.encoding, 1, "{way:?}");
            // `grep` never saw the large one, and `find` no broken link.
            let is_every = u64::from(*way == Way::Every);
            assert_eq!(there.skipped.large, is_every);
            assert_eq!(there.skipped.unreadable, is_every);
        }
        assert!(!fs::exists("x").unwrap());
    }

    /// The one difference: a link that leads through more links than the walk
    /// on this computer follows.
    #[test]
    fn a_long_chain_of_links_is_followed_on_a_server() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            let root = remote.path("tree");
            fs::create_dir(&root).unwrap();
            remote.write("target", b"needle");
            let links = [
                ("target", "l1"),
                ("l1", "l2"),
                ("l2", "l3"),
                ("../l3", "tree/l4"),
            ];
            for (target, link) in links {
                symlink(target, remote.path(link)).unwrap();
            }
            let wanted = Wanted::all_in(&root);
            assert!(wanted.here(&query("needle")).files.is_empty());
            assert_eq!(
                labels(&wanted.on(remote, &query("needle"))),
                ["l4"],
                "{way:?}"
            );
        }
    }

    /// C2: a file is read only when the server's programs can not say that it
    /// has no match.
    #[test]
    fn only_candidates_are_read() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for folder in 0..30 {
                let folder = remote.path(format!("d{folder}"));
                fs::create_dir(&folder).unwrap();
                for file in 0..100 {
                    fs::write(folder.join(format!("f{file}")), "nothing").unwrap();
                }
            }
            for name in ["d0/f1", "d7/f7", "d29/f99", "d3/f50"] {
                remote.write(name, b"a needle");
            }
            let reads = Arc::new(AtomicUsize::new(0));
            let counted = reads.clone();
            remote.files().at_each_step(move |step| {
                counted.fetch_add(
                    usize::from(matches!(step, Step::Search(_))),
                    Ordering::Relaxed,
                );
                Ok(())
            });
            let there = Wanted::all_in(&remote.path("")).on(remote, &query("needle"));
            assert_eq!(labels(&there), ["d0/f1", "d29/f99", "d3/f50", "d7/f7"]);
            let expected = if *way == Way::Every { 3000 } else { 4 };
            assert_eq!(reads.load(Ordering::Relaxed), expected);
            assert_eq!(there.examined, expected as u64);
        }
    }

    #[test]
    fn open_files_are_left_to_the_tabs() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            fs::create_dir(remote.path("a")).unwrap();
            for name in ["a/one", "two", "three"] {
                remote.write(name, b"needle");
            }
            symlink("../two", remote.path("a/link")).unwrap();
            symlink("three", remote.path("tab")).unwrap();
            let mut wanted = Wanted::all_in(&remote.path(""));
            // One by its own path, and one by a link outside of the results.
            wanted.open = vec![remote.path("two"), remote.path("tab")];
            let there = wanted.on(remote, &query("needle"));
            assert_eq!(labels(&there), ["a/one"], "{way:?}");
            assert_eq!(there.examined, 1);
        }
    }

    /// A server that names more and more, also what is left out, does not keep
    /// the walk for ever, nor fill the memory.
    #[test]
    fn a_walk_takes_no_more_names_than_it_has_room_for() {
        let Some(remote) = Remote::with(|_| NO_COMMANDS.into()) else {
            return;
        };
        let root = remote.path("");
        let mut wanted = Wanted::all_in(&root);
        wanted.show_hidden = false;
        remote.write("a", b"needle");
        // Left out by their names, in the opened folder and in one below.
        fs::create_dir(root.join("deep")).unwrap();
        for name in 0..100 {
            remote.write(format!(".{name:0100}"), b"needle");
            remote.write(format!("deep/.{name:0100}"), b"needle");
        }
        let all = 200 * (101 + size_of::<Entry>());
        for (names, limited) in [
            (all / 4, Some(Limit::Names)),
            (all * 3 / 4, Some(Limit::Names)),
            (2 * all, None),
        ] {
            wanted.limits.names = names;
            let there = wanted.on(&remote, &query("needle"));
            assert_eq!(there.limited, limited, "{names}");
            assert!(there.complete && there.error.is_none());
        }

        // The names of these would fit, but not their paths.
        let mut folder = root.join("deep");
        // A path on a Mac has fewer than 1,024 bytes.
        for _ in 0..7 {
            folder.push("x".repeat(100));
            fs::create_dir(&folder).unwrap();
        }
        let names = all + 5 + 7 * 100 + 9 * size_of::<Entry>();
        for (more, limited) in [(0, Some(Limit::Names)), (9 * 1024, None)] {
            wanted.limits.names = names + more;
            let there = wanted.on(&remote, &query("needle"));
            assert_eq!(there.limited, limited, "{more}");
            // It comes after the folder.
            assert_eq!(labels(&there), if more == 0 { vec![] } else { vec!["a"] });
        }
    }

    #[test]
    fn a_limit_ends_the_search() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for name in 0..20 {
                remote.write(format!("f{name:02}"), b"needle needle");
            }
            let mut wanted = Wanted::all_in(&remote.path(""));
            wanted.limits.files = 7;
            let there = wanted.on(remote, &query("needle"));
            let limit = match way {
                Way::Every => Limit::Walked,
                _ => Limit::Picked(7),
            };
            assert_eq!(there.limited, Some(limit));
            assert_eq!((there.examined, there.files.len()), (7, 7));
            assert!(there.complete && !there.cancelled);
            // As many as there may be are no limit.
            wanted.limits.files = 20;
            assert_eq!(wanted.on(remote, &query("needle")).limited, None, "{way:?}");

            wanted.limits.rows = 5;
            let there = wanted.on(remote, &query("needle"));
            assert!(there.truncated);
            let hits: Vec<_> = there.files.iter().map(|file| file.hits.len()).collect();
            assert_eq!(
                (&hits[..4], hits.iter().sum::<usize>()),
                (&[2, 2, 1, 0][..], 5)
            );
            assert_eq!(there.files.iter().map(|file| file.count).sum::<u64>(), 40);
        }
    }

    /// What a server says that is not the usual: files that have gone, that can
    /// not be read, or that change.
    #[test]
    fn a_file_that_goes_or_grows_does_not_end_the_search() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for name in ["a", "b", "c", "d"] {
                remote.write(name, b"needle");
            }
            let paths = ["a", "b", "c"].map(|name| remote.path(name));
            let step = std::sync::Once::new();
            remote.files().at_each_step(move |_| {
                step.call_once(|| {
                    fs::remove_file(&paths[0]).unwrap();
                    fs::write(&paths[1], "needle needle").unwrap();
                    fs::write(&paths[2], "x").unwrap();
                });
                Ok(())
            });
            // They are read one after the other only when there is one reader,
            // so the first step comes before any was read.
            let there = Wanted::all_in(&remote.path("")).on(remote, &query("needle"));
            assert!(there.complete, "{way:?} {there:?}");
            assert_eq!(there.examined, 4);
            let expected = Skipped {
                unreadable: 1,
                ..Skipped::default()
            };
            assert_eq!(there.skipped, expected, "{way:?}");
            assert_eq!(labels(&there), ["b", "d"]);
        }
    }

    #[test]
    fn a_folder_that_can_not_be_searched_says_why() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            remote.write("file", b"needle");
            for (name, reason) in [("missing", "Folder not found"), ("file", "Not a folder")] {
                let path = remote.path(name);
                let there = Wanted::all_in(&path).on(remote, &query("needle"));
                let expected = format!("{reason}: {}", path.display());
                assert_eq!(there.error, Some(expected), "{way:?}");
                assert!(there.files.is_empty() && !there.complete);
            }
        }
    }

    /// What may not be read is counted. (The superuser can read everything.)
    #[test]
    fn what_can_not_be_read_is_counted() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for name in ["locked", "open", "shut"] {
                fs::create_dir(remote.path(name)).unwrap();
                remote.write(format!("{name}/file"), b"needle");
            }
            remote.write("secret", b"needle");
            // One that can be entered, but not listed, and a link past it.
            fs::create_dir_all(remote.path("half/inner")).unwrap();
            remote.write("half/inner/file", b"needle");
            symlink("half/inner", remote.path("way")).unwrap();
            let set = |name: &str, mode| {
                let mode = fs::Permissions::from_mode(mode);
                fs::set_permissions(remote.path(name), mode).unwrap();
            };
            for name in ["locked", "secret", "shut"] {
                set(name, 0);
            }
            set("half", 0o311);
            let there = Wanted::all_in(&remote.path("")).on(remote, &query("needle"));
            let shut = Wanted::all_in(&remote.path("shut")).on(remote, &query("needle"));
            for name in ["half", "locked", "shut"] {
                set(name, 0o700);
            }
            assert_eq!(labels(&there), ["open/file", "way/file"]);
            let counted = there.unread + there.skipped.unreadable;
            assert_eq!(counted, 4, "{way:?} {there:?}");
            assert_eq!(there.unread != 0, *way == Way::Picked);
            let error = format!("Permission denied: {}", remote.path("shut").display());
            assert_eq!(shut.error, Some(error), "{way:?}");
        }
    }

    /// The programs of a server can end early, for example when it kills them.
    #[test]
    fn an_early_end_is_said() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        remote.write("a", b"needle");
        remote.write("b", b"needle");
        symlink("a", remote.path("link")).unwrap();
        let wanted = Wanted::all_in(&remote.path(""));
        assert!(!wanted.on(&remote, &query("needle")).is_part);
        remote.program(
            "grep",
            "case $* in */b*) kill -9 $$;; esac; exec /usr/bin/grep \"$@\"",
        );
        let there = wanted.on(&remote, &query("needle"));
        assert!(there.is_part && there.complete && there.cut.is_none());
        assert_eq!((labels(&there), there.unread), (vec!["link"], 0));
    }

    /// While the server picks, before the first name came and after it, nothing
    /// else says that the connection ended.
    #[test]
    fn a_server_that_goes_while_it_picks_is_not_a_part() {
        for waits_for in ["a", "b"] {
            let Some(remote) = Remote::with_programs() else {
                return;
            };
            for name in ["a", "b"] {
                fs::create_dir(remote.path(name)).unwrap();
                remote.write(format!("{name}/file"), b"needle");
            }
            // The second one is walked when the first one is done.
            symlink("../b", remote.path("a/next")).unwrap();
            let started = remote.fixture.root().join("started");
            remote.program(
                "grep",
                &format!(
                    "case $* in *needle*/{waits_for}/*) : >'{}'; exec sleep 1000;; esac\n\
                     exec /usr/bin/grep \"$@\"",
                    started.display()
                ),
            );
            let scan = Wanted::all_in(&remote.path("a")).start(&query("needle"), Some(&remote));
            wait_until(|| started.exists());
            remote.server.go();
            let there = finish(scan);
            assert_eq!(there.cut, Some(Cut::During), "{there:?}");
            assert!(!there.is_part && !there.complete && there.error.is_none());
        }
    }

    /// Each folder is walked once, however many ways lead to it.
    #[test]
    fn folders_that_lead_to_each_other_are_searched_once() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            let make = |name: &str, links: &[String]| {
                let folder = remote.path(name);
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("file"), "needle").unwrap();
                for link in links {
                    let name = Path::new(link).file_name().unwrap();
                    symlink(link, folder.join(name)).unwrap();
                }
            };
            // The packages of a workspace, each with links to all others.
            for at in 0..20 {
                let others = (0..20).filter(|other| *other != at);
                let others: Vec<_> = others.map(|at| format!("../../p{at:02}")).collect();
                make(&format!("all/work/p{at:02}/modules"), &others);
            }
            // Each one outside of the opened folder, and known from the one
            // before.
            for at in 0..5 {
                let next = [format!("../o{}", (at + 1) % 5), "../../work".into()];
                make(&format!("all/outside/o{at}"), &next);
            }
            symlink("../outside/o3", remote.path("all/work/z")).unwrap();
            for root in ["all/work", "all/outside/o1", "all"] {
                let wanted = Wanted::all_in(&remote.path(root));
                let here = wanted.here(&query("needle"));
                let there = wanted.on(remote, &query("needle"));
                assert_eq!(labels(&there), labels(&here), "{way:?} {root}");
                assert_eq!(found(&there), found(&here), "{way:?} {root}");
                assert!(there.complete && there.limited.is_none() && there.unread == 0);
                assert_eq!(there.skipped, here.skipped, "{way:?} {root}");
            }

            // A way so long that no program can go it. Most folders are come to
            // by a shorter one later, and the others are counted.
            let long = "l".repeat(90);
            for at in 0..100 {
                let next = format!("../../{:02}", (at + 1) % 100);
                make(&format!("long/{at:02}/{long}"), &[next]);
            }
            let there = Wanted::all_in(&remote.path("long")).on(remote, &query("needle"));
            let found = there
                .files
                .iter()
                .map(|file| match file.identity.as_ref().unwrap() {
                    Identity::There(real) => real.clone(),
                    Identity::Here(..) => unreachable!("it is on the server"),
                });
            let found = found.collect::<HashSet<_>>().len();
            assert_eq!(there.files.len(), found, "{way:?}");
            let unreadable = there.skipped.unreadable as usize;
            assert!((95..100).contains(&found), "{way:?} {found}");
            assert!(found + unreadable >= 100, "{way:?} {found} {unreadable}");
        }
    }

    /// Trees of any shape, with links to any of their folders.
    #[test]
    fn any_tree_gives_the_results_of_this_computer() {
        let Some(servers) = each_kind() else {
            return;
        };
        let mut state = 7_u64;
        let mut below = |end: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            (state >> 33) as usize % end
        };
        for tree in 0..30 {
            let (remote, way) = &servers[[0, 0, 2][tree % 3] % servers.len()];
            let root = remote.path(format!("tree{tree}"));
            let mut folders = vec![root.join("a"), root.join("b")];
            for at in 0..10 {
                let name = [".h", "f", "G", "x", ".git", "k"][below(6)];
                let number = if name == ".git" {
                    String::new()
                } else {
                    at.to_string()
                };
                let above = &folders[below(folders.len())];
                folders.push(above.join(format!("{name}{number}")));
            }
            for folder in &folders {
                fs::create_dir_all(folder).unwrap();
                for at in 0..below(3) {
                    fs::write(folder.join(format!("n{at}")), "needle").unwrap();
                }
            }
            for at in 0..12 {
                let mut target = folders[below(folders.len())].clone();
                if below(4) == 0 {
                    target.push("n0");
                }
                let name = format!("{}{at}", ["l", ".l", "Z"][below(3)]);
                symlink(target, folders[below(folders.len())].join(name)).unwrap();
            }
            for show_hidden in [true, false] {
                let mut wanted = Wanted::all_in(&root.join("a"));
                wanted.show_hidden = show_hidden;
                let here = wanted.here(&query("needle"));
                let there = wanted.on(remote, &query("needle"));
                let what = format!("{way:?} {tree} {show_hidden}");
                assert_eq!(labels(&there), labels(&here), "{what}");
                assert_eq!(found(&there), found(&here), "{what}");
                assert_eq!((there.way, there.unread), (*way, 0), "{what}");
            }
        }
    }

    /// The size of a file that the system makes while it is read is not true.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_of_an_untrue_size_are_read_to_their_end() {
        let Some(servers) = each_kind() else {
            return;
        };
        // None at all, one that is too large, and more than one answer long.
        let places = [
            ("/proc/sys/kernel", "Linux", "ostype"),
            ("/sys/kernel/mm", "always", "transparent_hugepage/enabled"),
            ("/proc/tty", "", "drivers"),
        ];
        for (remote, way) in &servers {
            for (root, text, label) in places {
                if !fs::exists(Path::new(root).join(label)).unwrap() {
                    eprintln!("Skipped in part: {root} is missing");
                    continue;
                }
                let text = if text.is_empty() { "tty" } else { text };
                let wanted = Wanted::all_in(Path::new(root));
                let here = wanted.here(&query(text));
                let there = wanted.on(remote, &query(text));
                assert!(labels(&here).contains(&label));
                assert_eq!(found(&there), found(&here), "{way:?} {root}");
            }
        }
    }

    #[track_caller]
    fn wait_until(is_so: impl Fn() -> bool) {
        let until = deadline();
        while !is_so() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// C7: Cancel ends the programs on the server and keeps what was found.
    #[test]
    fn cancel_ends_the_search() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for name in 0..200 {
                remote.write(format!("f{name:03}"), b"needle");
            }
            let hold = Arc::new(AtomicBool::new(true));
            let (held, reads) = (hold.clone(), AtomicUsize::new(0));
            remote.files().at_each_step(move |_| {
                if reads.fetch_add(1, Ordering::Relaxed) >= 50 {
                    while held.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Ok(())
            });
            let scan = Wanted::all_in(&remote.path("")).start(&query("needle"), Some(remote));
            wait_until(|| scan.read(|progress| progress.examined >= 47));
            scan.stop();
            hold.store(false, Ordering::Relaxed);
            let there = finish(scan);
            assert!(there.cancelled && !there.complete, "{way:?}");
            assert!(there.cut.is_none() && there.error.is_none());
            assert!((47..200).contains(&there.files.len()));
        }

        // While a `grep` is at work that takes long.
        let (remote, _) = &servers[0];
        for listed_by in [["ps", "awk"].as_slice(), &[]] {
            // By those of BusyBox, and by its own.
            if let Some(busybox) = busybox() {
                for name in listed_by {
                    remote.program(name, &format!("exec {busybox} {name} \"$@\""));
                }
            }
            let started = remote.fixture.root().join("started");
            let _ = fs::remove_file(&started);
            remote.program(
                "grep",
                &format!(
                    "case $* in *f000*) echo $$ >'{}'; exec sleep 1000;; esac\n\
                     exec /usr/bin/grep \"$@\"",
                    started.display()
                ),
            );
            let scan = Wanted::all_in(&remote.path("")).start(&query("needle"), Some(remote));
            assert_eq!(scan.read(|progress| progress.way), Way::Picking);
            let pid = || {
                let text = fs::read_to_string(&started).ok()?;
                text.trim().parse::<i32>().ok()
            };
            wait_until(|| pid().is_some());
            let stopped = Instant::now();
            scan.stop();
            let there = finish(scan);
            assert!(there.cancelled && there.files.is_empty());
            let pid = nix::unistd::Pid::from_raw(pid().unwrap());
            wait_until(|| nix::sys::signal::kill(pid, None).is_err());
            assert!(stopped.elapsed() < Duration::from_secs(10));
            for name in listed_by {
                let programs = remote.fixture.root().join("programs");
                let _ = fs::remove_file(programs.join(name));
            }
        }
    }

    /// The file transfer of some servers shows other paths than their programs
    /// see.
    #[test]
    fn a_folder_that_the_programs_do_not_find_is_read() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        remote.write("a", b"needle");
        remote.write("b", b"nothing");
        let wanted = Wanted::all_in(&remote.path(""));
        // The folder is another one for `sh` once that has asked.
        assert_eq!(wanted.on(&remote, &query("needle")).way, Way::Picked);
        remote.program(
            "sh",
            "exec /bin/bash -c 'cd() { return 1; }; export -f cd; exec /bin/bash'",
        );
        let is_read = || {
            let there = wanted.on(&remote, &query("needle"));
            assert_eq!((there.way, there.examined), (Way::Every, 2));
            assert_eq!(labels(&there), ["a"]);
            assert!(there.complete && there.error.is_none() && !there.is_part);
        };
        is_read();
        // Another folder has this path there.
        remote.program(
            "sh",
            "exec /bin/bash -c 'cd() { command cd /; }; export -f cd; exec /bin/bash'",
        );
        is_read();
    }

    /// The `find` of BusyBox gives a program so many names that nothing starts
    /// when the environment is large. Every file is read then.
    #[test]
    fn a_server_that_can_not_start_grep_is_read() {
        let Some(program) = busybox() else {
            return;
        };
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        // A small stack allows only the 128 KiB that every system has to allow.
        remote.program(
            "find",
            &format!("ulimit -s 256; export PAD=$(printf %03000d 0); exec {program} find \"$@\""),
        );
        let count = 1000;
        for at in 0..count {
            remote.write(format!("{at:04}{}", "x".repeat(120)), b"needle");
        }
        let wanted = Wanted::all_in(&remote.path(""));
        let there = wanted.on(&remote, &query("needle"));
        assert_eq!((there.way, there.files.len()), (Way::Every, count));
        assert!(there.complete && !there.is_part && there.unread == 0);
    }

    /// `/proc/kmsg` waits for the next message of the system. The file transfer
    /// answers nothing else until then.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_file_that_gives_no_answer_is_not_read() {
        let Some(remote) = Remote::with(|_| "Subsystem sftp internal-sftp\n".into()) else {
            return;
        };
        remote.write("a", b"needle");
        symlink("/proc/kmsg", remote.path("b")).unwrap();
        let mut wanted = query("NEEDLE");
        wanted.match_case = false;
        wanted.literal.push('\u{e9}');
        remote.write("c", "needle\u{c9}".as_bytes());
        let there = Wanted::all_in(&remote.path("")).on(&remote, &wanted);
        assert_eq!((labels(&there), there.way), (vec!["c"], Way::Every));
        assert_eq!((there.complete, there.skipped.unreadable), (true, 1));
    }

    /// A second walk that comes to the same files adds none.
    #[test]
    fn as_many_files_as_may_be_are_all_of_them() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            fs::create_dir(remote.path("a")).unwrap();
            for name in 0..3 {
                remote.write(format!("a/{name}"), b"needle");
            }
            symlink("..", remote.path("a/up")).unwrap();
            let mut wanted = Wanted::all_in(&remote.path("a"));
            wanted.limits.files = 3;
            let there = wanted.on(remote, &query("needle"));
            let here = wanted.here(&query("needle"));
            assert_eq!((there.files.len(), there.limited), (3, None), "{way:?}");
            assert_eq!(found(&there), found(&here));
        }
    }

    /// C9: when the connection ends, what was found stays.
    #[test]
    fn a_cut_ends_the_search_and_keeps_the_results() {
        let Some(servers) = each_kind() else {
            return;
        };
        for (remote, way) in &servers {
            for name in 0..200 {
                remote.write(format!("f{name:03}"), b"needle");
            }
            let (files, reads) = (remote.files(), AtomicUsize::new(0));
            remote.files().at_each_step(move |_| {
                if reads.fetch_add(1, Ordering::Relaxed) == 50 {
                    files.cut();
                }
                Ok(())
            });
            let there = Wanted::all_in(&remote.path("")).on(remote, &query("needle"));
            assert_eq!(there.cut, Some(Cut::During), "{way:?}");
            assert!(!there.complete && !there.cancelled && there.error.is_none());
            let expected: Vec<_> = (0..there.files.len())
                .map(|at| format!("f{at:03}"))
                .collect();
            assert_eq!(labels(&there), expected);
            // Those after one that was slow to come are not among them.
            assert!((1..200).contains(&expected.len()), "{}", expected.len());
        }
    }
}
