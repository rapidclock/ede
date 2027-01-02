//! Unsaved edits that a document had when ede ended.
//!
//! [`Document::kept_edits`] gives what has to be stored of edits that could not be
//! saved when ede was quit, and [`Document::back_up`] says where those are that a
//! crash can leave behind. [`Document::open_kept`] makes the document again from
//! either, and from what the file is now. When that is another one than the one
//! that the edits were made to, the document is *marked*: from then on a save on a
//! server asks the user first (see [`Mark`]), and one on this computer refuses.

use super::{
    Cancellation, Document, Error, Fetched, Format, OpenLeft, OpenOptions, OpenProgress, Revision,
    Snapshot, TextRange,
    left::{Serialized, is_whole},
    model::{Baseline, CameBack, Place},
    platform::{self, Unsynced, Version},
    resources::Resources,
    source::Original,
};
use crate::recovery::catalog::{NamedVersion, registry::rebase};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempPath;

/// What was known about a file when ede read or saved it last.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Noted {
    /// Where the path led to, with every link in it followed.
    pub(crate) resolved: PathBuf,
    /// Whether something in the path was renamed since.
    pub(crate) moved: bool,
    pub(crate) len: u64,
    /// Seconds since 1970, or -1 when the server did not say.
    pub(crate) modified: i64,
    pub(crate) mode: u32,
    /// The numbers of the user and of the group.
    pub(crate) owner: (u32, u32),
    /// The same and more of a file on this computer. Whoever finds this again
    /// can take the file for the same one without reading it, as long as nothing
    /// is written on the strength of that.
    pub(crate) here: Option<NamedVersion>,
}

impl Noted {
    pub(super) fn of(baseline: &Baseline) -> Self {
        let version = &baseline.version;
        Self {
            resolved: baseline.resolved.clone(),
            moved: baseline.moved,
            len: version.len,
            modified: version.modified_on_server(),
            mode: version.mode,
            owner: (version.uid, version.gid),
            here: (baseline.place == Place::Here).then(|| version.named()),
        }
    }

    fn version(&self) -> Version {
        Version::noted(self.len, self.mode, self.owner, self.modified)
    }

    /// Follow a rename in the path of the file, which had these spellings and
    /// has the other ones now.
    pub(crate) fn retarget(&mut self, spellings: &[(PathBuf, PathBuf)]) {
        self.moved = true;
        let resolved = |(from, to): &(PathBuf, PathBuf)| rebase(&self.resolved, from, to);
        if let Some(resolved) = spellings.iter().find_map(resolved) {
            self.resolved = resolved;
        }
    }

    /// What the path takes in memory.
    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.resolved.capacity()
    }
}

/// What to store of a document with edits that can not be saved now.
pub struct KeptEdits {
    /// The file as ede read or saved it last.
    pub(crate) base: Snapshot,
    /// The text with the edits.
    pub(crate) text: Snapshot,
    /// The text that a save was writing when the connection ended, when it is
    /// not `text`.
    pub(crate) cut: Option<Snapshot>,
    pub(crate) noted: Noted,
}

/// A text that was stored, and how to tell that it is as it was.
#[derive(Debug)]
pub(crate) struct StoredText {
    pub(crate) file: File,
    /// Of the text, without the byte-order mark that the file can have.
    pub(crate) len: u64,
    /// CRC-32 of the file.
    pub(crate) check: u32,
}

/// The texts of kept edits.
#[derive(Debug)]
pub(crate) enum KeptTexts {
    /// The base, the text, and the text of a save that was cut off, each in a file
    /// that was stored for it.
    Stored(StoredText, StoredText, Option<StoredText>),
    /// All of them in the working files of an ede that ended.
    Left(OpenLeft),
}

/// One of them.
pub(super) enum OneText {
    Stored(StoredText, Format),
    Left(Snapshot),
}

/// What a server has at the path of the file now.
#[derive(Debug)]
pub(crate) enum There {
    /// A file that was read.
    File(Box<Fetched>),
    Gone,
    /// Nothing that the edits could be compared with, and why.
    Unclear(String),
}

impl There {
    /// What there is, after an attempt to read it. An error says that nobody
    /// could look.
    pub(crate) fn of(read: Result<Fetched, Error>) -> Result<Self, Error> {
        match read {
            Ok(file) => Ok(Self::File(Box::new(file))),
            Err(error @ (Error::Disconnected | Error::Cancelled)) => Err(error),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(Self::Gone),
            Err(Error::UnsupportedType) => Ok(Self::Unclear("not a regular file".into())),
            Err(error) => Ok(Self::Unclear(error.to_string())),
        }
    }
}

/// What a document with kept edits is made from.
pub struct OpenKept {
    /// The path of the file, as the tab has it.
    pub(crate) path: PathBuf,
    /// An error when one of them can not be opened.
    pub(crate) texts: io::Result<KeptTexts>,
    pub(crate) format: Format,
    pub(crate) noted: Noted,
    /// `None` when the file is on this computer. Then the document's worker looks
    /// what it is now.
    pub(crate) there: Option<There>,
}

/// What is at the path of the file now, wherever that is.
enum Now {
    File {
        bytes: File,
        resolved: PathBuf,
        version: Version,
        /// When it came from a server.
        fetched: Option<Box<Fetched>>,
    },
    Gone,
    Unclear(String),
}

/// What became of kept edits when their document was opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Restored {
    /// They are in the document, on top of what the file has.
    Unchanged,
    /// The file has them already, and the document has no edits.
    AlreadyThere,
    /// They are in the document, and there is another file now.
    Changed,
    /// They are in the document, and there is no file any more.
    Gone,
    /// They are in the document, and nobody can say what the file has.
    Unclear(String),
    /// They can not be read. The document is what the file has.
    Damaged,
}

/// That a document has kept edits to a file which is not the one that they were
/// made to. A save then writes nothing. On a server it says what is there, and the
/// user can overwrite that.
#[derive(Clone, Debug, Default)]
pub(super) struct Mark {
    /// The file as the user was last told about it. `None` when there was
    /// nothing that could be replaced.
    pub(super) warned: Option<Warned>,
    /// The number of that warning. The next one has the same when it is about the
    /// same file.
    pub(super) number: u64,
}

/// A file of a server that the user knows about.
#[derive(Clone, Debug)]
pub(super) struct Warned {
    /// A copy of it outside of the folder of the document, which therefore can
    /// sleep.
    pub(super) bytes: Arc<TempPath>,
    pub(super) resolved: PathBuf,
    /// A rename in the path since has left open where the file is.
    pub(super) moved: bool,
    pub(super) version: Version,
}

impl Warned {
    pub(super) fn new(file: Fetched) -> Self {
        Self {
            bytes: Arc::new(file.file.into_temp_path()),
            resolved: file.resolved,
            moved: false,
            version: file.version,
        }
    }
}

