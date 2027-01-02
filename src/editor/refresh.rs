//! Periodic observations, private-generation preparation, and short guarded refresh handoffs.
//!
//! The files of this computer and those of servers are looked after apart, each
//! by a [`Monitor`], so that a server that takes its time holds up nothing else.
//! Of the files of servers, only the one on screen is looked at.

use super::*;
use crate::ssh::{connections::State, files::Files};
use std::{io, time::Instant};

/// What the row says until a clean tab has its file's new contents. `place` is
/// "disk" or the name of the server.
fn refreshing(place: &str) -> String {
    format!("Changed on {place}; refreshing")
}

fn is_refreshing(warning: &str) -> bool {
    warning.starts_with("Changed on ") && warning.ends_with("; refreshing")
}

/// How often the files of this computer are looked at, and the one of a server
/// that is on screen.
const EVERY: Duration = Duration::from_secs(1);
const EVERY_ON_SERVER: Duration = Duration::from_secs(5);

/// Say `warning` about the file of `screen` in the row, also when another
/// message has taken its place. Only what differs from the warning `before` is
/// news.
fn warn(screen: &mut Screen, warning: &str, before: Option<&str>) {
    if screen.message == warning {
        return;
    }
    if is_refreshing(warning) || before == Some(warning) {
        screen.report_routine(warning);
    } else {
        screen.report_news(warning);
    }
}

/// How long a file must have been the same before its new text is read. Another
/// program may still be writing to it.
const SETTLED: Duration = Duration::from_millis(250);

/// How long a search waits for a tab that it has woken to have the text that its file
/// has by now, as long as nothing is read. A file that is written to again and again
/// never settles.
const CATCH_UP: Duration = Duration::from_secs(2);

/// Each tab retains its observed version, stability check, and bounded retry state.
#[derive(Default)]
pub(super) struct Watch {
    /// When the tab woke, until ede knows that its text is that of its file. Nobody
    /// has looked at the file while the tab slept.
    woke: Option<Instant>,
    observed: Option<document::FileObservation>,
    stable: Option<Instant>,
    confirmed: bool,
    retry: Option<Instant>,
    failures: u8,
    pub(super) warning: Option<String>,
    /// That the last save is uncertain. A warning about the file, which may be
    /// that save's own, does not take its place in the row.
    pub(super) uncertain: Option<String>,
}

pub(super) struct Target {
    pub(super) tab: TabId,
    document: DocumentId,
    path: PathBuf,
    /// Those of the server where the file is. `None` for a file of this
    /// computer.
    files: Option<Files>,
    /// The version of the file that the tab had when it asked.
    known: Option<document::FileObservation>,
    /// When the tab woke before this look, if nothing was seen since.
    woke: Option<Instant>,
}

impl TabState {
    /// Forget what the monitor saw of the file, as it looks anew when the tab
    /// wakes. The mark of a tab that needs the user stays.
    pub(super) fn forget_observation(&mut self) {
        let Watch {
            warning, uncertain, ..
        } = std::mem::take(&mut self.watch);
        self.watch.uncertain = uncertain;
        if !warning.as_deref().is_some_and(is_refreshing) {
            self.watch.warning = warning;
        } else if is_refreshing(&self.screen.message) {
            self.screen.message = READY.into();
        }
    }

    /// The tab has slept, so ede looks at its file first.
    pub(super) fn note_waking(&mut self) {
        self.watch.woke = Some(Instant::now());
    }

    /// The version of its file that the tab last read or saved.
    fn known_file(&self) -> Option<document::FileObservation> {
        self.info.as_ref()?.file_observation.clone()
    }

    /// The file that the tab takes its text from, in the version that it has, unless
    /// somebody has changed the text here.
    pub(super) fn followed(&self) -> Option<super::search::unread::Followed> {
        let path = self.followed_file().filter(|_| !self.screen.modified)?;
        Some(super::search::unread::Followed {
            path: path.to_owned(),
            known: self.known_file()?,
        })
    }

    /// The file whose text the tab has, and takes over when another program changes it.
    fn followed_file(&self) -> Option<&Path> {
        let waits_for_user = |info: &document::DocumentInfo| info.changed_meanwhile;
        let follows = self.screen.document.is_some()
            && self.live.is_none()
            && self.capability != crate::search::Capability::ReadOnly
            // The user has yet to say what becomes of its kept edits.
            && !self.info.as_ref().is_some_and(waits_for_user);
        self.screen.path.as_deref().filter(|_| follows)
    }
}

struct Observation {
    target: Target,
    result: Result<document::FileObservation, String>,
}

/// All view work is completed before the owner may publish a replacement.
#[derive(Clone, Copy)]
pub(super) struct RefreshView {
    before: Position,
    position: Position,
    cursor: Option<(u64, u64)>,
    top: u64,
    left: u64,
    preferred: Option<u64>,
    pub(super) publication: u64,
}

enum PreparedStage {
    Root(document::PreparedRefresh),
    Mapped {
        prepared: document::PreparedRefresh,
        view: Result<RefreshView, Error>,
    },
}

struct Preparing {
    tab: TabId,
    document: DocumentId,
    path: PathBuf,
    revision: document::Revision,
    observation: document::FileObservation,
    pub(super) cancel: Cancellation,
    worker: Option<JoinHandle<Result<PreparedStage, Error>>>,
    ready: Option<document::PreparedRefresh>,
    progress: Arc<Mutex<Option<document::RefreshProgress>>>,
    /// The progress that the row was last given.
    said: Option<String>,
}

/// One metadata worker and one preparation/mapping worker, with bounded retained state.
pub(super) struct Monitor {
    /// Whether it looks after the files of servers.
    on_server: bool,
    /// Ends the look that goes on.
    pub(super) cancel: Cancellation,
    /// The tab that was on screen at the last look.
    shown: Option<TabId>,
    sender: Option<SyncSender<(Vec<Target>, Cancellation)>>,
    inbox: Receiver<Vec<Observation>>,
    worker: Option<JoinHandle<()>>,
    probing: bool,
    pub(super) due: Instant,
    preparing: Option<Preparing>,
    /// The tab whose new contents were prepared last.
    turn: Option<TabId>,
    _permit: document::Permit,
}

impl Monitor {
    pub(super) fn new(permit: document::Permit, on_server: bool) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<(Vec<Target>, Cancellation)>(1);
        let (outbox, inbox) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("ede-file-monitor".into())
            .spawn(move || {
                for (targets, cancel) in receiver {
                    let observations = targets
                        .into_iter()
                        .filter_map(|target| {
                            let result = match &target.files {
                                None => document::observe(&target.path),
                                Some(files) => document::observe_on(files, &target.path, &cancel),
                            };
                            // That says nothing about the file.
                            if let Err(Error::Disconnected | Error::Cancelled) = result {
                                return None;
                            }
                            let result = result.map_err(|error| error.to_string());
                            Some(Observation { target, result })
                        })
                        .collect();
                    if outbox.send(observations).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            on_server,
            cancel: Cancellation::default(),
            shown: None,
            sender: Some(sender),
            inbox,
            worker: Some(worker),
            probing: false,
            due: Instant::now(),
            preparing: None,
            turn: None,
            _permit: permit,
        })
    }

