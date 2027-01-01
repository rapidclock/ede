//! Reading a text whose files are closed.
//!
//! A document that sleeps lies in its folder under fixed names (see
//! [`super::sleep`]), and so does the text that an edit of a whole document has
//! replaced. [`ClosedText`] is what it takes to read such a text: where the
//! files are and the few numbers that are in none of them. It holds nothing
//! open, so a list of thousands of them costs memory only.
//!
//! [`KeptText`] is a replaced text that somebody wants to look at later. It has
//! its folder for itself and removes it when it is dropped.

use super::{
    DocumentId, Error, IoPoint, OpenOptions, Revision, Snapshot,
    folder::Folder,
    history::State,
    platform,
    resources::Resources,
    source::{ClosedSource, HISTORY, LINES, Reader, TEXT, TREE},
    tree::ClosedTree,
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicUsize},
};

/// One revision of a text, in files that are closed.
pub struct ClosedText {
    pub(super) folder: PathBuf,
    pub(super) source: ClosedSource,
    pub(super) tree: ClosedTree,
    pub(super) state: State,
    pub(super) document: DocumentId,
    pub(super) revision: Revision,
    pub(super) options: OpenOptions,
    pub(super) resources: Arc<Resources>,
}

impl ClosedText {
    /// Open the files for one reader, which closes them when it is dropped.
    ///
    /// The document may wake and change meanwhile: what was written is never
    /// written over, so this stays the text that it was. It fails with
    /// [`Error::WorkingCopyLost`] when the document was closed, or has moved
    /// to other files.
    pub fn open(&self) -> Result<Snapshot, Error> {
        platform::check_descriptors()?;
        if let Some(faults) = &self.options.faults {
            faults.check(IoPoint::Read)?;
        }
        let limits = &self.options.limits;
        let (text, lines) = self.source.lengths(limits);
        let open = |name, length| working_file(&self.folder, name, length, Access::Read);
        let mut source = self.source.open(
            open(TEXT, text)?,
            open(LINES, lines)?,
            &self.options,
            self.resources.clone(),
        );
        source.uncached = true;
        let mut tree = self.tree.open(
            open(TREE, self.tree.length(limits.node_page_bytes))?,
            limits.node_page_bytes,
            self.resources.nodes.clone(),
        );
        tree.uncached = true;
        Ok(Snapshot {
            store: None,
            state: Box::new(self.state),
            reader: Box::new(Reader { source, tree }),
            document: self.document,
            revision: self.revision,
            leases: Arc::new(AtomicUsize::new(1)),
            blocking_leases: None,
        })
    }

    /// The document this is the text of.
    pub fn document(&self) -> DocumentId {
        self.document
    }

    /// The revision this is the text of.
    pub fn revision(&self) -> Revision {
        self.revision
    }
}

/// The text that a document had before an edit replaced it.
///
/// Its files are closed, and [`Self::open`] opens them for one reader. Only
/// while something else still reads the old text do they stay open, until
/// [`Self::close`] finds that nobody does.
pub struct KeptText(Mutex<Held>);

enum Held {
    Open(Box<Snapshot>),
    Closed {
        text: Box<ClosedText>,
        _folder: Arc<Folder>,
    },
    /// Only while the text goes from open to closed.
    Between,
}

impl KeptText {
    /// Take over `before`, which was the document's text until just now.
    pub(super) fn new(mut before: Snapshot) -> Self {
        before.detach();
        let kept = Self(Mutex::new(Held::Open(Box::new(before))));
        kept.close();
        kept
    }

    /// Close the files if nothing reads them. Returns whether they are closed.
    pub fn close(&self) -> bool {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *held, Held::Between) {
            Held::Open(snapshot) => {
                *held = match closed(*snapshot) {
                    Ok((text, _folder)) => Held::Closed { text, _folder },
                    Err(snapshot) => Held::Open(snapshot),
                };
            }
            other => *held = other,
        }
        matches!(*held, Held::Closed { .. })
    }

    /// The text for one reader.
    pub fn open(&self) -> Result<Snapshot, Error> {
        match &*self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Held::Open(snapshot) => snapshot.duplicate_live(),
            Held::Closed { text, .. } => text.open(),
            Held::Between => Err(Error::CorruptStorage),
        }
    }
}

/// Close the files of `snapshot`, which has its text for itself. It comes back
/// when it has not, or when one of its files has lost its name and could not be
/// opened again.
fn closed(mut snapshot: Snapshot) -> Result<(Box<ClosedText>, Arc<Folder>), Box<Snapshot>> {
    let Some(store) = snapshot.store.take() else {
        return Err(Box::new(snapshot));
    };
    let alone = Arc::strong_count(&store) == 1;
    let named = alone
        && store.lock().is_ok_and(|store| {
            let folder = store.directory.path();
            store.source.is_named_in(folder)
                && platform::is_named(&folder.join(TREE), store.tree.file())
        });
    if !named {
        snapshot.store = Some(store);
        return Err(Box::new(snapshot));
    }
    let store = match Arc::try_unwrap(store) {
        Ok(store) => store.into_inner().unwrap_or_else(|e| e.into_inner()),
        Err(store) => {
            snapshot.store = Some(store);
            return Err(Box::new(snapshot));
        }
    };
    let data = store.into_data();
    // A cache that is locked by a panic gives up its pages later.
    let _ = data.source.discard_cached();
    let _ = data.tree.discard_cached();
    let folder = data.directory;
    // The undo steps went on with the document.
    let _ = fs::remove_file(folder.path().join(HISTORY));
    let text = ClosedText {
        folder: folder.path().to_owned(),
        source: data.source.closed(),
        tree: data.tree.closed(),
        state: *snapshot.state,
        document: snapshot.document,
        revision: snapshot.revision,
        options: OpenOptions {
            limits: data.source.limits.clone(),
            faults: data.source.faults.clone(),
            ..OpenOptions::default()
        },
        resources: data.source.resources.clone(),
    };
    Ok((Box::new(text), folder))
}

