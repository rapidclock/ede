//! The side panel's Delete confirmation.
//!
//! Delete opens a [`Dialog`] at once and starts a [`Counter`] thread that
//! records what the entry is (its [`Identity`]) and, for a folder, counts
//! what it holds without following symlinks. A count that takes longer than
//! [`SLOW`] shows `Counting…` and keeps updating; **Delete** appears only
//! once counting has finished. Confirming sends a
//! [`DeleteRequest`](crate::editor::shared::DeleteRequest); when the editor
//! answers that open tabs hold unsaved edits inside the entry, the dialog
//! shows them and asks again with **Delete Anyway**.
//!
//! For an entry of a server the counter also makes the list of all that is in
//! it (see [`noted`](crate::editor::noted)). The request has that list, and
//! what is on it is all that is deleted.
//!
//! Cancel, Escape and a click outside back out at either step. While the
//! editor is checking a confirmed delete, the dialog waits for its answer. That
//! is there at once, unless a server is asked: then the user can still cancel.

use super::tree;
use crate::{
    document::Cancellation,
    editor::{
        noted::{self, Amount, Noted},
        refused_without_connection,
        shared::{Confirmed, Count, Identity, UNSAVED_SHOWN, UnsavedFile, count, identify},
    },
    ssh::{
        address::Server,
        files::{Attributes, Error, Files},
    },
    working_folder::WorkingFolder,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How long counting may take before the dialog shows `Counting…`.
pub(crate) const SLOW: Duration = Duration::from_millis(200);

/// What the counter has learned so far.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Survey {
    /// The entry as `lstat` saw it, or why it could not be read. A server has
    /// no numbers for it: they are 0.
    pub(crate) identity: Option<Result<Identity, String>>,
    /// What a folder holds, so far.
    pub(crate) count: Count,
    /// Counting finished.
    pub(crate) done: bool,
    /// The entry of a server, once counting has finished.
    pub(crate) there: Option<Counted>,
}

/// An entry of a server with all that was counted in it.
#[derive(Clone, Debug)]
pub(crate) struct Counted {
    pub(crate) noted: Arc<Noted>,
    /// It really is outside the opened folder.
    pub(crate) is_outside: bool,
}

/// An entry that is counted again has another list.
impl PartialEq for Counted {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.noted, &other.noted)
    }
}

impl Eq for Counted {}

#[derive(Default)]
struct Shared {
    survey: Mutex<Survey>,
    stop: AtomicBool,
}

/// A background survey of one delete target. Dropping it stops counting.
pub(crate) struct Counter {
    shared: Arc<Shared>,
    started: Instant,
    /// The dialog this counter feeds.
    pub(crate) id: u64,
}

impl Counter {
    /// Start surveying the entry at `path` for dialog `id`.
    pub(crate) fn start(id: u64, path: PathBuf) -> Self {
        Self::with(id, move |shared| survey(&path, shared))
    }

    /// The same for the entry of a server at `path`, in the opened folder
    /// `root`. A long list of what is in it goes to the folder `work`.
    pub(crate) fn start_there(
        id: u64,
        path: PathBuf,
        root: PathBuf,
        files: Files,
        work: Option<WorkingFolder>,
    ) -> Self {
        Self::with(id, move |shared| {
            survey_there(&path, &root, &files, work.as_ref(), shared);
        })
    }

    fn with(id: u64, survey: impl FnOnce(&Shared) + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        let spawned = thread::Builder::new()
            .name("ede-delete-count".into())
            .spawn(move || survey(&worker));
        if let Err(error) = spawned
            && let Ok(mut survey) = shared.survey.lock()
        {
            survey.identity = Some(Err(error.to_string()));
            survey.done = true;
        }
        Self {
            shared,
            started: Instant::now(),
            id,
        }
    }

    /// The survey so far.
    pub(crate) fn snapshot(&self) -> Survey {
        self.shared
            .survey
            .lock()
            .map(|survey| survey.clone())
            .unwrap_or_default()
    }