    /// Ends the reading of a file's new contents that goes on.
    #[cfg(test)]
    pub(super) fn reads(&self) -> Option<Cancellation> {
        self.preparing
            .as_ref()
            .map(|preparing| preparing.cancel.clone())
    }

    /// Join only on coordinator shutdown, after terminal restoration can proceed independently.
    pub(super) fn shutdown(mut self) {
        self.sender.take();
        self.cancel.cancel();
        if let Some(mut preparing) = self.preparing.take() {
            preparing.cancel.cancel();
            if let Some(worker) = preparing.worker.take() {
                let _ = worker.join();
            }
        }
        let worker = self.worker.take();
        drop(self);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        self.sender.take();
        self.cancel.cancel();
        if let Some(preparing) = &self.preparing {
            preparing.cancel.cancel();
        }
    }
}

/// Fallible reads, grapheme mapping, and source validation all precede publication.
pub(super) fn map_view(
    prepared: &mut document::PreparedRefresh,
    mut view: RefreshView,
    admitted: Arc<AtomicU64>,
    cancel: &Cancellation,
) -> Result<RefreshView, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if !view.publication.is_multiple_of(2) {
        return Err(Error::Busy);
    }
    if prepared.changed() {
        let mut old = Text::new(prepared.before(), cancel);
        let caret = old.grapheme_coordinates(view.before.caret)?;
        let anchor = old.grapheme_coordinates(view.before.anchor)?;
        let snapshot = prepared.view_snapshot()?;
        let mut text = Text::new(&snapshot, cancel);
        view.position = Position {
            caret: text.at_grapheme(caret.0.min(snapshot.line_count() - 1), caret.1)?,
            anchor: text.at_grapheme(anchor.0.min(snapshot.line_count() - 1), anchor.1)?,
        };
        view.cursor = text
            .coordinates(view.position.caret, &mut Checkpoints::default())
            .ok();
        view.top = view.top.min(snapshot.line_count() - 1);
    }
    prepared.guard_admission(admitted, view.publication);
    prepared.validate_source(cancel)?;
    Ok(view)
}

impl Coordinator {
    /// Look at the files of the tabs without waiting for the next turn.
    pub(super) fn look_at_file_now(&mut self) {
        let monitors = [&mut self.monitor, &mut self.server_monitor];
        for monitor in monitors.into_iter().flatten() {
            monitor.due = Instant::now();
        }
    }

    /// Where the file of `tab` is: "disk", or the name of the server.
    fn place_of(&self, tab: TabId) -> String {
        let server = self.file_server(tab);
        server.map_or_else(|| "disk".into(), |server| server.name.clone())
    }

    /// The files to look for changes in. Those of tabs that rest are looked at
    /// when the tabs are needed again.
    pub(super) fn watched_files(&self) -> Vec<Target> {
        self.watched(self.tabs_in_use(), false)
    }

    /// The file of a server that is on screen, if ede is connected to it.
    pub(super) fn watched_server_file(&self) -> Vec<Target> {
        self.watched(self.tab.screen.tab.into_iter().collect(), true)
    }

    fn watched(&self, tabs: Vec<TabId>, on_server: bool) -> Vec<Target> {
        let watched = tabs.into_iter().filter_map(|tab| {
            let state = self.state(tab)?;
            if state.rest != super::session::Rest::Awake || state.screen.loading {
                return None;
            }
            let path = state.followed_file()?;
            let files = match self.file_server(tab) {
                None if on_server => return None,
                None => None,
                Some(_) if !on_server => return None,
                Some(server) => match self.servers.state(&server) {
                    State::LoggedIn(files, _) => Some(files),
                    _ => return None,
                },
            };
            Some(Target {
                tab,
                files,
                document: state.screen.document?,
                path: path.to_owned(),
                known: state.known_file(),
                woke: state.watch.woke,
            })
        });
        watched.collect()
    }

    /// Whether the new contents of the tab's file are being prepared.
    pub(super) fn refreshing(&self, tab: TabId) -> bool {
        self.preparing(tab).is_some()
    }

    fn preparing(&self, tab: TabId) -> Option<&Preparing> {
        let monitors = [&self.monitor, &self.server_monitor].into_iter().flatten();
        let mut preparing = monitors.filter_map(|monitor| monitor.preparing.as_ref());
        preparing.find(|preparing| preparing.tab == tab)
    }

    /// Whether tab `id` has slept and may have an older text than its file, or than another
    /// window has stored for it, and is about to have that: ede reads it, or has yet to look
    /// at the file. What is changed in the tab now is changed in the old text.
    ///
    /// This does not go on for long while nothing is read. A file that is written to all
    /// the time has no text to wait for.
    pub(super) fn catches_up(&self, id: TabId) -> bool {
        let Some(state) = self.state(id).filter(|state| {
            state.rest == super::session::Rest::Awake
                && state.screen.document.is_some()
                && !state.screen.loading
        }) else {
            return false;
        };
        if state.screen.path.is_none() {
            return state.live.is_none() && self.settling(id);
        }
        let goes_on = |woke: Instant| woke.elapsed() < CATCH_UP || self.refreshing(id);
        state.watch.woke.is_some_and(goes_on)
            && self.monitor.is_some()
            && !state.screen.modified
            && state.followed_file().is_some()
            && self.file_server(id).is_none()
    }

    /// Background readers own old immutable generations, so cancellation never waits on their I/O.
    pub(super) fn yield_refresh_for_edit(&mut self, tab: TabId) -> Result<(), Error> {
        if let Some(preparing) = self.preparing(tab) {
            preparing.cancel.cancel();
        }
        Ok(())
    }

    pub(super) fn retry_refresh(&mut self, tab: TabId) -> Result<(), Error> {
        if self.retry_shared_open(tab) {
            return Ok(());
        }
        // Another window can have closed it.
        let Some(state) = self.state_mut(tab) else {
            return Ok(());
        };
        if state.screen.path.is_none() || state.live.is_some() {
            return Ok(());
        }
        if state.screen.modified {
            state.screen.message =
                "Local edits prevent refresh; use Save As or close/reopen".into();
            return Ok(());
        }
        state.watch.retry = None;
        state.watch.failures = 0;
        self.look_at_file_now();
        Ok(())
    }

    fn refresh_eligible(&self, preparing: &Preparing) -> bool {
        self.state(preparing.tab).is_some_and(|state| {
            state.screen.document == Some(preparing.document)
                && !state.screen.modified
                && state.screen.path.as_deref() == Some(&preparing.path)
                && state
                    .info
                    .as_ref()
                    .is_some_and(|info| info.revision == preparing.revision)
                && state.pending_edit.is_none()
                && state.watch.confirmed
                && state.watch.observed.as_ref() == Some(&preparing.observation)
                && !self.view_cancel.receiving_for(preparing.tab)
        }) && !self.saves.iter().any(|save| save.tab == preparing.tab)
            && !self.saving_for(preparing.tab)
    }

    pub(super) fn refresh_view(&self, tab: TabId) -> Result<RefreshView, Error> {
        let state = self.state(tab).ok_or(Error::Closed)?;
        Ok(RefreshView {
            before: state.screen.position,
            position: state.screen.position,
            cursor: state.screen.cursor_coordinates().or(state.parked_cursor),
            top: state.top,
            left: state.left,
            preferred: state.preferred,
            publication: state.input.value.load(Ordering::Acquire),
        })
    }

