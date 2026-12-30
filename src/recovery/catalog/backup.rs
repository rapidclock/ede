//! The list of the unsaved edits that are backed up while ede runs.
//!
//! ede does not copy a text to back it up: its working files have every edit
//! (see [`crate::document`]). What is left to do is to have them on the disk, and
//! to note where in them the texts are. That note is an [`Entry`] in the file
//! [`FILE`] of the Instance's folder. After a crash the next ede finds the texts
//! with it and puts them on the rows of their tabs (see
//! [`registry::Registry`](super::registry::Registry)).
//!
//! Each tab has a history of its own in the list, and only its last note counts:
//! an entry, that its edits have ended, or that they are exactly those that its row
//! has already. That edits have ended is in the list before anything else follows
//! from it, so whoever finds the list later can complete the rest.
//!
//! # The file
//!
//! It begins with [`MAGIC`], and each note with [`MARK`], a length and a CRC-32 of
//! that and of what follows. A note that was written only in part when ede ended is
//! at the end and was never relied on, so it is left out. One that is damaged and
//! has others behind it is left out too, and [`Notes::is_damaged`] says so.

use super::{
    Check, Id, Options, SavedView, Server,
    codec::{Decoder, Encoder, decode_server},
    invalid, private_open,
};
use crate::document::{Folder, IoPoint, LeftTexts, Noted};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// The name of the list in the folder of an Instance.
pub(super) const FILE: &str = "backup";
/// The name of a new one until it is complete.
const STAGE: &str = "backup.new";
/// The name of a list of which only a part could be read, once that part has been
/// taken over.
const DAMAGED: &str = "backup.damaged";
/// The last character is the version. Another one is left alone.
const MAGIC: &[u8; 8] = b"EDEBACK1";
/// What each note begins with.
const MARK: [u8; 4] = *b"\x1e\x02ed";
/// The mark, the length and the check.
const FRAME_BYTES: usize = 16;
const MAX_NOTE_BYTES: usize = 1 << 20;
/// What a disk writes as a whole.
const SECTOR_BYTES: usize = 512;
/// The list is written anew when it is longer than this and most of it is old.
const LONG_BYTES: u64 = 1 << 20;

/// Where the unsaved edits of a tab are, and what else it takes to get them back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    /// What the edits are known by from now on.
    pub(crate) id: Id,
    pub(crate) tab: Id,
    pub(crate) session: Id,
    pub(crate) path: PathBuf,
    /// Where the file is, when it is not on this computer.
    pub(crate) server: Option<Server>,
    pub(crate) texts: LeftTexts,
    pub(crate) noted: Noted,
    /// The kept edits that are part of the text. It takes their place.
    pub(crate) kept: Vec<Id>,
    pub(crate) view: Option<SavedView>,
    /// In milliseconds since 1970.
    pub(crate) time: u64,
}

impl Entry {
    /// What was known about the file, which has the name `path` now: it can have been
    /// renamed in ede since.
    pub(crate) fn noted_at(&self, path: &Path) -> Noted {
        let mut noted = self.noted.clone();
        if path.as_os_str() != self.path.as_os_str() {
            noted.retarget(&[(self.path.clone(), path.to_owned())]);
        }
        noted
    }
}

/// What the list says about a tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Note {
    Entry(Box<Entry>),
    /// This Instance has no unsaved edits in the tab any more, and these kept edits
    /// have ended with them.
    Ended {
        tab: Id,
        kept: Vec<Id>,
    },
    /// The text of the tab is that of these kept edits, wherever they are by now.
    Same {
        tab: Id,
        kept: Id,
    },
}

impl Note {
    pub(crate) fn tab(&self) -> Id {
        match self {
            Self::Entry(entry) => entry.tab,
            Self::Ended { tab, .. } | Self::Same { tab, .. } => *tab,
        }
    }

    /// Whether somebody has to do something about it after a crash.
    fn matters(&self) -> bool {
        match self {
            Self::Entry(_) => true,
            Self::Ended { kept, .. } => !kept.is_empty(),
            Self::Same { .. } => false,
        }
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Encoder(vec![0; FRAME_BYTES]);
        match self {
            Self::Entry(entry) => {
                bytes.byte(1);
                for id in [entry.tab, entry.id, entry.session] {
                    bytes.id(id);
                }
                bytes.bytes(entry.path.as_os_str().as_bytes())?;
                bytes.optional(entry.server.clone(), Encoder::server)?;
                bytes.left(&entry.texts)?;
                bytes.noted_with_version(&entry.noted)?;
                bytes.ids(&entry.kept);
                bytes.optional(entry.view, Encoder::view)?;
                bytes.word(entry.time);
            }
            Self::Ended { tab, kept } => {
                bytes.byte(2);
                bytes.id(*tab);
                bytes.ids(kept);
            }
            Self::Same { tab, kept } => {
                bytes.byte(3);
                bytes.id(*tab);
                bytes.id(*kept);
            }
        }
        let mut bytes = bytes.0;
        let length = bytes.len() - FRAME_BYTES;
        if length > MAX_NOTE_BYTES {
            return Err(invalid("A note about unsaved edits is too long"));
        }
        bytes[..4].copy_from_slice(&MARK);
        let length = length as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes[8..12].copy_from_slice(&(!length).to_le_bytes());
        let check = check(&bytes);
        bytes[12..16].copy_from_slice(&check.to_le_bytes());
        Ok(bytes)
    }