    /// Counting has run longer than [`SLOW`].
    pub(crate) fn slow(&self) -> bool {
        self.started.elapsed() >= SLOW
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Shared {
    fn store(&self, change: impl FnOnce(&mut Survey)) {
        if let Ok(mut survey) = self.survey.lock() {
            change(&mut survey);
        }
    }
}

fn survey(path: &Path, shared: &Shared) {
    let identity = identify(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "It no longer exists.".to_owned(),
        _ => error.to_string(),
    });
    let folder = matches!(identity, Ok(Identity { folder: true, .. }));
    shared.store(|survey| survey.identity = Some(identity));
    if folder {
        let total = count(path, &shared.stop, |so_far| {
            shared.store(|survey| survey.count = *so_far);
        });
        shared.store(|survey| survey.count = total);
    }
    shared.store(|survey| survey.done = true);
}

fn survey_there(
    path: &Path,
    root: &Path,
    files: &Files,
    work: Option<&WorkingFolder>,
    shared: &Shared,
) {
    let is_stopped = || shared.stop.load(Ordering::Relaxed);
    // The profile was opened before any session on a server.
    let work = work.and_then(|work| work.wait(is_stopped).ok());
    let mut update = |found: &Attributes, amount: &Amount| {
        shared.store(|survey| {
            survey.identity = Some(Ok(Identity {
                dev: 0,
                ino: 0,
                link: found.is_link(),
                folder: found.is_folder(),
            }));
            survey.count = Count {
                files: amount.files,
                folders: amount.folders,
                over: false,
                unreadable: amount.unreadable,
            };
        });
    };
    let counted = noted::note(files, path, work, &mut update, &is_stopped).and_then(|noted| {
        let root = files.resolve(root, &is_stopped)?;
        Ok(Counted {
            is_outside: !noted.real().starts_with(root),
            noted: Arc::new(noted),
        })
    });
    shared.store(|survey| {
        match counted {
            Ok(counted) => survey.there = Some(counted),
            Err(error) => {
                survey.identity = Some(Err(match error {
                    Error::NoSuchFile => "It no longer exists.".into(),
                    Error::Gone | Error::Stopped => refused_without_connection(files.server()),
                    error => format!("{}: {error}", files.server()),
                }));
            }
        }
        survey.done = true;
    });
}

/// Which confirmation the dialog shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Stage {
    /// The first confirmation.
    Confirm,
    /// A confirmed delete is being checked by the editor.
    Checking,
    /// Open tabs hold unsaved edits for these files.
    Unsaved(Vec<UnsavedFile>),
}

/// Where an entry reached through a followed link really is, when that is
/// outside the opened folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Outside {
    /// The opened folder's name.
    pub(crate) root: String,
    /// The entry's real path.
    pub(crate) real: PathBuf,
}