    fn refresh_failed(&mut self, tab: TabId, error: Error) {
        if matches!(error, Error::Disconnected) {
            // ede looks again as soon as the server is back.
            if let Some(state) = self.state_mut(tab) {
                state.forget_observation();
            }
            return;
        }
        if matches!(error, Error::Cancelled | Error::StaleRevision | Error::Busy) {
            return;
        }
        if let Some(state) = self.state_mut(tab) {
            state.watch.woke = None;
            state.watch.failures = state.watch.failures.saturating_add(1);
            let seconds = (1u64 << state.watch.failures.saturating_sub(1).min(5)).min(30);
            state.watch.retry = Some(Instant::now() + Duration::from_secs(seconds));
            let warning = format!("File refresh failed: {error}");
            let before = state.watch.warning.replace(warning.clone());
            warn(&mut state.screen, &warning, before.as_deref());
        }
    }

    /// Observe and prepare without letting filesystem work occupy the interactive coordinator.
    pub(super) fn poll_refreshes(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        if let Some(mut monitor) = self.monitor.take() {
            let result = self.poll_monitor(&mut monitor);
            self.monitor = Some(monitor);
            changed |= result?;
        }
        if let Some(mut monitor) = self.server_monitor.take() {
            let result = self.poll_monitor(&mut monitor);
            self.server_monitor = Some(monitor);
            changed |= result?;
        }
        Ok(changed)
    }

    /// Something in the path of the file was renamed on its server, and this is
    /// the first look since. When it is still the same file, the document gets
    /// to know where that is now.
    fn find_after_rename(&mut self, observation: &Observation) {
        let Observation { target, result } = observation;
        let known = target.known.as_ref();
        if let Ok(seen) = result
            && known.is_some_and(|known| known.has_moved_to(seen))
            && let Ok(Response::Info(info)) = self.call(Request::Locate {
                document: target.document,
                resolved: seen.leads_to().to_owned(),
            })
            && let Some(state) = self.state_mut(target.tab)
        {
            state.apply_info(info);
        }
    }

