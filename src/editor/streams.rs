//! Read-only tab capabilities and serialized transfer to scratch ownership at EOF.

use super::*;
use crate::{
    document::StoredCopy,
    recovery::catalog::{TabKind, registry::TabAuthority},
    ssh::address::Server,
    stream::{self, Phase, Source},
};

/// Phase of a remote tab whose download failed part-way.
pub(crate) const INCOMPLETE_DOWNLOAD: &str = "Incomplete download";

/// Small display state independent of storage ownership or the file descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StreamStatus {
    pub following: bool,
    pub unseen: bool,
    pub retained: u64,
    pub generations: u64,
    pub boundary: Option<&'static str>,
    pub phase: &'static str,
    /// What stands in the place of the phase while the server of a followed file
    /// is not connected.
    pub away: Option<Arc<str>>,
    pub detail: Option<String>,
    pub stopped: bool,
    pub retry: bool,
    /// URL and response details of a remote tab; `None` for Stdin and Follow.
    pub remote: Option<Arc<crate::remote::Status>>,
    /// Polling state of a remote tab; `None` for Stdin and Follow.
    pub poll: Option<super::polling::PollStatus>,
}

impl StreamStatus {
    /// What goes on with the source.
    pub(crate) fn state(&self) -> &str {
        self.away.as_deref().unwrap_or(self.phase)
    }

    /// Why the source, or the latest check of a remote tab, failed.
    pub(super) fn failure(&self) -> Option<&str> {
        let last = self.poll.as_ref().and_then(|poll| poll.last.as_ref());
        match last {
            Some((_, super::polling::Outcome::Failed(reason))) => Some(reason),
            Some(_) => None,
            None => self.detail.as_deref(),
        }
    }
}

impl Default for StreamStatus {
    fn default() -> Self {
        Self {
            following: true,
            unseen: false,
            retained: 0,
            generations: 1,
            boundary: None,
            phase: "Opening stream",
            away: None,
            detail: None,
            stopped: false,
            retry: false,
            remote: None,
            poll: None,
        }
    }
}

pub(super) struct LiveTab {
    reader: stream::Reader,
    pub snapshot: Option<Snapshot>,
    pub(super) adoption: Option<document::CaptureAdoption>,
    draw_after: std::time::Instant,
    protected_path: Option<PathBuf>,
    pub syntax_due: std::time::Instant,
    /// Continue mapping appended text without rescanning an inactive stream's last line.
    pub(super) parked_checkpoints: Checkpoints,
    /// Polling and Refresh state of a remote tab; `None` for Stdin and Follow.
    pub(super) poll: Option<Box<super::polling::RemotePoll>>,
}

impl LiveTab {
    /// A source that has published nothing yet.
    pub(super) fn new(
        reader: stream::Reader,
        poll: Option<Box<super::polling::RemotePoll>>,
    ) -> Self {
        let now = std::time::Instant::now();
        Self {
            reader,
            snapshot: None,
            adoption: None,
            draw_after: now,
            protected_path: None,
            syntax_due: now,
            parked_checkpoints: Checkpoints::default(),
            poll,
        }
    }

    /// Map a parked caret against the latest committed stream extent.
    pub(super) fn parked_cursor(&mut self, caret: u64) -> Option<(u64, u64)> {
        Text::new(self.snapshot.as_ref()?, &Cancellation::default())
            .coordinates(caret, &mut self.parked_checkpoints)
            .ok()
    }
}

/// Publication may already have committed when cancellation arrives. Replay a
/// pending Close/Quit only after reporting the actual result.
pub(super) struct Export {
    pub tab: TabId,
    worker: Option<JoinHandle<document::SaveReport>>,
    cancel: Cancellation,
    deferred: Option<(Action, u64)>,
    /// For Save or Save As on a remote tab: the new file the tab becomes once
    /// the copy is published, with its reservations. `None` for Export
    /// Retained Copy.
    replace: Option<super::remote_copy::RemoteCopy>,
    /// The name of the tab whose text this copies to this computer (see
    /// [`Coordinator::save_copy`]).
    copied: Option<Arc<str>>,
    /// Whether the question about the kept edits of the tab waits for this.
    answers: bool,
    /// The file being written.
    written: PathBuf,
    /// The server it is on. `None` for this computer.
    pub(super) server: Option<Arc<Server>>,
}

impl Export {
    /// The file this export is writing.
    pub(super) fn written(&self) -> &Path {
        &self.written
    }

    /// The file a remote copy is writing, reserved until the copy settles.
    pub(super) fn destination(&self) -> Option<&Arc<Path>> {
        self.replace.as_ref().map(|copy| &copy.path)
    }

    /// Whether this is a remote copy of tab `tab`.
    pub(super) fn copying(&self, tab: TabId) -> bool {
        self.tab == tab && self.replace.is_some()
    }

    pub(super) fn defer(&mut self, action: Action, sequence: u64) {
        self.cancel.cancel();
        self.deferred = Some((action, sequence));
    }

    pub(super) fn cancel_deferred(&mut self) {
        self.deferred = None;
    }
}

/// What is said of an export to `server` that had no answer to its last step, or after
/// which another file is there. Then the tab is all that is sure to have the text.
pub(super) fn not_known(path: &Path, server: &Server, error: Option<Error>) -> String {
    format!(
        "It is not known whether {} is on {}: {}",
        super::session::path_label(path),
        server.name,
        error.unwrap_or(Error::CorruptStorage)
    )
}

/// What came of [`Coordinator::save_copy`].
fn copy_report(name: &str, path: &str, result: thread::Result<document::SaveReport>) -> String {
    let done = format!("Saved a copy of {name} to {path} on this computer");
    let Ok(report) = result else {
        return format!("Save worker stopped; {path} may have been written");
    };
    let error = report.error.unwrap_or(Error::CorruptStorage);
    match report.outcome {
        SaveOutcome::Saved => done,
        SaveOutcome::NotCommitted => {
            let reason = match error {
                Error::SaveConflict => format!("{path} already exists"),
                error => error.to_string(),
            };
            format!("Could not save a copy of {name}: {reason}")
        }
        SaveOutcome::CommittedDurabilityUncertain => {
            format!("{done}; durability uncertain: {error}")
        }
    }
}

/// Another window can close a tab while the user picks a name here.
pub(super) const TAB_IS_GONE: &str = "The Tab has been closed, so nothing was saved";

impl Drop for Export {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Coordinator {
    pub(super) fn export_retained(&mut self, tab: TabId, path: PathBuf) -> Result<(), Error> {
        let Some(state) = self.state(tab) else {
            self.event(Event::Exported(TAB_IS_GONE.into()));
            return Ok(());
        };
        let stopped = state.screen.stream.as_ref().map(|status| status.stopped);
        if stopped != Some(true) {
            return Err(Error::ReadOnly);
        }
        self.start_export(tab, path, None, None)
    }