    fn decode(mut data: &[u8]) -> io::Result<Self> {
        let note = match data.byte()? {
            1 => {
                let (tab, id, session) = (data.id()?, data.id()?, data.id()?);
                Self::Entry(Box::new(Entry {
                    id,
                    tab,
                    session,
                    path: data.path()?,
                    server: data.optional(decode_server)?,
                    texts: data.left()?,
                    noted: data.noted_with_version()?,
                    kept: data.ids()?,
                    view: data.optional(Decoder::view)?,
                    time: data.word()?,
                }))
            }
            2 => Self::Ended {
                tab: data.id()?,
                kept: data.ids()?,
            },
            3 => Self::Same {
                tab: data.id()?,
                kept: data.id()?,
            },
            _ => return Err(invalid("Unknown note about unsaved edits")),
        };
        if data.is_empty() {
            Ok(note)
        } else {
            Err(invalid("Trailing bytes after a note about unsaved edits"))
        }
    }

    /// The note at the start of `bytes` and its length, if there is a whole one.
    fn first(bytes: &[u8]) -> Option<(Self, usize)> {
        let end = frame(bytes)??;
        let bytes = bytes.get(..end)?;
        if number(bytes, 12)? != check(bytes) {
            return None;
        }
        Some((Self::decode(&bytes[FRAME_BYTES..]).ok()?, end))
    }
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The length of the note that begins here, with its frame. The outer `None` stands
/// for a frame that is cut off, the inner one for something else than a frame.
fn frame(bytes: &[u8]) -> Option<Option<usize>> {
    let mark = &MARK[..bytes.len().min(MARK.len())];
    if !bytes.starts_with(mark) {
        return Some(None);
    }
    let length = number(bytes, 4)?;
    let is_length = number(bytes, 8)? == !length && length as usize <= MAX_NOTE_BYTES;
    Some(is_length.then_some(length as usize + FRAME_BYTES))
}

/// Whether nothing but a note that was still being written begins at `at`, the end of
/// what can be read. Then it was never confirmed, and nobody misses it.
///
/// Its end is not there, or the disk has the length of the file already but not all
/// that belongs there: that reads as zeros, from the note or a sector of the disk on.
/// Everything else was damaged after it had been written.
fn was_being_written(bytes: &[u8], at: usize) -> bool {
    let written = bytes.len() - bytes.iter().rev().take_while(|byte| **byte == 0).count();
    let end = match written <= at {
        true => at,
        false => written.next_multiple_of(SECTOR_BYTES).min(bytes.len()),
    };
    let rest = &bytes[at..end];
    match frame(rest) {
        None => true,
        Some(None) => false,
        Some(Some(end)) => rest.len() < end,
    }
}

/// The CRC-32 of a framed note, but for the four bytes that have it.
fn check(note: &[u8]) -> u32 {
    let mut check = Check::default();
    check.add(&note[..12]);
    check.add(&note[FRAME_BYTES..]);
    check.value()
}

/// What a list says that an Instance has left behind.
#[derive(Debug, Default)]
pub(super) struct Notes {
    /// The last one about each tab, in the order in which they were written.
    pub(super) newest: Vec<Note>,
    /// Something else was there that can not be read any more.
    pub(super) is_damaged: bool,
}

/// What there is in the folder of an Instance.
#[derive(Debug)]
pub(super) enum Found {
    Nothing,
    /// A list that a newer ede has written.
    Newer,
    Notes(Notes),
}

impl Found {
    pub(super) fn read(directory: &Path) -> io::Result<Self> {
        let mut file = match private_open(&directory.join(FILE), false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::Nothing),
            file => file?,
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let (name, version) = MAGIC.split_at(MAGIC.len() - 1);
        let is_ours = bytes.starts_with(MAGIC);
        if !is_ours
            && bytes.starts_with(name)
            && let Some(other) = bytes.get(name.len())
            && other.is_ascii_graphic()
            && *other > version[0]
        {
            return Ok(Self::Newer);
        }
        let mut notes = Notes {
            newest: Vec::new(),
            is_damaged: !is_ours,
        };
        let mut found: Vec<Option<Note>> = Vec::new();
        let mut places = HashMap::new();
        let mut at = if is_ours { MAGIC.len() } else { 0 };
        while at < bytes.len() {
            let Some((note, length)) = Note::first(&bytes[at..]) else {
                // Go on where the next whole one begins.
                let marks = memchr::memmem::find_iter(&bytes[at + 1..], &MARK);
                let mut starts = marks.map(|place| at + 1 + place);
                let next = starts.find(|start| Note::first(&bytes[*start..]).is_some());
                let Some(next) = next else {
                    notes.is_damaged |= !was_being_written(&bytes, at);
                    break;
                };
                notes.is_damaged = true;
                at = next;
                continue;
            };
            at += length;
            if let Some(old) = places.insert(note.tab(), found.len()) {
                found[old] = None;
            }
            found.push(Some(note));
        }
        notes.newest = found.into_iter().flatten().collect();
        Ok(Self::Notes(notes))
    }
}

/// The list of an Instance that runs. Its editor writes in it, and so does the
/// thread that backs up its documents.
///
/// It owns the folders with working files that its last notes name, together with
/// the documents that work in them. Unless [`Self::remove`] was called they stay
/// on the disk when ede ends, whatever ends it.
pub(crate) struct List {
    options: Options,
    /// The folder of the Instance.
    directory: PathBuf,
    /// The number of the next note.
    next: AtomicU64,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// `None` when there is no file yet, or when nobody knows any more what is in
    /// it. Then the next notes are written together with all others that count.
    file: Option<File>,
    length: u64,
    /// The last note about each tab.
    last: BTreeMap<Id, Last>,
    /// The folders of notes of which nobody knows whether they are in the file.
    doubtful: Vec<Arc<Folder>>,
    /// Everything was decided, so nothing is written any more.
    is_over: bool,
}

struct Last {
    number: u64,
    bytes: Vec<u8>,
    matters: bool,
    folder: Option<Arc<Folder>>,
}

/// A note for the list. Of two about the same tab the one with the higher number
/// counts, whichever comes first.
#[derive(Debug)]
pub(crate) struct Numbered {
    pub(crate) number: u64,
    pub(crate) note: Note,
    /// The folder that an entry names.
    pub(crate) folder: Option<Arc<Folder>>,
}

impl List {
    pub(super) fn new(options: Options, directory: PathBuf) -> Self {
        Self {
            options,
            directory,
            next: AtomicU64::new(1),
            inner: Mutex::default(),
        }
    }

