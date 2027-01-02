//! The texts of a document in working files that outlive ede.
//!
//! The working files of a document have every edit (see [`super::source`]), and
//! nothing that was written in them is written over. So the text as it is now and
//! the file as it was read last can be read from them by another ede as well, when
//! it knows where in them they are. [`Document::back_up`] says that, as a
//! [`LeftTexts`] for the list of the unsaved edits that are backed up (see
//! [`crate::recovery::catalog::backup`]), and [`LeftTexts::open`] reads it again.
//!
//! Nothing here waits for the disk. Whoever writes the list does that first.

use super::{
    Cancellation, Document, DocumentId, Error, Format, Noted, OpenOptions, Revision, Snapshot,
    folder::Folder,
    history::State,
    index::{self, LineIndex, Validator},
    model::{Baseline, CameBack, is_dirty},
    platform,
    resources::Resources,
    source::{ClosedSource, LINES, Reader, Source, TEXT, TREE},
    tree::{ClosedTree, Entry, Root, Tree},
    types::identity,
};
use crate::recovery::private_open;
use std::{
    fs::{self, File},
    io,
    path::Path,
    sync::{Arc, atomic::AtomicUsize},
};

/// Where a text begins in working files, and what it has to come to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LeftText {
    /// The page of the tree that is its root, and how many levels it has.
    pub(crate) page: u64,
    pub(crate) height: u16,
    pub(crate) bytes: u64,
    /// Line feeds.
    pub(crate) lines: u64,
}

/// The texts of a document with unsaved edits, by where they are in its working
/// files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LeftTexts {
    /// The name of their folder, beside those of the other documents.
    pub(crate) folder: String,
    /// How much of the files counts: the bytes of the text and the line feeds in
    /// them, and the pages of the tree. They can be longer.
    pub(crate) bytes: u64,
    pub(crate) lines: u64,
    pub(crate) pages: u64,
    /// The sizes of the pages of the text and of the tree.
    pub(crate) page_bytes: (u32, u32),
    /// The file as it was read or saved last.
    pub(crate) base: LeftText,
    /// The text with the edits.
    pub(crate) text: LeftText,
    /// What a save wrote of which nobody knew yet whether it arrived, when that
    /// is not `text`.
    pub(crate) cut: Option<LeftText>,
    /// Of all of them.
    pub(crate) format: Format,
}

/// What a backup of a document depends on. While this stays the same, the last one
/// is good.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Unsaved {
    /// Which text the document has, which the file had, and which a save writes
    /// (see [`State::identity`]).
    pub(crate) content: u64,
    saved: u64,
    pub(crate) writing: Option<u64>,
    /// Which working files it has.
    files: u64,
    noted: Noted,
    /// The text is the one that came back from kept edits.
    pub(crate) is_as_kept: bool,
    /// The user has undone the text that came back from kept edits.
    pub(crate) is_without_kept: bool,
    /// The disk may lack something of these files, so no backup in them counts.
    pub(crate) is_doubtful: bool,
}

impl Unsaved {
    /// The same, whether or not the disk has these files.
    pub(crate) fn on_a_good_disk(self) -> Self {
        Self {
            is_doubtful: false,
            ..self
        }
    }
}

/// The unsaved edits of a document as they are now, for the list.
#[derive(Debug)]
pub struct Backup {
    pub(crate) of: Unsaved,
    pub(crate) texts: LeftTexts,
    pub(crate) noted: Noted,
    /// It stays as it is for as long as somebody has this.
    pub(crate) folder: Arc<Folder>,
}

/// The parts of a document that say which edits it has.
pub(super) struct Edits<'a> {
    pub(super) current: State,
    pub(super) baseline: Option<&'a Baseline>,
    /// What a save writes, or has written without an answer.
    pub(super) writing: Option<State>,
    pub(super) came_back: Option<CameBack>,
    pub(super) attention: bool,
    pub(super) source: ClosedSource,
    pub(super) tree: ClosedTree,
    pub(super) folder: &'a Arc<Folder>,
}

impl Edits<'_> {
    /// `None` when there is nothing to back up: no unsaved edit, or no file. While a
    /// save writes another text than the document has, nobody knows which of them the
    /// file has. So the document has an edit even when it has the text of the last
    /// save again, which can be gone by now.
    pub(super) fn unsaved(&self) -> Option<Unsaved> {
        let baseline = self.baseline?;
        let is_unsaved = is_dirty(&self.current, Some(baseline), self.attention);
        (is_unsaved || self.cut().is_some()).then(|| Unsaved {
            content: self.current.identity,
            saved: baseline.state.identity,
            writing: self.cut().map(|state| state.identity),
            files: self.source.generation.0,
            noted: Noted::of(baseline),
            is_as_kept: self
                .came_back
                .is_some_and(|came_back| came_back.text == self.current.identity),
            is_without_kept: self.came_back.is_some_and(|came_back| came_back.is_undone),
            is_doubtful: self.folder.doubt().is_there(),
        })
    }

    /// The text that a save writes, when it is not the one that the document has.
    fn cut(&self) -> Option<State> {
        self.writing
            .filter(|state| state.identity != self.current.identity)
    }

    /// Whether another ede could find and read the files.
    pub(super) fn can_be_left(&self, files: [(&str, &File); 3]) -> bool {
        let folder = self.folder.path();
        !self.folder.doubt().is_there()
            && files
                .iter()
                .all(|(name, file)| platform::is_named(&folder.join(name), file))
    }

    /// `page_bytes` are the sizes of the pages of the text and of the tree.
    pub(super) fn back_up(&self, page_bytes: (usize, usize)) -> Result<Option<Backup>, Error> {
        let (Some(of), Some(baseline)) = (self.unsaved(), self.baseline) else {
            return Ok(None);
        };
        let folder = self
            .folder
            .path()
            .file_name()
            .and_then(|name| name.to_str());
        let folder = folder.ok_or(Error::CorruptStorage)?.to_owned();
        let size = |bytes| u32::try_from(bytes).map_err(|_| Error::CorruptStorage);
        let left = |state: State| LeftText {
            page: state.root.entry.id,
            height: state.root.height,
            bytes: state.root.entry.bytes,
            lines: state.root.entry.lines,
        };
        Ok(Some(Backup {
            noted: of.noted.clone(),
            of,
            texts: LeftTexts {
                folder,
                bytes: self.source.length,
                lines: self.source.lines,
                pages: self.tree.pages,
                page_bytes: (size(page_bytes.0)?, size(page_bytes.1)?),
                base: left(baseline.state),
                text: left(self.current),
                cut: self.cut().map(left),
                format: self.current.format,
            },
            folder: self.folder.clone(),
        }))
    }
}

impl Document {
    /// See [`Edits::unsaved`].
    pub(super) fn unsaved(&self) -> Result<Option<Unsaved>, Error> {
        self.with_edits(|edits, _| Ok(edits.unsaved()))
    }

    /// Where the unsaved edits are in the working files now, if there are any.
    ///
    /// Working files that another ede could not read are replaced first, which
    /// copies the text.
    pub(super) fn back_up(&mut self, cancel: &Cancellation) -> Result<Option<Backup>, Error> {
        if self.unsaved()?.is_none() {
            return Ok(None);
        }
        let can_be_left =
            |edits: Edits<'_>, files: [(&str, &File); 3]| Ok(edits.can_be_left(files));
        if !self.with_edits(can_be_left)? {
            self.compact(cancel)?;
            if !self.with_edits(can_be_left)? {
                return Err(Error::WorkingCopyLost);
            }
        }
        let limits = {
            let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
            let limits = &store.source.limits;
            (limits.text_page_bytes, limits.node_page_bytes)
        };
        self.with_edits(|edits, _| edits.back_up(limits))
    }

