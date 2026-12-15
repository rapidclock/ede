//! Save or Save As on a remote tab: keep a local copy and edit that instead.
//!
//! A remote tab is read-only. Saving it writes the downloaded bytes, exactly
//! as retained, to a new file with the same worker as Export Retained Copy
//! ([`Coordinator::start_export`]), which never replaces an existing file, as
//! every Save As in ede. Once the file is published,
//! [`Coordinator::settle_remote_copy`] turns the same tab into that file:
//!
//! 1. its catalog row is converted to a named row, keeping its place in the
//!    session, so a restart restores the local file and the cached download
//!    is reclaimed;
//! 2. the live download, polling, and certificate state are dropped;
//! 3. the tab is renamed and reloaded from the new file through the normal
//!    open queue, so it is editable like any opened file.
//!
//! When the file was written but the tab could not be converted, the remote
//! tab stays as it was and the status names the copy and the reason.

use super::*;

/// Shown when Save or Save As is asked for before a remote tab can be copied.
pub(crate) const WAIT_FOR_DOWNLOAD: &str = "Wait for the download to finish, then save";

impl Coordinator {
    /// Start saving remote tab `tab` to a new local `path`.
    ///
    /// Refused with [`WAIT_FOR_DOWNLOAD`] while the download or a check runs:
    /// the copy must be the text the tab shows when the save finishes.
    pub(super) fn save_remote_copy(&mut self, tab: TabId, path: PathBuf) -> Result<(), Error> {
        let Some(state) = self.state_mut(tab) else {
            return Err(Error::Closed);
        };
        let Some(status) = state
            .screen
            .stream
            .as_ref()
            .filter(|status| status.remote.is_some())
        else {
            return Err(Error::ReadOnly);
        };
        let checking = status
            .poll
            .as_ref()
            .is_some_and(|poll| poll.activity == super::polling::Activity::Checking);
        if !status.stopped || checking {
            state.screen.message = WAIT_FOR_DOWNLOAD.into();
            return Ok(());
        }
        self.start_export(tab, path, true)
    }

    /// Report a finished remote copy and, when it was published, switch the
    /// tab to the new file. Returns the status text.
    pub(super) fn settle_remote_copy(
        &mut self,
        tab: TabId,
        path: PathBuf,
        result: std::thread::Result<document::SaveReport>,
    ) -> String {
        let report = match result {
            Ok(report) => report,
            Err(_) => return "Save worker stopped; the copy may have been written".into(),
        };
        let uncertain = match report.outcome {
            SaveOutcome::Saved => None,
            SaveOutcome::CommittedDurabilityUncertain => report.error,
            SaveOutcome::NotCommitted => {
                return format!(
                    "Save did not publish: {}",
                    report.error.unwrap_or(Error::CorruptStorage)
                );
            }
        };
        let shown = crate::text::safe(&path.to_string_lossy());
        let mut text = match self.replace_with_local(tab, path) {
            Ok(name) => format!("Saved local copy as {name}"),
            Err(error) => format!("Saved local copy to {shown}; kept the remote tab: {error}"),
        };
        if let Some(error) = uncertain {
            text.push_str(&format!("; durability uncertain: {error}"));
        }
        text
    }

