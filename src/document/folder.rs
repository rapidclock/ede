//! The folder of one generation of working files.

use super::{left::LEFT_FILES, platform};
use std::{
    fs::File,
    io,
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
/// [`crate::recovery::catalog::backup`]). Nothing in a folder that both have is
/// removed, renamed or shortened.
#[derive(Debug)]
pub(crate) struct Folder {
    directory: TempDir,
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
    pub(crate) fn new(directory: TempDir) -> Self {
        Self {
            directory,
            doubt: Doubt::default(),
            is_named: AtomicBool::new(false),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }

    /// Wait until the disk has the files that a backup needs, and their names.
    /// Answers whether it can still lack the name of the folder, which is so
    /// before [`Self::set_named`].
    pub(crate) fn sync(&self) -> io::Result<bool> {
        for name in LEFT_FILES {
            let file = File::open(self.path().join(name))?;
            self.doubt.note(platform::pass_to_disk(&file))?;
        }
        if self.doubt.is_there() {
            return Err(io::Error::other("The disk did not take a working file"));
        }
        let is_new = !self.is_named();
        if is_new {
            platform::pass_to_disk(&File::open(self.path())?)?;
        }
        Ok(is_new)
    }

    /// Some of the files are those of a folder with this doubt. What the disk says
    /// about one of them in either folder counts for both.
    pub(crate) fn share_doubt(&mut self, doubt: &Doubt) {
        self.doubt = doubt.clone();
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