impl Mark {
    /// Follow a rename in the path of the file.
    pub(super) fn retarget(&mut self, from: &Path, to: &Path) {
        if let Some(warned) = &mut self.warned {
            match rebase(&warned.resolved, from, to) {
                Some(resolved) => warned.resolved = resolved,
                // The path goes through a link.
                None => warned.moved = true,
            }
        }
    }

    /// The file is at `resolved`, whatever a rename had left open.
    pub(super) fn locate(&mut self, resolved: PathBuf) {
        if let Some(warned) = &mut self.warned {
            warned.resolved = resolved;
            warned.moved = false;
        }
    }
}

/// What a save of a marked document found on the server instead of saving.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Warning {
    /// Which file it is about: an overwrite names it with this.
    pub number: u64,
    /// Whether the user was told about another version before.
    pub again: bool,
    /// What the server has.
    pub found: Found,
}

/// What a server has where a file was.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Found {
    /// A file that ede can replace when the user wants that.
    File {
        /// Its size in bytes.
        len: u64,
        /// Seconds since 1970, or -1 when the server does not say.
        modified: i64,
    },
    /// Nothing.
    Gone,
    /// Something that is no regular file.
    NotAFile,
    /// The path is a link, or goes through one, that leads elsewhere now.
    Elsewhere,
    /// A file that can not be read, and why.
    Unreadable(String),
}

impl StoredText {
    /// Whether the file has every byte that it was written with.
    pub(super) fn is_whole(&self, format: Format, cancel: &Cancellation) -> Result<bool, Error> {
        let mark = if format.bom { 3 } else { 0 };
        if self.file.metadata()?.len() != self.len.saturating_add(mark) {
            return Ok(false);
        }
        let mut check = crate::recovery::catalog::Check::default();
        let mut buffer = vec![0; 64 << 10];
        let mut place = 0;
        loop {
            cancel.check()?;
            let count = self.file.read_at(&mut buffer, place)?;
            if count == 0 {
                return Ok(check.value() == self.check);
            }
            check.add(&buffer[..count]);
            place += count as u64;
        }
    }
}

impl KeptTexts {
    /// The base, the text and the text of a save that was cut off. `None` when
    /// one of them is not as it was.
    fn whole(
        self,
        format: Format,
        options: &OpenOptions,
        resources: &Arc<Resources>,
        cancel: &Cancellation,
    ) -> Result<Option<(OneText, OneText, Option<OneText>)>, Error> {
        let (base, text, cut) = match self {
            Self::Stored(base, text, cut) => {
                let one = |text| OneText::Stored(text, format);
                (one(base), one(text), cut.map(one))
            }
            Self::Left(left) => {
                let one = |text| left.read(text, options, resources).map(OneText::Left);
                let texts = &left.texts;
                (
                    one(texts.base)?,
                    one(texts.text)?,
                    texts.cut.map(one).transpose()?,
                )
            }
        };
        for text in [&base, &text].into_iter().chain(&cut) {
            if !text.is_whole(cancel)? {
                return Ok(None);
            }
        }
        Ok(Some((base, text, cut)))
    }

    /// Only the text with the edits. `None` when it is not as it was.
    pub(super) fn edited(
        self,
        format: Format,
        options: &OpenOptions,
        resources: &Arc<Resources>,
        cancel: &Cancellation,
    ) -> Result<Option<OneText>, Error> {
        let text = match self {
            Self::Stored(_, text, _) => OneText::Stored(text, format),
            Self::Left(left) => OneText::Left(left.read(left.texts.text, options, resources)?),
        };
        Ok(text.is_whole(cancel)?.then_some(text))
    }
}

impl OneText {
    fn is_whole(&self, cancel: &Cancellation) -> Result<bool, Error> {
        match self {
            Self::Stored(text, format) => match text.is_whole(*format, cancel) {
                // Nobody can read it, as when it is not there.
                Err(Error::Io(_)) => Ok(false),
                whole => whole,
            },
            Self::Left(text) => is_whole(text, cancel),
        }
    }

    /// Read it as it would be in a file.
    fn read(&self) -> Box<dyn Read + '_> {
        match self {
            Self::Stored(text, _) => Box::new(Stored(&text.file, 0)),
            Self::Left(text) => Box::new(Serialized::new(text)),
        }
    }

    /// The same without the byte-order mark.
    fn read_plain(&self) -> Box<dyn Read + '_> {
        match self {
            Self::Stored(text, format) => {
                Box::new(Stored(&text.file, if format.bom { 3 } else { 0 }))
            }
            Self::Left(text) => Box::new(Serialized::plain(text)),
        }
    }

    /// Whether `file` has these bytes. One that somebody shortens meanwhile has
    /// not.
    fn is_in(&self, file: &File, cancel: &Cancellation) -> Result<bool, Error> {
        let len = match self {
            Self::Stored(text, _) => text.file.metadata()?.len(),
            Self::Left(text) => Serialized::new(text).len(),
        };
        if file.metadata()?.len() != len {
            return Ok(false);
        }
        let mut text = self.read();
        let (mut left, mut right) = (vec![0; 64 << 10], vec![0; 64 << 10]);
        let mut place = 0;
        while place < len {
            cancel.check()?;
            let count = (len - place).min(left.len() as u64) as usize;
            text.read_exact(&mut left[..count])?;
            match file.read_exact_at(&mut right[..count], place) {
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                read => read?,
            }
            if left[..count] != right[..count] {
                return Ok(false);
            }
            place += count as u64;
        }
        Ok(true)
    }

    /// It as the text of a new document.
    fn into_original(
        self,
        options: &OpenOptions,
        cancel: &Cancellation,
    ) -> Result<Original, Error> {
        let text = match self {
            Self::Stored(text, _) => return Ok(Original::Copy(text.file)),
            Self::Left(text) => text,
        };
        let mut from = Serialized::new(&text);
        // The editor always gives one.
        let folder = options.working_directory.as_deref();
        let folder = folder.ok_or(Error::CorruptStorage)?;
        let mut file = tempfile::Builder::new()
            .prefix(super::left::FOLDER)
            .tempfile_in(folder)?;
        platform::reserve(
            file.as_file(),
            0,
            from.len(),
            options.limits.disk_reserve_bytes,
        )?;
        let mut unsynced = Unsynced::default();
        let mut buffer = vec![0; 64 << 10];
        loop {
            cancel.check()?;
            let count = from.read(&mut buffer)?;
            if count == 0 {
                return Ok(Original::Take(file, unsynced.bytes()));
            }
            file.write_all(&buffer[..count])?;
            let faults = options.faults.as_deref();
            unsynced.wrote(count as u64, file.as_file(), faults)?;
        }
    }
}