    /// The number for a note about what is so now.
    pub(crate) fn number(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        // What a thread that failed has left is no worse than after an error, and
        // each of those is noted before it can happen.
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Wait until the disk has the working files in these folders. The answers are
    /// in the same order.
    ///
    /// On macOS the disk itself can still have them in its cache. It is emptied
    /// when the list is written.
    pub(crate) fn sync(&self, folders: &[Arc<Folder>]) -> Vec<io::Result<()>> {
        let mut is_new = false;
        let mut results: Vec<_> = folders
            .iter()
            .map(|folder| {
                self.options.check(IoPoint::BackupFiles)?;
                is_new |= folder.sync()?;
                Ok(())
            })
            .collect();
        let done = folders.iter().zip(&results);
        let done = done.filter(|(_, result)| result.is_ok());
        let done: Vec<_> = done.map(|(folder, _)| &**folder).collect();
        if is_new && let Err(error) = self.sync_names(&done) {
            for result in results.iter_mut().filter(|result| result.is_ok()) {
                *result = Err(io::Error::new(error.kind(), error.to_string()));
            }
        }
        results
    }

    /// The same for the names of new folders.
    fn sync_names(&self, folders: &[&Folder]) -> io::Result<()> {
        let parents: HashSet<_> = folders
            .iter()
            .filter(|folder| !folder.is_named())
            .filter_map(|folder| folder.path().parent())
            .collect();
        for parent in parents {
            File::open(parent)?.sync_all()?;
        }
        for folder in folders {
            folder.set_named();
        }
        Ok(())
    }

    /// Add these notes and wait until the disk has them. After an error nobody
    /// knows whether it has, and each of them has to be written again.
    ///
    /// The working files that an entry names have to be on the disk before.
    pub(crate) fn add(&self, notes: Vec<Numbered>) -> io::Result<()> {
        let mut inner = self.inner();
        if inner.is_over {
            return Err(io::Error::other("ede is quitting"));
        }
        let result = inner.add(self, notes);
        // Folders go without the lock: that takes as long as they are large.
        let (freed, result) = match result {
            Ok(freed) => (freed, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        };
        drop(inner);
        drop(freed);
        result
    }

    /// The unsaved edits of this tab as the list has them.
    pub(crate) fn entry(&self, tab: Id) -> Option<Entry> {
        let inner = self.inner();
        match Note::first(&inner.last.get(&tab)?.bytes)? {
            (Note::Entry(entry), _) => Some(*entry),
            _ => None,
        }
    }

    /// Note that all edits have ended because the user has decided about each, and
    /// for these tabs which kept edits have. What the list says about others that
    /// have ended before stays. Nothing is written after that until [`Self::go_on`].
    pub(crate) fn end_all(&self, mut kept: HashMap<Id, Vec<Id>>) -> io::Result<()> {
        let mut inner = self.inner();
        for (tab, last) in &inner.last {
            if !matches!(Note::first(&last.bytes), Some((Note::Ended { .. }, _))) {
                kept.entry(*tab).or_default();
            }
        }
        let notes = kept.into_iter().map(|(tab, kept)| Numbered {
            number: self.number(),
            note: Note::Ended { tab, kept },
            folder: None,
        });
        let notes: Vec<_> = notes.collect();
        if inner.is_over || notes.is_empty() && inner.doubtful.is_empty() {
            inner.is_over = true;
            return Ok(());
        }
        // What may be in the file although it failed has ended too.
        let freed = match notes.is_empty() {
            true => inner.write_anew(self)?,
            false => inner.add(self, notes)?,
        };
        inner.is_over = true;
        drop(inner);
        drop(freed);
        Ok(())
    }

    /// Quit was given up after [`Self::end_all`], so that edits can be unsaved
    /// again.
    pub(crate) fn go_on(&self) {
        self.inner().is_over = false;
    }

    /// Write nothing any more. When the list leaves something to be done, these are
    /// the names of the folders that it needs for that.
    pub(super) fn close(&self) -> Option<HashSet<OsString>> {
        let mut inner = self.inner();
        inner.is_over = true;
        let named = inner.last.values().filter_map(|last| last.folder.as_ref());
        let named = named.chain(&inner.doubtful);
        let named = named.filter_map(|folder| folder.path().file_name());
        inner
            .matters()
            .then(|| named.map(OsStr::to_owned).collect())
    }

    /// Remove the list. Everything that it says is done, or the user has decided
    /// that it is not needed.
    pub(crate) fn remove(&self) -> io::Result<()> {
        let mut inner = self.inner();
        // The working files go in any case. Without them the list means nothing.
        let done = std::mem::take(&mut *inner);
        inner.is_over = true;
        drop(inner);
        drop(done);
        self.options.check(IoPoint::BackupRemoval)?;
        remove(&self.directory)
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> PathBuf {
        self.directory.join(FILE)
    }
}

/// Remove the list in the folder of an Instance, and wait until the disk has done
/// that: it would be followed again.
pub(super) fn remove(directory: &Path) -> io::Result<()> {
    let mut is_new = false;
    for name in [STAGE, FILE] {
        match fs::remove_file(directory.join(name)) {
            Ok(()) => is_new = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    if is_new {
        File::open(directory)?.sync_all()?;
    }
    Ok(())
}

/// Give a damaged list a name under which nobody follows it again.
pub(super) fn set_aside(directory: &Path) -> io::Result<()> {
    fs::rename(directory.join(FILE), directory.join(DAMAGED))?;
    File::open(directory)?.sync_all()
}

/// Whether there is a list in the folder of an Instance that nobody has taken over
/// yet.
pub(super) fn waits(directory: &Path) -> bool {
    has(directory, FILE)
}

/// Whether there is a list that was damaged. What it did not say may be all that
/// is left of the text in the working files beside it.
pub(super) fn was_damaged(directory: &Path) -> bool {
    has(directory, DAMAGED)
}

/// Something that can not be looked at is there.
fn has(directory: &Path, name: &str) -> bool {
    let is_gone = |error: io::Error| error.kind() == io::ErrorKind::NotFound;
    !fs::symlink_metadata(directory.join(name)).is_err_and(is_gone)
}

impl Drop for List {
    /// Leave the folders that are named, for whoever reads the list.
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        let named = std::mem::take(&mut inner.last).into_values();
        for folder in named.filter_map(|last| last.folder) {
            std::mem::forget(folder);
        }
        for folder in inner.doubtful.drain(..) {
            std::mem::forget(folder);
        }
    }
}

impl Inner {
    /// Whether a crash now would leave something to be done.
    fn matters(&self) -> bool {
        !self.doubtful.is_empty() || self.last.values().any(|last| last.matters)
    }

    /// Write what is newer than what there is. Answers with the folders that
    /// nothing in the list names any more.
    fn add(&mut self, list: &List, notes: Vec<Numbered>) -> io::Result<Vec<Arc<Folder>>> {
        let mut new: BTreeMap<Id, Last> = BTreeMap::new();
        for Numbered {
            number,
            note,
            folder,
        } in notes
        {
            let tab = note.tab();
            let is_newer = |last: &Last| last.number < number;
            if self.last.get(&tab).is_none_or(is_newer) && new.get(&tab).is_none_or(is_newer) {
                let last = Last {
                    number,
                    bytes: note.encode()?,
                    matters: note.matters(),
                    folder,
                };
                new.insert(tab, last);
            }
        }
        if new.is_empty() {
            return Ok(Vec::new());
        }
        let written = match self.file.take() {
            Some(file) => self.append(list, file, &new),
            None => self.write(list, &new),
        };
        if let Err(error) = written {
            // The file can have all of it nevertheless.
            let folders = new.into_values().filter_map(|last| last.folder);
            self.doubtful.extend(folders);
            return Err(error);
        }
        // Only what was written whole says that none of the others are in it.
        let mut freed = std::mem::take(&mut self.doubtful);
        for (tab, last) in new {
            let old = self.last.insert(tab, last);
            freed.extend(old.and_then(|old| old.folder));
        }
        let counts: u64 = self.last.values().map(|last| last.bytes.len() as u64).sum();
        if self.length > LONG_BYTES && counts < self.length / 2 {
            // When that fails the next notes are written like this.
            self.file = None;
            let _ = self.write(list, &BTreeMap::new());
        }
        Ok(freed)
    }

    /// Write only what counts, so that nothing is in the file of which nobody knows.
    /// Answers with the folders that only that could name.
    fn write_anew(&mut self, list: &List) -> io::Result<Vec<Arc<Folder>>> {
        self.file = None;
        self.write(list, &BTreeMap::new())?;
        Ok(std::mem::take(&mut self.doubtful))
    }

    fn append(&mut self, list: &List, mut file: File, new: &BTreeMap<Id, Last>) -> io::Result<()> {
        let bytes: Vec<u8> = new.values().flat_map(|last| &last.bytes).copied().collect();
        write(list, &mut file, &bytes)?;
        list.options.check(IoPoint::BackupSync)?;
        file.sync_data()?;
        self.length += bytes.len() as u64;
        self.file = Some(file);
        Ok(())
    }

    /// Write a new list in place of the one that there is.
    fn write(&mut self, list: &List, new: &BTreeMap<Id, Last>) -> io::Result<()> {
        let stage = list.directory.join(STAGE);
        match fs::remove_file(&stage) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = private_open(&stage, true)?;
        let mut bytes = MAGIC.to_vec();
        let others = self.last.iter().filter(|(tab, _)| !new.contains_key(tab));
        for (_, last) in others.chain(new) {
            bytes.extend(&last.bytes);
        }
        write(list, &mut file, &bytes)?;
        list.options.check(IoPoint::BackupSync)?;
        file.sync_all()?;
        fs::rename(&stage, list.directory.join(FILE))?;
        list.options.check(IoPoint::BackupNames)?;
        File::open(&list.directory)?.sync_all()?;
        // The folder of the Instance is as new as its first list.
        if let Some(instances) = list.directory.parent() {
            File::open(instances)?.sync_all()?;
        }
        self.length = bytes.len() as u64;
        self.file = Some(file);
        Ok(())
    }
}

/// Write the bytes. A test can have it end after a part of them.
fn write(list: &List, file: &mut File, bytes: &[u8]) -> io::Result<()> {
    if let Err(error) = list.options.check(IoPoint::BackupWrite) {
        file.write_all(&bytes[..bytes.len() / 2])?;
        return Err(error);
    }
    file.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{FaultInjector, Format, LeftText, Newline},
        recovery::{View, catalog::Binding},
        ssh::address::Kind,
    };
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering},
    };

    /// Fails at one point as often as it is told to.
    #[derive(Debug)]
    struct Fails(IoPoint, AtomicUsize);

    impl FaultInjector for Fails {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            let fail = |left: usize| left.checked_sub(1);
            let is_due = point == self.0
                && self
                    .1
                    .try_update(Ordering::AcqRel, Ordering::Acquire, fail)
                    .is_ok();
            if is_due {
                return Err(io::Error::from_raw_os_error(nix::libc::ENOSPC));
            }
            Ok(())
        }
    }