    fn poll_monitor(&mut self, monitor: &mut Monitor) -> Result<bool, Error> {
        let mut changed = false;
        if let Ok(observations) = monitor.inbox.try_recv() {
            monitor.probing = false;
            for observation in observations {
                // A save changes the file before the tab knows the new
                // version. What is seen until then, or was seen before a
                // save or refresh that has ended, may be its own. What
                // still differs is found by the next look.
                let tab = observation.target.tab;
                // One that waits looks for itself first.
                if self.saving_for(tab)
                    || self.queued_for(tab)
                    || self
                        .state(tab)
                        .is_some_and(|state| state.known_file() != observation.target.known)
                {
                    continue;
                }
                if let Some(preparing) = monitor
                    .preparing
                    .as_ref()
                    .filter(|preparing| preparing.tab == observation.target.tab)
                    && !observation
                        .result
                        .as_ref()
                        .is_ok_and(|observed| observed == &preparing.observation)
                {
                    preparing.cancel.cancel();
                }
                let place = self.place_of(tab);
                self.find_after_rename(&observation);
                let Some(state) = self.state_mut(observation.target.tab) else {
                    continue;
                };
                if state.screen.document != Some(observation.target.document)
                    || state.screen.path.as_deref() != Some(&observation.target.path)
                {
                    continue;
                }
                let watch = &mut state.watch;
                let before = watch.warning.clone();
                // A look from before the tab slept says nothing of what came after it.
                let has_seen_it = watch.woke == observation.target.woke;
                match observation.result {
                    Ok(observed)
                        if state
                            .info
                            .as_ref()
                            .and_then(|info| info.file_observation.as_ref())
                            == Some(&observed) =>
                    {
                        watch.woke = watch.woke.filter(|_| !has_seen_it);
                        watch.observed = None;
                        watch.stable = None;
                        watch.confirmed = false;
                        watch.retry = None;
                        watch.failures = 0;
                        // A recovered file must not keep showing the old warning.
                        if let Some(warning) = watch.warning.take()
                            && state.screen.message == warning
                        {
                            state.screen.message = READY.into();
                        }
                    }
                    Ok(observed) => {
                        if watch.observed.as_ref() != Some(&observed) {
                            // Most of what changed while the tab slept did so long ago.
                            watch.confirmed =
                                watch.woke.is_some() && observed.has_been_so_for(SETTLED);
                            watch.observed = Some(observed);
                            watch.stable = Some(Instant::now() + SETTLED);
                            watch.retry = None;
                            watch.failures = 0;
                            monitor.due = monitor.due.min(Instant::now() + SETTLED);
                        } else if watch.stable.is_some_and(|stable| Instant::now() >= stable) {
                            watch.confirmed = true;
                        }
                        if state.screen.modified || watch.failures == 0 {
                            watch.warning = Some(if state.screen.modified {
                                format!("Changed on {place}; local edits preserved")
                            } else {
                                refreshing(&place)
                            });
                        }
                    }
                    Err(error) => {
                        watch.woke = watch.woke.filter(|_| !has_seen_it);
                        watch.warning = Some(format!("File refresh unavailable: {error}"));
                        watch.confirmed = false;
                    }
                }
                if let Some(warning) = &watch.warning
                    && watch.uncertain.as_ref() != Some(&state.screen.message)
                {
                    // A warning that waited is news now.
                    let before = before.filter(|_| watch.uncertain.take().is_none());
                    warn(&mut state.screen, warning, before.as_deref());
                }
                changed = true;
            }
        }
        if let Some(preparing) = &mut monitor.preparing
            && self.refresh_eligible(preparing)
            && let Some(progress) = preparing
                .progress
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            && let Some(state) = self.state_mut(preparing.tab)
        {
            let said = format!(
                "Refresh {} {}/{} bytes",
                if progress.importing {
                    "import"
                } else {
                    "preparation"
                },
                progress.completed,
                progress.total
            );
            state.screen.report_routine(said.as_str());
            preparing.said = Some(said);
            changed = true;
        }
        if monitor.preparing.as_ref().is_some_and(|preparing| {
            preparing.ready.is_some()
                || preparing
                    .worker
                    .as_ref()
                    .is_some_and(JoinHandle::is_finished)
        }) {
            let mut preparing = monitor.preparing.take().ok_or(Error::CorruptStorage)?;
            let (tab, said) = (preparing.tab, preparing.said.clone());
            let stage = if let Some(ready) = preparing.ready.take() {
                Ok(PreparedStage::Root(ready))
            } else {
                preparing
                    .worker
                    .take()
                    .ok_or(Error::CorruptStorage)?
                    .join()
                    .unwrap_or(Err(Error::CorruptStorage))
            };
            if self.refresh_eligible(&preparing) {
                match stage {
                    Ok(PreparedStage::Root(prepared)) => {
                        if self
                            .state(preparing.tab)
                            .ok_or(Error::Closed)?
                            .input
                            .pending
                            .load(Ordering::Acquire)
                            != 0
                        {
                            preparing.ready = Some(prepared);
                        } else {
                            let view = self.refresh_view(preparing.tab)?;
                            let admitted = self
                                .state(preparing.tab)
                                .ok_or(Error::Closed)?
                                .input
                                .value
                                .clone();
                            let cancel = Cancellation::default()
                                .for_epoch(admitted.clone(), view.publication);
                            let running = cancel.clone();
                            preparing.cancel = cancel;
                            preparing.worker = Some(
                                thread::Builder::new()
                                    .name("ede-refresh-view".into())
                                    .spawn(move || {
                                        let mut prepared = prepared;
                                        let view =
                                            map_view(&mut prepared, view, admitted, &running);
                                        Ok(PreparedStage::Mapped { prepared, view })
                                    })?,
                            );
                        }
                        monitor.preparing = Some(preparing);
                    }
                    Ok(PreparedStage::Mapped { prepared, view }) => match view {
                        Ok(view)
                            if self.state(preparing.tab).is_some_and(|state| {
                                state.input.pending.load(Ordering::Acquire) == 0
                                    && state.input.value.load(Ordering::Acquire) == view.publication
                            }) =>
                        {
                            if let Err(error) = self.commit_refresh(
                                preparing.tab,
                                preparing.document,
                                prepared,
                                view,
                            ) {
                                self.refresh_failed(preparing.tab, error);
                            }
                        }
                        Ok(_) | Err(Error::Cancelled | Error::StaleRevision) => {
                            preparing.ready = Some(prepared);
                            monitor.preparing = Some(preparing);
                        }
                        Err(error) => self.refresh_failed(preparing.tab, error),
                    },
                    Err(error) => self.refresh_failed(preparing.tab, error),
                }
            }
            // A refresh that was given up leaves no progress in the row.
            if monitor.preparing.is_none()
                && let Some(state) = self.state_mut(tab)
                && said.is_some_and(|said| state.screen.message == said)
            {
                match state.watch.warning.clone() {
                    Some(warning) => state.screen.report_routine(warning),
                    None => state.screen.message = READY.into(),
                }
            }
            changed = true;
        }
        if monitor.on_server && monitor.shown != self.tab.screen.tab {
            monitor.shown = self.tab.screen.tab;
            monitor.due = Instant::now();
            // The server of the last tab may not answer. This one need not wait.
            monitor.cancel.cancel();
            if let Some(preparing) = &monitor.preparing
                && Some(preparing.tab) != monitor.shown
            {
                preparing.cancel.cancel();
            }
        }
        if !monitor.probing && Instant::now() >= monitor.due {
            let targets = if monitor.on_server {
                self.watched_server_file()
            } else {
                self.watched_files()
            };
            if !targets.is_empty() {
                monitor.cancel = Cancellation::default();
                monitor
                    .sender
                    .as_ref()
                    .ok_or(Error::Closed)?
                    .try_send((targets, monitor.cancel.clone()))
                    .map_err(|_| Error::Busy)?;
                monitor.probing = true;
            }
            let every = if monitor.on_server {
                EVERY_ON_SERVER
            } else {
                EVERY
            };
            monitor.due = Instant::now() + every;
        }
        let mut tabs = self.tabs_in_use();
        tabs.retain(|tab| {
            let on_server = self.file_server(*tab).is_some();
            on_server == monitor.on_server && (!on_server || Some(*tab) == self.tab.screen.tab)
        });
        let loading = |tab: &TabId| self.state(*tab).is_some_and(|state| state.screen.loading);
        if monitor.preparing.is_none() && self.opening.is_none() && !tabs.iter().any(loading) {
            let turn = tabs.iter().position(|tab| Some(*tab) == monitor.turn);
            let (before, after) = tabs.split_at(turn.map_or(0, |last| last + 1));
            for &tab in after.iter().chain(before) {
                let Some(state) = self.state(tab) else {
                    continue;
                };
                if state.rest != super::session::Rest::Awake
                    || !state.watch.confirmed
                    || state.input.pending.load(Ordering::Acquire) != 0
                    || self.view_cancel.receiving_for(tab)
                    || state.screen.modified
                    || state.pending_edit.is_some()
                    || state
                        .watch
                        .retry
                        .is_some_and(|retry| Instant::now() < retry)
                    || self.saves.iter().any(|save| save.tab == tab)
                    || self.saving_for(tab)
                {
                    continue;
                }
                let Some(document) = state.screen.document else {
                    continue;
                };
                let Some(path) = state.screen.path.clone() else {
                    continue;
                };
                let files = match self.file_server(tab).map(|on| self.servers.state(&on)) {
                    None => None,
                    Some(State::LoggedIn(files, _)) => Some(files),
                    Some(_) => continue,
                };
                let revision = state.info.as_ref().ok_or(Error::Busy)?.revision;
                let observation = state.watch.observed.clone().ok_or(Error::Busy)?;
                let task = match self.call_background(Request::PrepareRefresh(document)) {
                    Ok(Response::RefreshTask(task)) => {
                        let task = (*task).expect_observation(observation.clone());
                        task.on_server(files)
                    }
                    Err(
                        Error::Busy | Error::Cancelled | Error::StaleRevision | Error::SaveConflict,
                    ) => continue,
                    Err(error) => {
                        self.refresh_failed(tab, error);
                        continue;
                    }
                    _ => return Err(Error::CorruptStorage),
                };
                let cancel = Cancellation::default();
                let running = cancel.clone();
                let progress = Arc::new(Mutex::new(None));
                let updates = progress.clone();
                let worker =
                    thread::Builder::new()
                        .name("ede-refresh".into())
                        .spawn(move || {
                            task.run_with_progress(&running, |progress| {
                                if let Ok(mut slot) = updates.lock() {
                                    *slot = Some(progress);
                                }
                            })
                            .map(PreparedStage::Root)
                        })?;
                monitor.preparing = Some(Preparing {
                    tab,
                    document,
                    path,
                    revision,
                    observation,
                    cancel,
                    worker: Some(worker),
                    ready: None,
                    progress,
                    said: None,
                });
                monitor.turn = Some(tab);
                break;
            }
        }
        if self
            .tab
            .view_retry
            .is_some_and(|retry| Instant::now() >= retry)
            && self.tab.input.pending.load(Ordering::Acquire) == 0
        {
            self.render_refreshed();
            changed = true;
        }
        Ok(changed)
    }