/// The Delete confirmation for one entry.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    /// Matches the counter and the editor's answers.
    pub(crate) id: u64,
    /// The server that has the entry. `None` is this computer.
    pub(crate) server: Option<Server>,
    /// Set when the entry is outside the opened folder.
    pub(crate) outside: Option<Outside>,
    /// The entry's absolute path.
    pub(crate) path: PathBuf,
    /// The entry's path relative to the folder session's root.
    pub(crate) relative: PathBuf,
    /// The entry's display name.
    pub(crate) name: String,
    /// What the tree shows it as, until the survey knows better.
    pub(crate) listed_folder: bool,
    pub(crate) stage: Stage,
    pub(crate) survey: Survey,
    /// Counting has taken longer than [`SLOW`].
    pub(crate) slow: bool,
    /// Gives a confirmed delete up. The editor has a clone of it.
    pub(crate) cancel: Cancellation,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Dialog {
    /// Whether the user can still back out.
    pub(crate) fn can_cancel(&self) -> bool {
        self.stage != Stage::Checking || self.server.is_some()
    }

    /// What **Delete** deletes, once the entry has been read and counted.
    pub(crate) fn ready(&self) -> Option<Confirmed> {
        let identity = match &self.survey.identity {
            Some(Ok(identity)) if self.survey.done => *identity,
            _ => return None,
        };
        Some(match &self.server {
            None => Confirmed::Here(identity),
            Some(server) => {
                let counted = self.survey.there.as_ref()?;
                Confirmed::There(server.clone(), counted.noted.clone())
            }
        })
    }

    /// The dialog's title.
    pub(crate) fn title(&self) -> String {
        match (&self.stage, &self.server) {
            (Stage::Unsaved(_), _) => " Unsaved edits ".into(),
            (_, None) => " Delete ".into(),
            (_, Some(server)) => format!(" Delete on {} ", server.name),
        }
    }

    /// The count line for a folder, if there is one to show yet.
    fn count_line(&self) -> Option<String> {
        let count = self.survey.count;
        let items = || {
            format!(
                "{} and {}",
                plural(count.files, "file", "files"),
                // Every file inside, at any depth, and the folders inside
                // it: "subfolders", so the folder itself is not counted.
                plural(count.folders, "subfolder", "subfolders")
            )
        };
        if !self.survey.done {
            return self.slow.then(|| format!("Counting… {}", items()));
        }
        let mut line = if count.over {
            "more than 100,000 items".to_owned()
        } else {
            items()
        };
        if count.unreadable {
            line.push_str(". Some folders could not be read");
        }
        Some(line)
    }

    /// The dialog's text, most important line first.
    pub(crate) fn text(&self) -> String {
        let name = &self.name;
        if let Stage::Unsaved(files) = &self.stage {
            let mut lines = vec![format!(
                "Unsaved edits will be lost in {}:",
                plural(files.len(), "file", "files")
            )];
            lines.extend(
                files
                    .iter()
                    .take(UNSAVED_SHOWN)
                    .map(|file| file.label.clone()),
            );
            if files.len() > UNSAVED_SHOWN {
                lines.push(format!("… and {} more", files.len() - UNSAVED_SHOWN));
            }
            return lines.join("\n");
        }
        let identity = match &self.survey.identity {
            Some(Err(error)) => return format!("Cannot delete {name}. {error}"),
            Some(Ok(identity)) => Some(*identity),
            None => None,
        };
        let link = identity.is_some_and(|identity| identity.link);
        let folder = identity.map_or(self.listed_folder, |identity| identity.folder);
        if let Some(server) = &self.server {
            return self.text_there(&server.name, link, folder);
        }
        let mut lines = vec![if link {
            format!("Delete link {name}?")
        } else if folder {
            format!("Delete folder {name} and everything in it permanently?")
        } else {
            format!("Delete {name} permanently?")
        }];
        if let Some(outside) = &self.outside {
            lines.push(format!(
                "It is outside {}, at {}",
                outside.root,
                outside.real.display()
            ));
        }
        if link {
            lines.push("Its target is not touched.".into());
        } else if folder && let Some(line) = self.count_line() {
            lines.push(line);
        }
        lines.join("\n")
    }

    /// The first question for an entry of `server`, also while that is asked.
    fn text_there(&self, server: &str, link: bool, folder: bool) -> String {
        let name = &self.name;
        let count = self.survey.count;
        let amount = format!(
            "{} and {}",
            plural(count.files, "file", "files"),
            plural(count.folders, "folder", "folders")
        );
        let mut lines = vec![if link {
            format!("Delete the link {name}?")
        } else if !folder {
            format!("Delete the file {name}?")
        } else if self.survey.done {
            format!("Delete the folder {name} with {amount}?")
        } else {
            format!("Delete the folder {name}?")
        }];
        lines.push(match &self.outside {
            None => tree::display_name(self.path.as_os_str()),
            Some(outside) => format!(
                "It is outside {}, at {}",
                outside.root,
                tree::display_name(outside.real.as_os_str())
            ),
        });
        if link {
            lines.push("Its target is not touched.".into());
        } else if folder && !self.survey.done && self.slow {
            lines.push(format!("Counting… {amount}"));
        } else if count.unreadable {
            lines.push("Some folders could not be read.".into());
        }
        lines.push(match self.stage {
            Stage::Checking => format!("Waiting for {server}…"),
            _ => "This cannot be undone.".into(),
        });
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(survey: Survey) -> Dialog {
        Dialog {
            id: 1,
            server: None,
            outside: None,
            path: "/p/src".into(),
            relative: "src".into(),
            name: "src".into(),
            listed_folder: true,
            stage: Stage::Confirm,
            survey,
            slow: false,
            cancel: Cancellation::default(),
        }
    }

    fn folder() -> Option<Result<Identity, String>> {
        Some(Ok(Identity {
            dev: 1,
            ino: 2,
            link: false,
            folder: true,
        }))
    }

    #[test]
    fn text_follows_the_survey() {
        let mut d = dialog(Survey::default());
        assert_eq!(
            d.text(),
            "Delete folder src and everything in it permanently?"
        );
        d.survey.identity = folder();
        d.slow = true;
        d.survey.count = Count {
            files: 3,
            folders: 1,
            ..Count::default()
        };
        assert_eq!(
            d.text(),
            "Delete folder src and everything in it permanently?\nCounting… 3 files and 1 subfolder"
        );
        assert!(d.ready().is_none(), "Delete waits for the count");
        d.survey.done = true;
        assert!(d.text().ends_with("\n3 files and 1 subfolder"));
        assert!(d.ready().is_some());
        d.survey.count.over = true;
        assert!(d.text().ends_with("\nmore than 100,000 items"));
        d.survey.identity = Some(Ok(Identity {
            dev: 1,
            ino: 2,
            link: true,
            folder: false,
        }));
        assert!(d.text().starts_with("Delete link src?"));
        d.listed_folder = false;
        d.survey.identity = Some(Ok(Identity {
            dev: 1,
            ino: 2,
            link: false,
            folder: false,
        }));
        assert_eq!(d.text(), "Delete src permanently?");
        d.survey.identity = Some(Err("It no longer exists.".into()));
        assert_eq!(d.text(), "Cannot delete src. It no longer exists.");
        assert!(d.ready().is_none());
    }

    #[test]
    fn unsaved_lists_five_then_counts_the_rest() {
        let mut d = dialog(Survey::default());
        d.stage = Stage::Unsaved(
            (1..=7)
                .map(|n| UnsavedFile {
                    path: format!("/p/src/{n}.md").into(),
                    label: format!("{n}.md in src"),
                })
                .collect(),
        );
        let text = d.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "Unsaved edits will be lost in 7 files:");
        assert_eq!(lines[1], "1.md in src");
        assert_eq!(lines[5], "5.md in src");
        assert_eq!(lines[6], "… and 2 more");
        assert_eq!(lines.len(), 7);
    }

    #[test]
    fn counter_reads_identity_and_counts_without_following_links() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("t");
        std::fs::create_dir_all(target.join("a/b")).unwrap();
        std::fs::write(target.join("a/x"), "").unwrap();
        std::fs::write(target.join("y"), "").unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir_all(outside.join("deep")).unwrap();
        std::fs::write(outside.join("deep/z"), "").unwrap();
        std::os::unix::fs::symlink(&outside, target.join("link")).unwrap();
        let counter = Counter::start(1, target);
        let deadline = crate::test_support::deadline();
        while !counter.snapshot().done {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let survey = counter.snapshot();
        assert!(matches!(
            survey.identity,
            Some(Ok(Identity { folder: true, .. }))
        ));
        // a, a/b are folders; a/x, y and the link are files.
        assert_eq!(
            survey.count,
            Count {
                files: 3,
                folders: 2,
                ..Count::default()
            }
        );
    }
}