    struct Work {
        root: tempfile::TempDir,
        list: Option<List>,
    }

    impl Work {
        fn new() -> Self {
            Self::failing(IoPoint::Cleanup).0
        }

        fn failing(point: IoPoint) -> (Self, Arc<Fails>) {
            let faults = Arc::new(Fails(point, AtomicUsize::new(0)));
            let root = tempfile::tempdir().unwrap();
            let directory = root.path().join("instances/one");
            fs::create_dir_all(directory.join("work")).unwrap();
            let options = Options {
                root: root.path().to_owned(),
                faults: Some(faults.clone()),
                ..Options::default()
            };
            let list = Some(List::new(options, directory));
            (Self { root, list }, faults)
        }

        fn list(&self) -> &List {
            self.list.as_ref().unwrap()
        }

        fn directory(&self) -> PathBuf {
            self.root.path().join("instances/one")
        }

        /// A folder with working files.
        fn folder(&self, name: &str) -> Arc<Folder> {
            let prefix = format!("ede-{name}");
            let folder = tempfile::Builder::new()
                .prefix(&prefix)
                .rand_bytes(0)
                .tempdir_in(self.directory().join("work"))
                .unwrap();
            for file in ["text", "lines", "tree"] {
                fs::write(folder.path().join(file), "").unwrap();
            }
            Arc::new(Folder::new(folder))
        }