impl Now {
    fn there(there: There) -> Result<Self, Error> {
        Ok(match there {
            There::File(file) => Self::File {
                bytes: file.file.as_file().try_clone()?,
                resolved: file.resolved.clone(),
                version: file.version.clone(),
                fetched: Some(file),
            },
            There::Gone => Self::Gone,
            There::Unclear(reason) => Self::Unclear(reason),
        })
    }

    fn here(path: &Path) -> Result<Self, Error> {
        // Without room for another file nobody could look, which says nothing
        // about this one.
        platform::check_descriptors()?;
        let mut opened = platform::open(path);
        if matches!(opened, Err(Error::SourceChanged)) {
            opened = platform::open(path);
        }
        Ok(match opened {
            Ok((bytes, resolved, version)) => Self::File {
                bytes,
                resolved,
                version,
                fetched: None,
            },
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Self::Gone,
            Err(Error::UnsupportedType) => Self::Unclear("not a regular file".into()),
            Err(error) => Self::Unclear(error.to_string()),
        })
    }
}

/// Whether the path of a file, which leads to `resolved` now, still leads where
/// it did, as far as that can be told without its text. After a rename in it,
/// where it should lead is only known when no link is in the new path.
pub(super) fn leads_to(resolved: &Path, before: &Path, moved: bool, supplied: &Path) -> bool {
    // Compared by bytes: `Path` takes some different texts for the same.
    let resolved = resolved.as_os_str();
    resolved == before.as_os_str() || moved && resolved == supplied.as_os_str()
}

/// Whether two files have the same bytes.
pub(super) fn are_same(one: &File, other: &File, cancel: &Cancellation) -> Result<bool, Error> {
    let len = one.metadata()?.len();
    if len != other.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; 64 << 10], vec![0; 64 << 10]);
    let mut place = 0;
    while place < len {
        cancel.check()?;
        let count = (len - place).min(left.len() as u64) as usize;
        one.read_exact_at(&mut left[..count], place)?;
        other.read_exact_at(&mut right[..count], place)?;
        if left[..count] != right[..count] {
            return Ok(false);
        }
        place += count as u64;
    }
    Ok(true)
}

impl Document {
    /// What to store of this document, whose file is on a server. `cut` is the
    /// text of a save that was cut off, if nobody could look since.
    pub(super) fn kept_edits(&self, cut: Option<Revision>) -> Result<KeptEdits, Error> {
        let baseline = self.baseline.as_ref();
        let baseline = baseline.filter(|baseline| baseline.place == Place::Server);
        let baseline = baseline.ok_or(Error::SaveAsRequired("unnamed document"))?;
        let kept = |revision| self.kept.iter().find(|kept| kept.0 == revision);
        let cut = match cut {
            Some(revision) if revision != self.revision => {
                Some(*kept(revision).ok_or(Error::StaleRevision)?)
            }
            _ => None,
        };
        let capture = |state| self.capture(state, false);
        Ok(KeptEdits {
            base: capture((self.revision, baseline.state))?,
            text: capture((self.revision, self.current))?,
            cut: cut.map(capture).transpose()?,
            noted: Noted::of(baseline),
        })
    }

    /// Whether a save has to ask the user first.
    pub(super) fn is_marked(&self) -> bool {
        self.mark.is_some()
    }

    /// Make a document again from its kept edits.
    ///
    /// It is as if ede had just read the base and the user had then typed the text,
    /// so one Undo gives the base back. When the file has the text of the save that
    /// was cut off, that is the base.
    pub(super) fn open_kept(
        kept: OpenKept,
        options: OpenOptions,
        resources: Arc<Resources>,
        cancel: &Cancellation,
        progress: impl FnMut(OpenProgress),
    ) -> Result<(Self, Restored), Error> {
        let OpenKept {
            path,
            texts,
            format,
            noted,
            there,
        } = kept;
        let place = match there {
            None => Place::Here,
            Some(_) => Place::Server,
        };
        let texts = match texts {
            Ok(texts) => texts.whole(format, &options, &resources, cancel)?,
            // This says nothing about the texts. They can be opened a moment later.
            Err(error) if platform::is_short_of_files(&error) => return Err(error.into()),
            Err(_) => None,
        };
        let Some((mut base, text, cut)) = texts else {
            let document = match there {
                None => Self::open_shared(&path, options, resources, cancel, progress),
                Some(There::File(file)) => {
                    Self::open_fetched(*file, options, resources, cancel, progress)
                }
                Some(There::Gone) => {
                    Err(io::Error::new(io::ErrorKind::NotFound, "No such file").into())
                }
                Some(There::Unclear(reason)) => Err(Error::Server(reason)),
            };
            return document.map(|document| (document, Restored::Damaged));
        };
        let now = match there {
            None => Now::here(&path)?,
            Some(there) => Now::there(there)?,
        };
        let leads_there = |resolved: &Path| leads_to(resolved, &noted.resolved, noted.moved, &path);
        let elsewhere = || {
            let reason = "its link leads elsewhere".into();
            (Restored::Unclear(reason), None, Some(Mark::default()))
        };
        // The values that the next save compares with, and the mark.
        let unclear = |reason| (Restored::Unclear(reason), None, Some(Mark::default()));
        let (restored, seen, mark) = match now {
            Now::Gone => (Restored::Gone, None, Some(Mark::default())),
            Now::Unclear(reason) => unclear(reason),
            Now::File { resolved, .. } if !noted.moved && !leads_there(&resolved) => elsewhere(),
            Now::File {
                bytes,
                resolved,
                version,
                fetched,
            } => match find(&bytes, &text, &mut base, cut, cancel).and_then(|known| {
                // The edits end with that, and ede can have been killed before the
                // disk had the file.
                if known == Known::Text && fetched.is_none() {
                    platform::confirm(&bytes, &resolved, options.faults.as_deref())?;
                }
                Ok(known)
            }) {
                Ok(Known::Text) => {
                    let document = match fetched {
                        Some(file) => {
                            Self::open_fetched(*file, options, resources, cancel, progress)
                        }
                        // It fails when the file is another one meanwhile.
                        None => Self::read_open(
                            Original::Copy(bytes),
                            version,
                            Some((&path, resolved)),
                            options,
                            resources,
                            cancel,
                            progress,
                        ),
                    };
                    return document.map(|document| (document, Restored::AlreadyThere));
                }
                Ok(Known::Base) => (Restored::Unchanged, Some((resolved, version)), None),
                // Another file at the end of a path that was renamed: only its text
                // could have said that it is the same.
                Ok(Known::Nothing) if !leads_there(&resolved) => elsewhere(),
                Ok(Known::Nothing) => {
                    let warned = fetched.map(|file| Warned::new(*file));
                    (Restored::Changed, None, Some(Mark { warned, number: 1 }))
                }
                // This says nothing about the file.
                Err(Error::Io(error)) if platform::is_short_of_files(&error) => {
                    return Err(error.into());
                }
                // The kept texts were just read, so it is the file.
                Err(Error::Io(error)) if place == Place::Here => unclear(error.to_string()),
                Err(error) => return Err(error),
            },
        };
        let original = base.into_original(&options, cancel)?;
        let version = Version::of(&original.file().metadata()?);
        let mut document = Self::read_open(
            original, version, None, options, resources, cancel, progress,
        )?;
        if document.current.format.bom != format.bom {
            return Err(Error::CorruptStorage);
        }
        document.start_with(format)?;
        let moved = noted.moved && seen.is_none();
        let (resolved, version) = seen.unwrap_or_else(|| {
            let version = noted.version();
            (noted.resolved, version)
        });
        document.baseline = Some(Baseline {
            state: document.current,
            supplied: path,
            resolved,
            version,
            place,
            moved,
        });
        document.mark = mark.map(Box::new);
        let mut transaction = document.transaction(document.revision())?;
        let all = TextRange::new(0, document.current.root.entry.bytes)?;
        transaction.replace(all, &mut text.read_plain(), cancel)?;
        document.apply_restored(transaction, cancel)?;
        document.kept.came_back = Some(CameBack {
            text: document.current.identity,
            is_undone: false,
        });
        document.leave(cancel)?;
        Ok((document, restored))
    }
}

