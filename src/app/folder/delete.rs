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
//! Cancel, Escape and a click outside back out at either step. While the
//! editor is checking a confirmed delete, the dialog waits for its answer.

use crate::editor::shared::{Count, Identity, UNSAVED_SHOWN, UnsavedFile, count, identify};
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
    /// The entry as `lstat` saw it, or why it could not be read.
    pub(crate) identity: Option<Result<Identity, String>>,
    /// What a folder holds, so far.
    pub(crate) count: Count,
    /// Counting finished.
    pub(crate) done: bool,
}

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
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        let spawned = thread::Builder::new()
            .name("ede-delete-count".into())
            .spawn(move || survey(&path, &worker));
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

fn survey(path: &Path, shared: &Shared) {
    let store = |change: &dyn Fn(&mut Survey)| {
        if let Ok(mut survey) = shared.survey.lock() {
            change(&mut survey);
        }
    };
    let identity = identify(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "It no longer exists.".to_owned(),
        _ => error.to_string(),
    });
    let folder = matches!(identity, Ok(Identity { folder: true, .. }));
    store(&|survey| survey.identity = Some(identity.clone()));
    if folder {
        let total = count(path, &shared.stop, |so_far| {
            store(&|survey| survey.count = *so_far);
        });
        store(&|survey| survey.count = total);
    }
    store(&|survey| survey.done = true);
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
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Dialog {
    /// The confirmed identity, once the entry has been read and counted.
    pub(crate) fn ready(&self) -> Option<Identity> {
        match &self.survey.identity {
            Some(Ok(identity)) if self.survey.done => Some(*identity),
            _ => None,
        }
    }

    /// The dialog's title.
    pub(crate) fn title(&self) -> &'static str {
        match self.stage {
            Stage::Unsaved(_) => " Unsaved edits ",
            _ => " Delete ",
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(survey: Survey) -> Dialog {
        Dialog {
            id: 1,
            outside: None,
            path: "/p/src".into(),
            relative: "src".into(),
            name: "src".into(),
            listed_folder: true,
            stage: Stage::Confirm,
            survey,
            slow: false,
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
        assert_eq!(d.ready(), None, "Delete waits for the count");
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
        assert_eq!(d.ready(), None);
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
        let deadline = Instant::now() + Duration::from_secs(10);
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