        fn folders(&self) -> Vec<String> {
            let folders = fs::read_dir(self.directory().join("work")).unwrap();
            let names = folders.map(|folder| folder.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        }

        fn add(&self, note: Note, folder: Option<&Arc<Folder>>) -> io::Result<()> {
            let numbered = Numbered {
                number: self.list().number(),
                note,
                folder: folder.cloned(),
            };
            self.list().add(vec![numbered])
        }

        #[track_caller]
        fn notes(&self) -> Notes {
            match Found::read(&self.directory()).unwrap() {
                Found::Notes(notes) => notes,
                other => panic!("{other:?}"),
            }
        }

        #[track_caller]
        fn newest(&self) -> Vec<Note> {
            let notes = self.notes();
            assert!(!notes.is_damaged);
            notes.newest
        }
    }

    fn entry(tab: u128, folder: &str) -> Note {
        let text = LeftText {
            page: 7,
            height: 2,
            bytes: 11,
            lines: 3,
        };
        Note::Entry(Box::new(Entry {
            id: Id(tab * 100),
            tab: Id(tab),
            session: Id(9),
            path: "/srv/\u{fc}.conf".into(),
            server: tab.is_multiple_of(2).then(|| Server {
                name: "web1".into(),
                user: Some("me".into()),
                port: Some(22),
                kind: Kind::Target,
            }),
            texts: LeftTexts {
                folder: format!("ede-{folder}"),
                bytes: 1 << 40,
                lines: 5,
                pages: 8,
                page_bytes: (65536, 16384),
                base: text,
                text: LeftText { page: 8, ..text },
                cut: tab
                    .is_multiple_of(3)
                    .then_some(LeftText { page: 9, ..text }),
                format: Format {
                    bom: true,
                    newline: Newline::CrLf,
                },
            },
            noted: Noted {
                resolved: "/srv/real".into(),
                moved: true,
                len: 4,
                modified: -1,
                mode: 0o100644,
                owner: (1000, u32::MAX),
                here: (tab % 2 == 1).then_some(super::super::NamedVersion {
                    device: 1,
                    inode: 2,
                    len: 3,
                    modified: (-4, 5),
                    changed: (6, 7),
                }),
            },
            kept: vec![Id(1), Id(2)],
            view: Some(SavedView {
                binding: Binding::Scratch(1),
                view: View {
                    caret: 5,
                    anchor: 6,
                    ..View::default()
                },
            }),
            time: 1_767_000_000_000,
        }))
    }

