//! Save or Save As on a remote tab: keep a local copy and edit that instead.
//!
//! A remote tab is read-only. Saving it writes the downloaded bytes, exactly
//! as retained, to a new file with the same worker as Export Retained Copy
//! ([`Coordinator::start_export`]), which never replaces an existing file, as
//! every Save As in ede.
//!
//! Before anything is written, [`Coordinator::save_remote_copy`] checks and
//! reserves the destination the way Save As does: no other tab or save may
//! hold the path, the window refuses to open it while the copy runs, and in a
//! session the catalog reserves it against other windows. It also reserves
//! the path's memory charge, so nothing can fail once the catalog changes.
//! Polling checks of the tab are held off until the copy settles, so the
//! text written is the text the tab shows.
//!
//! Once the file is published, [`Coordinator::settle_remote_copy`] turns the
//! same tab into that file:
//!
//! 1. its catalog row is converted to a named row, keeping its place in the
//!    session, so a restart restores the local file and the cached download
//!    is reclaimed;
//! 2. the live download, polling, and certificate state are dropped;
//! 3. the tab is renamed and reloaded from the new file through the normal
//!    open queue, so it is editable like any opened file.
//!
//! When the file was written but the tab could not be converted, the remote
//! tab stays as it was and the status names the copy and the reason. It stays,
//! too, when nobody knows whether the file is on its server. Every
//! outcome, refusals included, is reported with [`Event::Exported`].

use super::{session::is_same_computer, *};

/// Shown when Save or Save As is asked for before a remote tab can be copied.
pub(crate) const WAIT_FOR_DOWNLOAD: &str = "Wait for the download to finish, then save";
/// Shown when a restored remote tab has no text to copy (its cache was unreadable).
pub(crate) const NOTHING_TO_SAVE: &str = "No downloaded text to save; Refresh first";
/// Shown when the destination is open in another tab or held by another save.
pub(crate) const DESTINATION_BUSY: &str = "Save As destination is busy in another tab or save";

/// A remote copy in progress: its destination and what it holds for it.
pub(super) struct RemoteCopy {
    /// Absolute destination, also listed among the window's reserved paths.
    pub(super) path: Arc<Path>,
    /// The tab's path charge, taken before writing so conversion cannot fail.
    charge: document::Permit,
    /// The catalog's claim on the path, in a session.
    reservation: Option<super::shared::CopyReservation>,
}