    /// Write the text of `tab` as it stands to a new file on this computer. The
    /// tab stays what it is: this is for tabs of a session on a server.
    pub(super) fn save_copy(&mut self, tab: TabId, path: PathBuf) -> Result<(), Error> {
        // Its text can be on this computer although its server is away.
        if self.is_stored_only(tab) {
            return self.copy_stored(tab, path, false);
        }
        self.need_newest(tab)?;
        let path = absolute(&self.launch_directory, &path);
        let Some(state) = self.state(tab) else {
            self.event(Event::Exported(TAB_IS_GONE.into()));
            return Ok(());
        };
        let is_here = state.live.as_ref().map(|live| live.snapshot.is_some());
        let refusal = if !is_here.unwrap_or_else(|| !self.settling(tab)) {
            if self.gets_edits_back(tab) {
                return Err(self.opened_again(tab));
            }
            Some(super::remote_copy::WAIT_FOR_DOWNLOAD)
        } else if self.reserved(None, &path) {
            Some(super::remote_copy::DESTINATION_BUSY)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.event(Event::Exported(refusal.into()));
            return Ok(());
        }
        let name = self.tabs.with_id(tab).ok_or(Error::Closed)?.label.clone();
        self.start_export(tab, path, None, Some(name))
    }

    /// Whether the text of tab `id` is in the profile and can only come from
    /// there: its server is not connected.
    fn is_stored_only(&self, id: TabId) -> bool {
        let state = self.state(id);
        let is_loaded =
            state.is_none_or(|state| state.screen.document.is_some() || state.live.is_some());
        if is_loaded || self.is_unconnected(id).is_none() {
            return false;
        }
        let row = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref());
        row.is_some_and(|tab| match &tab.row().kind {
            TabKind::Named { kept, .. } => kept.is_some(),
            TabKind::Scratch { .. } => true,
            TabKind::Stream { .. } => false,
        })
    }

    /// Write the kept edits of tab `id` to a new file on this computer. The
    /// question about them waits for that.
    pub(super) fn save_kept_copy(&mut self, id: TabId, path: PathBuf) -> Result<(), Error> {
        if self.tabs.with_id(id).is_none() {
            self.event(Event::KeptCopied(id, TAB_IS_GONE.into()));
        } else if let Err(error) = self.copy_stored(id, path, true) {
            self.event(Event::KeptCopied(id, error.to_string()));
        }
        Ok(())
    }

    /// Write the text that the profile has for tab `id` to a new file at `path`
    /// on this computer.
    fn copy_stored(&mut self, id: TabId, path: PathBuf, answers: bool) -> Result<(), Error> {
        if self.export.is_some() {
            return Err(Error::Busy);
        }
        let path = absolute(&self.launch_directory, &path);
        if self.reserved(None, &path) {
            return Err(Error::Server(super::remote_copy::DESTINATION_BUSY.into()));
        }
        if self.deleting(None, &path) {
            return Err(Error::being_deleted());
        }
        let text = self.stored_copy(id)?;
        let name = self.tabs.with_id(id).ok_or(Error::Closed)?.label.clone();
        let cancel = Cancellation::default();
        let mut running = self.view_cancel.export.lock();
        let running = running.as_mut().map_err(|_| Error::CorruptStorage)?;
        **running = Some(cancel.clone());
        let (token, captures) = (cancel.clone(), self.service.captures());
        let written = path.clone();
        let worker = thread::Builder::new()
            .name("ede-export".into())
            .spawn(move || captures.copy_stored(text, path, &token))?;
        self.export = Some(Export {
            tab: id,
            worker: Some(worker),
            cancel,
            deferred: None,
            replace: None,
            copied: Some(name),
            answers,
            written,
            server: None,
        });
        Ok(())
    }