    /// Turn remote tab `tab` into the local file at `path`, in place.
    ///
    /// Returns the tab's new label. Fails, changing nothing, when the tab is
    /// gone or no longer remote, or the catalog refuses the conversion.
    fn replace_with_local(&mut self, tab: TabId, path: PathBuf) -> Result<Arc<str>, Error> {
        let remote = self.state(tab).is_some_and(|state| {
            state.live.is_some()
                && state
                    .screen
                    .stream
                    .as_ref()
                    .is_some_and(|status| status.remote.is_some())
        });
        if !remote {
            return Err(Error::Closed);
        }
        self.convert_shared_to_named(tab, &path)?;
        if let Some(state) = self.state_mut(tab) {
            // Dropping the live tab stops its reader and checks; a cache write
            // still running is discarded with its staged file.
            state.live = None;
        }
        self.reload_tab_as(tab, path)?;
        // Results and highlights for the downloaded text no longer apply.
        self.search.stream_promoted(tab);
        if self.tab.screen.tab == Some(tab) {
            self.tab.screen.message = "Loading local copy".into();
        }
        Ok(self
            .tabs
            .iter()
            .find(|entry| entry.id == tab)
            .map_or_else(|| Arc::from(""), |entry| entry.label.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editor::polling::{Activity, RemoteSettings},
        recovery::catalog::TabKind,
        remote::{
            Policy, Request, Url,
            test_server::{Route, Server},
        },
        stream::Source,
    };
    use std::{
        sync::mpsc::Receiver,
        time::{Duration, Instant},
    };

    const BODY: &[u8] = b"line one\r\nline two\r\n";

    fn policy() -> Arc<Policy> {
        Arc::new(Policy {
            enabled: true,
            http: true,
            https: true,
            follow_redirects: true,
            max_redirects: 5,
            domains: vec!["127.0.0.1".into()],
            ..Policy::default()
        })
    }

    /// A window on the shared profile at `options`, with its events kept.
    fn window(options: &crate::recovery::Options) -> (Coordinator, Receiver<Event>) {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        owner.events = events;
        owner.shared = Some(super::super::shared::Shared::new(options.clone()).unwrap());
        owner.attach_startup(false).unwrap();
        owner.apply_remote_settings(RemoteSettings {
            policy: policy(),
            poll: false,
            delay: Duration::from_secs(3600),
        });
        (owner, inbox)
    }

    /// Run the owner's background work until `done`.
    fn pump(owner: &mut Coordinator, what: &str, done: impl Fn(&Coordinator) -> bool) {
        let end = crate::test_support::deadline();
        while !done(owner) {
            owner.receive().unwrap();
            owner.poll_streams().unwrap();
            owner.poll_remote().unwrap();
            owner.poll_export().unwrap();
            owner.poll_opens().unwrap();
            owner.publish();
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn stream(owner: &Coordinator, tab: TabId) -> Option<StreamStatus> {
        owner.state(tab)?.screen.stream.clone()
    }

    fn exported(inbox: &Receiver<Event>) -> Vec<String> {
        inbox
            .try_iter()
            .filter_map(|event| match event {
                Event::Exported(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Save As of a remote tab refuses while a check runs and refuses an
    /// existing file; a new file gets the exact download, and the same tab,
    /// in the same place and session row, becomes that editable file.
    #[test]
    fn saving_a_remote_tab_replaces_it_with_the_local_copy() {
        let server = Server::http(vec![Route::ok("/files/feed.txt", None, BODY)]);
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let (mut owner, inbox) = window(&options);
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/files/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Default::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        pump(&mut owner, "the download", |owner| {
            stream(owner, tab).is_some_and(|status| status.stopped) && owner.remote_cache_saved(tab)
        });
        owner.add_new().unwrap();
        owner.switch_tab(tab).unwrap();
        let index = owner.tabs.iter().position(|entry| entry.id == tab).unwrap();
        assert!(index > 0 && index + 1 < owner.tabs.len(), "a middle tab");

        let directory = tempfile::tempdir().unwrap();
        let taken = directory.path().join("taken.txt");
        std::fs::write(&taken, b"keep").unwrap();
        let target = directory.path().join("copy.txt");

        // A running check refuses the save.
        owner.refresh_remote(tab);
        owner.poll_remote().unwrap();
        assert_eq!(
            stream(&owner, tab).unwrap().poll.unwrap().activity,
            Activity::Checking
        );
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        assert_eq!(owner.tab.screen.message, WAIT_FOR_DOWNLOAD);
        assert!(owner.export.is_none());
        pump(&mut owner, "the check", |owner| {
            stream(owner, tab).unwrap().poll.unwrap().activity == Activity::Idle
        });

        // An existing file is never replaced; the tab stays remote.
        owner
            .action(Action::SaveRemoteCopy(tab, taken.clone()))
            .unwrap();
        pump(&mut owner, "the refused save", |owner| {
            owner.export.is_none()
        });
        assert_eq!(std::fs::read(&taken).unwrap(), b"keep");
        let refused = exported(&inbox);
        assert!(
            refused.len() == 1 && refused[0].starts_with("Save did not publish"),
            "{refused:?}"
        );
        assert!(owner.state(tab).unwrap().live.is_some());

        let cached = match &owner.tabs[index].shared.as_ref().unwrap().row().kind {
            TabKind::Stream {
                remote: Some(remote),
                ..
            } => {
                let cache = remote.cache.as_ref().expect("a cached body");
                options.object_path(cache.creator, cache.object)
            }
            kind => panic!("not a remote row: {kind:?}"),
        };
        assert!(cached.exists());
        // Published and staged objects alike.
        let objects = || {
            std::fs::read_dir(options.root.join("objects"))
                .unwrap()
                .count()
        };
        let before = objects();
        // A cache write still running when the tab converts leaves nothing behind.
        owner.save_remote_cache(tab);
        assert!(owner.remote_poll_mut(tab).unwrap().save.is_some());
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        pump(&mut owner, "the local tab", |owner| {
            owner.export.is_none()
                && owner
                    .state(tab)
                    .is_some_and(|state| !state.screen.loading && state.screen.document.is_some())
        });
        assert_eq!(exported(&inbox), ["Saved local copy as copy.txt"]);
        assert_eq!(std::fs::read(&target).unwrap(), BODY);
        assert_eq!(owner.tabs[index].id, tab, "the tab keeps its place");
        assert_eq!(&*owner.tabs[index].label, "copy.txt");
        assert_eq!(owner.tab.screen.tab, Some(tab));
        assert!(owner.tab.live.is_none());
        assert!(owner.tab.screen.stream.is_none());
        assert_eq!(owner.tab.screen.path.as_deref(), Some(target.as_path()));
        assert!(owner.tab.screen.can_replace, "the local copy is editable");
        assert!(!owner.tab.input.read_only.load(Ordering::Acquire));
        assert_eq!(
            super::super::tests::contents(&mut owner),
            "line one\r\nline two\r\n"
        );
        let row = &owner.tabs[index].shared.as_ref().unwrap().row();
        assert!(
            matches!(&row.kind, TabKind::Named { path, .. } if *path == target),
            "{:?}",
            row.kind
        );
        assert!(!owner.remote_cache_saved(tab));
        assert!(!cached.exists(), "the cached download is reclaimed");
        pump(&mut owner, "no cache object left behind", |_| {
            objects() == before - 1
        });
        let requests = server.requests().len();
        owner.refresh_remote(tab);
        std::thread::sleep(Duration::from_millis(20));
        pump(&mut owner, "a quiet moment", |_| true);
        assert_eq!(server.requests().len(), requests, "nothing polls the copy");
        drop(owner);

        // The session brings the local file back, in the same place.
        let (second, _inbox) = window(&options);
        let restored = &second.tabs[index];
        assert_eq!(&*restored.label, "copy.txt");
        assert!(
            second
                .state(restored.id)
                .is_some_and(|state| state.live.is_none()
                    && state.screen.path.as_deref() == Some(target.as_path()))
        );
    }

    /// A copy whose tab is no longer remote is reported with its path, and
    /// the tab is left alone.
    #[test]
    fn a_copy_for_a_tab_that_is_not_remote_keeps_the_tab() {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let tab = owner.tab.screen.tab.unwrap();
        let report = document::SaveReport {
            document: owner.tab.screen.document.unwrap(),
            revision: document::Revision(0),
            outcome: SaveOutcome::Saved,
            error: None,
        };
        let text = owner.settle_remote_copy(tab, PathBuf::from("/tmp/copy.txt"), Ok(report));
        assert!(
            text.starts_with("Saved local copy to /tmp/copy.txt; kept the remote tab"),
            "{text}"
        );
        assert_eq!(owner.tab.screen.path, None);
        assert!(owner.tabs[0].label.starts_with("Untitled"));
    }
}
