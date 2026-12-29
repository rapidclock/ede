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

use super::folder::{
    Cut, Left, Limit, Outcome, Scan, Scope, Search, Way, is_binary_start, is_in_git, lock,
    search_text, text_of,
};
use crate::{
    app::folder::tree::{self, Identity, Kind},
    document::Error,
    search::Query,
    ssh::{
        files::{self, Attributes, Files, Step},
        find::{Pick, Picked},
    },
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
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
/// The most that the names of the picked files can have together.
const NAME_BYTES: usize = 8 << 20;

/// The files that the server picked, in tree order, and the limit that ended
/// the list.
type Names = (Vec<PathBuf>, Option<Limit>);
/// A longer path is not followed: no server opens it.
const PATH_BYTES: usize = 4096;
/// How often a file is read that changes meanwhile.
const TRIES: usize = 3;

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
    /// It was named by a program of the server.
    Named,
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
    size.map_or(What::Left(Left::Unreadable), |size| What::File {
        real,
        size,
    })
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

/// Whether an answer is about one path only, so that the search goes on.
fn is_about_one(error: &files::Error) -> bool {
    !matches!(error, files::Error::Gone | files::Error::Stopped)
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
            Some((names, limited)) => {
                lock(&self.search.progress).way = Way::Picked;
                self.search_picked(names, limited, stop)
            }
            None => {
                lock(&self.search.progress).way = Way::Every;
                self.walk(stop)
            }
        }
    }

    /// Have the server pick the files, in tree order. Nothing when it can not.
    fn pick(&mut self, stop: files::Stop) -> Result<Option<Names>, files::Error> {
        let commands = self.files.commands();
        let Some(tools) = commands.tools(stop)? else {
            return Ok(None);
        };
        let what = Pick {
            folder: &self.scope.root,
            show_hidden: self.scope.show_hidden,
            largest: self.search.limits.size,
            literal: &self.query.literal,
            match_case: self.query.match_case,
        };
        let mut names = Vec::new();
        let mut bytes = 0;
        let mut take = |name: &[u8]| {
            bytes += name.len();
            let is_enough = names.len() as u64 == self.search.limits.files || bytes > NAME_BYTES;
            if !is_enough {
                names.push(PathBuf::from(OsString::from_vec(name.to_vec())));
            }
            !is_enough
        };
        let picked = commands.pick(tools, &what, &mut take, stop)?;
        let mut limited = None;
        let unread = match picked {
            Picked::All { unread } => unread,
            Picked::Part { unread } => {
                lock(&self.search.progress).is_part = true;
                unread
            }
            Picked::Enough => {
                limited = Some(Limit::Picked(names.len() as u64));
                0
            }
            Picked::Unable => return Ok(None),
            // It was a folder a moment ago.
            Picked::NoFolder => return Err(files::Error::Denied),
            Picked::Stopped if stop() => return Err(files::Error::Stopped),
            Picked::Stopped => return Err(files::Error::Gone),
        };
        if names.is_empty() && unread != 0 {
            // The opened folder can be what could not be read.
            self.files.list(&self.root, &mut |_| false, stop)?;
        }
        lock(&self.search.progress).unread = unread;
        names.sort_unstable_by(|one, other| tree::walk_order(one, other));
        Ok(Some((names, limited)))
    }

    fn search_picked(
        &mut self,
        names: Vec<PathBuf>,
        limited: Option<Limit>,
        stop: files::Stop,
    ) -> Result<(), files::Error> {
        let mut names = names.into_iter().peekable();
        while names.peek().is_some() {
            let named = names.by_ref().take(TOGETHER).map(|relative| Candidate {
                relative,
                what: What::Named,
            });
            if !self.examine(named.collect(), stop)? {
                return Ok(());
            }
        }
        self.search.complete(limited);
        Ok(())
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
                // One that has gone is not what the server named, which can
                // happen to a name with a line break.
                return !matches!(candidate.what, What::Named);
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
        let named: Vec<_> = (0..candidates.len())
            .filter(|at| matches!(candidates[*at].what, What::Named))
            .collect();
        let path = |at: &usize| self.scope.root.join(&candidates[*at].relative);
        let paths: Vec<_> = named.iter().map(path).collect();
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
                && to.send((at, self.read(candidate, &stop_reading))).is_ok()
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

    /// Read and search one file.
    fn read(&self, candidate: &Candidate, stop: files::Stop) -> Result<Outcome, files::Error> {
        let (real, mut size) = match &candidate.what {
            What::File { real, size } => (real, *size),
            What::Left(left) => return Ok(Outcome::Skipped(*left)),
            What::Named => return Ok(Outcome::Covered),
        };
        let limits = &self.search.limits;
        for _ in 0..TRIES {
            if size > limits.size {
                return Ok(Outcome::Skipped(Left::Large));
            }
            self.files.step(Step::Read)?;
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
                // A file that has grown is searched as it was.
                Ok(is_whole) if is_whole || got as u64 == size => {
                    return Ok(self.search_file(candidate, real, bytes));
                }
                Ok(_) => {}
            }
            match self.files.look_through(real, stop) {
                Ok(found) if found.is_file() => size = found.size.unwrap_or(u64::MAX),
                Err(error) if !is_about_one(&error) => return Err(error),
                _ => break,
            }
        }
        Ok(Outcome::Skipped(Left::Unreadable))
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

    /// Walk the folder in tree order and search every file.
    fn walk(&mut self, stop: files::Stop) -> Result<(), files::Error> {
        let root = (PathBuf::new(), self.root.clone());
        let mut listed = self.list(std::slice::from_ref(&root.1), stop)?;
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
                    if self.examine(waiting, stop)? {
                        self.search.complete(Some(Limit::Walked));
                    }
                    return Ok(());
                }
                stack.pop();
                continue;
            };
            let relative = level.relative.join(&entry.name);
            let real = match entry.real(&level.real) {
                Ok(real) if real.as_os_str().len() <= PATH_BYTES => real,
                _ => {
                    let what = What::Left(Left::Unreadable);
                    waiting.push(Candidate { relative, what });
                    continue;
                }
            };
            match entry.kind {
                Kind::Folder => {
                    if is_in_git(&real, Some(&self.root)) || !walked.insert(real.clone()) {
                        continue;
                    }
                    if !ahead.contains_key(&real) {
                        let mut wanted = vec![real.clone()];
                        let later = stack.iter().rev().flat_map(Level::folders);
                        let later = later.filter(|real| {
                            !walked.contains(real)
                                && !ahead.contains_key(real)
                                && !is_in_git(real, Some(&self.root))
                        });
                        wanted.extend(later.take(FOLDERS - 1));
                        let listed = self.list(&wanted, stop)?;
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

    /// Whether the search has nothing to do with an entry of this name.
    fn leaves_out(&self, name: &OsStr) -> bool {
        name == ".git" || !self.scope.show_hidden && name.as_bytes().first() == Some(&b'.')
    }

    /// List these folders at once, each in tree order.
    fn list(
        &self,
        folders: &[PathBuf],
        stop: files::Stop,
    ) -> Result<Vec<Result<Listed, files::Error>>, files::Error> {
        let all = folders.iter().map(|_| Ok(Listed::default()));
        let all = RefCell::new(all.collect::<Vec<_>>());
        // The entries that the listing does not tell enough of, and the links.
        let (unknown, links) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let mut each = |at: usize, name: files::Name| {
            if self.leaves_out(&name.name) {
                return true;
            }
            let mut all = all.borrow_mut();
            let Ok(listed) = &mut all[at] else {
                return false;
            };
            listed.is_cut = listed.entries.len() as u64 > self.search.limits.files;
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
                }
            }
        };
        self.files.look_through_all(&paths, &mut found, stop)?;
        let mut resolved = |at: usize, real: Result<PathBuf, _>| {
            if let (Some(entry), Ok(real)) = (entry(&mut all, links[at]), real)
                // Without a kind, nothing is there.
                && entry.kind != Kind::Special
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

    /// A server with commands, and one without.
    fn both() -> Option<[(Remote, Way); 2]> {
        let commands = Remote::with_programs()?;
        let transfer = Remote::with(|_| NO_COMMANDS.into())?;
        Some([(commands, Way::Picked), (transfer, Way::Every)])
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
        let Some(servers) = both() else {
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
        let Some(servers) = both() else {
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
        let Some(servers) = both() else {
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
                counted.fetch_add(usize::from(step == Step::Read), Ordering::Relaxed);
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
        let Some(servers) = both() else {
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

    #[test]
    fn a_limit_ends_the_search() {
        let Some(servers) = both() else {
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
        let Some(servers) = both() else {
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
        let Some(servers) = both() else {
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
        let Some(servers) = both() else {
            return;
        };
        for (remote, way) in &servers {
            for name in ["locked", "open", "shut"] {
                fs::create_dir(remote.path(name)).unwrap();
                remote.write(format!("{name}/file"), b"needle");
            }
            remote.write("secret", b"needle");
            let set = |name: &str, mode| {
                let mode = fs::Permissions::from_mode(mode);
                fs::set_permissions(remote.path(name), mode).unwrap();
            };
            for name in ["locked", "secret", "shut"] {
                set(name, 0);
            }
            let there = Wanted::all_in(&remote.path("")).on(remote, &query("needle"));
            let shut = Wanted::all_in(&remote.path("shut")).on(remote, &query("needle"));
            for name in ["locked", "shut"] {
                set(name, 0o700);
            }
            assert_eq!(labels(&there), ["open/file"]);
            let counted = there.unread + there.skipped.unreadable;
            assert_eq!(counted, 3, "{way:?} {there:?}");
            assert_eq!(there.unread != 0, *way == Way::Picked);
            let error = format!("Permission denied: {}", remote.path("shut").display());
            assert_eq!(shut.error, Some(error), "{way:?}");
        }
    }

    /// C8: without the NUL, only a name with a line break is not found.
    #[test]
    fn a_grep_without_null_misses_only_names_with_a_line_break() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        remote.program(
            "grep",
            "for it; do case $it in --) break;; --null) echo bad >&2; exit 2;; esac; done\n\
             PATH=/bin:/usr/bin; exec grep \"$@\"",
        );
        let wanted = Wanted::all_in(&make_tree(&remote));
        for query in queries() {
            let there = wanted.on(&remote, &query);
            let mut here = found(&wanted.here(&query));
            if there.way == Way::Picked {
                here.retain(|(_, label, ..)| !label.contains('\u{fffd}'));
            }
            assert_eq!(found(&there), here, "{query:?}");
            assert!(there.error.is_none() && there.unread == 0, "{there:?}");
        }
    }

    /// The programs of a server can end early, for example when it kills them.
    #[test]
    fn an_early_end_is_said() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        remote.write("a", b"needle");
        let wanted = Wanted::all_in(&remote.path(""));
        assert!(!wanted.on(&remote, &query("needle")).is_part);
        remote.program("find", "printf './a\\0'; echo 'find: x: No' >&2; kill $$");
        let there = wanted.on(&remote, &query("needle"));
        assert!(there.is_part);
        assert_eq!((labels(&there), there.unread), (vec!["a"], 1));
    }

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
        let Some(servers) = both() else {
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
        let folder = remote.fixture.root().join("running");
        fs::create_dir(&folder).unwrap();
        let started = folder.join("started");
        remote.program(
            "grep",
            &format!(
                "case $* in *f000*) echo $$ >'{}'; exec sleep 1000;; esac\n\
                 PATH=/bin:/usr/bin; exec grep \"$@\"",
                started.display()
            ),
        );
        let scan = Wanted::all_in(&remote.path("")).start(&query("needle"), Some(remote));
        assert_eq!(scan.read(|progress| progress.way), Way::Picking);
        let pid = || {
            fs::read_to_string(&started)
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
        };
        wait_until(|| pid().is_some());
        let stopped = Instant::now();
        scan.stop();
        let there = finish(scan);
        assert!(there.cancelled && there.files.is_empty());
        let pid = nix::unistd::Pid::from_raw(pid().unwrap());
        wait_until(|| nix::sys::signal::kill(pid, None).is_err());
        assert!(stopped.elapsed() < Duration::from_secs(10));
    }

    /// C9: when the connection ends, what was found stays.
    #[test]
    fn a_cut_ends_the_search_and_keeps_the_results() {
        let Some(servers) = both() else {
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
            assert!((40..200).contains(&expected.len()), "{}", expected.len());
        }
    }
}
