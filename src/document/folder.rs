//! The folder of one generation of working files.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

/// A folder with working files, which goes when nobody needs it any more.
///
/// The document that works in it needs it, and so does the list of the unsaved
/// edits that are backed up, as long as an entry of it names this folder (see
/// [`crate::recovery::backup`]). Nothing in a folder that both have is
/// removed, renamed or shortened.
#[derive(Debug)]
pub(crate) struct Folder {
    /// `None` only while it is dropped.
    directory: Option<TempDir>,
    /// It outlives ede, for whoever reads the list.
    stays: AtomicBool,
    doubt: Doubt,
    /// The disk has the names of the files and of the folder.
    is_named: AtomicBool,
}

/// Whether the disk has said once that it did not take something of these files.
/// It does not say so twice, so a second wait for it proves nothing.
#[derive(Clone, Debug, Default)]
pub(crate) struct Doubt(Arc<AtomicBool>);

impl Doubt {
    /// Pass on what came of a wait for the disk, and remember a failure.
    pub(crate) fn note<T, E>(&self, result: Result<T, E>) -> Result<T, E> {
        if result.is_err() {
            self.0.store(true, Ordering::Release);
        }
        result
    }

    pub(crate) fn is_there(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Folder {
    pub(super) fn new(directory: TempDir) -> Self {
        Self {
            directory: Some(directory),
            stays: AtomicBool::new(false),
            doubt: Doubt::default(),
            is_named: AtomicBool::new(false),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.directory.as_ref().expect("a living folder").path()
    }

    /// Leave the folder on the disk when this ede ends.
    pub(crate) fn stay(&self) {
        self.stays.store(true, Ordering::Release);
    }

    /// Whether the disk may lack something of these files.
    pub(crate) fn doubt(&self) -> &Doubt {
        &self.doubt
    }

    /// Whether the disk has the names in this folder, and its own. The first
    /// backup waits for that, and only that one has to.
    pub(crate) fn is_named(&self) -> bool {
        self.is_named.load(Ordering::Acquire)
    }

    pub(crate) fn set_named(&self) {
        self.is_named.store(true, Ordering::Release);
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if self.stays.load(Ordering::Acquire)
            && let Some(directory) = self.directory.take()
        {
            let _ = directory.keep();
        }
    }
}
