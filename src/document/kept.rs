//! Edits to a file on a server that could not be saved when ede was quit.
//!
//! [`Document::kept_edits`] gives what has to be stored for them, and
//! [`Document::open_kept`] makes the document again from what was stored and
//! from what the server has now. When that is another file than the one that the
//! edits were made to, the document is *marked*: from then on a save asks the
//! user first (see [`Mark`]).

use super::{
    Cancellation, Document, Error, Fetched, Format, OpenOptions, OpenProgress, Revision, Snapshot,
    TextRange,
    model::{Baseline, Place},
    platform::Version,
    resources::Resources,
    source::Original,
};
use crate::recovery::catalog::registry::rebase;
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempPath;

/// What a server had said about a file when ede read or saved it last.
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
}

impl Noted {
    fn of(baseline: &Baseline) -> Self {
        let version = &baseline.version;
        Self {
            resolved: baseline.resolved.clone(),
            moved: baseline.moved,
            len: version.len,
            modified: version.modified_on_server(),
            mode: version.mode,
            owner: (version.uid, version.gid),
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
    /// The base, the text and the text of a save that was cut off. An error
    /// when one of them can not be opened.
    pub(crate) texts: io::Result<(StoredText, StoredText, Option<StoredText>)>,
    pub(crate) format: Format,
    pub(crate) noted: Noted,
    pub(crate) there: There,
}

/// What became of kept edits when their document was opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Restored {
    /// They are in the document, on top of what the server has.
    Unchanged,
    /// The server has them already, and the document has no edits.
    AlreadyThere,
    /// They are in the document, and the server has another file now.
    Changed,
    /// They are in the document, and the server has no file any more.
    Gone,
    /// They are in the document, and nobody can say what the server has.
    Unclear(String),
    /// They can not be read. The document is what the server has.
    Damaged,
}

/// That a document has kept edits to a file which is not the one that they were
/// made to. A save then writes nothing and says what the server has.
#[derive(Clone, Debug, Default)]
pub(super) struct Mark {
    /// The file as the user was last told about it. `None` when there was
    /// nothing that could be replaced.
    pub(super) warned: Option<Warned>,
}

/// A file of a server that the user knows about.
#[derive(Clone, Debug)]
pub(super) struct Warned {
    /// A copy of it outside of the folder of the document, which therefore can
    /// sleep.
    pub(super) bytes: Arc<TempPath>,
    pub(super) resolved: PathBuf,
    pub(super) version: Version,
}

impl Warned {
    pub(super) fn new(file: Fetched) -> Self {
        Self {
            bytes: Arc::new(file.file.into_temp_path()),
            resolved: file.resolved,
            version: file.version,
        }
    }
}

impl Mark {
    /// Follow a rename in the path of the file.
    pub(super) fn retarget(&mut self, from: &Path, to: &Path) {
        if let Some(warned) = &mut self.warned
            && let Some(resolved) = rebase(&warned.resolved, from, to)
        {
            warned.resolved = resolved;
        }
    }
}

/// What a save of a marked document found on the server instead of saving.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Warning {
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
    fn is_whole(&self, format: Format, cancel: &Cancellation) -> Result<bool, Error> {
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
    /// It is as if ede had just read the base from the server and the user had
    /// then typed the text, so one Undo gives the base back. When the server
    /// has the text of the save that was cut off, that is the base.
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
        let texts = texts.ok().map(|(base, text, cut)| {
            let mut whole = true;
            for text in [&base, &text].into_iter().chain(&cut) {
                whole &= text.is_whole(format, cancel)?;
            }
            Ok::<_, Error>(whole.then_some((base, text, cut)))
        });
        let Some((base, text, cut)) = texts.transpose()?.flatten() else {
            return match there {
                There::File(file) => {
                    Self::open_fetched(*file, options, resources, cancel, progress)
                        .map(|document| (document, Restored::Damaged))
                }
                There::Gone => Err(io::Error::new(io::ErrorKind::NotFound, "No such file").into()),
                There::Unclear(reason) => Err(Error::Server(reason)),
            };
        };
        let leads_there =
            |resolved: &Path| noted.moved || resolved.as_os_str() == noted.resolved.as_os_str();
        let mut base = base.file;
        // The values that the next save compares with, and the mark.
        let (restored, seen, mark) = match there {
            There::Gone => (Restored::Gone, None, Some(Mark::default())),
            There::Unclear(reason) => (Restored::Unclear(reason), None, Some(Mark::default())),
            There::File(file) if !leads_there(&file.resolved) => (
                Restored::Unclear("its link leads elsewhere".into()),
                None,
                Some(Mark::default()),
            ),
            There::File(file) => {
                let now = file.file.as_file();
                if are_same(now, &text.file, cancel)? {
                    return Self::open_fetched(*file, options, resources, cancel, progress)
                        .map(|document| (document, Restored::AlreadyThere));
                }
                let mut is_known = are_same(now, &base, cancel)?;
                if let Some(cut) = cut
                    && !is_known
                    && are_same(now, &cut.file, cancel)?
                {
                    base = cut.file;
                    is_known = true;
                }
                if is_known {
                    let seen = (file.resolved, file.version);
                    (Restored::Unchanged, Some(seen), None)
                } else {
                    let warned = Some(Warned::new(*file));
                    (Restored::Changed, None, Some(Mark { warned }))
                }
            }
        };
        let mut document = Self::read_open(
            Original::Copy(base.try_clone()?),
            Version::of(&base.metadata()?),
            None,
            options,
            resources,
            cancel,
            progress,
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
            place: Place::Server,
            moved,
        });
        document.mark = mark.map(Box::new);
        let mut transaction = document.transaction(document.revision())?;
        let all = TextRange::new(0, document.current.root.entry.bytes)?;
        let mut stored = Stored(&text.file, if format.bom { 3 } else { 0 });
        transaction.replace(all, &mut stored, cancel)?;
        document.apply_staged(transaction, cancel)?;
        document.leave(cancel)?;
        Ok((document, restored))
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