    fn stored_copy(&self, id: TabId) -> Result<StoredCopy, Error> {
        let row = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref());
        let row = row.ok_or(Error::Closed)?.row();
        let at = TabAuthority::from(row);
        let profile = self.shared.as_ref().ok_or(Error::Closed)?.profile();
        if let TabKind::Scratch { content, .. } = row.kind {
            let (file, _) = profile.call(move |registry| registry.pin_scratch(at, content))?;
            return Ok(StoredCopy::Scratch(file));
        }
        let pinned = profile.call(move |registry| registry.pin_kept(at))?;
        Ok(StoredCopy::Kept(pinned.texts?, pinned.kept.format))
    }

    /// Copy a stopped source's retained bytes to a new `path` on a worker.
    ///
    /// With `replace`, [`Self::poll_export`] turns the tab into that file
    /// once the copy is published (Save As of a remote tab).
    pub(super) fn start_export(
        &mut self,
        tab: TabId,
        path: PathBuf,
        replace: Option<super::remote_copy::RemoteCopy>,
        copied: Option<Arc<str>>,
    ) -> Result<(), Error> {
        if self.export.is_some() {
            return Err(Error::Busy);
        }
        let tab_server = self.tabs.with_id(tab).and_then(|tab| tab.server.clone());
        // Only a copy that the user wants here leaves the server.
        let server = tab_server.filter(|_| copied.is_none());
        // A copy into a folder that is being deleted could be removed right
        // after it reports success.
        if self.deleting(server.as_deref(), &path) {
            if let Some(copy) = replace {
                self.abandon_remote_copy(copy);
            }
            return Err(Error::being_deleted());
        }
        let written = path.clone();
        match self.spawn_export(tab, path, server.as_deref()) {
            Ok((worker, cancel)) => {
                if let Some(server) = &server
                    && let Some(away) = self.servers.away(server)
                {
                    let name = super::session::path_label(&written);
                    self.event(Event::Exported(away.holds_up(&name, &server.name)));
                }
                self.export = Some(Export {
                    tab,
                    worker: Some(worker),
                    cancel,
                    deferred: None,
                    replace,
                    copied,
                    answers: false,
                    written,
                    server,
                });
                Ok(())
            }
            Err(error) => {
                if let Some(copy) = replace {
                    self.abandon_remote_copy(copy);
                }
                Err(error)
            }
        }
    }

    /// Start the worker that publishes the text of tab `tab` at `path`, on
    /// `server` or on this computer: of a source, what has been retained.
    fn spawn_export(
        &mut self,
        tab: TabId,
        path: PathBuf,
        server: Option<&Server>,
    ) -> Result<(JoinHandle<document::SaveReport>, Cancellation), Error> {
        let state = self.state(tab).ok_or(Error::Closed)?;
        let live = state.live.as_ref();
        // Its own file, when the copy goes to the same computer.
        let tab_server = self.tabs.with_id(tab).and_then(|tab| tab.server.as_deref());
        let is_there = tab_server == server;
        let source = state.screen.path.clone().filter(|_| is_there);
        let protected_path = live.and_then(|live| live.protected_path.clone());
        let protected_path = protected_path.filter(|_| is_there);
        let snapshot = match (live, state.screen.document) {
            (Some(live), _) => live
                .snapshot
                .as_ref()
                .ok_or(Error::Busy)?
                .duplicate_live()?,
            (None, Some(document)) => self.snapshot_of(document)?,
            (None, None) => return Err(Error::Closed),
        };
        let hold = server.map(|server| self.log_in(server)).transpose()?;
        if let Some(hold) = &hold {
            hold.restart(Cause::Save);
        }
        let path = absolute(&self.launch_directory, &path);
        let cancel = Cancellation::default();
        *self
            .view_cancel
            .export
            .lock()
            .map_err(|_| Error::CorruptStorage)? = Some(cancel.clone());
        let token = cancel.clone();
        let worker = thread::Builder::new()
            .name("ede-export".into())
            .spawn(move || {
                let sources = [source.as_deref(), protected_path.as_deref()];
                let Some(hold) = hold else {
                    let nothing = document::Earlier::Nothing;
                    return snapshot.export_retained(path, sources, Ok(None), nothing, &token);
                };
                let connect = || super::servers::wait_for_login(&hold, &token);
                snapshot.export_to_server(&path, sources, connect, &token)
            })?;
        Ok((worker, cancel))
    }

    pub(super) fn poll_export(&mut self) -> Result<bool, Error> {
        let Some(mut export) = self.export.take_if(|export| {
            export
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
        }) else {
            return Ok(false);
        };
        let deferred = export.deferred.take();
        if let Ok(mut cancellation) = self.view_cancel.export.lock() {
            cancellation.take();
        }
        let result = export.worker.take().expect("finished export").join();
        let answers = export.answers;
        let text = if let Some(copy) = export.replace.take() {
            self.settle_remote_copy(export.tab, copy, export.server.as_deref(), result)
        } else if let Some(name) = export.copied.take() {
            let path = crate::text::safe(&export.written.to_string_lossy()).to_string();
            copy_report(&name, &path, result)
        } else {
            match result {
                Ok(report) => match report.outcome {
                    SaveOutcome::Saved => "Exported retained copy".into(),
                    SaveOutcome::NotCommitted => format!(
                        "Export did not publish: {}",
                        report.error.unwrap_or(Error::CorruptStorage)
                    ),
                    SaveOutcome::CommittedDurabilityUncertain
                        if let Some(server) = &export.server =>
                    {
                        not_known(&export.written, server, report.error)
                    }
                    SaveOutcome::CommittedDurabilityUncertain => format!(
                        "Export published; durability uncertain: {}",
                        report.error.unwrap_or(Error::CorruptStorage)
                    ),
                },
                Err(_) => "Export worker stopped; publication may have occurred".into(),
            }
        };
        self.event(if answers {
            Event::KeptCopied(export.tab, text)
        } else {
            Event::Exported(text)
        });
        if let Some((action, sequence)) = deferred {
            let current = std::mem::replace(&mut self.active_sequence, sequence);
            let result = self.action(action);
            self.active_sequence = current;
            result?;
        }
        Ok(true)
    }
    /// Source admission uses the same tab budget, with a separate limit on actual readers.
    pub(super) fn add_stream(&mut self, source: Source, focus: bool) -> Result<(), Error> {
        let (scope, server) = (self.session_scope(), self.session_server());
        let id = self.add_stream_in(source, scope, server)?;
        if focus {
            self.switch_tab(id)?;
        }
        Ok(())
    }

    /// Add a tab for `source` to the session `scope`, which is on `server`.
    pub(super) fn add_stream_in(
        &mut self,
        source: Source,
        scope: Option<crate::recovery::Id>,
        server: Option<Arc<Server>>,
    ) -> Result<TabId, Error> {
        let path = match &source {
            Source::Stdin(_) | Source::Remote(_) => None,
            Source::Follow(path) => Some(absolute(&self.launch_directory, path)),
            Source::FollowOnServer(_, path) => Some(path.clone()),
            Source::Check(_) | Source::Cached(_) => return Err(Error::InvalidRange),
        };
        let remote = match &source {
            Source::Remote(request) => Some((request.url.clone(), request.env_proxy)),
            _ => None,
        };
        let source = match (source, &path) {
            (Source::Follow(_), Some(path)) => Source::Follow(path.clone()),
            (source, _) => source,
        };
        let id = self.admit_awake_tab(path.clone(), scope, server)?;
        let kind = if let Some((url, _)) = &remote {
            super::shared::NewMembership::Remote(url.label(), url.to_string())
        } else if let Some(path) = path.as_ref() {
            super::shared::NewMembership::Stream(
                crate::recovery::catalog::StreamSource::Follow,
                super::session::path_label(path).to_string(),
            )
        } else {
            super::shared::NewMembership::Stream(
                crate::recovery::catalog::StreamSource::Stdin,
                "Stdin".into(),
            )
        };
        if let Err(error) = self.publish_shared_tab(id, kind) {
            self.remove_tab(id)?;
            return Err(error);
        }
        self.view_cancel.streamed.store(true, Ordering::Release);
        let reader = match stream::Reader::spawn(
            source,
            self.service.captures(),
            &self.reader_slots,
            &self.capture_threads,
        ) {
            Ok(reader) => reader,
            Err(error) => {
                self.retire_shared_tab(id)?;
                self.remove_tab(id)?;
                return Err(error);
            }
        };
        if let Some((url, _)) = &remote {
            self.label_tab(id, Arc::from(url.label()));
        } else if path.is_none() {
            self.label_tab(id, Arc::from("Stdin"));
        }
        let state = self.state_mut(id).expect("new source tab");
        state.capability = crate::search::Capability::ReadOnly;
        state.input.read_only.store(true, Ordering::Release);
        state.screen.can_replace = false;
        let poll = remote.as_ref().map(|(_, env_proxy)| {
            Box::new(super::polling::RemotePoll::new(
                self.remote.poll,
                *env_proxy,
            ))
        });
        let state = self.state_mut(id).expect("new source tab");
        state.screen.stream = Some(match remote {
            Some((requested, _)) => StreamStatus {
                following: false,
                phase: "Connecting",
                remote: Some(Arc::new(crate::remote::Status {
                    requested,
                    fetched: None,
                })),
                ..StreamStatus::default()
            },
            None => StreamStatus::default(),
        });
        state.screen.message = "Opening read-only stream".into();
        state.describe_stream();
        state.live = Some(LiveTab::new(reader, poll));
        self.publish_poll(id);
        Ok(id)
    }

    /// Consume at most the newest prepared revision of each source once per frame interval.
    pub(super) fn poll_streams(&mut self) -> Result<bool, Error> {
        if self.quit_ready {
            return Ok(false);
        }
        let mut changed = false;
        let now = std::time::Instant::now();
        for id in self.tabs_in_use() {
            if self.search.holds_stream(id) {
                continue;
            }
            let Some(live) = self.state_mut(id).and_then(|state| state.live.as_mut()) else {
                continue;
            };
            if now < live.draw_after {
                continue;
            }
            let update = live.reader.latest();
            if update.snapshot.is_none()
                && update.phase.is_none()
                && update.boundary.is_none()
                && update.protected_path.is_none()
                && update.remote.is_none()
            {
                continue;
            }
            live.draw_after = now + Duration::from_millis(32);
            if update.protected_path.is_some() {
                live.protected_path = update.protected_path;
            }
            changed = true;
            // A restored tab whose cached copy cannot be read keeps its row
            // and cache: the failure may be transient, and Refresh still works.
            if let Some(Phase::OpenFailed(reason)) = &update.phase
                && let Some(poll) = self
                    .state_mut(id)
                    .and_then(|state| state.live.as_mut())
                    .and_then(|live| live.poll.as_mut())
                    .filter(|poll| poll.is_restored())
            {
                // Nothing is shown, so the next check must fetch the body.
                poll.validators = crate::remote::Validators::default();
                poll.first_download_ended(None);
                let state = self.state_mut(id).expect("restored tab");
                state.screen.loading = false;
                if let Some(status) = &mut state.screen.stream {
                    status.phase = "Cached copy unavailable";
                    status.stopped = true;
                    status.detail = Some(reason.clone());
                }
                self.publish_poll(id);
                continue;
            }
            if let Some(phase) = &update.phase
                && let Phase::OpenFailed(reason) = phase
            {
                let startup = self.startup_tab(id);
                let path = self
                    .state(id)
                    .and_then(|state| state.screen.path.as_deref());
                let server = self.tabs.with_id(id).and_then(|tab| tab.server.as_deref());
                let there = server.zip(path).map(|(server, path)| {
                    super::servers::server_error_message(server, path, reason)
                });
                let label = self.state(id).map_or_else(
                    || "Stdin".into(),
                    |state| match (&state.screen.path, &state.screen.stream) {
                        (Some(path), _) => crate::text::safe(&path.to_string_lossy()),
                        (
                            None,
                            Some(StreamStatus {
                                remote: Some(_), ..
                            }),
                        ) => "Remote file".into(),
                        _ => "Stdin".into(),
                    },
                );
                self.retire_shared_tab(id)?;
                self.remove_tab(id)?;
                let text = there.unwrap_or_else(|| format!("{label}: {reason}"));
                self.event(Event::OpenFailed(text));
                if startup {
                    self.restore_startup()?;
                }
                break;
            }
            let active = self.tab.screen.tab == Some(id);
            if let Some(snapshot) = update.snapshot {
                self.publish_extent(id, snapshot)?;
            }
            if let Some(fetched) = update.remote {
                if let Some(poll) = self
                    .state_mut(id)
                    .and_then(|state| state.live.as_mut())
                    .and_then(|live| live.poll.as_mut())
                {
                    poll.validators = fetched.validators.clone();
                }
                let status = self.state_mut(id).unwrap().screen.stream.as_mut().unwrap();
                if let Some(remote) = &mut status.remote {
                    Arc::make_mut(remote).fetched = Some(fetched);
                }
                status.phase = "Downloading";
                let config = self.syntax.config();
                if let Some(state) = self.state_mut(id) {
                    state.resolve_syntax(&config);
                }
            }
            if let Some((generations, reason)) = update.boundary {
                let status = self.state_mut(id).unwrap().screen.stream.as_mut().unwrap();
                status.generations = generations;
                status.boundary = Some(reason);
            }
            let mut adoption = false;
            let mut first_download_ended = false;
            let mut downloaded = false;
            if let Some(phase) = update.phase {
                let state = self.state_mut(id).expect("source is still open");
                first_download_ended = matches!(phase, Phase::Downloaded | Phase::Failed(_));
                downloaded = matches!(phase, Phase::Downloaded);
                let status = state.screen.stream.as_mut().unwrap();
                status.detail = None;
                status.away = None;
                match phase {
                    Phase::Reading(warning) => {
                        status.phase = if status.remote.is_some() {
                            "Downloading"
                        } else {
                            "Receiving"
                        };
                        status.detail = warning;
                    }
                    Phase::Waiting(warning) => {
                        status.phase = "Waiting for more";
                        status.detail = warning;
                    }
                    Phase::Away(text) => {
                        status.phase = "Waiting for more";
                        status.away = Some(text.into());
                    }
                    Phase::Finishing => status.phase = "Finishing stdin",
                    Phase::Downloaded => {
                        status.phase = "Downloaded";
                        status.stopped = true;
                    }
                    Phase::Failed(reason) => {
                        status.phase = if status.remote.is_some() {
                            INCOMPLETE_DOWNLOAD
                        } else {
                            "Incomplete capture"
                        };
                        status.stopped = true;
                        status.detail = Some(reason);
                    }
                    Phase::FinishFailed(reason) => {
                        status.phase = "Finish failed";
                        status.stopped = true;
                        status.retry = true;
                        status.detail = Some(reason);
                    }
                    Phase::Finished(prepared) => {
                        state.live.as_mut().unwrap().adoption = Some(prepared);
                        adoption = true;
                    }
                    Phase::OpenFailed(_) => unreachable!("handled above"),
                    // Only a check reports these; checks run outside this reader.
                    Phase::Unchanged | Phase::CheckFailed(_) => {}
                }
            }
            if first_download_ended
                && let Some(poll) = self
                    .state_mut(id)
                    .and_then(|state| state.live.as_mut())
                    .and_then(|live| live.poll.as_mut())
            {
                // A restored tab's copy is already cached; only a complete
                // download replaces it.
                let save = downloaded && !poll.is_restored();
                if !downloaded {
                    // Validators describe the whole body; a partial one must
                    // not let the next check answer 304 and keep it.
                    poll.validators = crate::remote::Validators::default();
                }
                poll.first_download_ended(update.digest);
                if save {
                    self.save_remote_cache(id);
                }
                self.publish_poll(id);
            }
            if adoption {
                self.finish_stream(id)?;
            }
            if let Some(state) = self.state_mut(id) {
                state.describe_stream();
            }
            if active && self.tab.screen.document.is_some() {
                self.layout(false)?;
            }
        }
        Ok(changed)
    }

    fn publish_extent(&mut self, id: TabId, snapshot: Snapshot) -> Result<(), Error> {
        let active = self.tab.screen.tab == Some(id);
        let state = self
            .state_mut(id)
            .expect("extent belongs to an admitted tab");
        let live = state.live.as_mut().expect("live extent");
        let old = live.snapshot.as_ref().map(|s| (s.revision(), s.len()));
        live.syntax_due = std::time::Instant::now() + Duration::from_millis(120);
        let status = state.screen.stream.as_mut().expect("stream status");
        let len = snapshot.len();
        status.retained = len + u64::from(snapshot.format().bom) * 3;
        if old.is_some_and(|(_, previous_len)| len < previous_len) {
            // Shorter text can leave the other carets past its end: keep
            // only the primary (the body of `TabState::single`, spelled out
            // because `live` and `status` still borrow `state`).
            state.screen.extra = Arc::default();
            state.whole_word = false;
            state.preferred_all.clear();
        }
        let position = &mut state.screen.position;
        let previous_caret = position.caret;
        if status.following {
            position.move_to(len, false);
        } else if let Some((_, previous_len)) = old
            && len > previous_len
        {
            status.unseen = true;
            let cancel = Cancellation::default();
            let mut text = Text::new(&snapshot, &cancel);
            if position.caret == previous_len {
                position.caret = text.ceil(position.caret).unwrap_or(len);
            }
            if position.anchor == previous_len {
                position.anchor = text.ceil(previous_len).unwrap_or(len);
            }
        }
        let revision = snapshot.revision();
        if !active && let Some((previous, bytes)) = old {
            live.parked_checkpoints.edited(previous, revision, bytes);
        }
        state.screen.document = Some(snapshot.document());
        state.screen.loading = false;
        state.info = Some(DocumentInfo {
            revision: snapshot.revision(),
            dirty: false,
            len,
            lines: snapshot.line_count(),
            path: state.screen.path.clone(),
            content_id: 0,
            history: 0,
            history_begin: 0,
            compaction_pending: false,
            file_observation: None,
            changed_meanwhile: false,
        });
        live.snapshot = Some(snapshot);
        if !active
            && (state.parked_cursor.is_none()
                || old.is_none_or(|(_, previous_len)| previous_caret >= previous_len)
                || position.caret != previous_caret)
        {
            state.parked_cursor = live.parked_cursor(position.caret);
        }
        if active && let Some((previous, bytes)) = old {
            self.cache.edited(previous, revision, bytes);
        }
        self.search.stream_advanced(id, revision);
        Ok(())
    }

    /// Install the disk-backed result only while this tab still owns this source.
    pub(super) fn finish_stream(&mut self, id: TabId) -> Result<(), Error> {
        let Some(prepared) = self
            .state(id)
            .and_then(|s| s.live.as_ref())
            .and_then(|live| live.adoption.clone())
        else {
            return Ok(());
        };
        if self.prepare_stream_promotion(id)? {
            return Ok(());
        }
        let active = self.tab.screen.tab == Some(id);
        let prior_active = self
            .retention
            .as_ref()
            .and_then(|retention| retention.active);
        let outcome = (|| {
            let scratch = self.fresh_scratch()?;
            if !active && let Some(retention) = &mut self.retention {
                retention.active = prior_active;
            }
            let Response::Ready { document, revision } =
                self.call_background(Request::Adopt(prepared))?
            else {
                return Err(Error::CorruptStorage);
            };
            let info = self.read_info(document);
            Ok::<_, Error>((document, revision, info, scratch))
        })();
        let state = self
            .state_mut(id)
            .expect("adoption is serialized on the tab owner");
        match outcome {
            Ok((document, revision, info, scratch)) => {
                let prior = state.info.as_ref().map(|info| (info.revision, info.len));
                state.live = None;
                state.screen.stream = None;
                state.capability = crate::search::Capability::Editable;
                state.scratch = scratch;
                state.screen.document = Some(document);
                state.input.read_only.store(false, Ordering::Release);
                state.screen.can_replace = true;
                state.screen.message = "Editable scratch".into();
                if let Ok(info) = info {
                    state.apply_info(info);
                } else if let Some(info) = &mut state.info {
                    info.revision = revision;
                    info.dirty = true;
                    state.screen.modified = info.len != 0;
                }
                if active && let Some((old, len)) = prior {
                    self.cache.edited(old, revision, len);
                }
                self.acknowledge_shared_open(id);
                self.search.stream_promoted(id);
                Ok(())
            }
            Err(error) => {
                let status = state.screen.stream.as_mut().unwrap();
                status.phase = "Finish failed";
                status.stopped = true;
                status.retry = true;
                status.detail = Some(error.to_string());
                Ok(())
            }
        }
    }

    pub(super) fn retry_stream_finish(&mut self, id: TabId) -> Result<(), Error> {
        if let Some(live) = self.state(id).and_then(|s| s.live.as_ref()) {
            if live.adoption.is_some() {
                self.finish_stream(id)?;
                if self.tab.screen.tab == Some(id) {
                    self.layout(false)?;
                }
            } else {
                live.reader.retry();
            }
        }
        Ok(())
    }

    pub(super) fn stop_streams(&mut self) {
        self.export = None;
        self.tab.live = None;
        for tab in self.tabs.iter_mut() {
            if let Some(state) = &mut tab.state {
                state.live = None;
            }
        }
    }

    pub(super) fn background_snapshot(
        &mut self,
        id: TabId,
        document: DocumentId,
    ) -> Result<Snapshot, Error> {
        if let Some(snapshot) = self
            .state(id)
            .and_then(|s| s.live.as_ref())
            .and_then(|live| live.snapshot.as_ref())
        {
            return snapshot.duplicate_live();
        }
        self.need(id)?;
        // Another one is loaded in place of a document that is lost.
        if self.state(id).and_then(|state| state.screen.document) != Some(document) {
            return Err(Error::WorkingCopyLost);
        }
        match self.call_background(Request::BackgroundSnapshot(document))? {
            Response::Snapshot(snapshot) => Ok(snapshot),
            _ => Err(Error::CorruptStorage),
        }
    }
}