    /// The owner returns exact prepared metadata; all coordinator updates are infallible.
    pub(super) fn commit_refresh(
        &mut self,
        tab: TabId,
        document: DocumentId,
        prepared: document::PreparedRefresh,
        view: RefreshView,
    ) -> Result<(), Error> {
        let input = &self.state(tab).ok_or(Error::Closed)?.input;
        if input.pending.load(Ordering::Acquire) != 0
            || input.value.load(Ordering::Acquire) != view.publication
            || self.view_cancel.receiving_for(tab)
        {
            return Err(Error::StaleRevision);
        }
        let report = match self.call_background(Request::Refresh {
            document,
            prepared: Box::new(prepared),
        })? {
            Response::Refreshed(report) => report,
            _ => return Err(Error::CorruptStorage),
        };
        let server = self.file_server(tab).map(|server| server.name.clone());
        let place = self.place_of(tab);
        let state = self.state_mut(tab).ok_or(Error::Closed)?;
        state.apply_info(report.info);
        let before = state.selections();
        if report.changed {
            // The text changed under the carets: only the primary is mapped.
            state.single();
        }
        state.screen.position = view.position;
        state.parked_cursor = view.cursor;
        state.top = view.top;
        state.left = view.left;
        state.preferred = view.preferred;
        state.watch = Watch::default();
        state.screen.view = None;
        if report.undo_reset {
            state.screen.message =
                format!("Refreshed from {place}; previous contents exceeded the undo limit");
        } else if report.changed {
            let message = format!("Refreshed from {place}");
            state.screen.report_routine(message);
        } else if let Some(server) = server {
            let message = format!("The file on {server} has the same text");
            state.screen.report_routine(message);
        } else {
            state.screen.report_routine("Disk baseline updated");
        }
        if report.changed {
            if report.undo_reset {
                state.undo_views.clear();
            } else {
                // Undo returns to the selections held before the refresh
                // when its mapped caret was still the live primary.
                let before = if before.primary == view.before {
                    before
                } else {
                    view.before.into()
                };
                state
                    .undo_views
                    .record(before, view.position.into(), report.history_pruned);
            }
        }
        if self.tab.screen.tab == Some(tab) {
            self.cache = Checkpoints::default();
            self.render_refreshed();
        }
        Ok(())
    }

    /// A view failure after a successful handoff cannot leave stale revisions/history behind.
    pub(super) fn render_refreshed(&mut self) {
        let foreground = std::mem::take(&mut self.cancel);
        let result = self.layout(false);
        self.cancel = foreground;
        if let Err(error) = result {
            self.tab.screen.view = None;
            self.tab.view_retry = Some(Instant::now() + Duration::from_secs(1));
            self.tab.screen.message = format!("Refreshed; view retry pending: {error}");
        }
    }

    #[cfg(test)]
    pub(super) fn install_refresh(
        &mut self,
        tab: TabId,
        document: DocumentId,
        mut prepared: document::PreparedRefresh,
    ) -> Result<(), Error> {
        let view = self.refresh_view(tab)?;
        let mapped = map_view(
            &mut prepared,
            view,
            self.state(tab).ok_or(Error::Closed)?.input.value.clone(),
            &Cancellation::default(),
        )?;
        self.commit_refresh(tab, document, prepared, mapped)
    }
}

#[cfg(test)]
mod tests {
    //! Refresh ordering and mapping exercise real storage owners and private generations.

    use super::*;
    use crate::editor::recovery::tests::{coordinator, shutdown};

    const REFRESHING: &str = "Changed on disk; refreshing";

