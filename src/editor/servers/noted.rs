//! Removing something from a server for good, a folder with all that is in it.
//!
//! This has two parts. [`note`] looks at the entry before the user is asked, and
//! keeps a list of everything in it. [`Noted::remove`] then removes what is on
//! that list and nothing else.
//!
//! A server is told every entry by its full path. Someone who puts a link in the
//! place of a folder leads such a path elsewhere, and ede would remove what is
//! there. So a folder is looked at before each round of removals in it: it has
//! to be a folder, and where it really is has to be where it was noted. That
//! finds a link in the place of the folder, and of any folder above it. What
//! happens between that look and the removals is not found. No client can close
//! that gap, as the server knows no request for it.
//!
//! Nothing is tried again. What was asked for when the connection ended may have
//! been done.

use crate::{
    document::Unsynced,
    ssh::files::{Attributes, Error, Files, Name, Step, Stop},
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::FileExt},
    path::{Path, PathBuf},
};

/// How many entries are removed at a time, after one look at their folders.
const ROUND: usize = 32;
/// How many folders are listed before what they have goes to the list.
const FOLDERS: usize = 256;
/// The most bytes of names in one block of the list.
const BLOCK: usize = 64 << 10;
/// How much of the list is kept in memory. The rest goes to a file.
const MEMORY: usize = 1 << 20;
/// The most bytes of the list. A server can go on for ever.
const LIST: u64 = 1 << 30;
/// The most bytes that the paths of the folders have which are still to be
/// listed, and are kept in memory: those of about a million folders.
const WAITING: usize = 64 << 20;
/// No server lists a folder whose path is as long as this.
const PATH_BYTES: usize = 4096;

/// How much there is in a folder, as far as it was looked at.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Amount {
    /// Files, links and everything else that is no folder.
    pub files: usize,
    /// The folders in it, at any depth.
    pub folders: usize,
    /// Some of them could not be listed.
    pub unreadable: bool,
}

/// An entry of a server as it was when the user was asked, with a list of all
/// that is in it.
#[derive(Debug)]
pub(crate) struct Noted {
    /// Where it really is, without a link in the path.
    real: PathBuf,
    attributes: Attributes,
    amount: Amount,
    list: List,
}

/// Why a removal has stopped.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Stopped {
    /// The entry is not as it was noted. Nothing was removed.
    Changed,
    /// A folder is not where it was, after so many were removed.
    Moved(usize),
    /// The server did not remove `path`, which begins with the entry's name.
    Failed {
        path: PathBuf,
        reason: String,
        removed: usize,
    },
    /// The connection ended, or the user did not want it any more.
    Cut {
        removed: usize,
        without_answer: Open,
    },
}

/// What the server had been asked to remove when it was cut off, without an
/// answer. That can be gone or not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Open {
    Nothing,
    /// Something that is in the entry.
    Inside,
    /// The entry itself, which was the last.
    Itself,
}

/// The folders that are listed after those of the level above them.
struct Next {
    folders: Vec<PathBuf>,
    /// How many bytes these can still have.
    room: usize,
    /// How many bytes the path of one can have.
    longest: usize,
}

impl Next {
    /// False when it is too deep in folders for a server to list it.
    fn push(&mut self, folder: PathBuf) -> io::Result<bool> {
        let bytes = folder.as_os_str().len();
        if bytes > self.longest {
            return Ok(false);
        }
        let bytes = bytes + size_of::<PathBuf>();
        self.room = self.room.checked_sub(bytes).ok_or_else(too_many)?;
        self.folders.push(folder);
        Ok(true)
    }
}

/// All that is in a folder, in blocks. Each has one folder and some of the
/// entries in it. A folder comes after the one that it is in, so that the list
/// is read from its end.
#[derive(Debug)]
struct List {
    /// The first blocks, when they are too many for the memory.
    file: Option<(File, u64)>,
    /// What of the file the disk may not have yet.
    unsynced: Unsynced,
    memory: Vec<u8>,
    /// The most bytes in all.
    most: u64,
    /// How many bytes the folders of one level can have together.
    waiting: usize,
}

impl Default for List {
    fn default() -> Self {
        Self {
            file: None,
            unsynced: Unsynced::default(),
            memory: Vec::new(),
            most: LIST,
            waiting: WAITING,
        }
    }
}

/// A block of the list. The paths are relative to the entry.
struct Block {
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

fn put(bytes: &mut Vec<u8>, name: &[u8]) {
    let size = u32::try_from(name.len()).expect("a name of a server is short");
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(name);
}

fn take<'a>(bytes: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let broken = || io::Error::from(io::ErrorKind::InvalidData);
    let (size, rest) = bytes.split_first_chunk::<4>().ok_or_else(broken)?;
    let size = u32::from_le_bytes(*size) as usize;
    let (name, rest) = rest.split_at_checked(size).ok_or_else(broken)?;
    *bytes = rest;
    Ok(name)
}