impl Coordinator {
    /// Start saving remote tab `tab` to a new local `path`.
    ///
    /// Refused, with the reason reported, while the download or a check runs
    /// ([`WAIT_FOR_DOWNLOAD`]), when there is no text ([`NOTHING_TO_SAVE`]),
    /// or when the destination is taken ([`DESTINATION_BUSY`], or the
    /// catalog's reason in a session).
    pub(super) fn save_remote_copy(&mut self, tab: TabId, path: PathBuf) -> Result<(), Error> {
        let Some(state) = self.state(tab) else {
            self.event(Event::Exported(super::streams::TAB_IS_GONE.into()));
            return Ok(());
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
        let refusal = if !status.stopped || checking {
            Some(WAIT_FOR_DOWNLOAD.to_owned())
        } else if state
            .live
            .as_ref()
            .is_none_or(|live| live.snapshot.is_none())
        {
            Some(NOTHING_TO_SAVE.to_owned())
        } else if self.export.is_some() {
            Some(Error::Busy.to_string())
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.event(Event::Exported(refusal));
            return Ok(());
        }
        let path = absolute(&self.launch_directory, &path);
        let entry = self.tabs.with_id(tab).ok_or(Error::Closed)?;
        let server = entry.server.clone();
        let taken = self.reserved(server.as_deref(), &path)
            || self.tabs.iter().any(|entry| {
                is_same_computer(entry.server.as_deref(), server.as_deref())
                    && self
                        .state_of(entry)
                        .and_then(|state| state.screen.path.as_deref())
                        .is_some_and(|open| open.as_os_str() == path.as_os_str())
            });
        if taken {
            self.event(Event::Exported(DESTINATION_BUSY.into()));
            return Ok(());
        }
        let charge = self.reserve_path(&path)?;
        let reservation = match self.reserve_shared_copy(tab, &path) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.event(Event::Exported(format!("Save As refused: {error}")));
                return Ok(());
            }
        };
        let copy = RemoteCopy {
            path: Arc::from(path.as_path()),
            charge,
            reservation,
        };
        // On failure `start_export` releases the copy's reservations.
        self.start_export(tab, path, Some(copy), None)
    }

    /// Whether tab `tab` is being saved as a local copy, which holds off its
    /// checks so the copy matches the text shown.
    pub(super) fn copying_remote(&self, tab: TabId) -> bool {
        self.export
            .as_ref()
            .is_some_and(|export| export.copying(tab))
    }

    /// Report a finished remote copy and, when it was published, switch the
    /// tab to the new file, which is on `server` or on this computer. Always
    /// releases the copy's reservations. Returns the status text.
    pub(super) fn settle_remote_copy(
        &mut self,
        tab: TabId,
        copy: RemoteCopy,
        server: Option<&crate::ssh::address::Server>,
        result: std::thread::Result<document::SaveReport>,
    ) -> String {
        let RemoteCopy {
            path,
            charge,
            reservation,
        } = copy;
        let mut text = match result {
            Err(_) => "Save worker stopped; the copy may have been written".into(),
            Ok(report) => match report.outcome {
                SaveOutcome::NotCommitted => format!(
                    "Save did not publish: {}",
                    report.error.unwrap_or(Error::CorruptStorage)
                ),
                SaveOutcome::CommittedDurabilityUncertain if let Some(server) = server => {
                    super::streams::not_known(&path, server, report.error)
                }
                outcome => {
                    let shown = crate::text::safe(&path.to_string_lossy());
                    let server = server.map(|server| &server.name);
                    let mut text = match self.replace_with_file(tab, path.to_path_buf(), charge) {
                        Ok(name) => server.map_or_else(
                            || format!("Saved local copy as {name}"),
                            |server| format!("Saved {name} to {server}"),
                        ),
                        Err(error) => server.map_or_else(
                            || format!("Saved local copy to {shown}; kept the remote tab: {error}"),
                            |server| {
                                format!("Saved {shown} to {server}; kept the remote tab: {error}")
                            },
                        ),
                    };
                    if outcome == SaveOutcome::CommittedDurabilityUncertain {
                        text.push_str(&format!(
                            "; durability uncertain: {}",
                            report.error.unwrap_or(Error::CorruptStorage)
                        ));
                    }
                    text
                }
            },
        };
        if let Some(reservation) = reservation
            && let Err(error) = self.release_shared_copy(reservation)
        {
            text.push_str(&format!("; Save As reservation release pending: {error}"));
        }
        // The local copy may still be loading; when it finishes, its status
        // repeats this report instead of replacing it with "Ready".
        if let Some(state) = self.state_mut(tab)
            && state.info.is_none()
        {
            state.loaded_message = Some(text.clone());
        }
        text
    }

    /// Release the reservations of a copy whose worker never started.
    pub(super) fn abandon_remote_copy(&mut self, copy: RemoteCopy) {
        if let Some(reservation) = copy.reservation
            && let Err(error) = self.release_shared_copy(reservation)
        {
            self.event(Event::Failure(format!(
                "Save As reservation release pending: {error}"
            )));
        }
    }

    /// Turn remote tab `tab` into the file at `path`, in place: a file of the
    /// server that its session is on, or of this computer.
    ///
    /// Returns the tab's new label. Fails, changing nothing, when the tab is
    /// gone or no longer remote, or the catalog refuses the conversion. After
    /// the conversion nothing can fail: the path charge is already held.
    fn replace_with_file(
        &mut self,
        tab: TabId,
        path: PathBuf,
        charge: document::Permit,
    ) -> Result<Arc<str>, Error> {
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
        self.reload_tab_as(tab, path, charge)?;
        // Results and highlights for the downloaded text no longer apply.
        self.search.stream_promoted(tab);
        if self.tab.screen.tab == Some(tab) && self.file_server(tab).is_none() {
            self.tab.screen.message = "Loading local copy".into();
        }
        Ok(self
            .tabs
            .with_id(tab)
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
        owner.attach_startup(false, None).unwrap();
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

    /// The disk refuses twice in a row to confirm the cached download, and then
    /// that the tab shows the local copy. The catalog has both all the same:
    /// the download counts as saved, and the tab becomes the file for good.
    #[test]
    fn a_local_copy_that_stays_uncertain_takes_the_tab() {
        use crate::editor::shared::tests::FailSync;
        let server = Server::http(vec![Route::ok("/files/feed.txt", None, BODY)]);
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            faults: Some(fail.clone()),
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
        fail.arm();
        let tab = owner.tab.screen.tab.unwrap();
        pump(&mut owner, "the download", |owner| {
            stream(owner, tab).is_some_and(|status| status.stopped) && owner.remote_cache_saved(tab)
        });
        assert!(fail.is_over());
        fail.arm();
        let target = root.path().join("copy.txt");
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        pump(&mut owner, "the local tab", |owner| {
            let state = owner.state(tab).unwrap();
            owner.export.is_none() && state.info.is_some() && state.screen.path.is_some()
        });
        assert!(fail.is_over());
        let state = owner.state(tab).unwrap();
        assert!(state.live.is_none() && state.screen.stream.is_none());
        assert_eq!(state.screen.path.as_ref(), Some(&target));
        assert_eq!(std::fs::read(&target).unwrap(), BODY);
        let rows = owner.catalog_rows();
        assert!(
            matches!(&rows[..], [row] if matches!(&row.kind, TabKind::Named { path, .. } if *path == target))
        );
        let (mut told, mut saved) = (Vec::new(), Vec::new());
        for event in inbox.try_iter() {
            match event {
                Event::Notice(message) | Event::Failure(message) => told.push(message),
                Event::Exported(message) => saved.push(message),
                _ => {}
            }
        }
        assert_eq!(
            told,
            [format!("The tab shows the local copy. {}", FailSync::OPEN)]
        );
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert!(saved[0].starts_with("Saved local copy"), "{saved:?}");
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
        let index = owner.tabs.place(tab).unwrap();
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
        assert_eq!(exported(&inbox), [WAIT_FOR_DOWNLOAD]);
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
        // The local copy finishes loading after the copy is reported; its
        // status keeps the report rather than a bare "Ready".
        assert_eq!(owner.tab.screen.message, "Saved local copy as copy.txt");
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
        // The copy's catalog claim was released: the converted tab can take a
        // new one (a leftover claim on the old row would refuse it).
        let again = owner
            .reserve_shared_copy(tab, &directory.path().join("other.txt"))
            .unwrap()
            .expect("a session row");
        owner.release_shared_copy(again).unwrap();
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
        let path = PathBuf::from("/tmp/copy.txt");
        let copy = RemoteCopy {
            charge: owner.reserve_path(&path).unwrap(),
            path: Arc::from(path.as_path()),
            reservation: None,
        };
        let text = owner.settle_remote_copy(tab, copy, None, Ok(report));
        assert!(
            text.starts_with("Saved local copy to /tmp/copy.txt; kept the remote tab"),
            "{text}"
        );
        assert_eq!(owner.tab.screen.path, None);
        assert!(owner.tabs[0].label.starts_with("Untitled"));
    }

    /// A window without a session, with one remote tab of `BODY` downloaded.
    fn plain_window(server: &Server) -> (Coordinator, Receiver<Event>, TabId) {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        owner.events = events;
        owner.apply_remote_settings(RemoteSettings {
            policy: policy(),
            poll: false,
            delay: Duration::from_secs(3600),
        });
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
            stream(owner, tab).is_some_and(|status| status.stopped)
        });
        (owner, inbox, tab)
    }

    /// Like Save As, a copy refuses a destination open in another tab, and
    /// reserves its own until it settles: the window will not open it, it is
    /// listed as reserved, and checks of the tab wait. Without a session.
    #[test]
    fn a_remote_copy_reserves_its_destination_and_holds_checks() {
        let server = Server::http(vec![Route::ok("/files/feed.txt", None, BODY)]);
        let (mut owner, inbox, tab) = plain_window(&server);
        let directory = tempfile::tempdir().unwrap();
        let open = directory.path().join("open.txt");
        std::fs::write(&open, b"mine").unwrap();
        owner.add_named(&open, false).unwrap();
        owner
            .action(Action::SaveRemoteCopy(tab, open.clone()))
            .unwrap();
        assert_eq!(exported(&inbox), [DESTINATION_BUSY]);
        assert!(owner.export.is_none());

        let target = directory.path().join("copy.txt");
        let requests = server.requests().len();
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        assert!(owner.export.is_some());
        assert!(
            matches!(
                owner.add_named(&target, true),
                Err(Error::ResourceLimit("path busy with Save As"))
            ),
            "the destination cannot be opened during the copy"
        );
        owner.publish();
        assert!(
            owner
                .tab
                .screen
                .reserved_paths
                .iter()
                .any(|path| **path == *target)
        );
        // A Refresh asked for during the copy does not start.
        owner.refresh_remote(tab);
        owner.poll_remote().unwrap();
        assert_ne!(
            stream(&owner, tab).unwrap().poll.unwrap().activity,
            Activity::Checking
        );
        // A second copy of the same tab is refused while one runs.
        owner
            .action(Action::SaveRemoteCopy(tab, directory.path().join("b.txt")))
            .unwrap();
        assert_eq!(exported(&inbox), [Error::Busy.to_string()]);

        pump(&mut owner, "the local tab", |owner| {
            owner.export.is_none()
                && owner
                    .state(tab)
                    .is_some_and(|state| !state.screen.loading && state.screen.document.is_some())
        });
        assert_eq!(exported(&inbox), ["Saved local copy as copy.txt"]);
        assert_eq!(server.requests().len(), requests, "no check ran on the tab");
        assert!(
            !owner.reserved(None, &target),
            "the reservation ends with the copy"
        );
        assert_eq!(std::fs::read(&target).unwrap(), BODY);
        let ids = owner
            .tabs
            .iter()
            .filter(|entry| {
                owner
                    .state(entry.id)
                    .and_then(|state| state.screen.path.as_deref())
                    == Some(target.as_path())
            })
            .count();
        assert_eq!(ids, 1, "one tab on the file");
    }

    /// A remote tab with no text (a restored tab whose cache was unreadable)
    /// says so instead of starting a copy that cannot work.
    #[test]
    fn a_remote_tab_without_text_cannot_be_saved() {
        let server = Server::http(vec![Route::ok("/files/feed.txt", None, BODY)]);
        let (mut owner, inbox, tab) = plain_window(&server);
        owner
            .state_mut(tab)
            .unwrap()
            .live
            .as_mut()
            .unwrap()
            .snapshot = None;
        let target = tempfile::tempdir().unwrap().path().join("copy.txt");
        owner.action(Action::SaveRemoteCopy(tab, target)).unwrap();
        assert_eq!(exported(&inbox), [NOTHING_TO_SAVE]);
        assert!(owner.export.is_none());
    }

    /// F14: a copy into a folder being deleted is refused before its
    /// worker starts, and gives back what it reserved: the catalog's claim
    /// (another window can take the path) and the window's own hold.
    #[test]
    fn a_copy_refused_before_writing_releases_its_reservation() {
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
            stream(owner, tab).is_some_and(|status| status.stopped)
        });
        let folder = root.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let target = folder.join("copy.txt");
        owner.hold_test_deletion(&folder);
        let refused = owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap_err();
        assert_eq!(refused.to_string(), "Wait for the delete to finish.");
        assert!(owner.export.is_none());
        assert!(!target.exists());
        assert!(!owner.reserved(None, &target));
        assert!(
            !inbox
                .try_iter()
                .any(|event| matches!(event, Event::Failure(_))),
            "the release succeeded"
        );
        assert!(owner.state(tab).unwrap().live.is_some(), "still remote");

        let (mut peer, _peer_inbox) = window(&options);
        peer.add_new().unwrap();
        let scratch = peer.tab.screen.tab.unwrap();
        let held = peer
            .reserve_shared_copy(scratch, &target)
            .expect("the abandoned copy released the path")
            .expect("the peer's scratch has a row");
        peer.release_shared_copy(held).unwrap();

        owner.deletions.clear();
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        pump(&mut owner, "the local tab", |owner| owner.export.is_none());
        assert_eq!(exported(&inbox), ["Saved local copy as copy.txt"]);
        assert_eq!(std::fs::read(&target).unwrap(), BODY);
    }

    /// In a session, a path another window reserved for its Save As is
    /// refused before anything is written, and the remote tab stays.
    #[test]
    fn a_peer_reservation_refuses_the_copy_before_writing() {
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
            stream(owner, tab).is_some_and(|status| status.stopped)
        });
        let (mut peer, _peer_inbox) = window(&options);
        peer.add_new().unwrap();
        let scratch = peer.tab.screen.tab.unwrap();
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("copy.txt");
        let held = peer
            .reserve_shared_copy(scratch, &target)
            .unwrap()
            .expect("the peer's scratch has a row");

        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        let refused = exported(&inbox);
        assert!(
            refused.len() == 1 && refused[0].starts_with("Save As refused: Another window"),
            "{refused:?}"
        );
        assert!(owner.export.is_none());
        assert!(!target.exists(), "nothing was written");
        assert!(owner.state(tab).unwrap().live.is_some(), "still remote");
        assert!(!owner.reserved(None, &target));

        peer.release_shared_copy(held).unwrap();
        owner
            .action(Action::SaveRemoteCopy(tab, target.clone()))
            .unwrap();
        pump(&mut owner, "the local tab", |owner| owner.export.is_none());
        assert_eq!(exported(&inbox), ["Saved local copy as copy.txt"]);
    }
}