    fn with_edits<T>(
        &self,
        ask: impl FnOnce(Edits<'_>, [(&str, &File); 3]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let (text, lines) = store.source.files();
        let edits = Edits {
            current: self.current,
            baseline: self.baseline.as_ref(),
            writing: self.kept.writing.map(|(_, state)| state),
            came_back: self.kept.came_back,
            attention: self.attention,
            source: store.source.closed(),
            tree: store.tree.closed(),
            folder: &store.directory,
        };
        ask(
            edits,
            [(TEXT, text), (LINES, lines), (TREE, store.tree.file())],
        )
    }
}

/// The working files that the disk must have before an entry names them.
pub(super) const LEFT_FILES: [&str; 3] = [TEXT, LINES, TREE];

/// What the names of folders with working files start with.
pub(super) const FOLDER: &str = "ede-";

/// Texts in working files that were left, with the files open. They can be read
/// from now on whatever becomes of their names.
#[derive(Debug)]
pub(crate) struct OpenLeft {
    pub(crate) texts: LeftTexts,
    files: [File; 3],
}

impl LeftTexts {
    /// Whether this can be the name of a folder with working files, and nothing
    /// else, such as a way out of the profile.
    pub(crate) fn has_plain_name(&self) -> bool {
        let rest = self.folder.strip_prefix(FOLDER);
        rest.is_some_and(|rest| {
            !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    }

    /// Open the files in `folders`, the folder for all working files of the ede
    /// that left them.
    ///
    /// It is an error of the kind `NotFound` when their folder is not there. That
    /// happens when they were not needed any more, and means that there is nothing.
    /// While too many files are open, nobody can say anything (see
    /// [`platform::is_short_of_files`]). Everything else is damage.
    pub(crate) fn open(&self, folders: &Path) -> io::Result<OpenLeft> {
        let damaged = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        if !self.has_plain_name() {
            return Err(damaged("Invalid name of a folder with working files"));
        }
        let folder = folders.join(&self.folder);
        // Not what a link in its place leads to.
        if !fs::symlink_metadata(&folder)?.is_dir() {
            return Err(damaged("Working files are not in a folder"));
        }
        let (text, node) = (u64::from(self.page_bytes.0), u64::from(self.page_bytes.1));
        if !(4..=1 << 20).contains(&text) || !(256..=1 << 20).contains(&node) {
            return Err(damaged("Invalid size of a page of working files"));
        }
        let tree = self.pages.checked_mul(node);
        let lengths = [
            self.bytes,
            index::disk_bytes(self.bytes, text),
            tree.ok_or_else(|| damaged("Invalid number of pages of working files"))?,
        ];
        let open = |name: &str, length| {
            let file = private_open(&folder.join(name), false).map_err(|error| {
                // This says nothing about the file, and whoever asks has to know that.
                if platform::is_short_of_files(&error) {
                    return error;
                }
                let kind = io::ErrorKind::InvalidData;
                io::Error::new(kind, format!("Cannot open working file {name}: {error}"))
            })?;
            if file.metadata()?.len() < length {
                return Err(damaged("A working file was cut short"));
            }
            Ok(file)
        };
        Ok(OpenLeft {
            files: [
                open(TEXT, lengths[0])?,
                open(LINES, lengths[1])?,
                open(TREE, lengths[2])?,
            ],
            texts: self.clone(),
        })
    }
}

impl OpenLeft {
    /// One of the texts, to read it. Nothing of it is looked at yet.
    pub(super) fn read(
        &self,
        text: LeftText,
        options: &OpenOptions,
        resources: &Arc<Resources>,
    ) -> Result<Snapshot, Error> {
        let LeftTexts {
            page_bytes: (text_page_bytes, node_page_bytes),
            ..
        } = self.texts;
        let mut limits = options.limits.clone();
        limits.text_page_bytes = text_page_bytes as usize;
        limits.node_page_bytes = node_page_bytes as usize;
        let [bytes, lines, tree] = &self.files;
        let generation = super::SourceId(identity()?);
        let mut tree = Tree::new(
            tree.try_clone()?,
            limits.node_page_bytes,
            generation.0,
            resources.nodes.clone(),
        );
        tree.pages = self.texts.pages;
        // Its pages are read once and do not belong in the shared caches.
        tree.uncached = true;
        let source = Source {
            file: bytes.try_clone()?,
            index: LineIndex::open(lines.try_clone()?, limits.text_page_bytes, self.texts.lines),
            length: self.texts.bytes,
            dirty_bytes: 0,
            generation,
            limits,
            resources: resources.clone(),
            faults: options.faults.clone(),
            uncached: true,
            doubt: Default::default(),
        };
        let root = Root {
            entry: Entry {
                id: text.page,
                bytes: text.bytes,
                lines: text.lines,
            },
            height: text.height,
        };
        Ok(Snapshot {
            store: None,
            state: Box::new(State {
                root,
                format: self.texts.format,
                identity: identity()?,
            }),
            reader: Box::new(Reader { source, tree }),
            document: DocumentId(0),
            revision: Revision(0),
            leases: Arc::new(AtomicUsize::new(1)),
            blocking_leases: None,
        })
    }
}

/// Reads a text as a file has it, which is with its byte-order mark.
pub(super) struct Serialized<'a> {
    text: &'a Snapshot,
    place: u64,
}

impl<'a> Serialized<'a> {
    pub(super) fn new(text: &'a Snapshot) -> Self {
        Self { text, place: 0 }
    }

    /// The same after the byte-order mark.
    pub(super) fn plain(text: &'a Snapshot) -> Self {
        let place = Self::mark(text).len() as u64;
        Self { text, place }
    }

    fn mark(text: &Snapshot) -> &'static [u8] {
        if text.format().bom {
            &[0xef, 0xbb, 0xbf]
        } else {
            &[]
        }
    }

    pub(super) fn len(&self) -> u64 {
        self.text
            .len()
            .saturating_add(Self::mark(self.text).len() as u64)
    }
}

impl Serialized<'_> {
    /// Read what comes next, which is nothing only at the end.
    fn fill(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        let mark = Self::mark(self.text);
        if let Some(rest) = usize::try_from(self.place)
            .ok()
            .and_then(|at| mark.get(at..))
            && !rest.is_empty()
        {
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            self.place += count as u64;
            return Ok(count);
        }
        let at = self.place - mark.len() as u64;
        let count = (self.text.len() - at).min(buffer.len() as u64) as usize;
        let part = &mut buffer[..count];
        self.text.reader.read(*self.text.state, at, part)?;
        self.place += count as u64;
        Ok(count)
    }
}

impl io::Read for Serialized<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.fill(buffer).map_err(|error| match error {
            Error::Io(error) => error,
            error => io::Error::other(error),
        })
    }
}