impl TabState {
    pub(super) fn pause_follow(&mut self) {
        if let Some(status) = &mut self.screen.stream {
            status.following = false;
            self.describe_stream();
        }
    }

    pub(super) fn describe_stream(&mut self) {
        use super::polling::{Activity, Outcome};
        if let Some(status) = &self.screen.stream
            && status.remote.is_some()
        {
            let bytes = status.retained;
            let poll = status.poll.as_ref();
            let last = poll.and_then(|poll| poll.last.as_ref());
            let mut message = match (poll.map(|poll| poll.activity), last) {
                (Some(Activity::Waiting), _) => "Remote | Waiting for a free live slot".into(),
                (Some(Activity::Checking), _) => {
                    format!("Remote | Checking · {bytes} bytes · read-only")
                }
                (_, Some((time, Outcome::Updated))) => {
                    format!("Remote | Updated {time} · {bytes} bytes · read-only")
                }
                (_, Some((time, Outcome::Unchanged))) => {
                    format!("Remote | Checked {time} · unchanged · {bytes} bytes · read-only")
                }
                (_, Some((time, Outcome::Failed(reason)))) => {
                    format!("Remote | Check failed {time} · {reason}")
                }
                // A failed or partial cached read reports its phase instead.
                _ if status.detail.is_none()
                    && let Some(saved) = poll.and_then(|poll| poll.cached.as_ref()) =>
                {
                    format!("Remote | Cached copy · saved {saved} · read-only")
                }
                _ => match status.phase {
                    "Connecting" => "Remote | Connecting".into(),
                    "Downloading" => format!("Remote | {bytes} bytes · read-only"),
                    phase => format!("Remote | {phase} · {bytes} bytes · read-only"),
                },
            };
            if last.is_none()
                && let Some(detail) = &status.detail
            {
                message.push_str(&format!(" | {detail}"));
            }
            // Lead with the warning so a narrow status bar keeps it.
            if status
                .remote
                .as_ref()
                .and_then(|remote| remote.fetched.as_ref())
                .is_some_and(crate::remote::Fetched::certificate_skipped)
            {
                message.insert_str("Remote | ".len(), "Certificate not verified | ");
            }
            self.screen.report_routine(message);
        } else if let Some(status) = &self.screen.stream {
            let view = if status.following {
                "Following"
            } else if status.unseen {
                "Paused · new text"
            } else {
                "Paused"
            };
            let mut message = if status.state() == "Receiving" {
                format!("{view} | {} bytes · read-only", status.retained)
            } else {
                format!(
                    "{view} | {} · {} bytes · read-only",
                    status.state(),
                    status.retained
                )
            };
            if let Some(detail) = &status.detail {
                message.push_str(&format!(" | {detail}"));
            }
            self.screen.report_routine(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Write, time::Instant};

    /// A remote tab downloads read-only, releases its slot, highlights from its
    /// URL, reports its details, and exports its retained text.
    #[test]
    fn remote_tab_downloads_read_only_and_exports() {
        use crate::remote::{
            Policy, Request, Url,
            test_server::{Route, Server},
        };
        let server = Server::http(vec![
            Route::redirect("/latest", 302, "/files/config.json"),
            Route::ok(
                "/files/config.json",
                Some("application/octet-stream"),
                b"{\"a\": 1}\n",
            ),
            Route::ok("/api/data", Some("application/json"), b"[1, 2]"),
        ]);
        let policy = Arc::new(Policy {
            enabled: true,
            http: true,
            https: true,
            follow_redirects: true,
            max_redirects: 5,
            domains: vec!["127.0.0.1".into()],
            ..Policy::default()
        });
        let request = |target| Request {
            url: Url::parse(&server.url("127.0.0.1", target)).unwrap(),
            policy: policy.clone(),
            env_proxy: false,
            validators: Default::default(),
        };
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let wait = |owner: &mut Coordinator, tab| {
            let end = crate::test_support::deadline();
            while owner
                .state(tab)
                .and_then(|state| state.screen.stream.as_ref())
                .is_none_or(|status| !status.stopped)
            {
                owner.poll_streams().unwrap();
                assert!(Instant::now() < end, "download did not finish");
                thread::sleep(Duration::from_millis(2));
            }
        };
        owner
            .add_stream(Source::Remote(Box::new(request("/latest"))), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        assert_eq!(owner.tab.screen.message, "Remote | Connecting");
        wait(&mut owner, tab);
        let state = owner.state(tab).unwrap();
        let status = state.screen.stream.clone().unwrap();
        assert_eq!(status.phase, "Downloaded");
        assert_eq!(status.retained, 9);
        assert!(state.input.read_only.load(Ordering::Acquire));
        assert_eq!(state.capability, crate::search::Capability::ReadOnly);
        assert_eq!(
            state.screen.message,
            "Remote | Downloaded · 9 bytes · read-only"
        );
        let remote = status.remote.clone().unwrap();
        assert!(remote.details().contains("Redirect 1: 302 →"));
        assert_eq!(
            state
                .screen
                .detection_path(&crate::syntax::Config::default())
                .unwrap(),
            Path::new("config.json"),
            "URL file name wins when it is recognized"
        );
        // The reader's thread frees its slot just after it shows the end.
        let end = crate::test_support::deadline();
        while owner.reader_slots.load(Ordering::Acquire) != 0 {
            assert!(
                Instant::now() < end,
                "a finished download holds no live-source slot"
            );
            thread::sleep(Duration::from_millis(2));
        }

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("copy.json");
        owner.export_retained(tab, target.clone()).unwrap();
        let end = crate::test_support::deadline();
        while !owner.poll_export().unwrap() {
            assert!(Instant::now() < end, "export did not finish");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"a\": 1}\n");

        owner
            .add_stream(Source::Remote(Box::new(request("/api/data"))), true)
            .unwrap();
        let api = owner.tab.screen.tab.unwrap();
        wait(&mut owner, api);
        assert_eq!(
            owner
                .state(api)
                .unwrap()
                .screen
                .detection_path(&crate::syntax::Config::default())
                .unwrap(),
            Path::new("remote.json"),
            "Content-Type names an unrecognized path"
        );
    }

    /// A tab fetched with Skip SSL Verification warns in its status and
    /// describes the skipped check in Tab Details; a verified fetch does not.
    #[test]
    fn skipped_certificates_warn_in_status_and_details() {
        use crate::remote::{
            Policy, Request, Url,
            test_server::{Route, Server},
        };
        let secure = Server::https(vec![Route::ok("/a.txt", None, b"secret\n")]);
        let plain = Server::http(vec![Route::ok("/b.txt", None, b"plain\n")]);
        let policy = Arc::new(Policy {
            enabled: true,
            http: true,
            https: true,
            follow_redirects: true,
            max_redirects: 5,
            domains: vec!["localhost".into(), "127.0.0.1".into()],
            skip_verification: true,
            skip_domains: vec!["localhost".into()],
            ..Policy::default()
        });
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let mut open = |url: String| {
            let request = Request {
                url: Url::parse(&url).unwrap(),
                policy: policy.clone(),
                env_proxy: false,
                validators: Default::default(),
            };
            owner
                .add_stream(Source::Remote(Box::new(request)), true)
                .unwrap();
            let tab = owner.tab.screen.tab.unwrap();
            let end = crate::test_support::deadline();
            while owner
                .state(tab)
                .and_then(|state| state.screen.stream.as_ref())
                .is_none_or(|status| !status.stopped)
            {
                owner.poll_streams().unwrap();
                assert!(Instant::now() < end, "download did not finish");
                thread::sleep(Duration::from_millis(2));
            }
            let state = owner.state(tab).unwrap();
            let details = state
                .screen
                .stream
                .as_ref()
                .unwrap()
                .remote
                .clone()
                .unwrap();
            (state.screen.message.clone(), details.details())
        };
        let (message, details) = open(secure.url("localhost", "/a.txt"));
        assert_eq!(
            message,
            "Remote | Certificate not verified | Downloaded · 7 bytes · read-only"
        );
        assert!(
            details.contains(
                "Certificate: Not verified (Skip SSL Verification); \
                 encrypted, handshake signature checked"
            ),
            "{details}"
        );
        let (message, details) = open(plain.url("127.0.0.1", "/b.txt"));
        assert_eq!(message, "Remote | Downloaded · 6 bytes · read-only");
        assert!(details.contains("Certificate: Not encrypted (HTTP)"));
    }

    /// A refused or failed fetch removes the tab and reports why.
    #[test]
    fn failed_remote_open_removes_the_tab() {
        use crate::remote::{Policy, Request, Url, test_server::Server};
        let server = Server::http(Vec::new());
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let before = owner.tabs.len();
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/missing")).unwrap(),
            policy: Arc::new(Policy {
                enabled: true,
                http: true,
                domains: vec!["127.0.0.1".into()],
                ..Policy::default()
            }),
            env_proxy: false,
            validators: Default::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let end = crate::test_support::deadline();
        while owner.tabs.len() != before {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "failed open kept its tab");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn parked_stream_cursor_tracks_resume_and_appends() {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let companion = owner.tab.screen.tab.unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        let stream = owner.tab.screen.tab.unwrap();
        let mut append = |owner: &mut Coordinator, bytes, len| {
            writer.write_all(bytes).unwrap();
            let end = crate::test_support::deadline();
            while owner
                .state(stream)
                .unwrap()
                .info
                .as_ref()
                .is_none_or(|info| info.len != len)
            {
                owner.poll_streams().unwrap();
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(2));
            }
        };

        append(&mut owner, b"first\nsecond".as_slice(), 12);
        owner
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        owner.switch_tab(companion).unwrap();
        owner.action(Action::ToggleFollow(stream)).unwrap();
        assert_eq!(owner.state(stream).unwrap().parked_cursor, Some((1, 6)));
        append(&mut owner, b"\nlast".as_slice(), 17);
        assert_eq!(owner.state(stream).unwrap().parked_cursor, Some((2, 4)));
        assert_eq!(owner.tab.screen.tab, Some(companion));
        owner.switch_tab(stream).unwrap();
        assert_eq!(owner.tab.screen.cursor_coordinates(), Some((2, 4)));
    }

    /// A10: text appended to a live tab leaves every caret where it was,
    /// and the tab stays read-only for edits at all of them.
    #[test]
    fn a_growing_live_tab_keeps_every_caret() {
        use crate::text::{Position, Selections};
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        let stream = owner.tab.screen.tab.unwrap();
        let mut append = |owner: &mut Coordinator, bytes, len| {
            writer.write_all(bytes).unwrap();
            let end = crate::test_support::deadline();
            while owner
                .state(stream)
                .unwrap()
                .info
                .as_ref()
                .is_none_or(|info| info.len != len)
            {
                owner.poll_streams().unwrap();
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(2));
            }
        };
        append(&mut owner, b"first\nsecond".as_slice(), 12);
        owner.action(Action::ToggleFollow(stream)).unwrap();
        let at = |anchor, caret| Position { anchor, caret };
        let (set, _) = Selections::normalized(&[at(0, 5), at(6, 6), at(8, 8)], 2);
        owner.tab.set_selections(set.clone());
        append(&mut owner, b"\nlast".as_slice(), 17);
        assert_eq!(owner.tab.selections(), set);
        assert!(matches!(
            owner.action(Action::Insert("x".into())),
            Err(Error::ReadOnly)
        ));
        assert_eq!(owner.tab.selections(), set);
    }

    #[test]
    fn eof_cannot_inherit_stream_discard_or_queued_replacement_authority() {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        owner.action(Action::Insert("one".into())).unwrap();
        let companion = owner.tab.screen.tab.unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        writer.write_all(b"one").unwrap();
        let end = crate::test_support::deadline();
        while owner.tab.info.as_ref().is_none_or(|info| info.len != 3) {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }

        let stream = owner.tab.screen.tab.unwrap();
        let scope = owner.view_cancel.replacement_scope();
        let close = After::Close(stream);
        owner.action(Action::Guard(close)).unwrap();
        assert_eq!(owner.stream_guard, Some(close));
        drop(writer);
        while owner.tab.live.is_some() {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        owner.action(Action::Discard(close, None)).unwrap();
        assert!(
            owner.state(stream).is_some(),
            "a stream confirmation discarded the scratch"
        );

        owner
            .action(Action::Search(search::SearchRequest {
                replacement_scope: Some(scope),
                navigation: None,
                query: crate::search::Query {
                    literal: "one".into(),
                    ..Default::default()
                },
                replacement: "two".into(),
                all: true,
                operation: search::Operation::ReplaceAll,
                browse: false,
                expected: None,
                folder: None,
                count: None,
            }))
            .unwrap();
        while owner.search.status.busy {
            owner.poll_search().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(super::super::tests::contents(&mut owner), "one");
        assert!(
            owner
                .search
                .status
                .outcomes
                .iter()
                .any(|outcome| outcome.tab == stream && outcome.message.contains("read-only"))
        );
        owner.switch_tab(companion).unwrap();
        assert_eq!(super::super::tests::contents(&mut owner), "two");
    }

    #[test]
    fn cancel_after_quit_readiness_keeps_the_source_and_unfreezes_publication() {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        writer.write_all(b"old").unwrap();
        let end = crate::test_support::deadline();
        while owner.tab.info.as_ref().is_none_or(|info| info.len != 3) {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }

        owner.action(Action::FinishQuit).unwrap();
        writer.write_all(b" plus").unwrap();
        assert!(
            owner.tab.live.is_some(),
            "QuitReady revoked the producer before UI acceptance"
        );
        assert!(
            !owner.poll_streams().unwrap(),
            "QuitReady must freeze publication"
        );
        assert_eq!(owner.tab.info.as_ref().unwrap().len, 3);
        owner.action(Action::CancelGuard).unwrap();
        while owner.tab.info.as_ref().unwrap().len != 8 {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// A coordinator with one downloaded, read-only remote tab holding
    /// `text`, whose saves pass through `faults`, and the receiver for its
    /// events. The server is returned so it outlives the download.
    fn stopped_stream(
        faults: Arc<dyn document::FaultInjector>,
        text: &'static [u8],
    ) -> (
        Coordinator,
        mpsc::Receiver<Event>,
        TabId,
        crate::remote::test_server::Server,
    ) {
        use crate::remote::{
            Policy, Request, Url,
            test_server::{Route, Server},
        };
        let server = Server::http(vec![Route::ok("/body.txt", Some("text/plain"), text)]);
        let policy = Arc::new(Policy {
            enabled: true,
            http: true,
            domains: vec!["127.0.0.1".into()],
            ..Policy::default()
        });
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/body.txt")).unwrap(),
            policy,
            env_proxy: false,
            validators: Default::default(),
        };
        let mut owner = super::super::tests::coordinator(OpenOptions {
            faults: Some(faults),
            ..OpenOptions::default()
        });
        let (events, inbox) = mpsc::sync_channel(256);
        owner.events = events;
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        let end = crate::test_support::deadline();
        while owner
            .state(tab)
            .and_then(|state| state.screen.stream.as_ref())
            .is_none_or(|status| !status.stopped)
        {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "download did not finish");
            thread::sleep(Duration::from_millis(2));
        }
        while inbox.try_recv().is_ok() {}
        (owner, inbox, tab, server)
    }

    /// Poll until the running export settles.
    fn settle_export(owner: &mut Coordinator) {
        let end = crate::test_support::deadline();
        while !owner.poll_export().unwrap() {
            assert!(Instant::now() < end, "export did not settle");
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// F6: Quit while "Export retained copy" is writing waits for the export.
    /// The export is cancelled before it publishes, so no destination (or
    /// staged file) is left, and only then is Quit answered, under the
    /// sequence it was asked with. Cancelling the guard while it waits means
    /// it is not replayed.
    #[test]
    fn guard_during_export_is_deferred_then_replayed() {
        let gate = super::super::tests::SaveGate::pause_publication();
        let (mut owner, inbox, tab, _server) = stopped_stream(gate.clone(), b"retained");
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("copy.txt");
        owner
            .action(Action::ExportRetained(tab, target.clone()))
            .unwrap();
        gate.wait_until_blocked();

        owner.active_sequence = 7;
        owner.action(Action::Guard(After::Quit)).unwrap();
        owner.active_sequence = 9;
        assert!(
            inbox.try_recv().is_err(),
            "Quit was answered while the export was still writing"
        );
        assert!(owner.stream_guard.is_none());
        gate.release();
        settle_export(&mut owner);

        let events: Vec<_> = inbox.try_iter().collect();
        assert!(
            matches!(
                events.as_slice(),
                [Event::Exported(text), Event::StreamGuard(7, After::Quit, _)]
                    if text.starts_with("Export did not publish")
            ),
            "{events:?}"
        );
        assert_eq!(owner.active_sequence, 9);
        assert_eq!(owner.stream_guard, Some(After::Quit));
        assert!(!target.exists(), "a cancelled export published");
        assert_eq!(
            std::fs::read_dir(directory.path()).unwrap().count(),
            0,
            "a cancelled export left a staged file"
        );

        // Cancelling the guard while it waits drops it: the export settles
        // and nothing else is answered.
        let gate = super::super::tests::SaveGate::pause_publication();
        let (mut owner, inbox, tab, _server) = stopped_stream(gate.clone(), b"retained");
        owner
            .action(Action::ExportRetained(tab, target.clone()))
            .unwrap();
        gate.wait_until_blocked();
        owner.action(Action::Guard(After::Close(tab))).unwrap();
        owner.action(Action::CancelGuard).unwrap();
        gate.release();
        settle_export(&mut owner);
        let events: Vec<_> = inbox.try_iter().collect();
        assert!(
            matches!(events.as_slice(), [Event::Exported(_)]),
            "{events:?}"
        );
        assert!(owner.stream_guard.is_none());
        assert!(owner.state(tab).is_some());
    }

    /// F10: when finishing a clean stdin capture fails, the tab says
    /// "Finish failed" and offers Retry; Retry Finish then turns it into an
    /// editable scratch with exactly the bytes that were read.
    #[test]
    fn retry_after_a_failed_finish_promotes_the_exact_bytes() {
        use std::sync::atomic::AtomicBool;

        /// Fails the next capture write once it is armed.
        #[derive(Debug, Default)]
        struct FailWrite(AtomicBool);
        impl document::FaultInjector for FailWrite {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Write && self.0.swap(false, Ordering::AcqRel) {
                    return Err(std::io::Error::other("injected finish failure"));
                }
                Ok(())
            }
        }

        let fault = Arc::new(FailWrite::default());
        let mut owner = super::super::tests::coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        let text = "first line\r\nsecond 界\n";
        writer.write_all(text.as_bytes()).unwrap();
        let end = crate::test_support::deadline();
        while owner
            .tab
            .info
            .as_ref()
            .is_none_or(|info| info.len != text.len() as u64)
        {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "stdin was not read");
            thread::sleep(Duration::from_millis(2));
        }
        fault.0.store(true, Ordering::Release);
        drop(writer);
        let status = |owner: &Coordinator| owner.state(tab).unwrap().screen.stream.clone();
        while status(&owner).is_none_or(|status| !status.retry) {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "the finish did not fail");
            thread::sleep(Duration::from_millis(2));
        }
        let failed = status(&owner).unwrap();
        assert_eq!(failed.phase, "Finish failed");
        assert!(failed.stopped);
        assert!(
            failed
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("injected finish failure")),
            "{failed:?}"
        );
        assert!(
            owner
                .state(tab)
                .unwrap()
                .input
                .read_only
                .load(Ordering::Acquire)
        );
        assert!(!fault.0.load(Ordering::Acquire), "the fault fired once");

        owner.action(Action::RetryFinish(tab)).unwrap();
        while owner.tab.screen.stream.is_some() {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "Retry Finish did not promote");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(owner.tab.screen.message, "Editable scratch");
        assert!(!owner.tab.input.read_only.load(Ordering::Acquire));
        assert_eq!(super::super::tests::contents(&mut owner), text);
    }

    /// F10: when installing a finished capture as a scratch fails, the tab
    /// offers Retry Finish, and the retry installs the same capture with its
    /// exact bytes. The fault fires where the document service would refuse
    /// the new document's buffer permit, before the capture is taken.
    #[test]
    fn retry_after_a_failed_adoption_promotes_the_exact_bytes() {
        use std::sync::atomic::AtomicBool;

        /// Fails the next adoption once it is armed.
        #[derive(Debug, Default)]
        struct FailAdopt(AtomicBool);
        impl document::FaultInjector for FailAdopt {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Adopt && self.0.swap(false, Ordering::AcqRel) {
                    return Err(std::io::Error::other("injected adoption failure"));
                }
                Ok(())
            }
        }

        let fault = Arc::new(FailAdopt(AtomicBool::new(true)));
        let mut owner = super::super::tests::coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        let text = "first line\r\nsecond 界\n";
        writer.write_all(text.as_bytes()).unwrap();
        drop(writer);
        let end = crate::test_support::deadline();
        let status = |owner: &Coordinator| owner.state(tab).unwrap().screen.stream.clone();
        while status(&owner).is_none_or(|status| !status.retry) {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "the adoption did not fail");
            thread::sleep(Duration::from_millis(2));
        }
        let failed = status(&owner).unwrap();
        assert_eq!(failed.phase, "Finish failed");
        assert!(failed.stopped);
        assert!(
            failed
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("injected adoption failure")),
            "{failed:?}"
        );
        assert!(owner.tab.input.read_only.load(Ordering::Acquire));
        assert!(!fault.0.load(Ordering::Acquire), "the fault fired once");

