//! Where this Instance keeps the files it creates for its own use while it
//! runs: `<profile>/instances/<instance id>/work`.
//!
//! These working files are the private copies behind open documents, captured
//! streams and downloads, the bytes of a paste or a copy, and the result list
//! of a search. They hold text of the user, so they belong in a folder that
//! only the user can enter, and that the next start removes when this
//! Instance is killed. They never go to the system's temporary folder, where
//! a cleaner may remove a file that ede has closed and still needs.
//!
//! The profile's registry creates the folder and removes it (see
//! `crate::recovery::catalog::registry`). The editor thread opens the profile
//! and knows the folder first. The terminal's input thread runs before that
//! and stages pastes, so the two share a [`WorkingFolder`].
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    thread,
    time::Duration,
};

/// How often a waiting thread checks whether it should stop.
const POLL: Duration = Duration::from_millis(5);

/// The folder for working files, known once the profile is open.
///
/// Clones share one value. It is set once, by [`Self::set`] or
/// [`Self::fail`], and read by everyone after that.
#[derive(Clone, Debug, Default)]
pub(crate) struct WorkingFolder(Arc<OnceLock<Option<PathBuf>>>);

impl WorkingFolder {
    /// Tell everyone the folder. It must exist. A second call has no effect.
    pub(crate) fn set(&self, folder: PathBuf) {
        let _ = self.0.set(Some(folder));
    }

    /// Tell everyone that there will be no folder, because the profile could
    /// not be opened. What needs a working file fails from now on.
    pub(crate) fn fail(&self) {
        let _ = self.0.set(None);
    }

    /// The folder, waiting for the profile to be opened when it is not known
    /// yet. `stopped` is asked every few milliseconds, so that a thread that
    /// should end does not wait on.
    ///
    /// There is no other folder to fall back to: without this one, the caller
    /// must refuse what it was asked to do.
    pub(crate) fn wait(&self, stopped: impl Fn() -> bool) -> io::Result<&Path> {
        loop {
            if let Some(folder) = self.0.get() {
                return folder
                    .as_deref()
                    .ok_or_else(|| io::Error::other("No folder for working files"));
            }
            if stopped() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        fs,
        sync::atomic::{AtomicBool, Ordering},
    };

    impl WorkingFolder {
        /// A folder that is known from the start.
        pub(crate) fn at(folder: impl Into<PathBuf>) -> Self {
            let known = Self::default();
            known.set(folder.into());
            known
        }

        /// The system's temporary folder, for tests that only need some folder.
        pub(crate) fn temporary() -> Self {
            Self::at(std::env::temp_dir())
        }
    }

    /// A waiter gets the folder that another thread sets later, and the
    /// first value stands.
    #[test]
    fn a_waiter_gets_the_folder_once_it_is_known() {
        let folder = WorkingFolder::default();
        let waiting = {
            let folder = folder.clone();
            thread::spawn(move || folder.wait(|| false).unwrap().to_owned())
        };
        thread::sleep(POLL * 4);
        assert!(!waiting.is_finished());
        folder.set("/profile/work".into());
        folder.set("/elsewhere".into());
        folder.fail();
        assert_eq!(waiting.join().unwrap(), Path::new("/profile/work"));
    }

    /// A profile that cannot be opened, and a thread that should stop, both
    /// end the wait without a folder.
    #[test]
    fn a_waiter_goes_on_without_a_folder() {
        let folder = WorkingFolder::default();
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = {
            let (folder, stop) = (folder.clone(), stop.clone());
            thread::spawn(move || {
                let result = folder.wait(|| stop.load(Ordering::Acquire));
                result.map(Path::to_owned).unwrap_err().kind()
            })
        };
        stop.store(true, Ordering::Release);
        assert_eq!(waiting.join().unwrap(), io::ErrorKind::Interrupted);
        folder.fail();
        assert!(folder.wait(|| false).is_err());
    }

    /// Every Rust file under `folder`.
    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    /// Lines of formatted source that are compiled outside tests, and the
    /// files of modules that are only compiled for tests.
    ///
    /// An item after `#[cfg(test)]` ends at the closing brace in the item's
    /// own column, or on its first line when that ends with `;` or `,`.
    fn shipped(path: &Path, text: &str) -> (Vec<String>, Vec<PathBuf>) {
        let mut lines = Vec::new();
        let mut modules = Vec::new();
        let mut source = text.lines();
        while let Some(line) = source.next() {
            let indent = &line[..line.len() - line.trim_start().len()];
            if line.trim_start() != "#[cfg(test)]" {
                lines.push(line.to_owned());
                continue;
            }
            let item = source
                .by_ref()
                .find(|line| !line.trim_start().starts_with(['#', '/']))
                .unwrap();
            if let Some(name) = item
                .trim_start()
                .strip_suffix(';')
                .and_then(|item| item.rsplit_once("mod "))
                .map(|(_, name)| name)
            {
                let root = matches!(path.file_stem().unwrap().to_str(), Some("lib" | "main"));
                let folder = if root {
                    path.parent().unwrap().to_owned()
                } else {
                    path.with_extension("")
                };
                modules.push(folder.join(name).with_extension("rs"));
            } else if !item.ends_with([';', ',']) {
                let end = format!("{indent}}}");
                source.by_ref().find(|line| line.starts_with(&end)).unwrap();
            }
        }
        (lines, modules)
    }

    /// No code of a running editor creates a file in the system's temporary
    /// folder. The one place that still can is the document store, for users
    /// of the library and for tests, when no folder is given; the editor
    /// always gives one.
    #[test]
    fn no_working_file_goes_to_the_temporary_folder() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src"), &mut files);
        let mut tests = HashSet::new();
        let mut found = Vec::new();
        for path in &files {
            let (lines, modules) = shipped(path, &fs::read_to_string(path).unwrap());
            tests.extend(modules);
            found.extend(lines.into_iter().map(|line| (path, line)));
        }
        let found: Vec<_> = found
            .into_iter()
            .filter(|(path, _)| !tests.contains(*path))
            .filter(|(_, line)| {
                let line = line.replace("tempfile::tempfile_in", "");
                !line.trim_start().starts_with("//")
                    && [
                        "tempfile::tempfile",
                        "tempfile::{",
                        "tempdir()",
                        ".tempfile()",
                        "NamedTempFile::new()",
                        "temp_dir()",
                        "spooled",
                    ]
                    .iter()
                    .any(|pattern| line.contains(pattern))
            })
            .map(|(path, line)| {
                let path = path.strip_prefix(root).unwrap().display();
                format!("{path}: {}", line.trim())
            })
            .collect();
        assert_eq!(
            found,
            [
                r#"src/document/source.rs: None => tempfile::Builder::new().prefix("ede-").tempdir()?,"#
            ]
        );
    }
}