fn too_many() -> io::Error {
    io::Error::other("too many entries to delete at once")
}

impl List {
    /// Add a block, whose `entries` each have a byte for the kind before the
    /// name.
    fn push(&mut self, folder: &Path, entries: &[u8], work: Option<&Path>) -> io::Result<()> {
        let start = self.memory.len();
        put(&mut self.memory, folder.as_os_str().as_bytes());
        self.memory.extend_from_slice(entries);
        // The size comes last, as the list is read from the end.
        let size = u32::try_from(self.memory.len() - start).expect("blocks are small");
        self.memory.extend_from_slice(&size.to_le_bytes());
        let in_file = self.file.as_ref().map_or(0, |(_, size)| *size);
        if in_file + self.memory.len() as u64 > self.most {
            return Err(too_many());
        }
        if let Some(work) = work
            && self.memory.len() >= MEMORY
        {
            let (file, size) = match &mut self.file {
                Some(file) => file,
                None => self.file.insert((tempfile::tempfile_in(work)?, 0)),
            };
            let bytes = self.memory.len() as u64;
            file.write_all(&self.memory)?;
            *size += bytes;
            self.unsynced.wrote(bytes, file, None)?;
            self.memory.clear();
        }
        Ok(())
    }

    /// Every block, the last one first.
    fn back(&self) -> Back<'_> {
        Back {
            memory: &self.memory,
            file: self.file.as_ref().map(|(file, size)| (file, *size)),
        }
    }
}

/// Reads a list from its end.
struct Back<'a> {
    /// What is not read yet.
    memory: &'a [u8],
    file: Option<(&'a File, u64)>,
}

impl Back<'_> {
    fn read(&mut self) -> io::Result<Option<Block>> {
        let broken = || io::Error::from(io::ErrorKind::InvalidData);
        if let Some((before, size)) = self.memory.split_last_chunk::<4>() {
            let size = u32::from_le_bytes(*size) as usize;
            let start = before.len().checked_sub(size).ok_or_else(broken)?;
            let (rest, block) = before.split_at(start);
            self.memory = rest;
            return Block::read(block).map(Some);
        }
        let Some((file, end)) = &mut self.file else {
            return Ok(None);
        };
        if *end == 0 {
            return Ok(None);
        }
        let mut size = [0; 4];
        let place = end.checked_sub(4).ok_or_else(broken)?;
        file.read_exact_at(&mut size, place)?;
        let size = u32::from_le_bytes(size);
        let start = place.checked_sub(size.into()).ok_or_else(broken)?;
        let mut bytes = vec![0; size as usize];
        file.read_exact_at(&mut bytes, start)?;
        *end = start;
        Block::read(&bytes).map(Some)
    }
}

impl Iterator for Back<'_> {
    type Item = io::Result<Block>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read().transpose()
    }
}

impl Block {
    fn read(mut bytes: &[u8]) -> io::Result<Self> {
        let folder = PathBuf::from(OsStr::from_bytes(take(&mut bytes)?));
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        while let Some((is_folder, rest)) = bytes.split_first() {
            bytes = rest;
            let path = folder.join(OsStr::from_bytes(take(&mut bytes)?));
            if *is_folder == 0 {
                files.push(path);
            } else {
                folders.push(path);
            }
        }
        Ok(Self { files, folders })
    }
}

/// Look at the entry `path` and all that is in it. Links are not followed.
/// `update` gets what the entry is at once, and then how much was found.
/// A long list goes to a file in the folder `work`.
pub(crate) fn note(
    files: &Files,
    path: &Path,
    work: Option<&Path>,
    update: &mut dyn FnMut(&Attributes, &Amount),
    stop: Stop,
) -> Result<Noted, Error> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::Refused("The folder root cannot be deleted.".into()));
    };
    let attributes = files.look(path, stop)?;
    let mut noted = Noted {
        real: files.resolve(folder, stop)?.join(name),
        attributes,
        amount: Amount::default(),
        list: List::default(),
    };
    update(&attributes, &noted.amount);
    if attributes.is_folder() {
        noted.list_all(files, work, update, stop)?;
    }
    Ok(noted)
}

impl Noted {
    /// Where the entry really is.
    pub(crate) fn real(&self) -> &Path {
        &self.real
    }

    pub(crate) fn is_folder(&self) -> bool {
        self.attributes.is_folder()
    }

    pub(crate) fn is_link(&self) -> bool {
        self.attributes.is_link()
    }

    #[cfg(test)]
    pub(crate) fn amount(&self) -> Amount {
        self.amount
    }