    fn ended(tab: u128, kept: &[u128]) -> Note {
        let kept = kept.iter().map(|kept| Id(*kept)).collect();
        Note::Ended { tab: Id(tab), kept }
    }

    fn same(tab: u128, kept: u128) -> Note {
        Note::Same {
            tab: Id(tab),
            kept: Id(kept),
        }
    }

    /// Everything that was noted comes back, in a file that only the user can
    /// read. The last note about a tab is the one that counts.
    #[test]
    fn the_last_note_about_each_tab_comes_back() {
        let work = Work::new();
        assert!(matches!(Found::read(&work.directory()), Ok(Found::Nothing)));
        assert!(!work.list().inner().matters());
        let notes = [
            entry(1, "a"),
            entry(2, "b"),
            entry(3, "c"),
            ended(4, &[41, 42]),
            same(5, 51),
        ];
        for note in &notes {
            work.add(note.clone(), None).unwrap();
        }
        assert_eq!(work.newest(), notes);
        assert!(work.list().inner().matters());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&work.list().path()), 0o600);
        assert!(!work.directory().join(STAGE).exists());

        work.add(ended(1, &[]), None).unwrap();
        work.add(same(2, 21), None).unwrap();
        work.add(entry(5, "e"), None).unwrap();
        let expected = [
            notes[2].clone(),
            notes[3].clone(),
            ended(1, &[]),
            same(2, 21),
            entry(5, "e"),
        ];
        assert_eq!(work.newest(), expected);
        for tab in [3, 4, 5] {
            work.add(ended(tab, &[]), None).unwrap();
        }
        assert!(!work.list().inner().matters());
    }

    /// C17: a note about what was so before is not taken any more, also not from
    /// the same round.
    #[test]
    fn an_older_note_does_not_count() {
        let work = Work::new();
        let [before, now, later] = [(); 3].map(|()| work.list().number());
        let add = |notes: Vec<(u64, Note)>| {
            let notes = notes.into_iter().map(|(number, note)| Numbered {
                number,
                note,
                folder: None,
            });
            work.list().add(notes.collect()).unwrap();
        };
        add(vec![(now, ended(1, &[11]))]);
        add(vec![(before, entry(1, "a")), (before, entry(2, "b"))]);
        assert_eq!(work.newest(), [ended(1, &[11]), entry(2, "b")]);
        add(vec![(later, ended(2, &[])), (now, entry(2, "c"))]);
        assert_eq!(work.newest(), [ended(1, &[11]), ended(2, &[])]);
    }