impl OpenKept {
    /// Whether the file, which is on this computer, is the one that these edits
    /// were made to or has them already. One with the size and the times that were
    /// noted is taken for the same without being read.
    pub(super) fn suits(
        self,
        options: &OpenOptions,
        resources: &Arc<Resources>,
        cancel: &Cancellation,
    ) -> Result<bool, Error> {
        let Now::File {
            bytes,
            resolved,
            version,
            ..
        } = Now::here(&self.path)?
        else {
            return Ok(false);
        };
        let noted = &self.noted;
        let leads_there = leads_to(&resolved, &noted.resolved, noted.moved, &self.path);
        // At the end of a path that was renamed and has a link in it, only the text
        // can say that it is the same file.
        if !leads_there && !noted.moved {
            return Ok(false);
        }
        let of = |version: NamedVersion| (version.len, version.modified, version.changed);
        if leads_there && noted.here.map(of) == Some(of(version.named())) {
            return Ok(true);
        }
        let Ok(texts) = self.texts else {
            return Ok(false);
        };
        let Some((mut base, text, cut)) = texts.whole(self.format, options, resources, cancel)?
        else {
            return Ok(false);
        };
        let found = find(&bytes, &text, &mut base, cut, cancel)?;
        Ok(!matches!(found, Known::Nothing))
    }
}

/// Which text of the kept edits a file has.
#[derive(Eq, PartialEq)]
enum Known {
    /// The edited one.
    Text,
    Base,
    Nothing,
}

/// Look what `file` has. When that is what a save wrote that was cut off, `base`
/// becomes that.
fn find(
    file: &File,
    text: &OneText,
    base: &mut OneText,
    cut: Option<OneText>,
    cancel: &Cancellation,
) -> Result<Known, Error> {
    if text.is_in(file, cancel)? {
        return Ok(Known::Text);
    }
    if base.is_in(file, cancel)? {
        return Ok(Known::Base);
    }
    match cut {
        Some(cut) if cut.is_in(file, cancel)? => {
            *base = cut;
            Ok(Known::Base)
        }
        _ => Ok(Known::Nothing),
    }
}

/// Reads a file from a place on, wherever others read it.
struct Stored<'a>(&'a File, u64);