/// Whether every byte of this text can be read, is text, and has the number of
/// lines that it had.
pub(super) fn is_whole(text: &Snapshot, cancel: &Cancellation) -> Result<bool, Error> {
    let mut bytes = Serialized::new(text);
    let end = bytes.len();
    let mut validator = Validator::new();
    let (mut buffer, mut lines) = (vec![0; 64 << 10], 0);
    loop {
        cancel.check()?;
        let count = match bytes.fill(&mut buffer) {
            Ok(count) => count,
            // These say nothing about the text.
            Err(error @ (Error::Cancelled | Error::ResourceLimit(_))) => return Err(error),
            Err(_) => return Ok(false),
        };
        lines += memchr::memchr_iter(b'\n', &buffer[..count]).count() as u64;
        let is_end = bytes.place == end;
        if validator.feed(&buffer[..count], is_end).is_err() {
            return Ok(false);
        }
        if is_end {
            return Ok(lines + 1 == text.line_count());
        }
        if count == 0 {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{
        Completion, FaultInjector, IoPoint, KeptTexts, OpenKept, Request, Response, Restored,
        SaveOutcome, SaveTarget, StorageService, TextRange,
        sleep::tests::{all, insert, options, text},
        source::Store,
    };
    use nix::libc;
    use std::{
        io::Write,
        os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink},
        path::PathBuf,
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };

    /// A file, and the folder for the working files of the ede that has it open.
    struct Work {
        root: tempfile::TempDir,
        options: OpenOptions,
        resources: Arc<Resources>,
    }

    impl Work {
        fn new() -> Self {
            Self::with(|_| {})
        }

        fn with(change: impl FnOnce(&mut OpenOptions)) -> Self {
            let root = tempfile::tempdir().unwrap();
            let work = root.path().join("work");
            fs::create_dir(&work).unwrap();
            let mut options = options(&work);
            change(&mut options);
            Self {
                resources: Resources::new(&options.limits).unwrap(),
                root,
                options,
            }
        }

        fn folders(&self) -> PathBuf {
            self.root.path().join("work")
        }

        fn file(&self) -> PathBuf {
            fs::canonicalize(self.root.path()).unwrap().join("file")
        }

        fn write(&self, text: impl AsRef<[u8]>) {
            fs::write(self.file(), text).unwrap();
        }

        fn open(&self, text: impl AsRef<[u8]>) -> Document {
            self.write(text);
            let options = self.options.clone();
            let cancel = Cancellation::default();
            let resources = self.resources.clone();
            Document::open_shared(&self.file(), options, resources, &cancel, |_| {}).unwrap()
        }

        /// The text of the file, the edited one, and that of a save, as another ede
        /// reads them.
        #[track_caller]
        fn read(&self, texts: &LeftTexts) -> (String, String, Option<String>) {
            let left = texts.open(&self.folders()).unwrap();
            let resources = Resources::new(&OpenOptions::default().limits).unwrap();
            let read = |text| {
                let options = OpenOptions::default();
                let text = left.read(text, &options, &resources).unwrap();
                assert!(is_whole(&text, &Cancellation::default()).unwrap());
                all(&text)
            };
            (read(texts.base), read(texts.text), texts.cut.map(read))
        }

        /// The document that another ede makes from the edits.
        fn restore(&self, backup: &Backup) -> Result<(Document, Restored), Error> {
            self.restore_from(backup, backup.texts.open(&self.folders()))
        }

        fn restore_from(
            &self,
            backup: &Backup,
            texts: io::Result<OpenLeft>,
        ) -> Result<(Document, Restored), Error> {
            let kept = OpenKept {
                path: self.file(),
                texts: texts.map(KeptTexts::Left),
                format: backup.texts.format,
                noted: backup.noted.clone(),
                there: None,
            };
            let options = self.options.clone();
            let resources = Resources::new(&options.limits)?;
            Document::open_kept(kept, options, resources, &Cancellation::default(), |_| {})
        }

        /// The names of the folders with working files.
        fn left(&self) -> Vec<String> {
            let folders = fs::read_dir(self.folders()).unwrap();
            let names = folders.map(|folder| folder.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        }

        /// The same once what is not needed is gone, which can take a moment.
        #[track_caller]
        fn becomes(&self, folders: &[&str]) {
            let end = Instant::now() + crate::test_support::timeout();
            while self.left() != folders {
                assert!(Instant::now() < end, "{:?}, not {folders:?}", self.left());
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// Undo keeps as many bytes as its budget allows, 256 MiB. Edits in a file that is
    /// larger come back all the same, as one step of Undo. The next edit keeps what
    /// fits.
    #[test]
    fn edits_beyond_the_budget_of_undo_come_back() {
        for size in [40 << 10, 600 << 10] {
            let work = Work::with(|options| options.limits.undo_bytes = 128 << 10);
            let base = "0123456 89\n".repeat(size / 11);
            let mut document = work.open(&base);
            insert(&mut document, base.len() as u64, "mine");
            let backup = back_up(&mut document);
            let (mut document, restored) = work.restore(&backup).unwrap();
            assert_eq!(restored, Restored::Unchanged, "{size}");
            let mine = format!("{base}mine");
            assert!(text(&document) == mine, "{size}");
            document.undo(document.revision()).unwrap();
            assert!(text(&document) == base, "{size}");
            document.redo(document.revision()).unwrap();

            insert(&mut document, 0, "more ");
            assert!(text(&document) == format!("more {mine}"), "{size}");
            document.undo(document.revision()).unwrap();
            assert!(text(&document) == mine, "{size}");
            assert!(document.is_dirty(), "{size}");
            save(&mut document);
            assert!(fs::read_to_string(work.file()).unwrap() == mine, "{size}");
            // One more leads back to the file as it was, if that had room.
            document.undo(document.revision()).unwrap();
            let fits = size < 128 << 10;
            assert!(
                text(&document) == *if fits { &base } else { &mine },
                "{size}"
            );
        }
    }

    #[track_caller]
    fn back_up(document: &mut Document) -> Backup {
        let backup = document.back_up(&Cancellation::default()).unwrap();
        backup.expect("unsaved edits")
    }

    fn delete(document: &mut Document, from: u64, to: u64) {
        let edit = crate::document::Edit {
            range: TextRange::new(from, to).unwrap(),
            text: "",
        };
        let revision = document.revision();
        let cancel = Cancellation::default();
        document.apply(revision, [edit], &cancel).unwrap();
    }

    fn save(document: &mut Document) {
        let snapshot = document.snapshot().unwrap();
        let report = document.save(&snapshot, SaveTarget::Current, &Cancellation::default());
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
    }

    /// Fails at one point for as long as it is told to, with this code of the system.
    #[derive(Debug)]
    struct Fails(IoPoint, AtomicBool, i32);
    impl Fails {
        fn at(point: IoPoint) -> Arc<Self> {
            Self::with(point, libc::ENOSPC)
        }

        fn with(point: IoPoint, code: i32) -> Arc<Self> {
            Arc::new(Self(point, AtomicBool::new(false), code))
        }

        fn set(&self, fails: bool) {
            self.1.store(fails, Ordering::Release);
        }
    }
    impl FaultInjector for Fails {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == self.0 && self.1.load(Ordering::Acquire) {
                return Err(io::Error::from_raw_os_error(self.2));
            }
            Ok(())
        }
    }

    const TEXTS: [&str; 4] = [
        "",
        "\u{feff}one\r\ntwo\r\n",
        "no end of a line",
        "Ünïcödé, over more than one of the small pages of this test\n\n\nand on\n",
    ];

    /// C1 and C10: at every moment the working files have the file as it was read
    /// and the text as it is, whatever is written in them later.
    #[test]
    fn working_files_have_both_texts() {
        for original in TEXTS {
            let work = Work::new();
            let mut document = work.open(original);
            let plain = original.trim_start_matches('\u{feff}');
            assert!(document.unsaved().unwrap().is_none());
            assert!(
                document
                    .back_up(&Cancellation::default())
                    .unwrap()
                    .is_none()
            );

            let mut backups = Vec::new();
            for step in 0..40 {
                insert(&mut document, 0, &format!("{step} édit\n"));
                if step % 5 == 4 {
                    delete(&mut document, 0, 2);
                }
                backups.push((back_up(&mut document), text(&document)));
            }
            for (backup, edited) in &backups {
                let expected = (plain.to_owned(), edited.clone(), None);
                assert_eq!(work.read(&backup.texts), expected, "{original:?}");
                assert_eq!(backup.texts.format, document.current.format);
            }
            while text(&document) != plain {
                document.undo(document.revision()).unwrap();
            }
            assert!(document.unsaved().unwrap().is_none());
        }
    }

    /// C10: a compaction leaves the files that are backed up as they are, and the
    /// new ones have names of their own. A folder that is not needed goes.
    #[test]
    fn a_compaction_leaves_backed_up_files_alone() {
        for has_links in [true, false] {
            let faults = Fails::at(IoPoint::LinkName);
            faults.set(!has_links);
            let work = Work::with(|options| options.faults = Some(faults.clone()));
            let mut document = work.open(TEXTS[3]);
            insert(&mut document, 3, "first ");
            let first = back_up(&mut document);
            let read = work.read(&first.texts);
            assert_eq!(read.0, TEXTS[3]);

            document.compact(&Cancellation::default()).unwrap();
            insert(&mut document, 3, "second ");
            assert_eq!(work.read(&first.texts), read);
            let second = back_up(&mut document);
            assert_ne!(first.texts.folder, second.texts.folder);
            assert_ne!(first.of, second.of);
            let expected = (TEXTS[3].to_owned(), text(&document), None);
            assert_eq!(work.read(&second.texts), expected);
            // Whether the text was copied.
            let file = |backup: &Backup| {
                let file = work.folders().join(&backup.texts.folder).join(TEXT);
                fs::metadata(file).unwrap().ino()
            };
            assert_eq!(file(&first) == file(&second), has_links);

            let folder = second.texts.folder.clone();
            drop(first);
            work.becomes(&[&folder]);
            assert_eq!(work.read(&second.texts), expected);
            // Now nobody has the text but the document, so its files only move.
            let texts = second.texts.clone();
            drop(second);
            document.compact(&Cancellation::default()).unwrap();
            assert!(texts.open(&work.folders()).is_err());
            assert_eq!(work.left().len(), 1);
            let mut document = asleep_and_awake(document, &work);
            assert_eq!(text(&document), expected.1);
            insert(&mut document, 0, "third ");
            let third = back_up(&mut document);
            assert_eq!(work.read(&third.texts).0, TEXTS[3]);
            let folder = third.texts.folder.clone();
            drop(document);
            work.becomes(&[&folder]);
            std::mem::forget(third.folder);
            assert_eq!(work.left(), [folder]);
            assert_eq!(work.read(&third.texts).0, TEXTS[3]);
        }
    }

    fn asleep_and_awake(document: Document, work: &Work) -> Document {
        let sleeping = document.sleep(b"view").map_err(|(_, error)| error).unwrap();
        let (document, view) = sleeping
            .wake(&work.options, &work.resources)
            .map_err(|(_, error)| error)
            .unwrap();
        assert_eq!(view.as_deref(), Some(&b"view"[..]));
        document
    }

    /// C10: a document that sleeps is backed up from its closed files, in the
    /// same way as before.
    #[test]
    fn a_sleeping_document_is_backed_up() {
        let work = Work::new();
        let mut document = work.open(TEXTS[3]);
        insert(&mut document, 0, "new ");
        let awake = back_up(&mut document);
        let edited = text(&document);
        let sleeping = document.sleep(b"").map_err(|(_, error)| error).unwrap();
        assert_eq!(sleeping.unsaved().as_ref(), Some(&awake.of));
        let asleep = sleeping.back_up(&work.options.limits).unwrap().unwrap();
        assert_eq!((&asleep.of, &asleep.texts), (&awake.of, &awake.texts));
        assert_eq!(asleep.noted, awake.noted);
        let expected = (TEXTS[3].to_owned(), edited, None);
        assert_eq!(work.read(&asleep.texts), expected);
    }

    /// The owner of kept edits can tell whether the text is still exactly theirs,
    /// also after a sleep.
    #[test]
    fn kept_edits_are_known_until_they_are_edited() {
        let work = Work::new();
        let mut document = work.open(TEXTS[3]);
        insert(&mut document, 0, "new ");
        let backup = back_up(&mut document);
        assert!(!backup.of.is_as_kept);
        drop(document);
        let is_as_kept = |document: &Document| document.unsaved().unwrap().unwrap().is_as_kept;

        let (document, restored) = work.restore(&backup).unwrap();
        assert_eq!(restored, Restored::Unchanged);
        assert!(is_as_kept(&document));
        let mut document = asleep_and_awake(document, &work);
        assert!(is_as_kept(&document));
        document.compact(&Cancellation::default()).unwrap();
        assert!(is_as_kept(&document));
        insert(&mut document, 0, "more ");
        assert!(!is_as_kept(&document));
        document.undo(document.revision()).unwrap();
        assert!(is_as_kept(&document));
        // Without these edits it is the file, which never is.
        document.undo(document.revision()).unwrap();
        assert!(document.unsaved().unwrap().is_none());
    }

    /// C16: after a failed wait for the disk nothing in these files counts. The
    /// document gets others, with all of its text.
    #[test]
    fn files_that_the_disk_may_lack_are_replaced() {
        let faults = Fails::at(IoPoint::Sync);
        let work = Work::with(|options| options.faults = Some(faults.clone()));
        let mut document = work.open(TEXTS[3]);
        insert(&mut document, 0, "new\n");
        let before = back_up(&mut document);
        assert!(!before.of.is_doubtful);

        insert(&mut document, 0, "newer\n");
        faults.set(true);
        document.store.lock().unwrap().source.sync().unwrap_err();
        faults.set(false);
        // That it says nothing the second time proves nothing.
        document.store.lock().unwrap().source.sync().unwrap();
        assert!(document.unsaved().unwrap().unwrap().is_doubtful);

        let after = back_up(&mut document);
        assert!(!after.of.is_doubtful);
        assert_ne!(before.texts.folder, after.texts.folder);
        let ino = |backup: &Backup| {
            let file = work.folders().join(&backup.texts.folder).join(TEXT);
            fs::metadata(file).unwrap().ino()
        };
        assert_ne!(ino(&before), ino(&after));
        let expected = (TEXTS[3].to_owned(), text(&document), None);
        assert_eq!(work.read(&after.texts), expected);
        // Its undo steps are there too.
        document.undo(document.revision()).unwrap();
        document.undo(document.revision()).unwrap();
        assert_eq!(text(&document), TEXTS[3]);

        // What reads differently since is not taken for the text.
        document.redo(document.revision()).unwrap();
        document
            .store
            .lock()
            .unwrap()
            .source
            .doubt
            .note(Err::<(), _>(()))
            .unwrap_err();
        let folder = document.store.lock().unwrap().directory.path().join(TEXT);
        let file = fs::OpenOptions::new().write(true).open(folder).unwrap();
        let end = file.metadata().unwrap().len();
        file.write_all_at(&vec![0; end as usize], 0).unwrap();
        // Not what the caches have.
        let store = document.store.lock().unwrap();
        store.source.discard_cached().unwrap();
        drop(store);
        let failed = document.back_up(&Cancellation::default());
        assert!(matches!(failed, Err(Error::CorruptStorage)), "{failed:?}");
        assert!(document.unsaved().unwrap().unwrap().is_doubtful);
        // Nor by who makes new files for another reason.
        let reader = document.store.lock().unwrap().reader().unwrap();
        let cancel = Cancellation::default();
        let failed = Store::fork(&reader, &work.options, &cancel, |_, _| {});
        assert!(matches!(failed, Err(Error::CorruptStorage)));
    }

    /// C16: a compaction gives the text file a second name in the new folder. When the
    /// disk refuses the file afterwards in the old one, the new one has the same file.
    #[test]
    fn a_refused_file_counts_in_both_folders() {
        for fails_in_the_old_one in [true, false] {
            let work = Work::new();
            let mut document = work.open(TEXTS[3]);
            insert(&mut document, 0, "new\n");
            let before = back_up(&mut document);
            insert(&mut document, 0, "newer\n");
            document.compact(&Cancellation::default()).unwrap();
            let ino = |folder: &Path| fs::metadata(folder.join(TEXT)).unwrap().ino();
            let now = document.store.lock().unwrap().directory.clone();
            assert_ne!(now.path(), before.folder.path());
            assert_eq!(ino(now.path()), ino(before.folder.path()));
            let of_which = if fails_in_the_old_one {
                &before.folder
            } else {
                &now
            };
            of_which.doubt().note(Err::<(), _>(())).unwrap_err();
            assert!(now.doubt().is_there() && before.folder.doubt().is_there());
            assert!(document.unsaved().unwrap().unwrap().is_doubtful);

            let after = back_up(&mut document);
            assert!(!after.of.is_doubtful);
            assert_ne!(ino(after.folder.path()), ino(before.folder.path()));
            let expected = (TEXTS[3].to_owned(), text(&document), None);
            assert_eq!(work.read(&after.texts), expected);
        }
    }

    /// A document whose files were moved away gets others before it is backed up.
    #[test]
    fn files_without_their_names_are_replaced() {
        for name in LEFT_FILES {
            let work = Work::new();
            let mut document = work.open(TEXTS[3]);
            insert(&mut document, 0, "new\n");
            let folder = document.store.lock().unwrap().directory.path().join(name);
            fs::remove_file(folder).unwrap();
            let backup = back_up(&mut document);
            let expected = (TEXTS[3].to_owned(), text(&document), None);
            assert_eq!(work.read(&backup.texts), expected, "{name}");
        }
    }

    /// C6: ede was killed right after a save had replaced the file. The edits do not end
    /// before the disk has that: the computer can still go back to the old file.
    #[test]
    fn a_save_counts_once_the_disk_has_it() {
        let faults = Fails::at(IoPoint::DirectorySync);
        let work = Work::with(|options| options.faults = Some(faults.clone()));
        let mut document = work.open(TEXTS[3]);
        insert(&mut document, 0, "new ");
        let backup = back_up(&mut document);
        std::mem::forget(backup.folder.clone());
        let expected = text(&document);
        drop(document);
        work.write(&expected);
        faults.set(true);
        let (document, restored) = work.restore(&backup).unwrap();
        assert!(matches!(restored, Restored::Unclear(_)), "{restored:?}");
        assert!(document.is_dirty());
        assert_eq!(text(&document), expected);
        faults.set(false);
        assert_eq!(work.restore(&backup).unwrap().1, Restored::AlreadyThere);

        // With too many files open nobody knows, and it is tried again.
        let faults = Fails::with(IoPoint::DirectorySync, libc::EMFILE);
        faults.set(true);
        let options = OpenOptions {
            faults: Some(faults.clone()),
            ..OpenOptions::default()
        };
        let resources = Resources::new(&options.limits).unwrap();
        let kept = OpenKept {
            path: work.file(),
            texts: backup.texts.open(&work.folders()).map(KeptTexts::Left),
            format: backup.texts.format,
            noted: backup.noted.clone(),
            there: None,
        };
        let cancel = Cancellation::default();
        let error = Document::open_kept(kept, options, resources, &cancel, |_| {});
        let error = error.map(|_| ()).unwrap_err();
        assert!(
            matches!(&error, Error::Io(error) if platform::is_short_of_files(error)),
            "{error:?}"
        );
    }

    /// C6: from the start of a save until it is known what became of it, a backup
    /// has the text that it writes.
    #[test]
    fn the_text_of_a_running_save_is_backed_up() {
        let work = Work::new();
        let mut document = work.open("text\n");
        insert(&mut document, 0, "saved ");
        let before = back_up(&mut document);
        let snapshot = document.snapshot().unwrap();
        let task = document
            .prepare_save(&snapshot, SaveTarget::Current)
            .unwrap();
        // It is the text of the document, so nothing is new.
        assert_eq!(document.unsaved().unwrap().as_ref(), Some(&before.of));
        insert(&mut document, 0, "later ");
        let read = |document: &mut Document| {
            let backup = back_up(document);
            work.read(&backup.texts)
        };
        let expected = |cut: Option<&str>| {
            let texts = ("text\n".to_owned(), "later saved text\n".to_owned());
            (texts.0, texts.1, cut.map(str::to_owned))
        };
        assert_eq!(read(&mut document), expected(Some("saved text\n")));
        drop(snapshot);

        // A failure that leaves the file alone.
        work.write("theirs");
        let completion = task.run(&Cancellation::default(), None);
        let task = |document: &mut Document| {
            let snapshot = document.snapshot().unwrap();
            document
                .prepare_save(&snapshot, SaveTarget::Current)
                .unwrap()
        };
        let report = document.finish_save(completion);
        assert!(
            matches!(report.error, Some(Error::SaveConflict)),
            "{report:?}"
        );
        assert_eq!(read(&mut document), expected(None));

        // A copy is no save of the file.
        let snapshot = document.snapshot().unwrap();
        let copy = SaveTarget::New(work.file().with_file_name("copy"));
        let copy = document.prepare_save(&snapshot, copy).unwrap();
        drop(snapshot);
        insert(&mut document, 0, "even ");
        let texts = read(&mut document);
        assert_eq!(
            (texts.1.as_str(), texts.2),
            ("even later saved text\n", None)
        );
        drop(copy);

        // One that gives the tab its name is, until it has failed.
        let snapshot = document.snapshot().unwrap();
        fs::create_dir(work.file().with_file_name("folder")).unwrap();
        let named = SaveTarget::New(work.file().with_file_name("folder"));
        let named = document.prepare_save(&snapshot, named).unwrap();
        let named = document.note_save_as(named);
        drop(snapshot);
        insert(&mut document, 0, "x");
        let expected = Some("even later saved text\n".to_owned());
        assert_eq!(read(&mut document).2, expected);
        let report = document.finish_save(named.run(&Cancellation::default(), None));
        assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{report:?}");
        assert_eq!(read(&mut document).2, None);
        let revision = document.revision();
        document.undo(revision).unwrap();

        // One without an answer, over a compaction, a sleep and a refresh of the
        // folder.
        let running = task(&mut document);
        insert(&mut document, 0, "and ");
        let expected = Some("even later saved text\n".to_owned());
        assert_eq!(read(&mut document).2, expected);
        document.compact(&Cancellation::default()).unwrap();
        assert_eq!(read(&mut document).2, expected);
        drop(running);
        let mut document = asleep_and_awake(document, &work);
        assert_eq!(read(&mut document).2, expected);
        document.compact(&Cancellation::default()).unwrap();
        assert_eq!(read(&mut document).2, expected);

        // Then one that is done.
        let mut document = {
            work.write("text\n");
            let mut fresh = work.open("text\n");
            insert(&mut fresh, 0, "saved ");
            fresh
        };
        let running = task(&mut document);
        insert(&mut document, 0, "later ");
        let report = document.finish_save(running.run(&Cancellation::default(), None));
        assert_eq!(report.outcome, SaveOutcome::Saved);
        let texts = read(&mut document);
        assert_eq!(texts.0, "saved text\n");
        assert_eq!((texts.1.as_str(), texts.2), ("later saved text\n", None));
        save(&mut document);
        assert!(document.unsaved().unwrap().is_none());
    }

    /// C3, C6: what the file is now decides what becomes of the edits. One Undo
    /// gives the base, and no save writes over another file.
    #[test]
    fn the_file_on_this_computer_decides_what_the_edits_become() {
        type Change = fn(&Path);
        let unclear = |reason: &str| Restored::Unclear(reason.into());
        let cases: [(&str, Change, Restored); 10] = [
            ("as it was", |_| {}, Restored::Unchanged),
            (
                "the same text in another file",
                |path| {
                    let text = fs::read(path).unwrap();
                    fs::remove_file(path).unwrap();
                    fs::write(path.with_file_name("other"), "").unwrap();
                    fs::write(path, text).unwrap();
                },
                Restored::Unchanged,
            ),
            (
                "the edits",
                |path| {
                    let text = fs::read_to_string(path).unwrap();
                    let plain = text.trim_start_matches('\u{feff}');
                    let mark = &text[..text.len() - plain.len()];
                    fs::write(path, format!("{mark}new {plain}")).unwrap();
                },
                Restored::AlreadyThere,
            ),
            (
                "another text",
                |path| fs::write(path, "other").unwrap(),
                Restored::Changed,
            ),
            (
                "another text of the same length and time",
                |path| {
                    let mut text = fs::read(path).unwrap();
                    let time = fs::metadata(path).unwrap().modified().unwrap();
                    match text.last_mut() {
                        Some(last) => *last = b'x',
                        None => text.push(b'x'),
                    }
                    let mut file = fs::File::create(path).unwrap();
                    file.write_all(&text).unwrap();
                    file.set_modified(time).unwrap();
                },
                Restored::Changed,
            ),
            (
                "gone",
                |path| fs::remove_file(path).unwrap(),
                Restored::Gone,
            ),
            (
                "a folder",
                |path| {
                    fs::remove_file(path).unwrap();
                    fs::create_dir(path).unwrap();
                },
                unclear("not a regular file"),
            ),
            (
                "a link to the same text elsewhere",
                |path| {
                    fs::rename(path, path.with_file_name("elsewhere")).unwrap();
                    symlink("elsewhere", path).unwrap();
                },
                unclear("its link leads elsewhere"),
            ),
            (
                "no text",
                |path| fs::write(path, b"\0").unwrap(),
                Restored::Changed,
            ),
            (
                "unreadable",
                |path| fs::set_permissions(path, fs::Permissions::from_mode(0o0)).unwrap(),
                unclear("Permission denied (os error 13)"),
            ),
        ];
        for (what, change, outcome) in &cases {
            // The administrator can read everything.
            if *what == "unreadable" && nix::unistd::getuid().is_root() {
                continue;
            }
            for original in TEXTS {
                let work = Work::new();
                let mut document = work.open(original);
                insert(&mut document, 0, "new ");
                let backup = back_up(&mut document);
                std::mem::forget(backup.folder.clone());
                let format = document.current.format;
                drop(document);
                change(&work.file());
                let now = fs::read(work.file()).ok();
                let what = format!("{what}, {original:?}");

                let (mut document, restored) = work.restore(&backup).unwrap();
                assert_eq!(restored, *outcome, "{what}");
                let plain = original.trim_start_matches('\u{feff}');
                assert_eq!(text(&document), format!("new {plain}"), "{what}");
                assert_eq!(document.current.format, format, "{what}");
                assert_eq!(document.path(), Some(&*work.file()));
                if restored == Restored::AlreadyThere {
                    assert!(!document.is_dirty() && !document.is_marked(), "{what}");
                    continue;
                }
                assert!(document.is_dirty(), "{what}");
                let is_known = restored == Restored::Unchanged;
                assert_eq!(document.is_marked(), !is_known, "{what}");
                document.undo(document.revision()).unwrap();
                assert_eq!(text(&document), plain, "{what}");
                assert!(!document.is_dirty(), "{what}");
                assert_eq!(document.prepare_refresh().is_ok(), is_known, "{what}");
                document.redo(document.revision()).unwrap();

                // Backed up again it is as before.
                let again = back_up(&mut document);
                let expected = (plain.to_owned(), format!("new {plain}"), None);
                assert_eq!(work.read(&again.texts), expected, "{what}");
                let (_, twice) = work.restore(&again).unwrap();
                assert_eq!(twice, *outcome, "{what}");

                let snapshot = document.snapshot().unwrap();
                let cancel = Cancellation::default();
                let report = document.save(&snapshot, SaveTarget::Current, &cancel);
                if is_known {
                    assert_eq!(report.outcome, SaveOutcome::Saved, "{what}");
                    let mark = &original[..original.len() - plain.len()];
                    let saved = fs::read_to_string(work.file()).unwrap();
                    assert_eq!(saved, format!("{mark}new {plain}"), "{what}");
                    continue;
                }
                let error = report.error.unwrap();
                assert!(matches!(error, Error::SaveConflict), "{what}: {error}");
                let overwrite = SaveTarget::Overwrite(1);
                let report = document.save(&snapshot, overwrite, &cancel);
                assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{what}");
                assert_eq!(fs::read(work.file()).ok(), now, "{what}");
                assert!(document.is_marked() && document.is_dirty(), "{what}");

                let copy = work.file().with_file_name("saved as");
                let target = SaveTarget::New(copy.clone());
                let report = document.save(&snapshot, target, &cancel);
                assert_eq!(report.outcome, SaveOutcome::Saved, "{what}");
                assert!(!document.is_marked() && !document.is_dirty(), "{what}");
                assert!(copy.exists());
            }
        }
    }

    /// C6: ede was killed while a save was at its last steps, with more typed
    /// since. What the save wrote is what the edits are made to.
    #[test]
    fn a_save_that_arrived_before_the_crash_is_the_base() {
        for has_arrived in [true, false] {
            let work = Work::new();
            let mut document = work.open("\u{feff}text\n");
            insert(&mut document, 0, "saved ");
            let snapshot = document.snapshot().unwrap();
            let task = document
                .prepare_save(&snapshot, SaveTarget::Current)
                .unwrap();
            insert(&mut document, 0, "later ");
            let backup = back_up(&mut document);
            if has_arrived {
                task.run(&Cancellation::default(), None);
            }
            let (mut document, restored) = work.restore(&backup).unwrap();
            assert_eq!(restored, Restored::Unchanged);
            assert_eq!(text(&document), "later saved text\n");
            document.undo(document.revision()).unwrap();
            let base = ["text\n", "saved text\n"][usize::from(has_arrived)];
            assert_eq!(text(&document), base);
            document.redo(document.revision()).unwrap();
            save(&mut document);
            let saved = fs::read_to_string(work.file()).unwrap();
            assert_eq!(saved, "\u{feff}later saved text\n");
        }
    }

    /// C6: the user takes the edits back while a save writes them. The file can have
    /// them already, and then the Undo is what a crash would lose.
    #[test]
    fn an_undo_during_a_save_is_backed_up() {
        for has_arrived in [true, false] {
            let work = Work::new();
            let mut document = work.open("\u{feff}text\n");
            insert(&mut document, 0, "saved ");
            let snapshot = document.snapshot().unwrap();
            let task = document
                .prepare_save(&snapshot, SaveTarget::Current)
                .unwrap();
            drop(snapshot);
            document.undo(document.revision()).unwrap();
            let backup = back_up(&mut document);
            let expected = ("text\n", "text\n", Some("saved text\n"));
            let read = work.read(&backup.texts);
            assert_eq!((&*read.0, &*read.1, read.2.as_deref()), expected);
            // It goes on for as long as nobody knows what the save did, also in a
            // tab that sleeps.
            let mut document = asleep_and_awake(document, &work);
            assert_eq!(back_up(&mut document).of, backup.of);
            let done = has_arrived.then(|| task.run(&Cancellation::default(), None));
            let (mut again, restored) = work.restore(&backup).unwrap();
            assert_eq!(text(&again), "text\n");
            if has_arrived {
                assert_eq!(restored, Restored::Unchanged);
                assert!(again.is_dirty());
                again.undo(again.revision()).unwrap();
                assert_eq!(text(&again), "saved text\n");
                assert!(!again.is_dirty());
            } else {
                // The file has it.
                assert_eq!(restored, Restored::AlreadyThere);
                assert!(!again.is_dirty());
            }
            let Some(done) = done else {
                continue;
            };
            assert_eq!(document.finish_save(done).outcome, SaveOutcome::Saved);
            let texts = back_up(&mut document).texts;
            let expected = ("saved text\n".into(), "text\n".into(), None);
            assert_eq!(work.read(&texts), expected);
        }
        // A save that has left the file alone leaves nothing to back up.
        let work = Work::new();
        let mut document = work.open("text");
        insert(&mut document, 0, "new ");
        let snapshot = document.snapshot().unwrap();
        let task = document
            .prepare_save(&snapshot, SaveTarget::Current)
            .unwrap();
        document.undo(document.revision()).unwrap();
        assert!(document.unsaved().unwrap().is_some());
        let cancel = Cancellation::default();
        cancel.cancel();
        let report = document.finish_save(task.run(&cancel, None));
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(document.unsaved().unwrap().is_none());
    }

    /// C15: what can not be read as it was is never shown. The document is what
    /// the file has.
    #[test]
    fn damaged_working_files_are_not_shown() {
        type Damage = fn(&Path, &LeftTexts);
        fn put(path: &Path, at: u64, bytes: &[u8]) {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.write_all_at(bytes, at).unwrap();
        }
        fn cut(path: &Path, len: u64) {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_len(len).unwrap();
        }
        let damages: [(&str, Damage); 11] = [
            ("no text", |folder, _| {
                fs::remove_file(folder.join(TEXT)).unwrap()
            }),
            ("no lines", |folder, _| {
                fs::remove_file(folder.join(LINES)).unwrap()
            }),
            ("no tree", |folder, _| {
                fs::remove_file(folder.join(TREE)).unwrap()
            }),
            ("a short text", |folder, texts| {
                cut(&folder.join(TEXT), texts.bytes - 1)
            }),
            ("short lines", |folder, _| cut(&folder.join(LINES), 1)),
            ("a short tree", |folder, texts| {
                let page = u64::from(texts.page_bytes.1);
                cut(&folder.join(TREE), texts.pages * page - 1);
            }),
            ("an empty page of the tree", |folder, texts| {
                let page = u64::from(texts.page_bytes.1);
                put(
                    &folder.join(TREE),
                    texts.text.page * page,
                    &vec![0; page as usize],
                );
            }),
            ("bytes that are no UTF-8", |folder, texts| {
                put(&folder.join(TEXT), texts.bytes - 4, b"\xff");
            }),
            ("a line more", |folder, texts| {
                put(&folder.join(TEXT), texts.bytes - 4, b"\n");
            }),
            ("a link in place of the text", |folder, _| {
                let text = folder.join(TEXT);
                fs::rename(&text, folder.join("moved")).unwrap();
                symlink("moved", text).unwrap();
            }),
            ("others can read the text", |folder, _| {
                let mode = fs::Permissions::from_mode(0o644);
                fs::set_permissions(folder.join(TEXT), mode).unwrap();
            }),
        ];
        for (what, damage) in damages {
            let work = Work::new();
            let mut document = work.open(TEXTS[3]);
            insert(&mut document, 0, "a new text of some length");
            let backup = back_up(&mut document);
            damage(&work.folders().join(&backup.texts.folder), &backup.texts);
            let (document, restored) = work.restore(&backup).unwrap();
            assert_eq!(restored, Restored::Damaged, "{what}");
            assert_eq!(text(&document), TEXTS[3], "{what}");
            assert!(!document.is_dirty() && !document.is_marked(), "{what}");
        }
    }

    /// C15: while too many files are open the texts can not be opened. That does not
    /// damage them, so the tab says so and does not show the file without the edits.
    #[test]
    fn edits_that_can_not_be_opened_for_the_moment_are_not_damaged() {
        let work = Work::new();
        let mut document = work.open("text");
        insert(&mut document, 0, "new ");
        let backup = back_up(&mut document);
        let restore = |code| work.restore_from(&backup, Err(io::Error::from_raw_os_error(code)));
        for code in [libc::EMFILE, libc::ENFILE] {
            let Err(Error::Io(error)) = restore(code) else {
                panic!("opened");
            };
            assert_eq!(error.raw_os_error(), Some(code));
        }
        assert_eq!(restore(libc::ENOENT).unwrap().1, Restored::Damaged);
    }

    /// The same as the system says it. In a process of its own, because the others
    /// need their files.
    #[test]
    fn a_process_with_too_many_files_damages_no_edits() {
        let test = "a_process_with_too_many_files_damages_no_edits";
        if std::env::var_os("EDE_TEST_NO_FILES").is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("document::left::tests::{test}")])
                .env("EDE_TEST_NO_FILES", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && said.contains("1 passed"),
                "{said}"
            );
            return;
        }
        use nix::sys::resource::{Resource::RLIMIT_NOFILE, getrlimit, setrlimit};
        let work = Work::new();
        let mut document = work.open("text");
        insert(&mut document, 0, "new ");
        let backup = back_up(&mut document);
        let (_, hard) = getrlimit(RLIMIT_NOFILE).unwrap();
        // One of the three files can be opened at most, and then none.
        for left in [2, 1, 0] {
            let mut taken = Vec::new();
            setrlimit(RLIMIT_NOFILE, 100, hard).unwrap();
            while let Ok(file) = fs::File::open("/dev/null") {
                taken.push(file);
            }
            taken.truncate(taken.len() - left);
            let texts = backup.texts.open(&work.folders());
            drop(taken);
            let Err(Error::Io(error)) = work.restore_from(&backup, texts) else {
                panic!("opened with {left}");
            };
            assert_eq!(error.raw_os_error(), Some(libc::EMFILE), "{left}");
        }
        let (document, restored) = work.restore(&backup).unwrap();
        assert_eq!(restored, Restored::Unchanged);
        assert_eq!(text(&document), "new text");
    }

    /// C21: a name in the list is only ever that of a folder with working files,
    /// and nothing is followed in its place.
    #[test]
    fn only_working_files_are_opened() {
        let work = Work::new();
        let mut document = work.open("text");
        insert(&mut document, 0, "new ");
        let texts = back_up(&mut document).texts;
        let secret = work.root.path().join("ede-secret");
        fs::rename(work.folders().join(&texts.folder), &secret).unwrap();
        for name in [
            "../ede-secret",
            "ede-",
            "ede-/../../ede-secret",
            "",
            ".",
            "ede-a.b",
        ] {
            let folder = name.to_owned();
            let texts = LeftTexts {
                folder,
                ..texts.clone()
            };
            let error = texts.open(&work.folders()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{name}");
        }
        let gone = texts.open(&work.folders()).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        symlink(&secret, work.folders().join(&texts.folder)).unwrap();
        let error = texts.open(&work.folders()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(texts.open(work.root.path()).is_err());
        for page_bytes in [(0, 256), (32, 0), (u32::MAX, 256), (32, u32::MAX)] {
            let texts = LeftTexts {
                page_bytes,
                folder: "ede-secret".into(),
                ..texts.clone()
            };
            assert!(texts.open(work.root.path()).is_err(), "{page_bytes:?}");
        }
    }

    /// The service answers for all documents, wakes none, and gives one that has to
    /// get other files its sleep and its view back.
    #[test]
    fn the_service_backs_up_documents_that_sleep() {
        let faults = Fails::at(IoPoint::Sync);
        let work = Work::with(|options| options.faults = Some(faults.clone()));
        let mut service = StorageService::new(work.options.clone()).unwrap();
        let mut ask = |request| {
            let job = service.submit(1, request).map_err(|error| error.error)?;
            let end = Instant::now() + crate::test_support::timeout();
            loop {
                match service.try_recv().unwrap() {
                    Some(Completion {
                        result, job: of, ..
                    }) if of == job.id => return result,
                    _ => assert!(Instant::now() < end, "no answer"),
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let mut documents = Vec::new();
        for name in ["one", "two", "three"] {
            let path = work.root.path().join(name);
            fs::write(&path, name).unwrap();
            let Ok(Response::Ready { document, revision }) = ask(Request::Open(path)) else {
                panic!("not opened");
            };
            documents.push(document);
            if name == "three" {
                continue;
            }
            let edit = Request::Replace {
                document,
                expected: revision,
                range: TextRange::new(0, 0).unwrap(),
                text: "new ".into(),
            };
            ask(edit).unwrap();
        }
        let view = b"carets".to_vec();
        let (awake, document) = (documents[0], documents[1]);
        ask(Request::Sleep { document, view }).unwrap();
        let unsaved = |ask: &mut dyn FnMut(Request) -> Result<Response, Error>| {
            let Ok(Response::Unsaved(mut found)) = ask(Request::Unsaved) else {
                panic!("no answer");
            };
            found.sort_by_key(|(id, _)| id.0);
            found
        };
        let before = unsaved(&mut ask);
        assert_eq!(before.len(), 2);
        let back_up = |ask: &mut dyn FnMut(Request) -> Result<Response, Error>| {
            let gone = DocumentId(u64::MAX);
            let ids = documents.iter().copied().chain([gone]).collect();
            let Ok(Response::BackedUp(backups)) = ask(Request::BackUp(ids)) else {
                panic!("no answer");
            };
            let ids: Vec<_> = backups.iter().map(|(id, _)| *id).collect();
            assert_eq!(ids, documents);
            let backups = backups.into_iter().map(|(_, backup)| backup.unwrap());
            <[_; 3]>::try_from(backups.collect::<Vec<_>>()).unwrap()
        };
        let [one, two, three] = back_up(&mut ask);
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(three.is_none());
        assert_eq!((&before[0].1, &before[1].1), (&one.of, &two.of));
        assert_eq!(work.read(&one.texts).1, "new one");
        assert_eq!(work.read(&two.texts).1, "new two");
        assert!(matches!(
            ask(Request::Snapshot(document)),
            Err(Error::Asleep)
        ));

        // The disk could not take something of its files.
        two.folder.doubt().note(Err::<(), _>(())).unwrap_err();
        assert!(unsaved(&mut ask)[1].1.is_doubtful);
        let [_, again, _] = back_up(&mut ask);
        let again = again.unwrap();
        assert_ne!(again.texts.folder, two.texts.folder);
        assert_eq!(work.read(&again.texts).1, "new two");
        assert!(matches!(
            ask(Request::Snapshot(document)),
            Err(Error::Asleep)
        ));

        // It can not go back to sleep, because the view can not be written there.
        again.folder.doubt().note(Err::<(), _>(())).unwrap_err();
        drop((one, two, again));
        let Ok(Response::Awake { view, info }) = ask(Request::Wake(document)) else {
            panic!("not awake");
        };
        assert_eq!(view.as_deref(), Some(&b"carets"[..]));
        assert!(info.dirty);
        assert!(matches!(ask(Request::Wake(document)), Err(Error::Busy)));
        assert!(matches!(ask(Request::Wake(awake)), Err(Error::Busy)));
    }

    /// C6: a save puts nothing in the place of the file while the backup of its
    /// text goes on. Then it does, however that has ended.
    #[test]
    fn a_save_waits_for_the_backup() {
        let work = Work::new();
        let mut document = work.open("text\n");
        insert(&mut document, 0, "new ");
        for is_cancelled in [true, false] {
            let snapshot = document.snapshot().unwrap();
            let task = document
                .prepare_save(&snapshot, SaveTarget::Current)
                .unwrap();
            let (backup, until) = std::sync::mpsc::channel();
            let task = task.after(Some(until));
            let cancel = Cancellation::default();
            let running = {
                let cancel = cancel.clone();
                std::thread::spawn(move || task.run(&cancel, None))
            };
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!running.is_finished());
            assert_eq!(fs::read(work.file()).unwrap(), b"text\n");
            if is_cancelled {
                cancel.cancel();
            } else {
                drop(backup);
            }
            let report = document.finish_save(running.join().unwrap());
            if is_cancelled {
                assert!(matches!(report.error, Some(Error::Cancelled)), "{report:?}");
                assert_eq!(fs::read(work.file()).unwrap(), b"text\n");
            } else {
                assert_eq!(report.outcome, SaveOutcome::Saved);
                assert_eq!(fs::read(work.file()).unwrap(), b"new text\n");
            }
        }
    }
}
