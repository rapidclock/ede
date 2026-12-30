//! Closing the files of a document that is not in use, and opening them again.
//!
//! An open document holds four files of its own folder: its text, the line
//! index, the tree and the undo history. A document that sleeps holds none.
//! Its files stay in the folder, and [`Sleeping`] is what the storage owner
//! keeps in memory: where each file belongs, how long it has to be, and the few
//! numbers that are in no file. The editor's own state of the document, such as
//! the carets and what they were before every undo step, is given to
//! [`Document::sleep`] as bytes, is kept in one more file, and comes back from
//! [`Sleeping::wake`].
//!
//! A file can be opened again only through its name, so every file that a
//! document holds has one in the document's folder (see
//! [`TEXT`](super::source::TEXT)). [`Document::sleep`] looks whether each name
//! still is the file that is open, and refuses otherwise. So a document whose
//! folder somebody else has emptied stays open, and nothing in it is lost.
//!
//! Nothing is synced to the disk here. That is done for a backup of the unsaved
//! edits (see [`super::left`]), which reads no file and does not wake the document.

use super::{
    Backup, ClosedText, Document, DocumentId, DocumentInfo, Error, IoPoint, OpenOptions, Revision,
    StorageLimits, Unsaved,
    closed::{Access, working_file},
    folder::Folder,
    history::{ClosedHistory, History, State},
    kept::Mark,
    left::Edits,
    model::{Baseline, CameBack, Kept, SaveTexts, is_dirty},
    platform,
    resources::Resources,
    source::{
        ClosedSource, GENERATION_CHARGE, HISTORY, LINES, Store, StoreData, TEXT, TREE,
        replacement_file,
    },
    tree::ClosedTree,
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

/// The name of the file with the editor's state, which is there only while the
/// document sleeps.
const VIEW: &str = "view";

/// A document whose files are closed. Dropping it removes them.
pub(super) struct Sleeping {
    directory: Arc<Folder>,
    source: ClosedSource,
    tree: ClosedTree,
    history: ClosedHistory,
    original_longest: u64,
    cloned: bool,
    current: State,
    baseline: Option<Baseline>,
    /// What a save wrote of which nobody knows whether it arrived. No save of a
    /// document that sleeps waits.
    writing: Option<Kept>,
    came_back: Option<CameBack>,
    attention: bool,
    mark: Option<Box<Mark>>,
    id: DocumentId,
    revision: Revision,
    pruned: u64,
    /// As the document answered it before it slept: nothing changes since.
    compaction_pending: bool,
}

/// What the record of one sleeping document takes in memory, with the name of
/// its folder.
#[cfg(test)]
pub(crate) const RECORD_BYTES: usize = size_of::<Sleeping>() + 256;

/// An open document, and the state that the editor gave with it, or `None`
/// when that cannot be read any more.
pub(super) type Awake = (Document, Option<Vec<u8>>);

impl Document {
    /// Close every file of this document and keep `view` for the editor until
    /// it wakes.
    ///
    /// The document comes back unchanged with [`Error::Busy`] while something
    /// else uses it: a snapshot, which a running save, a refresh, a search and
    /// a prepared edit hold, or a staged transaction. It also does when one of
    /// its files is not at its name, and with the reason when `view` cannot be
    /// written.
    pub(super) fn sleep(mut self, view: &[u8]) -> Result<Sleeping, (Box<Self>, Error)> {
        let compaction_pending = match self.prepare_sleep(view) {
            Ok(pending) => pending,
            Err(error) => return Err((Box::new(self), error)),
        };
        let store = match Arc::try_unwrap(self.store) {
            Ok(store) => store.into_inner().unwrap_or_else(|e| e.into_inner()),
            Err(store) => {
                self.store = store;
                if let Ok(store) = self.store.lock() {
                    let _ = fs::remove_file(store.directory.path().join(VIEW));
                }
                return Err((Box::new(self), Error::Busy));
            }
        };
        let StoreData {
            _permit,
            source,
            tree,
            directory,
            original_longest,
            cloned,
            captured: _,
        } = store.into_data();
        Ok(Sleeping {
            directory,
            source: source.closed(),
            tree: tree.closed(),
            history: self.history.closed(),
            original_longest,
            cloned,
            current: self.current,
            baseline: self.baseline,
            writing: self.kept.writing,
            came_back: self.kept.came_back,
            attention: self.attention,
            mark: self.mark,
            id: self.id,
            revision: self.revision,
            pruned: self.pruned,
            compaction_pending,
        })
    }

    /// Do everything about falling asleep that can fail. Returns whether a
    /// compaction is due, which only an open document can tell.
    fn prepare_sleep(&self, view: &[u8]) -> Result<bool, Error> {
        if self.leases.load(Ordering::Acquire) != 0
            || self.transactions.load(Ordering::Acquire) != 0
        {
            return Err(Error::Busy);
        }
        let compaction_pending = self.requires_compaction()?;
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        if self
            .files_of(&store)
            .iter()
            .any(|(name, file)| !platform::is_named(&store.directory.path().join(name), file))
        {
            return Err(Error::Busy);
        }
        store.source.reserve(view.len() as u64)?;
        let path = store.directory.path().join(VIEW);
        let written = store
            .source
            .check(IoPoint::Write)
            .and_then(|()| replacement_file(&path))
            .and_then(|mut file| Ok(file.write_all(view)?));
        if let Err(error) = written {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        store.source.discard_cached()?;
        store.tree.discard_cached()?;
        Ok(compaction_pending)
    }

    /// The files that this document holds open, with the names that they have
    /// in its folder.
    fn files_of<'a>(&'a self, store: &'a Store) -> [(&'static str, &'a File); 4] {
        let (text, lines) = store.source.files();
        [
            (TEXT, text),
            (LINES, lines),
            (TREE, store.tree.file()),
            (HISTORY, self.history.file()),
        ]
    }
}

impl Sleeping {
    fn edits(&self) -> Edits<'_> {
        Edits {
            current: self.current,
            baseline: self.baseline.as_ref(),
            writing: self.writing.map(|(_, state)| state),
            came_back: self.came_back,
            attention: self.attention,
            source: self.source,
            tree: self.tree,
            folder: &self.directory,
        }
    }

    /// The same as [`Document::unsaved`].
    pub(super) fn unsaved(&self) -> Option<Unsaved> {
        self.edits().unsaved()
    }

    /// Where the unsaved edits are in the closed files. Only an open document can
    /// get other files, so it fails when the disk may lack something of these.
    pub(super) fn back_up(&self, limits: &StorageLimits) -> Result<Option<Backup>, Error> {
        if self.directory.doubt().is_there() {
            return Err(Error::Asleep);
        }
        let page_bytes = (limits.text_page_bytes, limits.node_page_bytes);
        self.edits().back_up(page_bytes)
    }

    /// Open the files again.
    ///
    /// The record comes back as it was when that is not possible now, such as
    /// with too many open files, and with [`Error::WorkingCopyLost`] when a
    /// file is gone or shorter than it was.
    pub(super) fn wake(
        self,
        options: &OpenOptions,
        resources: &Arc<Resources>,
    ) -> Result<Awake, (Box<Self>, Error)> {
        let (_permit, [text, lines, tree, history]) = match self.open_files(options, resources) {
            Ok(opened) => opened,
            Err(error) => return Err((Box::new(self), error)),
        };
        let view = self.directory.path().join(VIEW);
        let state = fs::read(&view).ok();
        let _ = fs::remove_file(view);
        let limits = &options.limits;
        let mut source = self.source.open(text, lines, options, resources.clone());
        source.doubt = self.directory.doubt().clone();
        let store = Store::new(StoreData {
            _permit,
            source,
            tree: self
                .tree
                .open(tree, limits.node_page_bytes, resources.nodes.clone()),
            directory: self.directory,
            original_longest: self.original_longest,
            cloned: self.cloned,
            captured: None,
        });
        let document = Document {
            store: Arc::new(Mutex::new(store)),
            current: self.current,
            baseline: self.baseline,
            kept: SaveTexts {
                waiting: Vec::new(),
                writing: self.writing,
                came_back: self.came_back,
            },
            attention: self.attention,
            mark: self.mark,
            history: History::open(history, self.history),
            id: self.id,
            revision: self.revision,
            leases: Arc::new(AtomicUsize::new(0)),
            blocking_leases: Arc::new(AtomicUsize::new(0)),
            transactions: Arc::new(AtomicUsize::new(0)),
            pruned: self.pruned,
        };
        Ok((document, state))
    }

    /// The four files by name, each at least as long as it was, and the
    /// reservation of an open generation.
    fn open_files(
        &self,
        options: &OpenOptions,
        resources: &Arc<Resources>,
    ) -> Result<(super::Permit, [File; 4]), Error> {
        platform::check_descriptors()?;
        let permit = resources.buffers.acquire(GENERATION_CHARGE)?;
        if let Some(faults) = &options.faults {
            faults.check(IoPoint::Read)?;
        }
        let limits = &options.limits;
        let (text, lines) = self.source.lengths(limits);
        let folder = self.directory.path();
        let open = |name, length| working_file(folder, name, length, Access::Write);
        Ok((
            permit,
            [
                open(TEXT, text)?,
                open(LINES, lines)?,
                open(TREE, self.tree.length(limits.node_page_bytes))?,
                open(HISTORY, self.history.length())?,
            ],
        ))
    }

    /// The current text, to read it without waking the document.
    pub(super) fn text(&self, options: &OpenOptions, resources: &Arc<Resources>) -> ClosedText {
        ClosedText {
            folder: self.directory.path().to_owned(),
            source: self.source,
            tree: self.tree,
            state: self.current,
            document: self.id,
            revision: self.revision,
            options: options.clone(),
            resources: resources.clone(),
        }
    }

    /// What [`Document::info`](Document::info) said before, with the path that
    /// a rename has given it since.
    pub(super) fn info(&self) -> DocumentInfo {
        DocumentInfo {
            revision: self.revision,
            dirty: is_dirty(&self.current, self.baseline.as_ref(), self.attention),
            len: self.current.root.entry.bytes,
            lines: self.current.root.entry.lines + 1,
            path: self.baseline.as_ref().map(|b| b.supplied.clone()),
            content_id: self.current.identity,
            history: self.history.cursor,
            history_begin: self.history.begin,
            compaction_pending: self.compaction_pending,
            file_observation: self.baseline.as_ref().map(Baseline::observation),
            changed_meanwhile: self.mark.is_some(),
        }
    }

    /// Follow a rename of the save destination, or of a folder containing it.
    pub(super) fn retarget(&mut self, from: &Path, to: &Path) {
        if let Some(baseline) = &mut self.baseline {
            baseline.retarget(from, to);
        }
        if let Some(mark) = &mut self.mark {
            mark.retarget(from, to);
        }
    }

    /// The same as [`Document::locate`](super::Document::locate).
    pub(super) fn locate(&mut self, resolved: PathBuf) {
        if let Some(baseline) = &mut self.baseline {
            baseline.locate(resolved);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::document::{
        ByteOffset, Cancellation, Capture, CaptureAdoption, Completion, Edit, FaultInjector,
        Request, Response, SaveOutcome, SaveTarget, Snapshot, StorageLimits, StorageService,
        TextRange,
    };
    use nix::libc;
    #[cfg(target_os = "linux")]
    use std::path::PathBuf;
    use std::{
        io,
        os::unix::fs::MetadataExt,
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    pub(in crate::document) fn options(folder: &Path) -> OpenOptions {
        OpenOptions {
            limits: StorageLimits {
                text_page_bytes: 32,
                node_page_bytes: 256,
                text_cache_bytes: 1 << 10,
                node_cache_bytes: 2 << 10,
                buffer_bytes: 2 << 20,
                disk_reserve_bytes: 0,
                ..StorageLimits::default()
            },
            working_directory: Some(folder.to_owned()),
            ..OpenOptions::default()
        }
    }

    pub(in crate::document) fn insert(document: &mut Document, at: u64, text: &str) {
        let edit = Edit {
            range: TextRange::new(at, at).unwrap(),
            text,
        };
        let revision = document.revision();
        document
            .apply(revision, [edit], &Cancellation::default())
            .unwrap();
    }

    pub(in crate::document) fn text(document: &Document) -> String {
        let store = document.store.lock().unwrap();
        let mut bytes = vec![0; document.current.root.entry.bytes as usize];
        store.read(document.current, 0, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// Everything that `snapshot` reads.
    pub(in crate::document) fn all(snapshot: &Snapshot) -> String {
        if snapshot.is_empty() {
            return String::new();
        }
        let window = snapshot.read_window(ByteOffset(0), (snapshot.len() as usize).max(4));
        window.unwrap().text().to_owned()
    }

    /// The text after every step of undoing everything and redoing it again.
    fn walk(document: &mut Document) -> Vec<String> {
        let mut texts = vec![text(document)];
        for undo in [true, false] {
            loop {
                let before = document.revision();
                let after = if undo {
                    document.undo(before)
                } else {
                    document.redo(before)
                };
                if after.unwrap() == before {
                    break;
                }
                texts.push(text(document));
            }
        }
        texts
    }

    /// Every file that the document holds open, after checking that each has
    /// its name in the document's folder: its name, identity and length.
    fn files(document: &Document) -> Vec<(&'static str, u64, u64, u64)> {
        let store = document.store.lock().unwrap();
        let folder = store.directory.path();
        document
            .files_of(&store)
            .into_iter()
            .map(|(name, file)| {
                let held = file.metadata().unwrap();
                assert!(
                    platform::is_named(&folder.join(name), file),
                    "{name} is open under another name or none"
                );
                (name, held.dev(), held.ino(), held.len())
            })
            .collect()
    }

    /// Open descriptors of this process for files in `folder`.
    #[cfg(target_os = "linux")]
    pub(in crate::document) fn descriptors(folder: &Path) -> Vec<PathBuf> {
        fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| target.starts_with(folder))
            .collect()
    }

    /// One way that a document can come to be.
    type Make = fn(&Path) -> Document;

    /// Documents after everything that replaces some of their working files.
    fn documents() -> Vec<(&'static str, Make)> {
        fn opened(folder: &Path) -> Document {
            let path = folder.join("file.txt");
            fs::write(&path, "one\ntwo\r\nthree\n".repeat(40)).unwrap();
            let cancel = Cancellation::default();
            let mut document = Document::open(path, options(folder), &cancel, |_| {}).unwrap();
            for at in 0..12 {
                insert(&mut document, at * 3, &format!("edit {at}\n"));
            }
            let revision = document.revision();
            document.undo(revision).unwrap();
            document
        }
        /// A text without a hole: every edit so far can be undone.
        fn compacted(folder: &Path) -> Document {
            let mut document = opened(folder);
            document.compact(&Cancellation::default()).unwrap();
            document
        }
        /// Dead blocks in the text, so that it is packed into a new file.
        fn packed(folder: &Path) -> Document {
            let mut document = opened(folder);
            for _ in 0..8 {
                let revision = document.revision();
                document.undo(revision).unwrap();
            }
            insert(&mut document, 0, "another branch");
            document.compact(&Cancellation::default()).unwrap();
            document
        }
        fn replaced(folder: &Path) -> Document {
            let mut document = opened(folder);
            let cancel = Cancellation::default();
            let task = document.prepare_edit().unwrap();
            let mut edit = document.transaction(document.revision()).unwrap();
            for at in 0..5 {
                let range = TextRange::new(at * 7, at * 7 + 1).unwrap();
                edit.replace(range, b"<>".as_slice(), &cancel).unwrap();
            }
            let prepared = task.run(edit, &cancel).unwrap();
            document.finish_edit(prepared, &cancel).unwrap();
            document
        }
        fn maintained(folder: &Path) -> Document {
            let mut document = opened(folder);
            let cancel = Cancellation::default();
            let prepared = document.prepare_edit().unwrap().compact(&cancel).unwrap();
            document.finish_edit(prepared, &cancel).unwrap();
            document
        }
        fn refreshed(folder: &Path) -> Document {
            let mut document = opened(folder);
            let cancel = Cancellation::default();
            let snapshot = document.snapshot().unwrap();
            let report = document.save(&snapshot, SaveTarget::Current, &cancel);
            assert_eq!(report.outcome, SaveOutcome::Saved);
            drop(snapshot);
            fs::write(folder.join("file.txt"), "from outside\n".repeat(30)).unwrap();
            let prepared = document.prepare_refresh().unwrap().run(&cancel).unwrap();
            assert!(document.finish_refresh(prepared, &cancel).unwrap().changed);
            document
        }
        fn refreshed_and_compacted(folder: &Path) -> Document {
            let mut document = refreshed(folder);
            document.compact(&Cancellation::default()).unwrap();
            document
        }
        fn restored(folder: &Path) -> Document {
            let path = folder.join("checkpoint");
            fs::write(&path, "unsaved\nwords\n").unwrap();
            let cancel = Cancellation::default();
            let mut document = Document::open(path, options(folder), &cancel, |_| {}).unwrap();
            let format = super::super::Format::default();
            document.restore_scratch(format, 14).unwrap();
            insert(&mut document, 7, " and more");
            document
        }
        fn captured(folder: &Path) -> Document {
            let options = options(folder);
            let resources = Resources::new(&options.limits).unwrap();
            let factory = crate::document::CaptureFactory::new(options, resources);
            let cancel = Cancellation::default();
            let mut capture: Capture = factory.open().unwrap();
            for line in ["from a pipe\n", "and more\n"] {
                capture
                    .append(line.as_bytes(), false, |n| n, &cancel)
                    .unwrap();
            }
            let Ok(document) = capture.finish(&cancel) else {
                panic!("the capture did not finish");
            };
            let mut document = CaptureAdoption::new(document).take(&cancel).unwrap();
            insert(&mut document, 0, "first ");
            document
        }
        vec![
            ("opened", opened),
            ("compacted", compacted),
            ("packed", packed),
            ("Replace All", replaced),
            ("compacted beside the owner", maintained),
            ("refreshed", refreshed),
            ("refreshed and compacted", refreshed_and_compacted),
            ("restored scratch", restored),
            ("adopted capture", captured),
        ]
    }

    /// C2: after everything that replaces some of its files, a document holds
    /// only files with a name in its own folder. Asleep it holds none, and its
    /// text can be read all the same. Awake again it has the very same ones,
    /// with the same text, save state, undo steps and redo steps, and goes on
    /// from there.
    #[test]
    fn a_document_sleeps_and_wakes_with_the_same_files() {
        for (name, make) in documents() {
            let [slept, awake] = [true, false].map(|sleep| {
                let root = tempfile::tempdir().unwrap();
                let mut document = make(root.path());
                let resources = document.store.lock().unwrap().source.resources.clone();
                let options = options(root.path());
                for round in 0..3 {
                    if !sleep {
                        break;
                    }
                    let before = files(&document);
                    let folder = document.store.lock().unwrap().directory.path().to_owned();
                    let info = format!("{:?}", document.info().unwrap());
                    let words = text(&document);
                    let free = resources.buffers.available();
                    let Ok(asleep) = document.sleep(b"carets") else {
                        panic!("{name} did not sleep");
                    };
                    assert_eq!(resources.buffers.available(), free + GENERATION_CHARGE);
                    #[cfg(target_os = "linux")]
                    assert_eq!(descriptors(&folder), Vec::<PathBuf>::new(), "{name}");
                    assert_eq!(format!("{:?}", asleep.info()), info, "{name}");
                    let closed = asleep.text(&options, &resources);
                    let reader = closed.open().unwrap();
                    assert_eq!(all(&reader), words, "{name}");
                    drop(reader);
                    #[cfg(target_os = "linux")]
                    assert_eq!(descriptors(&folder), Vec::<PathBuf>::new(), "{name}");
                    let mut names: Vec<_> = fs::read_dir(&folder)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                        .collect();
                    names.sort();
                    assert_eq!(
                        names,
                        ["history", "lines", "text", "tree", "view"],
                        "{name}"
                    );
                    let Ok((woken, view)) = asleep.wake(&options, &resources) else {
                        panic!("{name} did not wake");
                    };
                    assert_eq!(view.as_deref(), Some(b"carets".as_slice()));
                    assert!(!folder.join(VIEW).exists());
                    assert_eq!(files(&woken), before, "{name}");
                    assert_eq!(format!("{:?}", woken.info().unwrap()), info, "{name}");
                    document = woken;
                    insert(&mut document, round, "+");
                }
                if !sleep {
                    (0..3).for_each(|round| insert(&mut document, round, "+"));
                }
                files(&document);
                (
                    walk(&mut document),
                    document.revision(),
                    document.is_dirty(),
                )
            });
            assert!(slept.0.len() > 3, "{name}");
            assert_eq!(slept, awake, "{name}");
        }
    }

    /// Fails one kind of operation while it is armed.
    #[derive(Debug)]
    struct Failing {
        point: IoPoint,
        armed: AtomicBool,
        code: i32,
    }
    impl FaultInjector for Failing {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == self.point && self.armed.load(Ordering::Acquire) {
                return Err(io::Error::from_raw_os_error(self.code));
            }
            Ok(())
        }
    }
    fn failing(root: &Path, point: IoPoint, code: i32) -> (Arc<Failing>, OpenOptions) {
        let faults = Arc::new(Failing {
            point,
            armed: AtomicBool::new(false),
            code,
        });
        let mut options = options(root);
        options.faults = Some(faults.clone());
        (faults, options)
    }

    /// A file that a compaction could not take along has no name any more. Its
    /// document stays open, with all its text, until another compaction has
    /// given it a new one. The same holds when somebody empties the folder.
    #[test]
    fn a_document_with_a_nameless_file_stays_open() {
        let root = tempfile::tempdir().unwrap();
        let (faults, options) = failing(root.path(), IoPoint::KeepName, libc::EIO);
        let cancel = Cancellation::default();
        let mut document = Document::new(options.clone()).unwrap();
        insert(&mut document, 0, "never lose this");
        faults.armed.store(true, Ordering::Release);
        document.compact(&cancel).unwrap();
        faults.armed.store(false, Ordering::Release);
        let Err((mut document, Error::Busy)) = document.sleep(b"") else {
            panic!("slept without its text");
        };
        assert_eq!(text(&document), "never lose this");
        document.compact(&cancel).unwrap();
        files(&document);
        let resources = document.store.lock().unwrap().source.resources.clone();
        let Ok(asleep) = document.sleep(b"") else {
            panic!("still awake");
        };
        let Ok((document, _)) = asleep.wake(&options, &resources) else {
            panic!("did not wake");
        };
        assert_eq!(text(&document), "never lose this");
        let folder = document.store.lock().unwrap().directory.path().to_owned();
        fs::remove_file(folder.join(TREE)).unwrap();
        let Err((document, Error::Busy)) = document.sleep(b"") else {
            panic!("slept without its tree");
        };
        assert_eq!(text(&document), "never lose this");
    }

    /// The document stays open when the editor's state cannot be kept, for
    /// lack of room or because of an error.
    #[test]
    fn a_document_stays_open_when_its_view_cannot_be_written() {
        for point in [IoPoint::Reserve, IoPoint::Write] {
            let root = tempfile::tempdir().unwrap();
            let (faults, options) = failing(root.path(), point, libc::ENOSPC);
            let mut document = Document::new(options).unwrap();
            insert(&mut document, 0, "text");
            faults.armed.store(true, Ordering::Release);
            let Err((document, error)) = document.sleep(b"carets") else {
                panic!("slept without the view");
            };
            assert!(matches!(error, Error::Io(_) | Error::ResourceLimit(_)));
            faults.armed.store(false, Ordering::Release);
            let folder = document.store.lock().unwrap().directory.path().to_owned();
            assert!(!folder.join(VIEW).exists());
            assert_eq!(text(&document), "text");
            assert!(document.sleep(b"carets").is_ok());
        }
    }

    /// C10: a document that cannot be opened for now stays asleep and wakes
    /// later. One whose working files are gone or cut short says so, and stays
    /// for its owner to close. Only the view missing costs only the view.
    #[test]
    fn a_failed_wake_leaves_the_document_asleep() {
        let root = tempfile::tempdir().unwrap();
        let (faults, options) = failing(root.path(), IoPoint::Read, libc::EMFILE);
        let mut document = Document::new(options.clone()).unwrap();
        insert(&mut document, 0, &"a line of text\n".repeat(20));
        let resources = document.store.lock().unwrap().source.resources.clone();
        let folder = document.store.lock().unwrap().directory.path().to_owned();
        let Ok(asleep) = document.sleep(b"carets") else {
            panic!("did not sleep");
        };
        faults.armed.store(true, Ordering::Release);
        let free = resources.buffers.available();
        let Err((asleep, Error::Io(error))) = asleep.wake(&options, &resources) else {
            panic!("woke without descriptors");
        };
        assert_eq!(error.raw_os_error(), Some(libc::EMFILE));
        assert_eq!(resources.buffers.available(), free);
        faults.armed.store(false, Ordering::Release);

        let mut asleep = asleep;
        for name in [TEXT, LINES, TREE, HISTORY] {
            let path = folder.join(name);
            let whole = fs::read(&path).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(whole.len() as u64 - 1).unwrap();
            let Err((still, Error::WorkingCopyLost)) = asleep.wake(&options, &resources) else {
                panic!("woke with {name} cut short");
            };
            fs::remove_file(&path).unwrap();
            let Err((still, Error::WorkingCopyLost)) = still.wake(&options, &resources) else {
                panic!("woke without {name}");
            };
            fs::write(&path, whole).unwrap();
            asleep = still;
        }
        fs::remove_file(folder.join(VIEW)).unwrap();
        let Ok((document, None)) = asleep.wake(&options, &resources) else {
            panic!("did not wake without the view");
        };
        assert_eq!(text(&document), "a line of text\n".repeat(20));
    }

    /// A storage service, asked for one thing at a time.
    struct Owner {
        service: StorageService,
        root: tempfile::TempDir,
    }
    impl Owner {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("work")).unwrap();
            let service = StorageService::new(options(&root.path().join("work"))).unwrap();
            Self { service, root }
        }
        fn complete(&mut self) -> Completion {
            let deadline = crate::test_support::deadline();
            loop {
                if let Some(completion) = self.service.try_recv().unwrap() {
                    return completion;
                }
                assert!(Instant::now() < deadline, "no answer");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        fn ask(&mut self, request: Request) -> Result<Response, Error> {
            self.service.submit(0, request).unwrap();
            self.complete().result
        }
        fn open(&mut self, text: &str) -> DocumentId {
            let path = self.root.path().join("file.txt");
            fs::write(&path, text).unwrap();
            match self.ask(Request::Open(path)) {
                Ok(Response::Ready { document, .. }) => document,
                _ => panic!("did not open"),
            }
        }
        fn sleep(&mut self, document: DocumentId) -> Result<(), Error> {
            let view = b"carets".to_vec();
            self.ask(Request::Sleep { document, view })
                .map(|answer| assert!(matches!(answer, Response::Asleep)))
        }
        fn folders(&self) -> usize {
            fs::read_dir(self.root.path().join("work")).unwrap().count()
        }
        fn info(&mut self, document: DocumentId) -> DocumentInfo {
            match self.ask(Request::Info(document)) {
                Ok(Response::Info(info)) => info,
                _ => panic!("no metadata"),
            }
        }
        fn read(&mut self, document: DocumentId) -> String {
            let Ok(Response::Snapshot(snapshot)) = self.ask(Request::Snapshot(document)) else {
                panic!("no snapshot");
            };
            let window = snapshot
                .read_window(crate::document::ByteOffset(0), 4 << 10)
                .unwrap();
            window.text().to_owned()
        }
    }

    /// C11: a snapshot or a staged transaction keeps the document open, and it
    /// sleeps once that is gone.
    #[test]
    fn whatever_uses_a_document_keeps_it_open() {
        let mut owner = Owner::new();
        let document = owner.open("text");
        for background in [false, true] {
            let request = if background {
                Request::BackgroundSnapshot(document)
            } else {
                Request::Snapshot(document)
            };
            let snapshot = owner.ask(request).unwrap();
            assert!(matches!(owner.sleep(document), Err(Error::Busy)));
            assert_eq!(owner.read(document), "text");
            drop(snapshot);
        }
        let expected = owner.info(document).revision;
        let staged = owner
            .ask(Request::BeginTransaction { document, expected })
            .unwrap();
        assert!(matches!(owner.sleep(document), Err(Error::Busy)));
        drop(staged);
        owner.sleep(document).unwrap();
    }

    /// A sleeping document tells its metadata, follows a rename and is closed
    /// without being opened. Everything that needs its files is refused, and
    /// counted as the fault of the caller that it is.
    #[test]
    fn a_sleeping_document_answers_what_needs_no_file() {
        let mut owner = Owner::new();
        let document = owner.open("some text");
        let free = owner.service.headroom().0;
        let Ok(Response::Changed { revision, .. }) = owner.ask(Request::Replace {
            document,
            expected: Revision(0),
            range: TextRange::new(0, 4).unwrap(),
            text: "new".into(),
        }) else {
            panic!("no edit");
        };
        let awake = format!("{:?}", owner.info(document));
        owner.sleep(document).unwrap();
        // A second time changes nothing, also not the view that is kept.
        assert!(matches!(
            owner.ask(Request::Sleep {
                document,
                view: b"other".to_vec()
            }),
            Ok(Response::Asleep)
        ));
        assert_eq!(
            owner.service.headroom().0,
            free + GENERATION_CHARGE + (4 << 10)
        );
        assert_eq!(format!("{:?}", owner.info(document)), awake);

        assert_eq!(owner.service.asleep_requests(), 0);
        let range = TextRange::new(0, 0).unwrap();
        let expected = revision;
        let refused = [
            Request::Snapshot(document),
            Request::BackgroundSnapshot(document),
            Request::Stats(document),
            Request::BeginTransaction { document, expected },
            Request::Replace {
                document,
                expected,
                range,
                text: "x".into(),
            },
            Request::Undo { document, expected },
            Request::Redo { document, expected },
            Request::Compact(document),
            Request::PrepareRefresh(document),
            Request::PrepareScratchRefresh(document),
            Request::PrepareEdit(document),
        ];
        let count = refused.len();
        for request in refused {
            assert!(matches!(owner.ask(request), Err(Error::Asleep)));
        }
        assert_eq!(owner.service.asleep_requests(), count);

        let from = owner.root.path().join("file.txt");
        let to = owner.root.path().join("renamed.txt");
        fs::rename(&from, &to).unwrap();
        let Ok(Response::Info(info)) = owner.ask(Request::Retarget {
            document,
            from,
            to: to.clone(),
        }) else {
            panic!("no answer to a rename");
        };
        assert_eq!(info.path.as_ref(), Some(&to));
        let Ok(Response::Awake { info, view }) = owner.ask(Request::Wake(document)) else {
            panic!("did not wake");
        };
        assert_eq!((info.revision, info.dirty), (revision, true));
        assert_eq!(view.as_deref(), Some(b"carets".as_slice()));
        assert!(matches!(
            owner.ask(Request::Wake(document)),
            Err(Error::Busy)
        ));
        assert_eq!(owner.service.headroom().0, free);
        let Ok(Response::Snapshot(snapshot)) = owner.ask(Request::Snapshot(document)) else {
            panic!("no snapshot");
        };
        let target = SaveTarget::Current;
        let Ok(Response::Saved(report)) = owner.ask(Request::Save { snapshot, target }) else {
            panic!("no save");
        };
        assert_eq!(report.outcome, SaveOutcome::Saved);
        assert_eq!(fs::read_to_string(to).unwrap(), "new text");
    }

    /// A running save holds the document open, and closing or leaving a
    /// sleeping document removes its folder.
    #[test]
    fn sleeping_documents_go_with_their_folders() {
        let mut owner = Owner::new();
        let ids = ["one", "two", "three"].map(|text| owner.open(text));
        assert_eq!(owner.folders(), 3);
        for id in ids {
            owner.sleep(id).unwrap();
        }
        assert_eq!(owner.folders(), 3);
        owner.service.close(ids[0]);
        owner.service.close(ids[1]);
        let deadline = crate::test_support::deadline();
        while owner.folders() != 1 {
            assert!(Instant::now() < deadline, "the folders are still there");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(owner.ask(Request::Wake(ids[2])).is_ok());
        assert_eq!(owner.read(ids[2]), "three");
        owner.sleep(ids[2]).unwrap();
        let Owner { service, root } = owner;
        service.shutdown().wait().unwrap();
        assert_eq!(fs::read_dir(root.path().join("work")).unwrap().count(), 0);
    }

    /// C13: how long a large document takes to fall asleep and to wake does not
    /// depend on its size, and asleep it reserves nothing.
    #[test]
    #[ignore = "time probe of a 200 MiB file for a release build"]
    fn a_large_document_sleeps_and_wakes_quickly() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let service = StorageService::new(OpenOptions {
            working_directory: Some(root.path().join("work")),
            ..OpenOptions::default()
        });
        let service = service.unwrap();
        let mut owner = Owner { service, root };
        let (free, _) = owner.service.headroom();
        let document = owner.open(&"0123456789abcde\n".repeat(200 << 16));
        let mut slowest = [Duration::ZERO; 2];
        for _ in 0..10 {
            let start = Instant::now();
            owner.sleep(document).unwrap();
            slowest[0] = slowest[0].max(start.elapsed());
            assert_eq!(owner.service.headroom().0, free, "it reserves something");
            let start = Instant::now();
            owner.ask(Request::Wake(document)).unwrap();
            slowest[1] = slowest[1].max(start.elapsed());
            assert_eq!(owner.info(document).len, 200 << 20);
        }
        println!("asleep in {:?}, awake in {:?}", slowest[0], slowest[1]);
        assert!(slowest.iter().all(|time| *time < Duration::from_millis(20)));
    }
}