    /// Put all that is in the folder on the list, one level after another.
    fn list_all(
        &mut self,
        files: &Files,
        work: Option<&Path>,
        update: &mut dyn FnMut(&Attributes, &Amount),
        stop: Stop,
    ) -> Result<(), Error> {
        let mut level = vec![PathBuf::new()];
        while !level.is_empty() {
            let mut next = Next {
                folders: Vec::new(),
                room: self.list.waiting,
                longest: PATH_BYTES.saturating_sub(self.real.as_os_str().len() + 1),
            };
            for part in level.chunks(FOLDERS) {
                self.list_some(files, part, &mut next, work, update, stop)?;
            }
            level = next.folders;
        }
        Ok(())
    }

    /// Put what is in these folders on the list. The folders in them come to
    /// `next`.
    fn list_some(
        &mut self,
        files: &Files,
        folders: &[PathBuf],
        next: &mut Next,
        work: Option<&Path>,
        update: &mut dyn FnMut(&Attributes, &Amount),
        stop: Stop,
    ) -> Result<(), Error> {
        let full: Vec<_> = folders
            .iter()
            .map(|folder| self.real.join(folder))
            .collect();
        // What was found in each and is not on the list yet.
        let mut found: Vec<Vec<u8>> = vec![Vec::new(); folders.len()];
        let mut failed = None;
        let (mut unreadable, mut is_deep) = (false, false);
        let mut each = |at: usize, entry: Name| {
            let entries = &mut found[at];
            let is_folder = entry.attributes.is_folder();
            entries.push(u8::from(is_folder));
            put(entries, entry.name.as_bytes());
            if is_folder {
                self.amount.folders += 1;
                match next.push(folders[at].join(&entry.name)) {
                    Ok(taken) => is_deep |= !taken,
                    Err(error) => failed = Some(error),
                }
            } else {
                self.amount.files += 1;
            }
            if (self.amount.files + self.amount.folders).is_multiple_of(256) {
                update(&self.attributes, &self.amount);
            }
            if entries.len() >= BLOCK {
                let pushed = self.list.push(&folders[at], entries, work);
                entries.clear();
                failed = failed.take().or(pushed.err());
            }
            failed.is_none()
        };
        let mut done = |_, listed: Result<(), Error>| unreadable |= listed.is_err();
        files.list_all(&full, &mut each, &mut done, stop)?;
        if let Some(error) = failed {
            return Err(error.into());
        }
        self.amount.unreadable |= unreadable || is_deep;
        for (folder, entries) in folders.iter().zip(found) {
            if !entries.is_empty() {
                self.list.push(folder, &entries, work)?;
            }
        }
        update(&self.attributes, &self.amount);
        Ok(())
    }

    /// Remove the entry and all that is on its list. `progress` gets how many
    /// were removed so far.
    pub(crate) fn remove(
        &self,
        files: &Files,
        progress: &mut dyn FnMut(usize),
        stop: Stop,
    ) -> Result<usize, Stopped> {
        self.remove_in_rounds(files, ROUND, progress, stop)
    }

    /// The same with `round` entries at a time.
    fn remove_in_rounds(
        &self,
        files: &Files,
        round: usize,
        progress: &mut dyn FnMut(usize),
        stop: Stop,
    ) -> Result<usize, Stopped> {
        let mut removal = Removal {
            noted: self,
            files,
            stop,
            round,
            waiting: Vec::new(),
            are_folders: false,
            removed: 0,
            progress,
        };
        removal.look_again()?;
        if self.is_folder() {
            for block in self.list.back() {
                let block = block.map_err(|error| removal.failed(Path::new(""), &error.into()))?;
                removal.block(&block)?;
            }
            removal.end_round()?;
        }
        removal.last()?;
        Ok(removal.removed)
    }
}

/// A removal that goes on.
struct Removal<'a> {
    noted: &'a Noted,
    files: &'a Files,
    stop: Stop<'a>,
    round: usize,
    /// What the next round removes, relative to the entry.
    waiting: Vec<PathBuf>,
    /// Whether these are folders, which are empty by then.
    are_folders: bool,
    removed: usize,
    progress: &'a mut dyn FnMut(usize),
}

/// Whether nothing has changed that a server tells. That it was read does not
/// matter.
fn is_same(one: &Attributes, other: &Attributes) -> bool {
    let of = |found: &Attributes| (found.mode, found.size, found.times.map(|times| times.1));
    of(one) == of(other)
}