    /// C9: the list was cut off anywhere. What was written before that counts.
    #[test]
    fn a_note_that_was_written_in_part_is_left_out() {
        let work = Work::new();
        work.add(entry(1, "a"), None).unwrap();
        work.add(entry(2, "b"), None).unwrap();
        let path = work.list().path();
        let start = fs::metadata(&path).unwrap().len() as usize;
        let long = entry(1, &"c".repeat(2 * SECTOR_BYTES));
        work.add(long.clone(), None).unwrap();
        let whole = fs::read(&path).unwrap();
        let is_left_out = |bytes: &[u8], what: &str, end: usize| {
            fs::write(&path, bytes).unwrap();
            let notes = work.notes();
            assert_eq!(notes.newest, [entry(1, "a"), entry(2, "b")], "{what} {end}");
            assert!(!notes.is_damaged, "{what} {end}");
        };
        let mut sectors = 0;
        for end in start..whole.len() {
            is_left_out(&whole[..end], "cut", end);
            // The disk can have the length and not the bytes.
            if end == start || end.is_multiple_of(SECTOR_BYTES) {
                let mut zeros = whole[..end].to_vec();
                zeros.resize(whole.len(), 0);
                is_left_out(&zeros, "zeros", end);
                sectors += 1;
            }
        }
        assert!(sectors > 2);
        fs::write(&path, &whole).unwrap();
        assert_eq!(work.newest(), [entry(2, "b"), long]);
    }