        owner.action(Action::RetryFinish(tab)).unwrap();
        while owner.tab.screen.stream.is_some() {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "Retry Finish did not promote");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(owner.tab.screen.message, "Editable scratch");
        assert!(!owner.tab.input.read_only.load(Ordering::Acquire));
        assert_eq!(super::super::tests::contents(&mut owner), text);
    }

    /// N2: a capture that ends while the document area has no rows keeps the
    /// position it had at its last real height, so the text shows when the
    /// terminal is full size again. Following at zero rows used to place the
    /// top past the last line, and the promoted scratch then drew nothing
    /// until a key moved the view.
    #[test]
    fn a_capture_ending_at_zero_rows_shows_its_text_after_the_resize() {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        let size = |owner: &mut Coordinator, height: u16, generation: u64| {
            owner
                .action(Action::Size {
                    width: if height == 0 { 0 } else { 80 },
                    height,
                    generation,
                    search_cover: 0,
                    numbers: false,
                })
                .unwrap();
        };
        size(&mut owner, 22, 1);
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        owner
            .add_stream(Source::Stdin(File::from(read)), true)
            .unwrap();
        let text = "first line\n";
        writer.write_all(text.as_bytes()).unwrap();
        let end = crate::test_support::deadline();
        while owner
            .tab
            .info
            .as_ref()
            .is_none_or(|info| info.len != text.len() as u64)
        {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "stdin was not read");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(owner.tab.top, 0);
        size(&mut owner, 0, 2);
        drop(writer);
        while owner.tab.screen.stream.is_some() {
            owner.poll_streams().unwrap();
            assert!(Instant::now() < end, "the capture was not promoted");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(owner.tab.screen.message, "Editable scratch");
        size(&mut owner, 22, 3);
        assert_eq!(owner.tab.top, 0, "the view starts past the text");
        let view = owner.tab.screen.view.clone().expect("a view at full size");
        assert!(
            format!("{view:?}").contains("first line"),
            "the text is not in the view: {view:?}"
        );
    }
}