impl Read for Stored<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.0.read_at(buffer, self.1)?;
        self.1 += count as u64;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    //! Documents whose files are on a real server, which is this computer.

    use super::*;
    use crate::{
        document::{
            ByteOffset, SaveOutcome, SaveReport, SaveTarget,
            server::tests::{SAVING, There as Server, mode, saved, write},
        },
        ssh::files::Step,
    };
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
        process::Command,
    };

    fn text(document: &Document) -> String {
        let snapshot = document.snapshot().unwrap();
        let window = snapshot.read_window(ByteOffset(0), (snapshot.len() as usize).max(4));
        window.unwrap().text().to_owned()
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn touch(path: &Path, time: &str) {
        let touched = Command::new("touch").args(["-t", time]).arg(path).status();
        assert!(touched.unwrap().success());
    }

    /// Store a text as the recovery store does.
    fn stored(snapshot: &Snapshot) -> StoredText {
        let mut bytes = if snapshot.format().bom {
            vec![0xef, 0xbb, 0xbf]
        } else {
            Vec::new()
        };
        let mut place = 0;
        while place < snapshot.len() {
            let window = snapshot.read_window(ByteOffset(place), 64 << 10).unwrap();
            bytes.extend(window.text().as_bytes());
            place += window.text().len() as u64;
        }
        let mut check = crate::recovery::catalog::Check::default();
        check.add(&bytes);
        let mut file = tempfile::tempfile().unwrap();
        io::Write::write_all(&mut file, &bytes).unwrap();
        StoredText {
            file,
            len: snapshot.len(),
            check: check.value(),
        }
    }

    /// Edits as the catalog has them until the next start.
    struct Stored {
        path: PathBuf,
        texts: (StoredText, StoredText, Option<StoredText>),
        format: Format,
        noted: Noted,
    }

    impl Stored {
        fn of(document: &Document, cut: Option<Revision>) -> Self {
            let edits = document.kept_edits(cut).unwrap();
            Self {
                path: document.path().unwrap().to_owned(),
                texts: (
                    stored(&edits.base),
                    stored(&edits.text),
                    edits.cut.as_ref().map(stored),
                ),
                format: edits.text.format(),
                noted: edits.noted,
            }
        }

        fn open(self, server: &Server) -> Result<(Document, Restored), Error> {
            self.open_within(server, OpenOptions::default().limits.undo_bytes)
        }

        /// The same with another budget for Undo.
        fn open_within(
            self,
            server: &Server,
            undo_bytes: u64,
        ) -> Result<(Document, Restored), Error> {
            let mut options = OpenOptions {
                working_directory: Some(server.work.path().to_owned()),
                ..OpenOptions::default()
            };
            options.limits.undo_bytes = undo_bytes;
            let resources = Resources::new(&options.limits)?;
            let there = There::of(server.fetch(&self.path)).unwrap();
            let kept = OpenKept {
                path: self.path,
                texts: Ok(KeptTexts::Stored(self.texts.0, self.texts.1, self.texts.2)),
                format: self.format,
                noted: self.noted,
                there: Some(there),
            };
            Document::open_kept(kept, options, resources, &Cancellation::default(), |_| {})
        }
    }

    /// A file with `base`, and edits to it that were kept: `new ` before it.
    fn kept(server: &Server, base: &str) -> (PathBuf, Stored) {
        let path = server.remote.path("file");
        let _ = fs::remove_dir(&path);
        let _ = fs::remove_file(&path);
        fs::write(&path, base).unwrap();
        set_mode(&path, 0o644);
        touch(&path, "202501010000.00");
        let mut document = server.open("file");
        write(&mut document, "new ");
        (path, Stored::of(&document, None))
    }

    #[track_caller]
    fn found(report: SaveReport) -> Warning {
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        match report.error {
            Some(Error::ChangedMeanwhile(warning)) => *warning,
            other => panic!("{other:?}"),
        }
    }

    fn overwrite(server: &Server, document: &mut Document) -> SaveReport {
        let number = document.mark.as_ref().map_or(0, |mark| mark.number);
        server.save_to(document, SaveTarget::Overwrite(number))
    }

    /// C7: what the server has decides what becomes of the edits. They are in
    /// the document in every case, one Undo gives the base back, and a save
    /// goes on or says what is there. The format is the one that was kept.
    #[test]
    fn the_file_on_the_server_decides_what_kept_edits_become() {
        type Change = fn(&Path);
        let cases: [(&str, Change, Restored, Option<Found>); 9] = [
            ("as it was", |_| {}, Restored::Unchanged, None),
            (
                "another time",
                |path| touch(path, "202501010001.00"),
                Restored::Unchanged,
                None,
            ),
            (
                "other permissions",
                |path| set_mode(path, 0o600),
                Restored::Unchanged,
                None,
            ),
            (
                "another text",
                |path| fs::write(path, "other").unwrap(),
                Restored::Changed,
                Some(Found::File {
                    len: 5,
                    modified: 0,
                }),
            ),
            (
                "gone",
                |path| fs::remove_file(path).unwrap(),
                Restored::Gone,
                Some(Found::Gone),
            ),
            (
                "a folder",
                |path| {
                    fs::remove_file(path).unwrap();
                    fs::create_dir(path).unwrap();
                },
                Restored::Unclear("not a regular file".into()),
                Some(Found::NotAFile),
            ),
            (
                "a link that leads elsewhere",
                |path| {
                    fs::rename(path, path.with_file_name("elsewhere")).unwrap();
                    symlink("elsewhere", path).unwrap();
                },
                Restored::Unclear("its link leads elsewhere".into()),
                Some(Found::Elsewhere),
            ),
            (
                "no text",
                |path| fs::write(path, b"\0").unwrap(),
                Restored::Unclear("Cannot open binary file".into()),
                Some(Found::Unreadable("Cannot open binary file".into())),
            ),
            (
                "unreadable",
                |path| set_mode(path, 0),
                Restored::Unclear("Permission denied".into()),
                Some(Found::Unreadable("Permission denied".into())),
            ),
        ];
        let Some(server) = Server::new() else {
            return;
        };
        for (what, change, outcome, asks) in cases {
            // The administrator can read everything.
            if what == "unreadable" && nix::unistd::getuid().is_root() {
                continue;
            }
            for base in ["one\r\ntwo\r\n", "\u{feff}one\n", ""] {
                let (path, stored) = kept(&server, base);
                let format = stored.format;
                change(&path);
                let before = fs::symlink_metadata(&path).ok().map(|file| file.ino());
                let (mut document, restored) = stored.open(&server).unwrap();
                assert_eq!(restored, outcome, "{what}");
                let plain = base.trim_start_matches('\u{feff}');
                assert_eq!(text(&document), format!("new {plain}"), "{what}");
                assert_eq!(document.current.format, format);
                assert!(document.is_dirty(), "{what}");
                assert_eq!(document.path(), Some(&*path));
                assert_eq!(document.is_marked(), asks.is_some(), "{what}");
                let info = document.info().unwrap();
                assert_eq!(info.changed_meanwhile, asks.is_some());

                document.undo(document.revision()).unwrap();
                assert_eq!(text(&document), plain, "{what}");
                assert!(!document.is_dirty(), "{what}");
                document.redo(document.revision()).unwrap();
                assert!(document.is_dirty(), "{what}");

                let report = server.save(&mut document);
                match &asks {
                    None => {
                        saved(&report);
                        let expected = format!("{}new {plain}", &base[..base.len() - plain.len()]);
                        assert_eq!(server.read("file"), expected.as_bytes(), "{what}");
                    }
                    Some(expected) => {
                        let warning = found(report);
                        assert!(!warning.again, "{what}");
                        match (&warning.found, expected) {
                            (Found::File { len, modified }, Found::File { len: wanted, .. }) => {
                                assert_eq!(len, wanted);
                                assert_eq!(*modified, fs::metadata(&path).unwrap().mtime());
                            }
                            (found, wanted) => assert_eq!(found, wanted, "{what}"),
                        }
                        let after = fs::symlink_metadata(&path).ok().map(|file| file.ino());
                        assert_eq!(before, after, "{what}");
                        assert!(document.is_dirty() && document.is_marked());
                    }
                }
                drop(document);
                assert!(server.is_work_empty(), "{what}");
                let _ = fs::remove_file(path.with_file_name("elsewhere"));
            }
        }
    }

    /// C8 and C21: ede was quit while nobody knew what had become of the last
    /// step of a save. The server has the old file, the text of that save, or
    /// that of somebody else.
    #[test]
    fn edits_of_a_save_that_was_cut_off_find_out_what_became_of_it() {
        let Some(mut server) = Server::new() else {
            return;
        };
        for has_arrived in [true, false] {
            for edits_on in [true, false] {
                let path = server.remote.write("file", b"text\n");
                let mut document = server.open("file");
                write(&mut document, "new ");
                // The document keeps the state that is being saved.
                let saving = document.keep_text(Vec::new());
                let at = [Step::Swap, Step::Confirm][usize::from(has_arrived)];
                cut_at(&server, at);
                let report = server.save(&mut document);
                let uncertain = SaveOutcome::CommittedDurabilityUncertain;
                assert_eq!(report.outcome, uncertain);
                if edits_on {
                    write(&mut document, "more ");
                }
                let texts = || Stored::of(&document, Some(saving));
                assert_eq!(texts().texts.2.is_some(), edits_on);
                server.remote.connect_again();

                let (mut again, restored) = texts().open(&server).unwrap();
                let what = format!("{has_arrived} {edits_on}");
                let expected = match (has_arrived, edits_on) {
                    (true, false) => Restored::AlreadyThere,
                    _ => Restored::Unchanged,
                };
                assert_eq!(restored, expected, "{what}");
                assert!(!again.is_marked(), "{what}");
                assert_eq!(again.is_dirty(), expected == Restored::Unchanged);
                let new = ["new text\n", "more new text\n"][usize::from(edits_on)];
                assert_eq!(text(&again), new, "{what}");
                if again.is_dirty() {
                    // What has arrived is what the edits were made to.
                    again.undo(again.revision()).unwrap();
                    let base = ["text\n", "new text\n"][usize::from(has_arrived)];
                    assert_eq!(text(&again), base, "{what}");
                    assert!(!again.is_dirty(), "{what}");
                    again.redo(again.revision()).unwrap();
                    saved(&server.save(&mut again));
                    assert_eq!(server.read("file"), new.as_bytes(), "{what}");
                }

                fs::write(&path, "theirs\n").unwrap();
                let (again, restored) = texts().open(&server).unwrap();
                assert_eq!(restored, Restored::Changed, "{what}");
                assert_eq!(text(&again), new, "{what}");
            }
        }
    }

    /// C12: a stored text that is not what was stored is never shown. The
    /// document is what the server has.
    #[test]
    fn damaged_edits_are_not_shown() {
        type Damage = fn(&mut Stored);
        let damages: [(&str, Damage); 6] = [
            ("a changed byte in the text", |stored| {
                stored.texts.1.file.write_at(b"N", 0).unwrap();
            }),
            ("a changed byte in the base", |stored| {
                stored.texts.0.file.write_at(b"T", 0).unwrap();
            }),
            ("a text that is too short", |stored| {
                let len = stored.texts.1.len - 1;
                stored.texts.1.file.set_len(len).unwrap();
            }),
            ("a text that is too long", |stored| {
                let len = stored.texts.1.len + 1;
                stored.texts.1.file.set_len(len).unwrap();
            }),
            ("another length", |stored| stored.texts.1.len -= 1),
            ("a text that can not be read", |stored| {
                let file = File::open(std::env!("CARGO_MANIFEST_DIR")).unwrap();
                let len = file.metadata().unwrap().len();
                let check = stored.texts.1.check;
                stored.texts.1 = StoredText { file, len, check };
            }),
        ];
        let Some(server) = Server::new() else {
            return;
        };
        for (what, damage) in damages {
            let (path, mut stored) = kept(&server, "text\n");
            damage(&mut stored);
            let (mut document, restored) = stored.open(&server).unwrap();
            assert_eq!(restored, Restored::Damaged, "{what}");
            assert_eq!(text(&document), "text\n", "{what}");
            assert!(!document.is_dirty() && !document.is_marked(), "{what}");
            write(&mut document, "more ");
            saved(&server.save(&mut document));

            // Without a file there is nothing to show.
            let (_, mut stored) = kept(&server, "text\n");
            damage(&mut stored);
            fs::remove_file(&path).unwrap();
            assert!(stored.open(&server).is_err(), "{what}");
        }
        assert!(server.is_work_empty());
    }

    /// Edits that come back and are kept again are the same ones.
    #[test]
    fn edits_can_be_kept_again() {
        let Some(server) = Server::new() else {
            return;
        };
        let (path, stored) = kept(&server, "text\n");
        let noted = stored.noted.clone();
        fs::write(&path, "theirs\n").unwrap();
        let (mut document, _) = stored.open(&server).unwrap();
        write(&mut document, "more ");
        let edits = document.kept_edits(None).unwrap();
        assert_eq!(edits.noted, noted);
        let all = |snapshot: &Snapshot| {
            let window = snapshot.read_window(ByteOffset(0), 100).unwrap();
            window.text().to_owned()
        };
        assert_eq!(all(&edits.base), "text\n");
        assert_eq!(all(&edits.text), "more new text\n");
        let (again, restored) = Stored::of(&document, None).open(&server).unwrap();
        assert_eq!(restored, Restored::Changed);
        assert_eq!(text(&again), "more new text\n");
    }

    /// Kept edits in a file that is larger than what Undo may keep are there, and can
    /// be saved.
    #[test]
    fn kept_edits_beyond_the_budget_of_undo_come_back() {
        let Some(server) = Server::new() else {
            return;
        };
        let base = "a line of text\n".repeat(40_000);
        let (path, stored) = kept(&server, &base);
        let (mut document, restored) = stored.open_within(&server, 128 << 10).unwrap();
        assert_eq!(restored, Restored::Unchanged);
        assert!(text(&document) == format!("new {base}"));
        document.undo(document.revision()).unwrap();
        assert!(text(&document) == base);
        document.redo(document.revision()).unwrap();
        let report = server.save(&mut document);
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
        assert!(fs::read_to_string(&path).unwrap() == format!("new {base}"));
    }

    fn cut_at(server: &Server, at: Step) {
        let files = server.remote.files();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
    }

    /// A document with kept edits to a file that somebody else changed since,
    /// and the user was told about.
    fn warned(server: &Server) -> (PathBuf, Document) {
        let (path, stored) = kept(server, "text\n");
        fs::write(&path, "theirs\n").unwrap();
        set_mode(&path, 0o640);
        touch(&path, "202501020000.00");
        let (mut document, _) = stored.open(server).unwrap();
        assert!(!found(server.save(&mut document)).again);
        (path, document)
    }

    /// C19: an overwrite puts the text of the document there with the
    /// permissions that the file has now.
    #[test]
    fn an_overwrite_replaces_the_version_of_the_warning() {
        let Some(server) = Server::new() else {
            return;
        };
        let (path, mut document) = warned(&server);
        write(&mut document, "more ");
        saved(&overwrite(&server, &mut document));
        assert_eq!(server.read("file"), b"more new text\n");
        assert_eq!(mode(&path), 0o640);
        assert_eq!(server.remote.names(), ["file"]);
        assert!(!document.is_dirty() && !document.is_marked());
        for _ in 0..2 {
            document.undo(document.revision()).unwrap();
        }
        assert_eq!(text(&document), "text\n");
        assert!(document.is_dirty());

        // From now on it is a document as any other.
        fs::write(&path, "theirs again\n").unwrap();
        for target in [SaveTarget::Current, SaveTarget::Overwrite(1)] {
            let report = server.save_to(&mut document, target);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted);
            assert!(matches!(report.error, Some(Error::SaveConflict)));
        }
        assert_eq!(server.read("file"), b"theirs again\n");
        drop(document);
        assert!(server.is_work_empty());
    }

    /// C20: only what the user was told about is replaced. Whatever is there
    /// instead stays, and they are told about that.
    #[test]
    fn only_the_version_of_the_warning_is_overwritten() {
        type Change = fn(&Path);
        let changes: [(&str, Change); 4] = [
            ("text and time", |path| {
                fs::write(path, "newer text\n").unwrap();
            }),
            ("text of that size and time", |path| {
                fs::write(path, "THEIRS\n").unwrap();
                touch(path, "202501020000.00");
            }),
            ("permissions", |path| set_mode(path, 0o600)),
            ("another file", |path| {
                fs::remove_file(path).unwrap();
                fs::write(path, "theirs\n").unwrap();
            }),
        ];
        let Some(server) = Server::new() else {
            return;
        };
        for (what, change) in changes {
            for at in [None, Some(Step::Permissions)] {
                let (path, mut document) = warned(&server);
                // The time does not tell when the file is this old.
                if at.is_some() && what == "text of that size and time" {
                    continue;
                }
                let changed = path.clone();
                match at {
                    None => change(&path),
                    Some(at) => server.remote.files().at_each_step(move |step| {
                        if step == at {
                            change(&changed);
                        }
                        Ok(())
                    }),
                }
                let report = overwrite(&server, &mut document);
                server.remote.files().at_each_step(|_| Ok(()));
                let theirs = server.read("file");
                assert!(!theirs.starts_with(b"new "), "{what}");
                let warning = found(report);
                assert!(warning.again, "{what}");
                let version = fs::metadata(&path).unwrap();
                let expected = Found::File {
                    len: version.len(),
                    modified: version.mtime(),
                };
                assert_eq!(warning.found, expected, "{what}");
                assert_eq!(server.remote.names(), ["file"], "{what}");
                assert!(document.is_dirty() && document.is_marked(), "{what}");
                // A second look finds the same.
                assert!(!found(server.save(&mut document)).again, "{what}");
                let theirs = mode(&path);
                saved(&overwrite(&server, &mut document));
                assert_eq!(server.read("file"), b"new text\n", "{what}");
                assert_eq!(mode(&path), theirs, "{what}");
            }
        }
    }

    /// C20: where nothing can be replaced, nothing is made either. Once there
    /// is a file again, the user is asked again.
    #[test]
    fn an_overwrite_makes_no_new_file() {
        type Change = fn(&Path);
        let changes: [(Change, Found); 4] = [
            (|path| fs::remove_file(path).unwrap(), Found::Gone),
            (
                |path| {
                    fs::remove_file(path).unwrap();
                    fs::create_dir(path).unwrap();
                },
                Found::NotAFile,
            ),
            (
                |path| {
                    fs::remove_file(path).unwrap();
                    fs::write(path.with_file_name("other"), "theirs\n").unwrap();
                    symlink("other", path).unwrap();
                },
                Found::Elsewhere,
            ),
            (
                |path| set_mode(path, 0),
                Found::Unreadable("Permission denied".into()),
            ),
        ];
        let Some(server) = Server::new() else {
            return;
        };
        for (change, expected) in changes {
            let is_root = nix::unistd::getuid().is_root();
            if matches!(expected, Found::Unreadable(_)) && is_root {
                continue;
            }
            let (path, mut document) = warned(&server);
            change(&path);
            let names = server.remote.names();
            for _ in 0..2 {
                let warning = found(overwrite(&server, &mut document));
                assert_eq!(warning.found, expected);
            }
            assert_eq!(server.remote.names(), names);
            let _ = fs::remove_dir(&path);
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_file_name("other"));

            fs::write(&path, "back\n").unwrap();
            // Nobody has seen this one yet.
            let warning = found(overwrite(&server, &mut document));
            assert!(matches!(warning.found, Found::File { len: 5, .. }));
            assert_eq!(server.read("file"), b"back\n");
            saved(&overwrite(&server, &mut document));
            assert_eq!(server.read("file"), b"new text\n");
        }
    }

    /// C21: the connection can end at every step of an overwrite. The file is
    /// the one of the warning or the new one. What did not happen is not tried
    /// again, and what has happened is found out.
    #[test]
    fn an_overwrite_can_be_cut_at_every_step() {
        let Some(mut server) = Server::new() else {
            return;
        };
        for at in SAVING {
            let (_, mut document) = warned(&server);
            cut_at(&server, at);
            let report = overwrite(&server, &mut document);
            // There is no such step in a save.
            let is_saved = at == Step::Look;
            let is_new = is_saved || at == Step::Confirm;
            let expected = [&b"theirs\n"[..], b"new text\n"][usize::from(is_new)];
            assert_eq!(server.read("file"), expected, "{at:?}");
            assert_eq!(document.is_marked(), !is_saved, "{at:?}");
            server.remote.connect_again();
            assert_eq!(server.remote.names(), ["file"], "{at:?}");
            match at {
                Step::Look => {
                    saved(&report);
                    continue;
                }
                Step::Swap | Step::Confirm => {
                    let uncertain = SaveOutcome::CommittedDurabilityUncertain;
                    assert_eq!(report.outcome, uncertain, "{at:?}");
                    assert!(document.attention);
                    // It only looks, and as often as it takes.
                    cut_at(&server, Step::Arrived);
                    let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
                    assert_eq!(report.outcome, uncertain, "{at:?}");
                    server.remote.connect_again();
                    let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
                    if is_new {
                        saved(&report);
                        assert!(!document.is_marked() && !document.is_dirty());
                        continue;
                    }
                    assert_eq!(report.outcome, SaveOutcome::NotCommitted);
                    assert!(matches!(report.error, Some(Error::DidNotArrive)));
                    assert!(!document.attention);
                }
                _ => assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{at:?}"),
            }
            assert_eq!(server.read("file"), b"theirs\n", "{at:?}");
            assert!(document.is_dirty(), "{at:?}");
            assert!(!found(server.save(&mut document)).again, "{at:?}");
            saved(&overwrite(&server, &mut document));
        }

        // Somebody else wrote meanwhile.
        for at in [Step::Swap, Step::Confirm] {
            let (path, mut document) = warned(&server);
            cut_at(&server, at);
            overwrite(&server, &mut document);
            fs::write(&path, "third\n").unwrap();
            server.remote.connect_again();
            let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
            let warning = found(report);
            assert!(warning.again && matches!(warning.found, Found::File { len: 6, .. }));
            assert_eq!(server.read("file"), b"third\n", "{at:?}");
            assert!(!document.attention);
        }
    }

    /// C21: the file of the warning is not at its path any more, and what is there has
    /// the text of the overwrite. This one did not put it there.
    #[test]
    fn a_link_does_not_end_an_overwrite_that_was_cut_off() {
        let Some(mut server) = Server::new() else {
            return;
        };
        let (path, mut document) = warned(&server);
        // A rename in the path does not change that.
        document.retarget(&path, &path);
        cut_at(&server, Step::Swap);
        let uncertain = SaveOutcome::CommittedDurabilityUncertain;
        assert_eq!(overwrite(&server, &mut document).outcome, uncertain);
        fs::rename(&path, path.with_file_name("theirs")).unwrap();
        server.remote.write("other", b"new text\n");
        symlink("other", &path).unwrap();
        server.remote.connect_again();
        // As long as nobody could tell the user what is there, nothing is known.
        for at in [Step::Arrived, Step::Look] {
            cut_at(&server, at);
            let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
            assert_eq!(report.outcome, uncertain, "{at:?}");
            assert!(document.attention, "{at:?}");
            server.remote.connect_again();
        }
        let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
        assert_eq!(found(report).found, Found::Elsewhere);
        assert!(document.is_dirty() && document.is_marked());
        assert_eq!(server.read("theirs"), b"theirs\n");
        assert_eq!(server.read("other"), b"new text\n");
    }

    /// A folder with a file, which a link leads to, and a document with kept edits to
    /// that file. The user was told that somebody else has changed it.
    fn warned_in_folder(server: &Server, through: &str) -> (PathBuf, Document) {
        fs::create_dir_all(server.remote.path("real/old")).unwrap();
        if !server.remote.path("link").exists() {
            symlink("real", server.remote.path("link")).unwrap();
        }
        let old = server.remote.path(through).join("old");
        let path = old.join("file");
        fs::write(&path, "text\n").unwrap();
        touch(&path, "202501010000.00");
        let mut document = server.open(&format!("{through}/old/file"));
        write(&mut document, "new ");
        let stored = Stored::of(&document, None);
        fs::write(&path, "theirs\n").unwrap();
        touch(&path, "202501020000.00");
        let (mut document, _) = stored.open(server).unwrap();
        assert!(!found(server.save(&mut document)).again);
        (old, document)
    }

    /// C21: a folder in the path gets another name in ede before the server is asked
    /// what became of an overwrite.
    #[test]
    fn an_overwrite_is_found_after_a_rename() {
        let Some(mut server) = Server::new() else {
            return;
        };
        for (through, at) in [
            ("real", Step::Swap),
            ("real", Step::Confirm),
            ("link", Step::Swap),
            ("link", Step::Confirm),
        ] {
            let what = format!("{through} {at:?}");
            let (old, mut document) = warned_in_folder(&server, through);
            cut_at(&server, at);
            let uncertain = SaveOutcome::CommittedDurabilityUncertain;
            assert_eq!(overwrite(&server, &mut document).outcome, uncertain);

            let new = old.with_file_name("new");
            fs::rename(&old, &new).unwrap();
            document.retarget(&old, &new);
            server.remote.connect_again();
            let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
            let has_arrived = at == Step::Confirm;
            if has_arrived {
                saved(&report);
            } else {
                assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{what}");
                let is_known = matches!(report.error, Some(Error::DidNotArrive));
                assert!(is_known, "{what}: {:?}", report.error);
            }
            assert_eq!(document.is_dirty(), !has_arrived, "{what}");
            let text = [&b"theirs\n"[..], b"new text\n"][usize::from(has_arrived)];
            assert_eq!(fs::read(new.join("file")).unwrap(), text, "{what}");
            fs::remove_dir_all(new).unwrap();
        }
    }

    /// C21: after a rename the first try of an overwrite finds out where the file is.
    /// The next one goes by that, and not by any file with the same text.
    #[test]
    fn an_overwrite_goes_by_the_place_that_it_found() {
        let Some(mut server) = Server::new() else {
            return;
        };
        let (old, mut document) = warned_in_folder(&server, "link");
        let new = old.with_file_name("new");
        fs::rename(&old, &new).unwrap();
        document.retarget(&old, &new);
        cut_at(&server, Step::Swap);
        let uncertain = SaveOutcome::CommittedDurabilityUncertain;
        assert_eq!(overwrite(&server, &mut document).outcome, uncertain);

        fs::create_dir_all(server.remote.path("other/new")).unwrap();
        server.remote.write("other/new/file", b"new text\n");
        fs::remove_file(server.remote.path("link")).unwrap();
        symlink("other", server.remote.path("link")).unwrap();
        server.remote.connect_again();
        let report = server.save_as(&mut document, SaveTarget::Overwrite(1), true);
        assert_eq!(found(report).found, Found::Elsewhere);
        assert!(document.is_dirty() && document.is_marked());
        assert_eq!(server.read("real/new/file"), b"theirs\n");
    }

    /// C21: an overwrite loses nothing that a save would not lose.
    #[test]
    fn an_overwrite_refuses_what_a_save_refuses() {
        type Change = fn(&Path);
        let changes: [(Change, &str); 2] = [
            (
                |path| fs::hard_link(path, path.with_file_name("other")).unwrap(),
                "Save As required: multiple hard links",
            ),
            (
                |path| set_mode(path, 0o2640),
                "Save As required: special permissions or flags",
            ),
        ];
        let Some(server) = Server::new() else {
            return;
        };
        for (change, reason) in changes {
            let (path, stored) = kept(&server, "text\n");
            fs::write(&path, "theirs\n").unwrap();
            change(&path);
            let (mut document, _) = stored.open(&server).unwrap();
            found(server.save(&mut document));
            let report = overwrite(&server, &mut document);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted);
            assert_eq!(report.error.unwrap().to_string(), reason);
            assert_eq!(server.read("file"), b"theirs\n");
            assert!(document.is_marked());
            let _ = fs::remove_file(path.with_file_name("other"));
        }
    }

    /// C23: the mark survives Undo and sleep, and ends with a Save As.
    #[test]
    fn a_mark_stays_until_the_document_is_saved() {
        let Some(server) = Server::new() else {
            return;
        };
        let (path, mut document) = warned(&server);
        document.undo(document.revision()).unwrap();
        assert!(!document.is_dirty() && document.is_marked());
        assert!(document.prepare_refresh().is_err());
        document.redo(document.revision()).unwrap();
        let asleep = document.sleep(&[]).map_err(|(_, error)| error).unwrap();
        assert!(asleep.info().changed_meanwhile);
        let options = OpenOptions {
            working_directory: Some(server.work.path().to_owned()),
            ..OpenOptions::default()
        };
        let resources = Resources::new(&options.limits).unwrap();
        let (mut document, _) = asleep
            .wake(&options, &resources)
            .map_err(|(_, error)| error)
            .unwrap();
        assert!(document.is_marked());
        // The version of the warning is known as well.
        assert!(!found(server.save(&mut document)).again);
        let copy = server.remote.path("copy");
        saved(&server.save_to(&mut document, SaveTarget::New(copy)));
        assert!(!document.is_marked() && !document.is_dirty());
        assert_eq!(server.read("copy"), b"new text\n");
        assert_eq!(server.read("file"), b"theirs\n");
        drop(document);
        assert!(server.is_work_empty());
        fs::remove_file(path).unwrap();
    }
}