    /// C15: a note with a changed byte is left out, and only that one. That it is the
    /// last one makes no difference: it had been written.
    #[test]
    fn a_damaged_note_does_not_take_the_others_with_it() {
        let work = Work::new();
        let path = work.list().path();
        work.add(entry(1, "a"), None).unwrap();
        let start = fs::metadata(&path).unwrap().len() as usize;
        work.add(entry(2, "b"), None).unwrap();
        let end = fs::metadata(&path).unwrap().len() as usize;
        work.add(entry(3, "c"), None).unwrap();
        let whole = fs::read(&path).unwrap();
        for at in start..whole.len() {
            let mut bytes = whole.clone();
            bytes[at] ^= 0x10;
            fs::write(&path, &bytes).unwrap();
            let notes = work.notes();
            assert!(notes.is_damaged, "{at}");
            let other = if at < end {
                entry(3, "c")
            } else {
                entry(2, "b")
            };
            assert_eq!(notes.newest, [entry(1, "a"), other], "{at}");
        }
        // The start of the file too.
        let mut bytes = whole.clone();
        bytes[0] = b'x';
        fs::write(&path, &bytes).unwrap();
        let notes = work.notes();
        assert!(notes.is_damaged);
        assert_eq!(notes.newest.len(), 3);

        // What a newer ede has written is for that one.
        let mut bytes = whole;
        bytes[7] = b'2';
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(Found::read(&work.directory()), Ok(Found::Newer)));
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("elsewhere", &path).unwrap();
        assert!(Found::read(&work.directory()).is_err());
    }

    /// A folder stays for as long as something in the file can name it, and goes
    /// then. When ede ends without having removed the list, what it names stays.
    #[test]
    fn named_folders_stay() {
        for point in [
            IoPoint::BackupWrite,
            IoPoint::BackupSync,
            IoPoint::BackupNames,
        ] {
            let (mut work, faults) = Work::failing(point);
            let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| work.folder(name));
            work.add(entry(1, "a"), Some(&a)).unwrap();
            work.add(entry(2, "b"), Some(&b)).unwrap();
            drop((a, b));
            assert_eq!(work.folders(), ["ede-a", "ede-b", "ede-c", "ede-d"]);

            // Nobody knows whether these are in the file.
            let failures = 1 + usize::from(point == IoPoint::BackupNames);
            faults.1.store(failures, Ordering::Release);
            if point == IoPoint::BackupNames {
                // Only a whole list gets a name.
                work.list().inner().file = None;
            }
            work.add(entry(1, "c"), Some(&c)).unwrap_err();
            if point == IoPoint::BackupNames {
                work.add(ended(2, &[]), None).unwrap_err();
            }
            drop(c);
            assert_eq!(work.folders(), ["ede-a", "ede-b", "ede-c", "ede-d"]);
            assert!(work.list().inner().matters());

            // The next one is written together with all that counts.
            work.add(entry(3, "d"), Some(&d)).unwrap();
            drop(d);
            assert_eq!(work.folders(), ["ede-a", "ede-b", "ede-d"], "{point:?}");
            assert_eq!(
                work.newest(),
                [entry(1, "a"), entry(2, "b"), entry(3, "d")],
                "{point:?}"
            );
            work.add(ended(2, &[]), None).unwrap();
            assert_eq!(work.folders(), ["ede-a", "ede-d"]);

            work.list = None;
            assert_eq!(work.folders(), ["ede-a", "ede-d"]);
        }
    }

    /// C4: at Quit the user has decided about everything. The list says so first,
    /// and takes nothing after that. Without it nothing is left.
    #[test]
    fn quit_ends_everything() {
        let (work, faults) = Work::failing(IoPoint::BackupWrite);
        let [a, b] = ["a", "b"].map(|name| work.folder(name));
        work.add(entry(1, "a"), Some(&a)).unwrap();
        work.add(ended(2, &[21]), None).unwrap();
        work.add(same(3, 31), None).unwrap();
        work.add(ended(4, &[]), None).unwrap();
        let discarded = || HashMap::from([(Id(2), vec![Id(22)]), (Id(3), vec![Id(31)])]);
        faults.1.store(1, Ordering::Release);
        work.list().end_all(discarded()).unwrap_err();
        // Quit did not happen, so backups go on.
        work.add(entry(5, "b"), Some(&b)).unwrap();
        drop((a, b));
        work.list().end_all(discarded()).unwrap();
        let mut newest = work.newest();
        newest.sort_by_key(|note| note.tab().0);
        let expected = [
            ended(1, &[]),
            ended(2, &[22]),
            ended(3, &[31]),
            ended(4, &[]),
            ended(5, &[]),
        ];
        assert_eq!(newest, expected);
        assert!(work.folders().is_empty());

        let late = work.folder("late");
        work.add(entry(1, "late"), Some(&late)).unwrap_err();
        assert_eq!(work.newest().len(), 5);
        work.list().go_on();
        work.add(entry(1, "late"), Some(&late)).unwrap();
        work.list().end_all(HashMap::new()).unwrap();
        drop(late);
        work.list().remove().unwrap();
        assert!(!work.list().path().exists());
        work.add(entry(1, "late"), None).unwrap_err();
        assert!(!work.list().path().exists());
        assert!(work.folders().is_empty());
    }

    /// C4: a note that failed can be in the file nevertheless. What it says has ended
    /// at Quit like everything else.
    #[test]
    fn quit_ends_what_may_be_in_the_list() {
        for point in [
            IoPoint::BackupWrite,
            IoPoint::BackupSync,
            IoPoint::BackupNames,
        ] {
            for has_other in [false, true] {
                let (work, faults) = Work::failing(point);
                let a = work.folder("a");
                if has_other {
                    work.add(ended(2, &[]), None).unwrap();
                }
                // The names are only waited for with a new list.
                let fails = !(has_other && matches!(point, IoPoint::BackupNames));
                faults.1.store(1, Ordering::Release);
                assert_eq!(work.add(entry(1, "a"), Some(&a)).is_err(), fails);
                faults.1.store(0, Ordering::Release);
                drop(a);
                work.list().end_all(HashMap::new()).unwrap();
                let is_entry = |note: &Note| matches!(note, Note::Entry(_));
                assert!(!work.newest().iter().any(is_entry), "{point:?}");
                assert!(work.folders().is_empty(), "{point:?}");
            }
        }
    }

    /// A list of which most is old is written anew.
    #[test]
    fn a_long_list_is_written_anew() {
        let work = Work::new();
        let path = work.list().path();
        let mut longest = 0;
        let round = |notes: u128| {
            let notes = (1..=notes).map(|tab| Numbered {
                number: work.list().number(),
                note: entry(tab, "a"),
                folder: None,
            });
            work.list().add(notes.collect()).unwrap();
        };
        for _ in 0..80 {
            round(200);
            longest = longest.max(fs::metadata(&path).unwrap().len());
            assert_eq!(work.newest().len(), 200);
        }
        // 80 times 200 notes are more than twice as long.
        assert!(
            (LONG_BYTES / 2..=LONG_BYTES).contains(&longest),
            "{longest}"
        );
        // Not when all of it counts.
        round(8000);
        let before = fs::metadata(&path).unwrap().len();
        assert!(before > 2 * LONG_BYTES);
        work.add(ended(1, &[]), None).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > before);
        assert_eq!(work.newest().len(), 8000);
    }

    /// C16: working files that the disk did not take are told one by one, and what
    /// was told once stays so.
    #[test]
    fn a_failed_sync_is_told_for_its_folder() {
        let (work, faults) = Work::failing(IoPoint::BackupFiles);
        let folders = ["a", "b", "c"].map(|name| work.folder(name));
        faults.1.store(1, Ordering::Release);
        let is_done = |folders: &[Arc<Folder>]| {
            let results = work.list().sync(folders).into_iter();
            results.map(|result| result.is_ok()).collect::<Vec<_>>()
        };
        assert_eq!(is_done(&folders), [false, true, true]);
        // Nobody has waited for the names in the first one.
        let is_named = |folder: &Arc<Folder>| folder.is_named();
        assert_eq!(folders.each_ref().map(is_named), [false, true, true]);
        assert_eq!(is_done(&folders), [true, true, true]);
        assert_eq!(folders.each_ref().map(is_named), [true; 3]);
        folders[1].doubt().note(Err::<(), _>(())).unwrap_err();
        assert_eq!(is_done(&folders), [true, false, true]);
        fs::remove_file(folders[2].path().join("tree")).unwrap();
        assert_eq!(is_done(&folders), [true, false, false]);
    }
}