/// What a working file is opened for.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Access {
    Read,
    Write,
}

/// Open the working file `name` in `folder`, which had `length` bytes or more.
pub(super) fn working_file(
    folder: &Path,
    name: &str,
    length: u64,
    access: Access,
) -> Result<File, Error> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .write(access == Access::Write)
        .open(folder.join(name))
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::WorkingCopyLost);
        }
        file => file?,
    };
    if file.metadata()?.len() < length {
        return Err(Error::WorkingCopyLost);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::super::sleep::tests::descriptors;
    use super::super::sleep::tests::{all, insert, options, text};
    use super::*;
    use crate::document::{Cancellation, Document, TextRange};

    /// Replace the first byte of the document with `by`, keeping the text from
    /// before that.
    fn replace(document: &mut Document, by: &str) -> KeptText {
        let cancel = Cancellation::default();
        let task = document.prepare_edit().unwrap();
        let mut edit = document.transaction(document.revision()).unwrap();
        let range = TextRange::new(0, 1).unwrap();
        edit.replace(range, by.as_bytes(), &cancel).unwrap();
        let mut prepared = task.run(edit, &cancel).unwrap();
        prepared.keep_before();
        let report = document.finish_edit(prepared, &cancel).unwrap();
        assert!(report.changed);
        report.before.unwrap()
    }

    fn folders(root: &Path) -> usize {
        fs::read_dir(root).unwrap().count()
    }

    /// The text from before an edit lies in a folder of its own with every
    /// file closed. It can be read again and again, whatever became of the
    /// document, which sleeps beside it. Its folder goes with it.
    #[test]
    fn a_replaced_text_is_kept_closed() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut document = Document::new(options.clone()).unwrap();
        let long = "one line of the text\n".repeat(200);
        insert(&mut document, 0, &long);
        let first = replace(&mut document, "AB");
        let second = replace(&mut document, "");
        assert_eq!(text(&document), format!("B{}", &long[1..]));
        assert_eq!(folders(root.path()), 3);
        assert!(first.close() && second.close());
        #[cfg(target_os = "linux")]
        assert_eq!(descriptors(root.path()).len(), 4, "only the document's");
        for _ in 0..2 {
            assert_eq!(all(&first.open().unwrap()), long);
            assert_eq!(all(&second.open().unwrap()), format!("AB{}", &long[1..]));
        }
        let Ok(asleep) = document.sleep(b"") else {
            panic!("a kept text holds the document awake");
        };
        #[cfg(target_os = "linux")]
        assert_eq!(descriptors(root.path()), Vec::<PathBuf>::new());
        drop(asleep);
        assert_eq!(all(&first.open().unwrap()), long);
        drop((first, second));
        assert_eq!(folders(root.path()), 0);
    }

    /// While another reader has the old text, it stays open, and it is read
    /// from there. It closes once that reader is done. The document sleeps in
    /// both cases.
    #[test]
    fn a_replaced_text_closes_when_nobody_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let mut document = Document::new(options(root.path())).unwrap();
        insert(&mut document, 0, "before");
        let reader = document.background_snapshot().unwrap();
        let kept = replace(&mut document, "B");
        assert!(!kept.close());
        assert_eq!(all(&kept.open().unwrap()), "before");
        drop(reader);
        let Ok(_asleep) = document.sleep(b"") else {
            panic!("a kept text holds the document awake");
        };
        assert!(kept.close());
        assert_eq!(all(&kept.open().unwrap()), "before");
        #[cfg(target_os = "linux")]
        assert_eq!(descriptors(root.path()), Vec::<PathBuf>::new());
    }

    /// When somebody has emptied the folder of the old text, it stays open and
    /// readable.
    #[test]
    fn a_replaced_text_without_names_stays_open() {
        let root = tempfile::tempdir().unwrap();
        let mut document = Document::new(options(root.path())).unwrap();
        insert(&mut document, 0, "before");
        let old = document.store.lock().unwrap().directory.path().to_owned();
        let reader = document.background_snapshot().unwrap();
        let kept = replace(&mut document, "B");
        drop(reader);
        fs::remove_file(old.join(TREE)).unwrap();
        assert!(!kept.close());
        assert_eq!(all(&kept.open().unwrap()), "before");
    }

    /// A text that is asked for after its document has gone to other files is
    /// lost, and says so.
    #[test]
    fn a_closed_text_that_has_moved_is_reported() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        let mut document = Document::new(options.clone()).unwrap();
        insert(&mut document, 0, "words");
        let resources = document.store.lock().unwrap().source.resources.clone();
        let Ok(asleep) = document.sleep(b"") else {
            panic!("the document did not sleep");
        };
        let closed = asleep.text(&options, &resources);
        // Awake and changed: still the text that it was.
        let Ok((mut document, _)) = asleep.wake(&options, &resources) else {
            panic!("the document did not wake");
        };
        insert(&mut document, 5, " and more");
        assert_eq!(all(&closed.open().unwrap()), "words");
        assert_eq!(closed.open().unwrap().revision(), closed.revision());
        document.compact(&Cancellation::default()).unwrap();
        assert!(matches!(closed.open(), Err(Error::WorkingCopyLost)));
    }
}