impl Removal<'_> {
    /// The entry is still what the user was asked about.
    fn look_again(&self) -> Result<(), Stopped> {
        let real = &self.noted.real;
        let folder = real.parent().unwrap_or(real);
        let looked = self.files.step(Step::LookAgain).and_then(|()| {
            let is_there = self.files.resolve(folder, self.stop)?.as_os_str() == folder.as_os_str();
            let now = self.files.look(real, self.stop)?;
            Ok(is_there && is_same(&now, &self.noted.attributes))
        });
        match looked {
            Ok(true) => Ok(()),
            Ok(false) | Err(Error::NoSuchFile) => Err(Stopped::Changed),
            Err(error) => Err(self.failed(Path::new(""), &error)),
        }
    }

    /// Remove what is in one folder. The folders in it are empty already, as
    /// they came before it.
    fn block(&mut self, block: &Block) -> Result<(), Stopped> {
        for file in &block.files {
            self.add(file, false)?;
        }
        for folder in &block.folders {
            self.add(folder, true)?;
        }
        Ok(())
    }

    /// Remove this in the next round.
    fn add(&mut self, path: &Path, is_folder: bool) -> Result<(), Stopped> {
        let has_some = |waiting: &PathBuf| waiting.starts_with(path);
        // What a folder has in it has to go in a round before it.
        if self.waiting.len() >= self.round
            || self.are_folders != is_folder
            || (is_folder && self.waiting.iter().any(has_some))
        {
            self.end_round()?;
        }
        self.are_folders = is_folder;
        self.waiting.push(path.to_owned());
        Ok(())
    }

    /// Remove what waits.
    fn end_round(&mut self) -> Result<(), Stopped> {
        let waiting = std::mem::take(&mut self.waiting);
        if waiting.is_empty() {
            return Ok(());
        }
        // The folder of each file, and each folder that goes.
        let folders: HashSet<&Path> = if self.are_folders {
            waiting.iter().map(PathBuf::as_path).collect()
        } else {
            waiting.iter().filter_map(|path| path.parent()).collect()
        };
        self.check(folders.into_iter().collect())?;
        self.remove(&waiting, self.are_folders)
    }

    /// Each of these folders is a folder, and where it was. A folder that is
    /// checked by its path has every folder above it checked too.
    fn check(&self, folders: Vec<&Path>) -> Result<(), Stopped> {
        let full: Vec<_> = folders.iter().map(|folder| self.full(folder)).collect();
        let mut wrong = false;
        let mut failed = None;
        let mut found = |at: usize, place: Result<(PathBuf, Attributes), Error>| match place {
            Ok((real, now)) => {
                wrong |= !now.is_folder() || real.as_os_str() != full[at].as_os_str();
            }
            Err(Error::NoSuchFile) => wrong = true,
            Err(error) => failed = Some((at, error)),
        };
        let looked = self.files.step(Step::Check);
        let looked = looked.and_then(|()| self.files.place_all(&full, &mut found, self.stop));
        if let Err(error) = looked {
            return Err(self.failed(Path::new(""), &error));
        }
        if wrong {
            return Err(Stopped::Moved(self.removed));
        }
        match failed {
            Some((at, error)) => Err(self.failed(folders[at], &error)),
            None => Ok(()),
        }
    }

    /// Remove all of these at once.
    fn remove(&mut self, paths: &[PathBuf], are_folders: bool) -> Result<(), Stopped> {
        let full: Vec<_> = paths.iter().map(|path| self.full(path)).collect();
        let mut answers = 0;
        let mut failed: Option<(usize, Error)> = None;
        let mut removed = |at: usize, result: Result<(), Error>| {
            answers += 1;
            match result {
                Ok(()) => {
                    self.removed += 1;
                    (self.progress)(self.removed);
                }
                Err(error) => {
                    if failed.as_ref().is_none_or(|(first, _)| at < *first) {
                        failed = Some((at, error));
                    }
                }
            }
        };
        let started = self.files.step(Step::Remove);
        let was_asked = started.is_ok();
        let result = started.and_then(|()| {
            let files = self.files;
            files.remove_all(&full, are_folders, &mut removed, self.stop)
        });
        if let Err(error) = result {
            let stopped = self.failed(Path::new(""), &error);
            return Err(match stopped {
                Stopped::Cut { removed, .. } => Stopped::Cut {
                    removed,
                    without_answer: if !was_asked || answers == paths.len() {
                        Open::Nothing
                    } else if paths.iter().any(|path| path.as_os_str().is_empty()) {
                        Open::Itself
                    } else {
                        Open::Inside
                    },
                },
                stopped => stopped,
            });
        }
        match failed {
            None => Ok(()),
            Some((at, error)) => Err(self.not_removed(&paths[at], are_folders, &error)),
        }
    }

    /// Servers do not say why they keep a folder. The usual reason is that
    /// something is in it.
    fn not_removed(&self, path: &Path, is_folder: bool, error: &Error) -> Stopped {
        let mut is_empty = true;
        if is_folder {
            let mut each = |_: Name| {
                is_empty = false;
                false
            };
            // Without an answer the server's reason is all there is.
            let _ = self.files.list(&self.full(path), &mut each, self.stop);
        }
        match self.failed(path, error) {
            Stopped::Failed { path, removed, .. } if !is_empty => Stopped::Failed {
                path,
                reason: "it is not empty".into(),
                removed,
            },
            stopped => stopped,
        }
    }

    /// Remove the entry itself.
    fn last(&mut self) -> Result<(), Stopped> {
        let itself = PathBuf::new();
        if self.noted.is_folder() {
            self.check(vec![&itself])?;
        }
        self.remove(&[itself], self.noted.is_folder())
    }

    fn full(&self, path: &Path) -> PathBuf {
        if path.as_os_str().is_empty() {
            self.noted.real.clone()
        } else {
            self.noted.real.join(path)
        }
    }

    fn failed(&self, path: &Path, error: &Error) -> Stopped {
        if matches!(error, Error::Gone | Error::Stopped) {
            return Stopped::Cut {
                removed: self.removed,
                without_answer: Open::Nothing,
            };
        }
        let name = PathBuf::from(self.noted.real.file_name().unwrap_or_default());
        Stopped::Failed {
            path: if path.as_os_str().is_empty() {
                name
            } else {
                name.join(path)
            },
            reason: error.to_string(),
            removed: self.removed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::files::tests::{Remote, text};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
        sync::atomic::{AtomicUsize, Ordering},
    };

    const ON: Stop = &|| false;

    /// A folder with everything that can be in one, and what is outside of it.
    fn tree(remote: &Remote) -> PathBuf {
        let top = remote.path("top");
        fs::create_dir_all(top.join("a/b/c")).unwrap();
        fs::create_dir_all(top.join("empty")).unwrap();
        for at in 0..5 {
            for folder in ["", "a", "a/b", "a/b/c"] {
                fs::write(top.join(folder).join(format!("file {at}")), "x").unwrap();
            }
        }
        let outside = remote.path("outside");
        fs::create_dir_all(outside.join("b/c")).unwrap();
        for folder in ["", "b", "b/c"] {
            for at in 0..5 {
                fs::write(outside.join(folder).join(format!("file {at}")), "keep").unwrap();
            }
        }
        symlink("../outside", top.join("to a folder")).unwrap();
        symlink("nowhere", top.join("a/broken")).unwrap();
        top
    }

    /// Whether everything outside is still there.
    #[track_caller]
    fn assert_outside_is_whole(outside: &Path) {
        for folder in ["", "b", "b/c"] {
            for at in 0..5 {
                let file = outside.join(folder).join(format!("file {at}"));
                assert_eq!(fs::read(file).unwrap(), b"keep");
            }
        }
    }

    fn note_it(files: &Files, path: &Path) -> Noted {
        note(files, path, None, &mut |_, _| {}, ON).unwrap()
    }

    fn remove_it(files: &Files, noted: &Noted) -> Result<usize, Stopped> {
        noted.remove_in_rounds(files, 2, &mut |_| {}, ON)
    }

    /// A server can do what it is asked in any order, so a folder goes only
    /// after the answers for all that was in it.
    #[test]
    fn a_folder_goes_after_what_is_in_it() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let top = remote.path("top");
        fs::create_dir_all(top.join("a/b/c")).unwrap();
        let files = remote.files();
        let noted = note_it(&files, &top);
        let rounds = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = rounds.clone();
        files.at_each_step(move |step| {
            seen.fetch_add(usize::from(step == Step::Remove), Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(noted.remove(&files, &mut |_| {}, ON), Ok(4));
        assert_eq!(rounds.load(Ordering::Relaxed), 4);
        assert!(!top.exists());
    }

    /// Everything goes, a link itself and not what it leads to.
    #[test]
    fn a_folder_is_removed_with_all_that_is_in_it() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        for round in [1, 2, 3, ROUND] {
            let top = tree(&remote);
            let mut seen = Vec::new();
            let mut update = |found: &Attributes, amount: &Amount| {
                assert!(found.is_folder());
                seen.push(amount.files + amount.folders);
            };
            let noted = note(&files, &top, None, &mut update, ON).unwrap();
            assert_eq!(seen.first(), Some(&0));
            assert!(seen.is_sorted());
            let amount = noted.amount();
            assert_eq!((amount.files, amount.folders), (22, 4));
            assert!(!amount.unreadable && noted.is_folder() && !noted.is_link());
            assert_eq!(noted.real(), top);
            let mut told = Vec::new();
            let removed = noted.remove_in_rounds(&files, round, &mut |all| told.push(all), ON);
            assert_eq!(removed, Ok(27));
            assert_eq!(told, (1..=27).collect::<Vec<_>>());
            assert_eq!(remote.names(), ["outside"]);
            assert_outside_is_whole(&remote.path("outside"));
        }

        // One file, and links to a file, a folder and nothing.
        let file = remote.write("file", b"text");
        for target in ["file", "outside", "nowhere"] {
            let link = remote.path("link");
            symlink(target, &link).unwrap();
            let noted = note_it(&files, &link);
            assert!(noted.is_link() && !noted.is_folder());
            assert_eq!(noted.real(), link);
            assert_eq!(noted.remove(&files, &mut |_| {}, ON), Ok(1));
        }
        assert_eq!(remote.names(), ["file", "outside"]);
        // Through a link to its folder it is noted where it is.
        symlink("outside", remote.path("link")).unwrap();
        let noted = note_it(&files, &remote.path("link/b"));
        assert_eq!(noted.real(), remote.path("outside/b"));
        assert_eq!(noted.remove(&files, &mut |_| {}, ON), Ok(12));
        assert_eq!(
            note_it(&files, &file).remove(&files, &mut |_| {}, ON),
            Ok(1)
        );
        let gone = note(&files, &file, None, &mut |_, _| {}, ON);
        assert!(matches!(gone, Err(Error::NoSuchFile)));
    }

    /// Names are bytes, and ede changes nothing about them.
    #[test]
    fn every_name_is_removed_by_its_bytes() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let mut names: Vec<&[u8]> = vec![b"-rf", b" a  b ", b"it's", b"a\nb", b"%20?#", b"*"];
        if cfg!(target_os = "linux") {
            names.push(b"\xff\xfe");
        }
        let top = remote.path("top");
        for name in &names {
            let folder = top.join(OsStr::from_bytes(name));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(OsStr::from_bytes(name)), "").unwrap();
        }
        let files = remote.files();
        let removed = note_it(&files, &top).remove(&files, &mut |_| {}, ON);
        assert_eq!(removed, Ok(2 * names.len() + 1));
        assert!(!top.exists());
    }

    /// What is not as it was noted stays, with everything in it.
    #[test]
    fn an_entry_that_changed_is_not_removed() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let file = remote.path("file");
        let write = |path: &Path, text: &str, seconds: u64| {
            fs::write(path, text).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let changes: [&dyn Fn(); 6] = [
            &|| write(&file, "another", 1000),
            &|| write(&file, "text", 1001),
            &|| fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap(),
            &|| fs::remove_file(&file).unwrap(),
            &|| {
                fs::remove_file(&file).unwrap();
                fs::create_dir(&file).unwrap();
            },
            &|| {
                fs::rename(&file, remote.path("other")).unwrap();
                symlink("other", &file).unwrap();
            },
        ];
        for change in changes {
            write(&file, "text", 1000);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            let noted = note_it(&files, &file);
            change();
            let before = remote.names();
            assert_eq!(remove_it(&files, &noted), Err(Stopped::Changed));
            assert_eq!(remote.names(), before);
            let _ = fs::remove_file(&file);
            let _ = fs::remove_dir(&file);
        }
        // Reading it changes nothing.
        write(&file, "text", 1000);
        let noted = note_it(&files, &file);
        let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
        File::open(&file).unwrap().set_times(times).unwrap();
        assert_eq!(remove_it(&files, &noted), Ok(1));

        // A link to a folder that looks the same takes the folder's place, or
        // that of the folder above.
        for place in ["a/top", "a"] {
            let _ = fs::remove_dir_all(remote.path("a"));
            let _ = fs::remove_dir_all(remote.path("real"));
            for folder in ["a/top", "real/top"] {
                let folder = remote.path(folder);
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("file"), "").unwrap();
                let times = fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH);
                File::open(&folder).unwrap().set_times(times).unwrap();
            }
            let noted = note_it(&files, &remote.path("a/top"));
            fs::rename(remote.path(place), remote.path("away")).unwrap();
            let target = if place == "a" { "real" } else { "../real/top" };
            symlink(target, remote.path(place)).unwrap();
            assert_eq!(remove_it(&files, &noted), Err(Stopped::Changed));
            assert!(remote.path("real/top/file").exists());
            fs::remove_file(remote.path(place)).unwrap();
            fs::remove_dir_all(remote.path("away")).unwrap();
        }
    }

    /// A link takes the place of a folder during the removal, before ede goes
    /// into it and when some of it is gone, or the place of a folder above that.
    /// Nothing where it leads to is removed.
    #[test]
    fn a_folder_that_is_swapped_for_a_link_ends_the_removal() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        // The folder, what it leads to in its place, and how many were removed.
        for (folder, target, at) in [
            ("a/b/c", "b/c", 0),
            ("a/b/c", "b/c", 2),
            ("a/b", "b", 2),
            ("a", "", 2),
            ("a", "", 14),
        ] {
            let top = tree(&remote);
            let outside = remote.path("outside");
            let noted = note_it(&files, &top);
            let removed = std::sync::Arc::new(AtomicUsize::new(0));
            let (seen, away) = (removed.clone(), remote.path("away"));
            let (place, target) = (top.join(folder), outside.join(target));
            files.at_each_step(move |step| {
                if step == Step::Check && seen.load(Ordering::Relaxed) >= at && !away.exists() {
                    fs::rename(&place, &away).unwrap();
                    symlink(&target, &place).unwrap();
                }
                Ok(())
            });
            let mut progress = |now| removed.store(now, Ordering::Relaxed);
            let result = noted.remove_in_rounds(&files, 2, &mut progress, ON);
            files.at_each_step(|_| Ok(()));
            let count = removed.load(Ordering::Relaxed);
            assert_eq!(result, Err(Stopped::Moved(count)), "{folder}");
            assert!((at..at + 2).contains(&count), "{count}");
            assert_outside_is_whole(&outside);
            for name in ["top", "outside", "away"] {
                fs::remove_dir_all(remote.path(name)).unwrap();
            }
        }
    }

    /// The way to the entry changes when all that was in it is gone: an empty
    /// folder of the same name elsewhere stays.
    #[test]
    fn the_last_step_looks_at_the_way_too() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        for at in ["way/top", "other/top"] {
            fs::create_dir_all(remote.path(at)).unwrap();
        }
        fs::write(remote.path("way/top/file"), "x").unwrap();
        let noted = note_it(&files, &remote.path("way/top"));
        let mut progress = |removed| {
            if removed == 1 {
                fs::rename(remote.path("way"), remote.path("away")).unwrap();
                symlink("other", remote.path("way")).unwrap();
            }
        };
        let result = noted.remove(&files, &mut progress, ON);
        assert_eq!(result, Err(Stopped::Moved(1)));
        assert!(remote.path("other/top").exists());
        assert!(remote.path("away/top").exists());
    }

    /// Only what was noted goes. What came since stays, and so does its folder.
    #[test]
    fn what_was_not_noted_stays() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let top = tree(&remote);
        let noted = note_it(&files, &top);
        fs::write(top.join("a/b/new"), "new").unwrap();
        let removed = remove_it(&files, &noted);
        let Err(Stopped::Failed {
            path,
            reason,
            removed,
        }) = removed
        else {
            panic!("{removed:?}");
        };
        assert_eq!(path, Path::new("top/a/b"));
        assert_eq!(reason, "it is not empty");
        assert!(removed >= 11, "{removed}");
        assert_eq!(fs::read(top.join("a/b/new")).unwrap(), b"new");
        assert!(!top.join("a/b/c").exists());
        assert_eq!(fs::read_dir(top.join("a/b")).unwrap().count(), 1);
    }

    /// The first thing that the server refuses ends it.
    #[test]
    fn a_removal_ends_at_the_first_error() {
        let Some(remote) = Remote::new() else {
            return;
        };
        if nix::unistd::geteuid().is_root() {
            eprintln!("skipped: nothing is refused to root");
            return;
        }
        let files = remote.files();
        let top = tree(&remote);
        let mode = |mode| fs::set_permissions(top.join("a/b"), fs::Permissions::from_mode(mode));
        let noted = note_it(&files, &top);
        mode(0o555).unwrap();
        let removed = remove_it(&files, &noted);
        mode(0o755).unwrap();
        let Err(Stopped::Failed { path, reason, .. }) = removed else {
            panic!("{removed:?}");
        };
        assert!(path.starts_with("top/a/b"), "{}", path.display());
        assert_eq!(reason, "Permission denied");
        assert!(top.join("a/b/file 0").exists() && top.join("a/file 0").exists());

        // What could not be listed is said, and stays.
        mode(0o000).unwrap();
        let noted = note_it(&files, &top);
        let removed = remove_it(&files, &noted);
        mode(0o755).unwrap();
        assert!(noted.amount().unreadable);
        assert!(
            matches!(removed, Err(Stopped::Failed { .. })),
            "{removed:?}"
        );
        assert!(top.join("a/b/file 0").exists());
    }

    /// The connection ends: it is known how much is gone, unless there were
    /// requests without an answer.
    #[test]
    fn a_removal_without_a_connection_ends() {
        let Some(mut remote) = Remote::new() else {
            return;
        };
        for step in [Step::Check, Step::Remove] {
            let top = tree(&remote);
            let files = remote.files();
            let noted = note_it(&files, &top);
            let (cut, seen) = (files.clone(), AtomicUsize::new(0));
            files.at_each_step(move |at| {
                if at == step && seen.fetch_add(1, Ordering::Relaxed) == 3 {
                    cut.cut();
                }
                Ok(())
            });
            let removed = remove_it(&files, &noted);
            let without_answer = match step {
                Step::Check => Open::Nothing,
                _ => Open::Inside,
            };
            let cut = Stopped::Cut {
                removed: 6,
                without_answer,
            };
            assert_eq!(removed, Err(cut));
            assert_eq!(fs::read_dir(top.join("a/b/c")).unwrap().count(), 0);
            remote.connect_again();
            let again = note_it(&remote.files(), &top);
            assert_eq!(remove_it(&remote.files(), &again), Ok(27 - 6));
        }
    }

    /// A server that has more and more folders in folders does not fill the
    /// memory with them.
    #[test]
    fn folders_that_wait_have_an_end() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let top = remote.path("top");
        for at in 10..50 {
            fs::create_dir_all(top.join(format!("{at}/inside"))).unwrap();
        }
        let files = remote.files();
        let list = |waiting: usize| {
            let mut noted = note_it(&files, &remote.path(""));
            noted.amount = Amount::default();
            noted.list = List {
                waiting,
                ..List::default()
            };
            let listed = noted.list_all(&files, None, &mut |_, _| {}, ON);
            listed.map(|()| noted.amount.folders)
        };
        let most = 40 * ("top/10/inside".len() + size_of::<PathBuf>());
        assert_eq!(list(most).unwrap(), 81);
        let error = list(most - 1).unwrap_err().to_string();
        assert!(error.contains("too many entries"), "{error}");

        // One that is too deep to be listed does not wait.
        let mut next = Next {
            folders: Vec::new(),
            room: 1000,
            longest: 10,
        };
        assert!(next.push("1234567/90".into()).unwrap());
        assert!(!next.push("1234567/901".into()).unwrap());
        assert_eq!(next.folders, [PathBuf::from("1234567/90")]);
    }

    /// The list of a server that never comes to an end does.
    #[test]
    fn a_list_has_an_end() {
        let work = tempfile::tempdir().unwrap();
        for work in [None, Some(work.path())] {
            let most = 3 * MEMORY as u64;
            let mut list = List {
                most,
                ..List::default()
            };
            let block = vec![0; BLOCK];
            let pushed = (0..100).find_map(|_| list.push(Path::new("a"), &block, work).err());
            assert!(pushed.unwrap().to_string().contains("too many entries"));
            let in_file = list.file.map_or(0, |(_, size)| size);
            let all = in_file + list.memory.len() as u64;
            assert!((most..most + 2 * BLOCK as u64).contains(&all), "{all}");
        }
    }

    /// Linux counts what waits for the disk as memory of ede, and kills it when
    /// a limit is reached before the disk has taken enough.
    #[cfg(target_os = "linux")]
    #[test]
    fn little_of_a_long_list_waits_for_the_disk() {
        let work = tempfile::tempdir().unwrap();
        let mut list = List::default();
        let block = vec![0; BLOCK];
        for _ in 0..(40 << 20) / BLOCK {
            list.push(Path::new("a"), &block, Some(work.path()))
                .unwrap();
        }
        let (file, size) = list.file.unwrap();
        assert!(size > 32 << 20);
        let waiting = crate::test_support::unsynced(&file).unwrap_or(0);
        assert!(waiting <= 8 << 20, "{waiting} bytes wait");
    }

    /// A long list goes to a file, and is read from its end like a short one.
    #[test]
    fn a_long_list_is_kept_in_a_file() {
        let work = tempfile::tempdir().unwrap();
        for work in [None, Some(work.path())] {
            let mut list = List::default();
            let name = "x".repeat(200);
            for at in 0..20_000 {
                let mut entries = vec![u8::from(at % 2 == 0)];
                put(&mut entries, format!("{name}{at}").as_bytes());
                list.push(Path::new("folder"), &entries, work).unwrap();
            }
            assert_eq!(list.file.is_some(), work.is_some());
            assert!(work.is_none() || list.memory.len() < MEMORY);
            let mut at = 20_000;
            for block in list.back() {
                at -= 1;
                let Block { files, folders } = block.unwrap();
                let path = Path::new("folder").join(format!("{name}{at}"));
                let expected = (vec![path], Vec::new());
                assert!(if at % 2 == 0 {
                    (folders, files) == expected
                } else {
                    (files, folders) == expected
                });
            }
            assert_eq!(at, 0);
        }
        // Nobody else sees the file.
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 0);
    }

    /// Wide and deep folders need no more requests than they have to. The names
    /// of one folder come in several blocks.
    #[test]
    fn a_large_folder_goes_in_rounds() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let top = remote.path("top");
        for folder in 0..40 {
            let folder = top.join(format!("folder {folder}"));
            fs::create_dir_all(&folder).unwrap();
            for file in 0..5 {
                fs::write(folder.join(file.to_string()), "").unwrap();
            }
        }
        let wide = top.join("wide");
        fs::create_dir(&wide).unwrap();
        let long = String::from_utf8(text(200).iter().map(|byte| b'a' + byte % 26).collect());
        let long = long.unwrap();
        for file in 0..1000 {
            fs::write(wide.join(format!("{long}{file}")), "").unwrap();
        }
        let files = remote.files();
        let work = tempfile::tempdir().unwrap();
        let noted = note(&files, &top, Some(work.path()), &mut |_, _| {}, ON).unwrap();
        assert_eq!((noted.amount().files, noted.amount().folders), (1200, 41));
        assert!(noted.list.back().count() > 42);
        let rounds = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = rounds.clone();
        files.at_each_step(move |step| {
            seen.fetch_add(usize::from(step == Step::Remove), Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(noted.remove(&files, &mut |_| {}, ON), Ok(1242));
        let rounds = rounds.load(Ordering::Relaxed);
        assert!(rounds <= 1200 / ROUND + 41 / ROUND + 4, "{rounds}");
        assert!(!top.exists());
        assert!(fs::metadata(remote.path(".")).unwrap().nlink() > 0);
    }
}