    /// F02: input in B cannot indefinitely defer an inactive clean A's refresh.
    #[test]
    fn unrelated_tab_input_does_not_block_refresh() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "old").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        worker.action(Action::New).unwrap();
        let other = worker.tab.screen.tab.unwrap();
        let held = worker.view_cancel.epochs(&Action::ForTab(
            other,
            Box::new(Action::Insert("queued".into())),
        ));
        held.iter().for_each(|epoch| epoch.admit());
        std::fs::write(&path, "new").unwrap();
        let prepared = prepared(&mut worker, document);
        worker.install_refresh(tab, document, prepared).unwrap();
        assert_eq!(
            worker.state(tab).unwrap().info.as_ref().unwrap().revision.0,
            1
        );
        assert_eq!(worker.tab.screen.tab, Some(other));
        for epoch in held.iter() {
            epoch.pending.fetch_sub(1, Ordering::AcqRel);
        }
        shutdown(worker);
    }

    /// F02: a bracketed paste protects its original bytes before the paste is enqueued.
    #[test]
    fn receiving_paste_revokes_prepared_handoff() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "original").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        std::fs::write(&path, "external").unwrap();
        let mut candidate = prepared(&mut worker, document);
        let view = worker.refresh_view(tab).unwrap();
        let mapped = map_view(
            &mut candidate,
            view,
            worker.tab.input.value.clone(),
            &Cancellation::default(),
        )
        .unwrap();
        worker.view_cancel.set_receiving(Some(tab));
        assert!(matches!(
            worker.commit_refresh(tab, document, candidate, mapped),
            Err(Error::StaleRevision)
        ));
        worker.action(Action::Insert("paste ".into())).unwrap();
        worker.view_cancel.set_receiving(None);
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "paste original"
        );
        shutdown(worker);
    }

    /// Holds a save once at `point`, until the test says how it goes on.
    #[derive(Debug)]
    struct Hold {
        point: document::IoPoint,
        entered: SyncSender<()>,
        release: Mutex<Option<Receiver<io::Result<()>>>>,
    }

    impl document::FaultInjector for Hold {
        fn check(&self, point: document::IoPoint) -> io::Result<()> {
            if point != self.point {
                return Ok(());
            }
            let Some(release) = self.release.lock().unwrap().take() else {
                return Ok(());
            };
            self.entered.send(()).map_err(io::Error::other)?;
            release
                .recv_timeout(crate::test_support::timeout())
                .map_err(io::Error::other)?
        }
    }

    /// Open `path` in a window that stops its first save at `point`.
    fn holding(
        root: &Path,
        path: &Path,
        point: document::IoPoint,
    ) -> (Coordinator, Receiver<()>, SyncSender<io::Result<()>>) {
        let (entered, held) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::sync_channel(1);
        let (mut worker, _events) = crate::editor::recovery::tests::coordinator_with_storage(
            root,
            None,
            Some(Arc::new(Hold {
                point,
                entered,
                release: Mutex::new(Some(blocked)),
            })),
        );
        worker.open_and_switch(path).unwrap();
        (worker, held, release)
    }

    /// Run the window until its save has ended.
    fn finish_save(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.saving.is_some() {
            assert!(worker.poll_background());
            let message = &worker.tab.screen.message;
            assert!(!message.starts_with("Refresh "), "{message}");
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Look at the files of all tabs, and take in what was seen.
    fn look(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        worker.monitor.as_mut().unwrap().due = Instant::now();
        while !worker.monitor.as_ref().unwrap().probing {
            assert!(Instant::now() < deadline);
            worker.poll_refreshes().unwrap();
        }
        while worker.monitor.as_ref().unwrap().probing {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
            worker.poll_refreshes().unwrap();
        }
    }

    /// Look until a change on disk would count as stable.
    fn look_twice(worker: &mut Coordinator) {
        look(worker);
        thread::sleep(Duration::from_millis(260));
        look(worker);
    }

    /// A refresh of the shown tab that reports progress until it is cancelled.
    fn endless(worker: &mut Coordinator, path: &Path) {
        let observation = document::observe(path).unwrap();
        worker.tab.watch.observed = Some(observation.clone());
        worker.tab.watch.confirmed = true;
        let cancel = Cancellation::default();
        let running = cancel.clone();
        let progress = Arc::new(Mutex::new(None));
        let updates = progress.clone();
        let monitor = worker.monitor.as_mut().unwrap();
        monitor.due = Instant::now() + Duration::from_secs(3600);
        monitor.preparing = Some(Preparing {
            tab: worker.tab.screen.tab.unwrap(),
            document: worker.tab.screen.document.unwrap(),
            path: path.into(),
            revision: worker.tab.info.as_ref().unwrap().revision,
            observation,
            cancel,
            worker: Some(thread::spawn(move || {
                while !running.is_cancelled() {
                    *updates.lock().unwrap() = Some(document::RefreshProgress {
                        importing: false,
                        completed: 4,
                        total: 9,
                    });
                    thread::sleep(Duration::from_millis(1));
                }
                Err(Error::Cancelled)
            })),
            ready: None,
            progress,
            said: None,
        });
        let deadline = crate::test_support::deadline();
        while worker.tab.screen.message != "Refresh preparation 4/9 bytes" {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
            worker.poll_refreshes().unwrap();
        }
        assert!(worker.tab.screen.is_routine());
    }

    /// Run the window until no refresh is under way.
    fn end_refresh(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.monitor.as_ref().unwrap().preparing.is_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
            worker.poll_refreshes().unwrap();
        }
    }

    /// A save puts its file in place and only then verifies it. On a slow disk
    /// the monitor sees that file before the tab knows it, which is no change
    /// by another program: `Saved` stays, and nothing is read again.
    #[test]
    fn a_slow_save_is_no_change_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, held, release) = holding(root.path(), &path, document::IoPoint::Verify);
        let tab = worker.tab.screen.tab.unwrap();
        let before = document::observe(&path).unwrap();
        worker.action(Action::Insert("new ".into())).unwrap();
        worker.queue_save(tab, None).unwrap();
        held.recv_timeout(crate::test_support::timeout()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new text");
        look_twice(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saving");
        assert!(worker.tab.watch.warning.is_none());
        release.send(Ok(())).unwrap();
        finish_save(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        // A look from before the save that is told after it.
        let (sender, inbox) = mpsc::sync_channel(1);
        let monitor = worker.monitor.as_mut().unwrap();
        let current = std::mem::replace(&mut monitor.inbox, inbox);
        sender
            .send(vec![Observation {
                target: Target {
                    tab,
                    document: worker.tab.screen.document.unwrap(),
                    path: path.clone(),
                    files: None,
                    known: Some(before.clone()),
                    woke: None,
                },
                result: Ok(before),
            }])
            .unwrap();
        worker.poll_refreshes().unwrap();
        assert_eq!(worker.tab.screen.message, "Saved");
        worker.monitor.as_mut().unwrap().inbox = current;
        look_twice(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        assert!(worker.monitor.as_ref().unwrap().preparing.is_none());
        // Another program's change still counts.
        std::fs::write(&path, "changed outside").unwrap();
        look(&mut worker);
        assert_eq!(worker.tab.screen.message, REFRESHING);
        shutdown(worker);
    }

    /// A look that was under way when a tab went to sleep, and that is told once it has
    /// woken, says nothing about what was written in between. A search goes on waiting.
    #[test]
    fn a_look_from_before_the_sleep_ends_no_waiting() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let (sender, inbox) = mpsc::sync_channel(1);
        let monitor = worker.monitor.as_mut().unwrap();
        monitor.inbox = inbox;
        monitor.due = Instant::now() + Duration::from_secs(3600);
        let known = worker.tab.known_file();
        for seen in [known.clone(), None] {
            worker.tab.note_waking();
            for (woke, goes_on) in [(None, true), (worker.tab.watch.woke, false)] {
                let target = Target {
                    tab,
                    document: worker.document().unwrap(),
                    path: path.clone(),
                    files: None,
                    known: known.clone(),
                    woke,
                };
                let result = seen.clone().ok_or_else(|| "not there".to_owned());
                sender.send(vec![Observation { target, result }]).unwrap();
                worker.poll_refreshes().unwrap();
                assert_eq!(worker.catches_up(tab), goes_on, "{seen:?}");
            }
        }
        shutdown(worker);
    }

    /// What another program writes during a save that fails is found after it.
    #[test]
    fn a_change_during_a_failed_save_is_found() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, held, release) = holding(root.path(), &path, document::IoPoint::Publish);
        let tab = worker.tab.screen.tab.unwrap();
        worker.queue_save(tab, None).unwrap();
        held.recv_timeout(crate::test_support::timeout()).unwrap();
        std::fs::write(&path, "changed outside").unwrap();
        look_twice(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saving");
        // The next look comes after the message of the save.
        worker.monitor.as_mut().unwrap().due = Instant::now() + Duration::from_secs(3600);
        release.send(Err(io::Error::other("no space"))).unwrap();
        finish_save(&mut worker);
        let message = &worker.tab.screen.message;
        assert!(message.starts_with("Save failed: "), "{message}");
        look_twice(&mut worker);
        end_refresh(&mut worker);
        assert_eq!(worker.tab.screen.message, "Refreshed from disk");
        assert_eq!(
            crate::editor::tests::contents(&mut worker),
            "changed outside"
        );
        shutdown(worker);
    }

    /// An uncertain save leaves a file that the tab does not know. The monitor
    /// says so only once something else has taken the place of that message.
    #[test]
    fn an_uncertain_save_keeps_its_message() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, held, release) = holding(root.path(), &path, document::IoPoint::Verify);
        let tab = worker.tab.screen.tab.unwrap();
        worker.action(Action::Insert("new ".into())).unwrap();
        worker.queue_save(tab, None).unwrap();
        held.recv_timeout(crate::test_support::timeout()).unwrap();
        release.send(Err(io::Error::other("read error"))).unwrap();
        finish_save(&mut worker);
        let message = worker.tab.screen.message.clone();
        assert!(message.contains("save is uncertain"), "{message}");
        look_twice(&mut worker);
        assert_eq!(worker.tab.screen.message, message);
        let warning = "Changed on disk; local edits preserved";
        assert_eq!(worker.tab.watch.warning.as_deref(), Some(warning));
        worker.action(Action::Insert("more ".into())).unwrap();
        look(&mut worker);
        assert_eq!(worker.tab.screen.message, warning);
        assert!(!worker.tab.screen.is_routine(), "the row says it first now");
        look(&mut worker);
        worker.action(Action::Insert("more ".into())).unwrap();
        look(&mut worker);
        assert_eq!(worker.tab.screen.message, warning);
        assert!(worker.tab.screen.is_routine(), "and then repeats it");
        shutdown(worker);
    }

    /// Save As leaves the changed file behind, and with it what was seen of it.
    #[test]
    fn save_as_forgets_the_change_of_the_old_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        worker.action(Action::Insert("new ".into())).unwrap();
        std::fs::write(&path, "changed outside").unwrap();
        look_twice(&mut worker);
        assert!(worker.tab.watch.confirmed);
        worker
            .queue_save(tab, Some(root.path().join("other")))
            .unwrap();
        finish_save(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        assert!(worker.tab.watch.warning.is_none());
        worker.poll_refreshes().unwrap();
        assert!(worker.monitor.as_ref().unwrap().preparing.is_none());
        look_twice(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        shutdown(worker);
    }

    /// So does a Save As while the old file is being read again: the refresh
    /// says nothing more, and ends.
    #[test]
    fn save_as_ends_a_refresh_of_the_old_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        endless(&mut worker, &path);
        worker
            .queue_save(tab, Some(root.path().join("other")))
            .unwrap();
        finish_save(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        end_refresh(&mut worker);
        assert_eq!(worker.tab.screen.message, "Saved");
        shutdown(worker);
    }

    /// A refresh that is given up takes its progress out of the row.
    #[test]
    fn progress_ends_with_its_refresh() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "text").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        for (warning, after) in [(None, READY), (Some(REFRESHING), REFRESHING)] {
            endless(&mut worker, &path);
            worker.tab.watch.confirmed = false;
            worker.tab.watch.warning = warning.map(Into::into);
            let monitor = worker.monitor.as_ref().unwrap();
            monitor.preparing.as_ref().unwrap().cancel.cancel();
            end_refresh(&mut worker);
            assert_eq!(worker.tab.screen.message, after);
            assert!(worker.tab.screen.is_routine());
        }
        shutdown(worker);
    }

    /// F02: view I/O after publication cannot leave a stale owner revision or broken Undo.
    #[test]
    fn failed_postcommit_render_keeps_authoritative_revision_and_history() {
        use crate::document::{FaultInjector, IoPoint};
        #[derive(Debug, Default)]
        struct ReadFault(AtomicBool);
        impl FaultInjector for ReadFault {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if point == IoPoint::Read && self.0.load(Ordering::Acquire) {
                    return Err(io::Error::other("injected view failure"));
                }
                Ok(())
            }
        }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "old text").unwrap();
        let faults = Arc::new(ReadFault::default());
        let (mut worker, _events) = crate::editor::recovery::tests::coordinator_with_storage(
            root.path(),
            None,
            Some(faults.clone()),
        );
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        std::fs::write(&path, "new text").unwrap();
        let mut candidate = prepared(&mut worker, document);
        let view = worker.refresh_view(tab).unwrap();
        let mapped = map_view(
            &mut candidate,
            view,
            worker.tab.input.value.clone(),
            &Cancellation::default(),
        )
        .unwrap();
        faults.0.store(true, Ordering::Release);
        worker
            .commit_refresh(tab, document, candidate, mapped)
            .unwrap();
        assert_eq!(worker.tab.info.as_ref().unwrap().revision.0, 1);
        assert!(worker.tab.view_retry.is_some());
        assert_eq!(worker.tab.undo_views.undoable(), 1);
        faults.0.store(false, Ordering::Release);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "old text"
        );
        worker.action(Action::Insert("usable ".into())).unwrap();
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "usable old text"
        );
        shutdown(worker);
    }

    fn prepared(worker: &mut Coordinator, document: DocumentId) -> document::PreparedRefresh {
        let task = match worker.call(Request::PrepareRefresh(document)).unwrap() {
            Response::RefreshTask(task) => task,
            _ => panic!("refresh task required"),
        };
        task.run(&Cancellation::default()).unwrap()
    }

    /// F04: retry deadlines grow to 30 seconds; explicit Retry bypasses the deadline.
    #[test]
    fn refresh_backoff_is_bounded_and_manual_retry_is_immediate() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "last good").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            let before = Instant::now();
            worker.refresh_failed(tab, Error::UnsupportedEncoding { offset: 0 });
            let after = Instant::now();
            let retry = worker.tab.watch.retry.unwrap();
            assert!(
                (before + Duration::from_secs(seconds)..=after + Duration::from_secs(seconds))
                    .contains(&retry)
            );
        }
        worker.retry_refresh(tab).unwrap();
        assert!(worker.tab.watch.retry.is_none());
        assert_eq!(worker.tab.watch.failures, 0);
        assert!(worker.monitor.as_ref().unwrap().due <= Instant::now());
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "last good"
        );
        shutdown(worker);
    }

    /// F02/F03: logical grapheme ordinals survive changed widths and tab expansion.
    #[test]
    fn refresh_maps_graphemes_instead_of_terminal_cells() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "界x\n\tend\n").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Right, false)))
            .unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        assert_eq!(worker.tab.screen.position.caret, 3);
        std::fs::write(&path, "abx\n end\n").unwrap();
        let prepared = prepared(&mut worker, document);
        worker.install_refresh(tab, document, prepared).unwrap();
        assert_eq!(worker.tab.screen.position.caret, 1);
        assert_eq!(worker.tab.screen.position.anchor, 1);
        let authoritative = worker.read_info(document).unwrap().revision;
        assert_eq!(worker.tab.info.as_ref().unwrap().revision, authoritative);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(worker.tab.screen.position.caret, 3);
        shutdown(worker);
    }

    /// A10: a refresh from disk changes the text under the carets, so only
    /// the primary is mapped and the others are dropped; Undo of the refresh
    /// brings the whole set back. A refresh that changes nothing keeps them.
    #[test]
    fn refresh_drops_the_other_carets_and_undo_restores_them() {
        use crate::text::Selections;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "one two\nthree\n").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        let at = |offset| Position {
            caret: offset,
            anchor: offset,
        };
        let (set, _) = Selections::normalized(&[at(1), at(5), at(9)], 1);
        worker.tab.set_selections(set.clone());
        // The file is rewritten with the same bytes: nothing to drop.
        std::fs::write(&path, "one two\nthree\n").unwrap();
        let same = prepared(&mut worker, document);
        worker.install_refresh(tab, document, same).unwrap();
        assert_eq!(worker.tab.selections(), set);
        // Different text: the primary is mapped and the others go.
        std::fs::write(&path, "ONE TWO!\nthree\n").unwrap();
        let changed = prepared(&mut worker, document);
        worker.install_refresh(tab, document, changed).unwrap();
        assert_eq!(worker.tab.selections(), Selections::from(at(5)));
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(worker.tab.selections(), set);
        shutdown(worker);
    }

    /// F02: an old foreground cancellation never disables an unattended background handoff.
    #[test]
    fn foreground_cancellation_does_not_poison_refresh() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "before").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        std::fs::write(&path, "after").unwrap();
        let prepared = prepared(&mut worker, document);
        worker.cancel.cancel();
        worker.install_refresh(tab, document, prepared).unwrap();
        assert_eq!(worker.tab.info.as_ref().unwrap().revision.0, 1);
        assert!(!worker.tab.screen.modified);
        assert!(worker.tab.screen.view.is_some());
        worker.begin();
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "after"
        );
        shutdown(worker);
    }

    /// F02: a newer delivered observation revokes a fully prepared older replacement.
    #[test]
    fn newer_observation_revokes_ready_old_generation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "original").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        std::fs::write(&path, "version A").unwrap();
        let observation_a = document::observe(&path).unwrap();
        let prepared = prepared(&mut worker, document);
        worker.tab.watch.observed = Some(observation_a.clone());
        worker.tab.watch.confirmed = true;
        worker.tab.watch.stable = Some(Instant::now());
        let (sender, inbox) = mpsc::sync_channel(1);
        let monitor = worker.monitor.as_mut().unwrap();
        monitor.inbox = inbox;
        monitor.due = Instant::now() + Duration::from_secs(3600);
        monitor.preparing = Some(Preparing {
            tab,
            document,
            path: path.clone(),
            revision: worker.tab.info.as_ref().unwrap().revision,
            observation: observation_a,
            cancel: Cancellation::default(),
            worker: None,
            ready: Some(prepared),
            progress: Arc::new(Mutex::new(Some(document::RefreshProgress {
                importing: false,
                completed: 4,
                total: 9,
            }))),
            said: None,
        });
        std::fs::write(&path, "version B").unwrap();
        sender
            .send(vec![Observation {
                target: Target {
                    tab,
                    document,
                    path: path.clone(),
                    files: None,
                    known: worker.tab.known_file(),
                    woke: None,
                },
                result: Ok(document::observe(&path).unwrap()),
            }])
            .unwrap();
        worker.poll_refreshes().unwrap();
        assert_eq!(worker.tab.screen.message, REFRESHING);
        assert!(worker.tab.screen.is_routine());
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "original"
        );
        assert!(worker.monitor.as_ref().unwrap().preparing.is_none());
        assert_eq!(
            worker.tab.watch.observed.as_ref(),
            Some(&document::observe(&path).unwrap())
        );
        shutdown(worker);
    }

    /// A clean tab that is about to take the file's new contents asks nothing
    /// of the user, so a notice of the window stays. A tab with edits does.
    #[test]
    fn a_disk_change_is_news_only_for_a_tab_with_edits() {
        for (edits, message) in [
            (false, "Changed on disk; refreshing"),
            (true, "Changed on disk; local edits preserved"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("named");
            std::fs::write(&path, "original").unwrap();
            let (mut worker, _events) = coordinator(root.path(), None);
            worker.open_and_switch(&path).unwrap();
            if edits {
                worker.action(Action::Insert("typed ".into())).unwrap();
            }
            std::fs::write(&path, "changed on disk").unwrap();
            let look = |worker: &mut Coordinator| {
                let target = Target {
                    tab: worker.tab.screen.tab.unwrap(),
                    document: worker.document().unwrap(),
                    path: path.clone(),
                    files: None,
                    known: worker.tab.known_file(),
                    woke: None,
                };
                let result = Ok(document::observe(&path).unwrap());
                let (sender, inbox) = mpsc::sync_channel(1);
                let monitor = worker.monitor.as_mut().unwrap();
                monitor.inbox = inbox;
                monitor.due = Instant::now() + Duration::from_secs(3600);
                sender.send(vec![Observation { target, result }]).unwrap();
                worker.poll_refreshes().unwrap();
            };
            look(&mut worker);
            assert_eq!(worker.tab.screen.message, message);
            assert_eq!(worker.tab.screen.is_routine(), !edits);
            // The next look says it again over what an edit or a copy said, but
            // it is not new. After the file was well, it is.
            for (between, well) in [
                ("Ready", false),
                ("Copied internally", false),
                ("Ready", true),
            ] {
                worker.tab.screen.message = between.into();
                if well {
                    worker.tab.watch.warning = None;
                }
                look(&mut worker);
                assert_eq!(worker.tab.screen.message, message);
                assert_eq!(worker.tab.screen.is_routine(), !(edits && well));
            }
            // So are a failed refresh, and one that fails again.
            for routine in [false, true] {
                worker.tab.screen.message = "Ready".into();
                let tab = worker.tab.screen.tab.unwrap();
                worker.refresh_failed(tab, Error::ReadOnly);
                let failed = &worker.tab.screen;
                assert!(failed.message.starts_with("File refresh failed: "));
                assert_eq!(failed.is_routine(), routine);
            }
            shutdown(worker);
        }
    }

    /// View history is pruned with storage history, and a budget reset clears it.
    #[test]
    fn refresh_keeps_view_history_aligned_with_pruned_and_reset_storage() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "first").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        for next in ["second", "third"] {
            std::fs::write(&path, next).unwrap();
            let candidate = prepared(&mut worker, document);
            worker.install_refresh(tab, document, candidate).unwrap();
        }
        assert_eq!(worker.tab.screen.message, "Refreshed from disk");
        assert!(worker.tab.screen.is_routine());
        assert_eq!(worker.tab.undo_views.undoable(), 1);
        std::fs::write(&path, "x".repeat(70 << 10)).unwrap();
        let candidate = prepared(&mut worker, document);
        worker.install_refresh(tab, document, candidate).unwrap();
        std::fs::write(&path, "small").unwrap();
        let candidate = prepared(&mut worker, document);
        worker.install_refresh(tab, document, candidate).unwrap();
        assert_eq!(
            worker.tab.screen.message,
            "Refreshed from disk; previous contents exceeded the undo limit"
        );
        assert!(!worker.tab.screen.is_routine(), "undo is lost");
        assert_eq!(worker.tab.undo_views.undoable(), 0);
        shutdown(worker);
    }

    /// A change to the file's metadata only updates the baseline and adds no
    /// undo step; a refresh that shortens the file below the caret clamps
    /// the caret and view; a refresh to an empty file leaves an empty,
    /// usable document; Retry on a tab with local edits explains why it
    /// does not refresh.
    #[test]
    fn refresh_reports_baseline_updates_and_clamps_the_view() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        let lines = "line\n".repeat(200);
        std::fs::write(&path, &lines).unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        // Metadata only: same bytes, a later modification time.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        drop(file);
        let candidate = prepared(&mut worker, document);
        worker.install_refresh(tab, document, candidate).unwrap();
        assert_eq!(worker.tab.screen.message, "Disk baseline updated");
        assert!(worker.tab.screen.is_routine());
        assert_eq!(worker.tab.undo_views.undoable(), 0);
        // The caret on the last line; the file shrinks to one short line.
        worker
            .action(Action::Command(Command::Move(Movement::Finish, false)))
            .unwrap();
        assert_eq!(worker.tab.screen.position.caret, lines.len() as u64);
        assert!(worker.tab.top > 0, "the view follows the caret");
        std::fs::write(&path, "x").unwrap();
        let candidate = prepared(&mut worker, document);
        worker.install_refresh(tab, document, candidate).unwrap();
        assert_eq!(worker.tab.screen.message, "Refreshed from disk");
        assert!(worker.tab.screen.position.caret <= 1);
        assert!(worker.tab.screen.position.anchor <= 1);
        assert_eq!(worker.tab.top, 0);
        // An empty file.
        std::fs::write(&path, "").unwrap();
        let candidate = prepared(&mut worker, document);
        worker.install_refresh(tab, document, candidate).unwrap();
        assert_eq!(worker.tab.screen.position, Position::default());
        worker.action(Action::Insert("typed".into())).unwrap();
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "typed"
        );
        // Local edits: Retry explains instead of refreshing.
        worker.retry_refresh(tab).unwrap();
        assert_eq!(
            worker.tab.screen.message,
            "Local edits prevent refresh; use Save As or close/reopen"
        );
        shutdown(worker);
    }

    /// F02: navigation while copying is mapped from the latest acknowledged view.
    #[test]
    fn mapping_uses_navigation_after_preparation_started() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("named");
        std::fs::write(&path, "界xy\nsecond\nthird").unwrap();
        let (mut worker, _events) = coordinator(root.path(), None);
        worker.open_and_switch(&path).unwrap();
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.document().unwrap();
        std::fs::write(&path, "abc\nchanged\nthird").unwrap();
        let prepared = prepared(&mut worker, document);
        worker
            .action(Action::Command(Command::Move(Movement::Right, false)))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Right, true)))
            .unwrap();
        worker.action(Action::Scroll(1, 0)).unwrap();
        let top = worker.tab.top;
        worker.install_refresh(tab, document, prepared).unwrap();
        assert_eq!(
            worker.tab.screen.position,
            Position {
                caret: 2,
                anchor: 1
            }
        );
        assert_eq!(worker.tab.top, top);
        shutdown(worker);
    }
}
