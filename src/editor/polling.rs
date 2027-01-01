//! Polling and Refresh of remote tabs.
//!
//! A remote tab first downloads through its [`LiveTab`] reader. Once that
//! download stops, the tab may be checked again: on a timer while its Poll
//! toggle is on, or once when the user asks for Refresh. A check is a
//! conditional GET ([`stream::Source::Check`]) that reads the whole body into
//! a fresh capture before anything is shown:
//!
//! - `304 Not Modified`, or a body whose keyed digest matches the text shown,
//!   leaves the tab untouched.
//! - A changed body replaces the text in one step. The view keeps its top
//!   line number (clamped), the selection is cleared, and search results for
//!   the tab are dropped.
//! - A failure keeps the old text and records why.
//!
//! The delay counts from the moment the previous check (or the first
//! download) finished, so a tab never has more than one request in flight.
//! A check holds one of the four live-source slots only while it runs; when
//! none is free the tab waits and shows that it is waiting.
//!
//! [`RemoteSettings`] carries the Settings values in force. The Poll
//! setting is a master switch: turning it off turns Poll off in every tab,
//! turning it on changes no open tab, and new tabs start with Poll on only
//! while it is on.
//!
//! After every complete download and every changed check, the text shown is
//! saved as the tab's cached body (see `shared::remote_cache`). A tab
//! restored after a restart shows that copy with Poll off until Refresh or
//! Poll is used.

use super::shared::remote_cache::CacheSave;
use super::*;
use crate::recovery::catalog::{RemoteDetails, RemoteRow};
use crate::remote::{Fetched, Policy, Status, Url, Validators};
use crate::stream::{self, Phase, Source};
use std::time::{SystemTime, UNIX_EPOCH};

/// The Remote settings the coordinator applies to every remote tab.
#[derive(Clone, Debug)]
pub(crate) struct RemoteSettings {
    /// Checked at the start of every check, like an open.
    pub policy: Arc<Policy>,
    /// The Poll remote tabs master switch.
    pub poll: bool,
    /// Time from the end of one check to the start of the next.
    pub delay: Duration,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        let values = crate::settings::Values::default();
        Self {
            policy: Arc::new(Policy::default()),
            poll: values.flag(crate::settings::Flag::PollEnabled),
            delay: values.poll_delay(),
        }
    }
}

/// What a tab is doing between checks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Activity {
    /// No check is running or due.
    #[default]
    Idle,
    /// A check is running.
    Checking,
    /// A check is due but every live slot is busy.
    Waiting,
}

/// How the most recent check ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    /// The body changed and replaced the text.
    Updated,
    /// `304`, or a body identical to the text shown.
    Unchanged,
    /// The check failed; the text shown is from an earlier download.
    Failed(String),
}

/// Polling state shown in the status bar, the tab controls, and Tab Details.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PollStatus {
    /// This tab's Poll toggle.
    pub enabled: bool,
    /// Whether a check is running, waiting for a slot, or neither.
    pub activity: Activity,
    /// Local time and outcome of the most recent check.
    pub last: Option<(String, Outcome)>,
    /// Local time of the next scheduled check, while one is scheduled.
    pub next: Option<String>,
    /// The delay in force, in seconds.
    pub delay: u64,
    /// `YYYY-MM-DD HH:MM` the cached copy shown was saved, for a tab
    /// restored after a restart that has not been refreshed yet.
    pub cached: Option<String>,
    /// Why the last attempt to save the cached body failed, if it did.
    pub cache_error: Option<String>,
}

impl PollStatus {
    /// Lines describing polling for Tab Details: toggle and delay, the last
    /// check, the next one, and the cached copy shown, if any.
    pub(crate) fn details(&self) -> String {
        let state = match (self.enabled, self.activity) {
            (_, Activity::Checking) => "checking now",
            (_, Activity::Waiting) => "waiting for a free live slot",
            (true, Activity::Idle) => "on",
            (false, Activity::Idle) => "off",
        };
        let mut text = format!("Poll: {state}; delay {} s", self.delay);
        if let Some((time, outcome)) = &self.last {
            let outcome = match outcome {
                Outcome::Updated => "updated".into(),
                Outcome::Unchanged => "unchanged".into(),
                Outcome::Failed(reason) => format!("failed: {}", crate::text::safe(reason)),
            };
            text.push_str(&format!("\nLast check: {time}, {outcome}"));
        }
        if let Some(next) = &self.next {
            text.push_str(&format!("\nNext check: {next}"));
        }
        if let Some(saved) = &self.cached {
            text.push_str(&format!("\nShowing the cached copy saved {saved}"));
        }
        if let Some(error) = &self.cache_error {
            text.push_str(&format!(
                "\nCached copy not saved: {}",
                crate::text::safe(error)
            ));
        }
        text
    }
}

/// A check in flight and what it has published so far.
struct Check {
    /// The [`Source::Check`] reader; dropping it cancels the request.
    reader: stream::Reader,
    /// The complete body, published only once it has all arrived.
    snapshot: Option<Snapshot>,
    /// Response details, including the new validators.
    fetched: Option<Fetched>,
    /// Keyed digest of the body, compared with the text shown.
    digest: Option<u64>,
}

/// Coordinator-side polling state of one remote tab.
pub(super) struct RemotePoll {
    /// This tab's Poll toggle.
    pub(super) enabled: bool,
    /// The check in flight, if any.
    check: Option<Check>,
    /// A check is due but no live slot was free.
    waiting: bool,
    /// Refresh asked for one check as soon as possible.
    requested: bool,
    /// When the last check, or the first download, finished.
    finished: Option<Instant>,
    /// Validators of the text shown.
    pub(super) validators: Validators,
    /// Digest of the text shown, when known.
    pub(super) digest: Option<u64>,
    /// Use proxy environment variables, as the first request did.
    env_proxy: bool,
    /// Local time and outcome of the last check.
    last: Option<(String, Outcome)>,
    /// When the cached copy shown was saved, until the first check.
    cached: Option<String>,
    /// The cached body being written, and whether newer text is waiting.
    pub(super) save: Option<CacheSave>,
    save_again: bool,
    /// Why the last cache write failed, shown in Tab Details.
    cache_error: Option<String>,
}

impl RemotePoll {
    /// State for a tab whose first download is still running.
    pub(super) fn new(enabled: bool, env_proxy: bool) -> Self {
        Self {
            enabled,
            check: None,
            waiting: false,
            requested: false,
            finished: None,
            validators: Validators::default(),
            digest: None,
            env_proxy,
            last: None,
            cached: None,
            save: None,
            save_again: false,
            cache_error: None,
        }
    }

    /// State for a tab restored from its cached copy, ready for Refresh.
    ///
    /// Like a first download, the cache read must end before any check.
    pub(super) fn restored(saved: String, validators: Validators) -> Self {
        Self {
            validators,
            cached: Some(saved),
            ..Self::new(false, true)
        }
    }

    /// Whether the tab shows a cached copy from before a restart.
    pub(super) fn is_restored(&self) -> bool {
        self.cached.is_some()
    }

    /// Whether a check is running or waiting for a slot.
    fn busy(&self) -> bool {
        self.check.is_some() || self.waiting
    }

    /// When the next timed check is due, if one is scheduled.
    fn due(&self, settings: &RemoteSettings) -> Option<Instant> {
        if !(self.enabled && settings.poll) || self.check.is_some() {
            return None;
        }
        self.finished.map(|finished| finished + settings.delay)
    }

    /// The first download stopped: start timing the next check from now.
    pub(super) fn first_download_ended(&mut self, digest: Option<u64>) {
        self.finished = Some(Instant::now());
        self.digest = digest;
    }

    fn status(&self, settings: &RemoteSettings, now: Instant) -> PollStatus {
        let next = self.due(settings).map(|due| {
            crate::clock::time_of_day(SystemTime::now() + due.saturating_duration_since(now))
        });
        PollStatus {
            enabled: self.enabled,
            activity: if self.check.is_some() {
                Activity::Checking
            } else if self.waiting {
                Activity::Waiting
            } else {
                Activity::Idle
            },
            last: self.last.clone(),
            next,
            delay: settings.delay.as_secs(),
            cached: self.cached.clone(),
            cache_error: self.cache_error.clone(),
        }
    }
}

impl Coordinator {
    /// Apply new Remote settings to every remote tab.
    ///
    /// Turning the master switch off turns Poll off in every tab; a delay
    /// change reschedules pending checks from their last finish time.
    pub(super) fn apply_remote_settings(&mut self, settings: RemoteSettings) {
        let switched_off = self.remote.poll && !settings.poll;
        self.remote = settings;
        for id in self.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() {
            if let Some(poll) = self.remote_poll_mut(id) {
                if switched_off {
                    poll.enabled = false;
                    poll.waiting &= poll.requested;
                }
                self.publish_poll(id);
            }
        }
    }

    pub(super) fn remote_poll_mut(&mut self, id: TabId) -> Option<&mut RemotePoll> {
        self.state_mut(id)?.live.as_mut()?.poll.as_deref_mut()
    }

    /// Copy one tab's polling state to its screen status and status text.
    pub(super) fn publish_poll(&mut self, id: TabId) {
        let settings = self.remote.clone();
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let Some(poll) = state.live.as_ref().and_then(|live| live.poll.as_deref()) else {
            return;
        };
        let status = poll.status(&settings, Instant::now());
        if let Some(stream) = &mut state.screen.stream {
            stream.poll = Some(status);
        }
        state.describe_stream();
    }

    /// Flip one tab's Poll toggle. Refused while the master switch is off.
    pub(super) fn toggle_poll(&mut self, id: TabId) {
        let master = self.remote.poll;
        let Some(poll) = self.remote_poll_mut(id) else {
            return;
        };
        if !master && !poll.enabled {
            if let Some(state) = self.state_mut(id) {
                state.screen.message = POLL_OFF.into();
            }
            return;
        }
        poll.enabled = !poll.enabled;
        if !poll.enabled && !poll.requested {
            poll.waiting = false;
        }
        self.publish_poll(id);
    }

    /// Ask for one check now. Ignored while a check runs or waits.
    pub(super) fn refresh_remote(&mut self, id: TabId) {
        let Some(poll) = self.remote_poll_mut(id) else {
            return;
        };
        if poll.busy() || poll.finished.is_none() {
            if let Some(state) = self.state_mut(id) {
                state.screen.message = CHECK_RUNNING.into();
            }
            return;
        }
        poll.requested = true;
        self.publish_poll(id);
    }

    /// Start due checks and apply finished ones. Returns whether anything changed.
    pub(super) fn poll_remote(&mut self) -> Result<bool, Error> {
        // Once Quit is ready, nothing new may start or replace text.
        if self.quit_ready {
            return Ok(false);
        }
        let mut changed = false;
        let now = Instant::now();
        for id in self.tabs_in_use() {
            let live = self.state(id).and_then(|state| state.live.as_ref());
            if live.is_none_or(|live| live.poll.is_none()) {
                continue;
            }
            // A search holding this tab's text sees no replacement until it ends.
            if !self.search.holds_stream(id) {
                changed |= self.receive_check(id)?;
            }
            changed |= self.start_due_check(id, now);
            changed |= self.receive_cache_save(id);
        }
        Ok(changed)
    }

    /// Save the text shown as tab `id`'s cached body, now or once the write
    /// in progress ends.
    pub(super) fn save_remote_cache(&mut self, id: TabId) {
        let Some(poll) = self.remote_poll_mut(id) else {
            return;
        };
        if poll.save.is_some() {
            poll.save_again = true;
            return;
        }
        poll.save_again = false;
        let Some(details) = self.cache_details(id) else {
            return;
        };
        let Some(snapshot) = self
            .state(id)
            .and_then(|state| state.live.as_ref())
            .and_then(|live| live.snapshot.as_ref())
        else {
            return;
        };
        let result = self.start_cache_save(id, snapshot, details);
        let Some(poll) = self.remote_poll_mut(id) else {
            return;
        };
        match result {
            Ok(save) => poll.save = save,
            Err(error) => poll.cache_error = Some(error.to_string()),
        }
    }

    /// Finish every cache write in progress, including one for text that
    /// arrived during a write, so Quit knows which tabs will come back.
    pub(super) fn flush_cache_saves(&mut self) {
        for id in self.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() {
            // A second round covers text that arrived during the first write.
            for _ in 0..2 {
                let Some(save) = self.remote_poll_mut(id).and_then(|poll| poll.save.take()) else {
                    break;
                };
                let error = self.finish_cache_save(id, save);
                let Some(poll) = self.remote_poll_mut(id) else {
                    break;
                };
                poll.cache_error = error;
                if poll.save_again {
                    self.save_remote_cache(id);
                }
            }
            self.publish_poll(id);
        }
    }

    /// Response details of the text shown, stored with its cached body.
    fn cache_details(&self, id: TabId) -> Option<RemoteDetails> {
        let state = self.state(id)?;
        let remote = state.screen.stream.as_ref()?.remote.as_ref()?;
        let fetched = remote.fetched.as_ref()?;
        let poll = state.live.as_ref()?.poll.as_deref()?;
        let saved = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        // Long headers are not worth keeping; the next check simply sends none.
        let short = |text: &Option<String>| text.clone().filter(|text| text.len() <= 1024);
        Some(RemoteDetails {
            saved,
            final_url: fetched.final_url.to_string(),
            content_type: short(&fetched.content_type),
            etag: short(&poll.validators.etag),
            last_modified: short(&poll.validators.last_modified),
        })
    }

    /// Publish a finished cache write, then start the next one if newer
    /// text arrived meanwhile. Returns whether anything changed.
    fn receive_cache_save(&mut self, id: TabId) -> bool {
        let Some(poll) = self.remote_poll_mut(id) else {
            return false;
        };
        if !poll.save.as_ref().is_some_and(CacheSave::is_finished) {
            return false;
        }
        let save = poll.save.take().expect("finished save");
        let again = poll.save_again;
        let error = self.finish_cache_save(id, save);
        if let Some(poll) = self.remote_poll_mut(id) {
            poll.cache_error = error;
        }
        if again {
            self.save_remote_cache(id);
        }
        self.publish_poll(id);
        true
    }

    /// Show remote tab `id`, adopted from a window that exited, from its
    /// cached body: Poll is off and nothing is fetched until Refresh.
    pub(super) fn restore_remote(&mut self, id: TabId, remote: &RemoteRow) -> Result<(), Error> {
        let cache = remote.cache.as_ref().ok_or(Error::CorruptStorage)?;
        let path = self.remote_cache_path(remote).ok_or(Error::Closed)?;
        let requested = Url::parse(&remote.url).map_err(|_| Error::CorruptStorage)?;
        let details = &cache.details;
        let final_url = Url::parse(&details.final_url).unwrap_or_else(|_| requested.clone());
        let validators = Validators {
            etag: details.etag.clone(),
            last_modified: details.last_modified.clone(),
            origin: Some(final_url.origin()),
        };
        let saved = crate::clock::date_minute(UNIX_EPOCH + Duration::from_secs(details.saved));
        // Mark the window as streamed before the capture thread exists, as
        // for every other source, so an exit that reads the flag meanwhile
        // still runs the bounded stream cleanup.
        self.view_cancel.streamed.store(true, Ordering::Release);
        let reader = stream::Reader::spawn(
            Source::Cached(path),
            self.service.captures(),
            &self.reader_slots,
            &self.capture_threads,
        )?;
        self.label_tab(id, Arc::from(requested.label()));
        let config = self.syntax.config();
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        state.capability = crate::search::Capability::ReadOnly;
        state.input.read_only.store(true, Ordering::Release);
        state.screen.can_replace = false;
        state.screen.loading = true;
        state.screen.stream = Some(StreamStatus {
            following: false,
            phase: "Opening cached copy",
            remote: Some(Arc::new(Status {
                requested,
                fetched: Some(Fetched {
                    final_url,
                    hops: Vec::new(),
                    status: 200,
                    content_type: details.content_type.clone(),
                    validators: validators.clone(),
                    unverified: Vec::new(),
                    cached: true,
                }),
            })),
            ..StreamStatus::default()
        });
        state.live = Some(super::streams::LiveTab::new(
            reader,
            Some(Box::new(RemotePoll::restored(saved, validators))),
        ));
        state.resolve_syntax(&config);
        self.publish_poll(id);
        Ok(())
    }

    /// Start the tab's check if one is due and a live slot is free.
    fn start_due_check(&mut self, id: TabId, now: Instant) -> bool {
        // A local copy in progress must match the text shown; checks wait.
        if self.copying_remote(id) {
            return false;
        }
        let settings = self.remote.clone();
        let url = self
            .state(id)
            .and_then(|state| state.screen.stream.as_ref())
            .and_then(|stream| stream.remote.as_ref())
            .map(|remote| remote.requested.clone());
        let captures = self.service.captures();
        let slots = self.reader_slots.clone();
        let threads = self.capture_threads.clone();
        let Some(poll) = self.remote_poll_mut(id) else {
            return false;
        };
        let due = poll.check.is_none()
            && poll.finished.is_some()
            && (poll.requested || poll.due(&settings).is_some_and(|due| now >= due));
        if !due {
            return false;
        }
        let Some(url) = url else {
            return false;
        };
        let request = crate::remote::Request {
            url,
            policy: settings.policy.clone(),
            env_proxy: poll.env_proxy,
            validators: poll.validators.clone(),
        };
        let was_waiting = poll.waiting;
        match stream::Reader::spawn(Source::Check(Box::new(request)), captures, &slots, &threads) {
            Ok(reader) => {
                poll.check = Some(Check {
                    reader,
                    snapshot: None,
                    fetched: None,
                    digest: None,
                });
                poll.waiting = false;
                poll.requested = false;
            }
            Err(Error::ResourceLimit(_)) => {
                poll.waiting = true;
                if was_waiting {
                    return false;
                }
            }
            Err(error) => {
                poll.requested = false;
                poll.waiting = false;
                poll.finished = Some(Instant::now());
                poll.last = Some((clock_now(), Outcome::Failed(error.to_string())));
            }
        }
        self.publish_poll(id);
        true
    }

    /// Collect what the tab's running check published; apply it once it ends.
    fn receive_check(&mut self, id: TabId) -> Result<bool, Error> {
        let Some(poll) = self.remote_poll_mut(id) else {
            return Ok(false);
        };
        let Some(check) = &mut poll.check else {
            return Ok(false);
        };
        let update = check.reader.latest();
        if let Some(snapshot) = update.snapshot {
            check.snapshot = Some(snapshot);
        }
        if let Some(fetched) = update.remote {
            check.fetched = Some(fetched);
        }
        if update.digest.is_some() {
            check.digest = update.digest;
        }
        let Some(phase) = update.phase else {
            return Ok(false);
        };
        let outcome = match phase {
            Phase::Downloaded => None,
            Phase::Unchanged => Some(Outcome::Unchanged),
            Phase::CheckFailed(reason) | Phase::Failed(reason) | Phase::OpenFailed(reason) => {
                Some(Outcome::Failed(reason))
            }
            // A check publishes no progress; anything else is not terminal.
            _ => return Ok(false),
        };
        let check = poll.check.take().expect("check in flight");
        poll.finished = Some(Instant::now());
        poll.cached = None;
        let outcome = match outcome {
            Some(Outcome::Unchanged) => {
                if let Some(fetched) = check.fetched {
                    poll.validators = fetched.validators.clone();
                    self.note_not_modified(id, fetched);
                }
                Outcome::Unchanged
            }
            Some(failed) => failed,
            None => {
                let Some(snapshot) = check.snapshot else {
                    return Err(Error::CorruptStorage);
                };
                let fetched = check.fetched;
                if let Some(fetched) = &fetched {
                    poll.validators = fetched.validators.clone();
                }
                let shown = self
                    .state(id)
                    .and_then(|state| state.live.as_ref())
                    .and_then(|live| live.snapshot.as_ref())
                    .map(Snapshot::len);
                let poll = self.remote_poll_mut(id).expect("polled tab");
                let same = check.digest.is_some()
                    && check.digest == poll.digest
                    && shown == Some(snapshot.len());
                poll.digest = check.digest;
                if let Some(fetched) = fetched {
                    self.set_fetched(id, fetched);
                }
                if same {
                    Outcome::Unchanged
                } else {
                    self.replace_extent(id, snapshot)?;
                    self.save_remote_cache(id);
                    Outcome::Updated
                }
            }
        };
        if let Some(poll) = self.remote_poll_mut(id) {
            poll.last = Some((clock_now(), outcome));
        }
        self.publish_poll(id);
        if self.tab.screen.tab == Some(id) && self.tab.screen.document.is_some() {
            self.layout(false)?;
        }
        Ok(true)
    }

    /// Record how a `304` check connected, keeping the shown body's details.
    ///
    /// The text shown is unchanged, so its Content-Type and final URL stay.
    /// The check did connect, so a restored copy is no longer "not checked",
    /// and any host it reached without verifying its certificate is added
    /// to the unverified hosts: an earlier warning is kept, a new one shown.
    fn note_not_modified(&mut self, id: TabId, check: Fetched) {
        let Some(remote) = self
            .state_mut(id)
            .and_then(|state| state.screen.stream.as_mut())
            .and_then(|stream| stream.remote.as_mut())
        else {
            return;
        };
        let remote = Arc::make_mut(remote);
        let Some(shown) = remote.fetched.as_mut() else {
            remote.fetched = Some(check);
            return;
        };
        shown.cached = false;
        shown.validators = check.validators;
        for host in check.unverified {
            if !shown.unverified.contains(&host) {
                shown.unverified.push(host);
            }
        }
    }

    /// Show a check's response details and re-detect the language.
    fn set_fetched(&mut self, id: TabId, fetched: Fetched) {
        let config = self.syntax.config();
        if let Some(state) = self.state_mut(id) {
            if let Some(remote) = state
                .screen
                .stream
                .as_mut()
                .and_then(|stream| stream.remote.as_mut())
            {
                Arc::make_mut(remote).fetched = Some(fetched);
            }
            state.resolve_syntax(&config);
        }
    }

    /// Replace a remote tab's text with a completed check's snapshot.
    ///
    /// The view keeps its top line number, clamped to the new text, with the
    /// caret at the start of that line and no selection.
    fn replace_extent(&mut self, id: TabId, snapshot: Snapshot) -> Result<(), Error> {
        let active = self.tab.screen.tab == Some(id);
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        let live = state.live.as_mut().ok_or(Error::Closed)?;
        let len = snapshot.len();
        let lines = snapshot.line_count();
        let top = state.top.min(lines.saturating_sub(1));
        let caret = Text::new(&snapshot, &Cancellation::default())
            .line_bounds(top)
            .map_or(0, |(start, _)| start);
        live.syntax_due = Instant::now();
        live.parked_checkpoints = Checkpoints::default();
        if let Some(status) = &mut state.screen.stream {
            status.retained = len + u64::from(snapshot.format().bom) * 3;
            status.unseen = false;
            // A complete body supersedes an earlier failed or partial read.
            status.phase = "Downloaded";
            status.stopped = true;
            status.detail = None;
            status.boundary = None;
        }
        state.top = top;
        state.preferred = None;
        // The body of `TabState::single`; `live` still borrows `state`.
        state.screen.extra = Arc::default();
        state.whole_word = false;
        state.preferred_all.clear();
        state.screen.position.move_to(caret, false);
        state.screen.document = Some(snapshot.document());
        state.screen.loading = false;
        state.screen.view = None;
        state.screen.syntax_projection = None;
        state.info = Some(DocumentInfo {
            revision: snapshot.revision(),
            dirty: false,
            len,
            lines,
            path: state.screen.path.clone(),
            content_id: 0,
            history: 0,
            history_begin: 0,
            compaction_pending: false,
            file_observation: None,
            changed_meanwhile: false,
        });
        live.snapshot = Some(snapshot);
        if !active {
            state.parked_cursor = live.parked_cursor(caret);
        } else {
            self.cache = Checkpoints::default();
        }
        // Results and highlights for the old text no longer apply.
        self.search.stream_promoted(id);
        Ok(())
    }
}

/// Shown when a tab's Poll is turned on while the master switch is off.
pub(crate) const POLL_OFF: &str = "Polling is off (Settings > Remote)";
/// Shown when Refresh is asked for while a check is running or waiting.
pub(crate) const CHECK_RUNNING: &str = "Check already running";

fn clock_now() -> String {
    crate::clock::time_of_day(SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editor::shared::MoveRequest,
        recovery::Id,
        remote::{
            Request, Url,
            test_server::{Route, Seen, Server},
        },
    };
    use std::sync::atomic::AtomicU64;

    /// A server whose `/feed.txt` returns `version N` with ETag `"N"` and
    /// answers `304` to a matching `If-None-Match`.
    fn versioned() -> (Server, Arc<AtomicU64>) {
        let version = Arc::new(AtomicU64::new(1));
        let current = version.clone();
        let server = Server::scripted(move |seen: &Seen| {
            let version = current.load(Ordering::Acquire);
            let tag = format!("\"{version}\"");
            if seen.header("if-none-match") == Some(tag.as_str()) {
                return Route::status(&seen.target, 304);
            }
            let mut route = Route::ok(
                &seen.target,
                Some("text/plain"),
                format!("line one\nversion {version}\n").as_bytes(),
            );
            route.headers.push(("ETag".into(), tag));
            route
        });
        (server, version)
    }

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

    /// A coordinator polling every `delay`, with one remote tab of `target`.
    fn open(server: &Server, target: &str, poll: bool, delay: Duration) -> (Coordinator, TabId) {
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        owner.apply_remote_settings(RemoteSettings {
            policy: policy(),
            poll,
            delay,
        });
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", target)).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        wait(&mut owner, "first download", |owner| {
            status(owner, tab).is_some_and(|status| status.stopped)
        });
        (owner, tab)
    }

    fn status(owner: &Coordinator, tab: TabId) -> Option<StreamStatus> {
        owner.state(tab)?.screen.stream.clone()
    }

    fn poll_status(owner: &Coordinator, tab: TabId) -> PollStatus {
        status(owner, tab).unwrap().poll.unwrap()
    }

    fn text(owner: &Coordinator, tab: TabId) -> String {
        let snapshot = owner
            .state(tab)
            .and_then(|state| state.live.as_ref())
            .and_then(|live| live.snapshot.as_ref())
            .unwrap();
        snapshot
            .read_window(document::ByteOffset(0), snapshot.len() as usize)
            .unwrap()
            .text()
            .to_owned()
    }

    fn document(owner: &Coordinator, tab: TabId) -> DocumentId {
        owner.state(tab).unwrap().screen.document.unwrap()
    }

    /// Drive the coordinator's background polling until `done` holds.
    fn wait(owner: &mut Coordinator, what: &str, done: impl Fn(&Coordinator) -> bool) {
        let end = crate::test_support::deadline();
        while !done(owner) {
            owner.poll_streams().unwrap();
            owner.poll_remote().unwrap();
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn last_outcome(owner: &Coordinator, tab: TabId) -> Option<Outcome> {
        poll_status(owner, tab).last.map(|(_, outcome)| outcome)
    }

    /// A changed body replaces the text; `304` and an identical body keep it.
    #[test]
    fn checks_replace_changed_text_and_keep_unchanged_text() {
        let (server, version) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", true, Duration::from_millis(20));
        assert_eq!(text(&owner, tab), "line one\nversion 1\n");
        assert!(
            poll_status(&owner, tab).enabled,
            "new tabs follow the master switch"
        );
        let first = document(&owner, tab);
        owner.tab.screen.position.move_to(3, true);
        owner.tab.top = 1;
        // Two more carets: an unchanged check keeps them, an update drops
        // them, because they would point into text that is gone.
        let other = |offset| Position {
            caret: offset,
            anchor: offset,
        };
        owner.tab.screen.extra = Arc::from([other(10), other(14)]);

        wait(&mut owner, "a 304", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Unchanged)
        });
        assert_eq!(document(&owner, tab), first, "304 keeps the text");
        assert_eq!(owner.tab.screen.extra.len(), 2, "and the other carets");
        assert!(owner.tab.screen.message.starts_with("Remote | Checked "));
        assert_eq!(owner.tab.screen.routine, owner.tab.screen.message);
        assert!(
            owner
                .tab
                .screen
                .message
                .ends_with(" · unchanged · 19 bytes · read-only")
        );

        version.store(22, Ordering::Release);
        wait(&mut owner, "an update", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Updated)
        });
        assert_eq!(text(&owner, tab), "line one\nversion 22\n");
        assert_ne!(document(&owner, tab), first);
        assert!(owner.tab.screen.extra.is_empty(), "new text: one caret");
        let position = owner.tab.screen.position;
        assert_eq!(
            position.selection(),
            9..9,
            "selection cleared at the kept top line"
        );
        assert_eq!(owner.tab.top, 1);
        assert!(
            owner.tab.screen.message.starts_with("Remote | Updated "),
            "{}",
            owner.tab.screen.message
        );
        assert_eq!(status(&owner, tab).unwrap().retained, 20);
        let requests = server.requests();
        assert!(
            requests[1..]
                .iter()
                .all(|seen| seen.header("if-none-match").is_some())
        );
    }

    /// The status warning follows the text shown: it appears when a body
    /// arrived through a skipped certificate, survives an unchanged check,
    /// clears when a verified body replaces the text, and does not return
    /// when a later check fails because the skip was turned off.
    #[test]
    fn certificate_warning_follows_the_text_shown() {
        let target = Server::https(vec![Route::ok("/x", Some("text/plain"), b"first\n")]);
        let location = target.url("localhost", "/x");
        let direct = Arc::new(AtomicU64::new(0));
        let mode = direct.clone();
        let feed = Server::scripted(move |seen: &Seen| {
            if mode.load(Ordering::Acquire) == 0 {
                Route::redirect(&seen.target, 302, &location)
            } else {
                Route::ok(&seen.target, Some("text/plain"), b"second\n")
            }
        });
        let skipping = |skip: bool| {
            Arc::new(Policy {
                domains: vec!["127.0.0.1".into(), "localhost".into()],
                skip_verification: skip,
                skip_domains: vec!["localhost".into()],
                ..(*policy()).clone()
            })
        };
        let mut owner = super::super::tests::coordinator(OpenOptions::default());
        owner.apply_remote_settings(RemoteSettings {
            policy: skipping(true),
            poll: false,
            delay: Duration::from_secs(60),
        });
        let request = Request {
            url: Url::parse(&feed.url("127.0.0.1", "/feed")).unwrap(),
            policy: skipping(true),
            env_proxy: false,
            validators: Validators::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        wait(&mut owner, "first download", |owner| {
            status(owner, tab).is_some_and(|status| status.stopped)
        });
        let message = |owner: &Coordinator| owner.tab.screen.message.clone();
        assert_eq!(text(&owner, tab), "first\n");
        assert_eq!(
            message(&owner),
            "Remote | Certificate not verified | Downloaded · 6 bytes · read-only"
        );
        let details = status(&owner, tab).unwrap().remote.unwrap().details();
        assert!(details.contains("(certificate not verified)"), "{details}");
        assert!(details.contains("Certificate: Not verified"), "{details}");

        let check = |owner: &mut Coordinator, expected: Outcome| {
            let before = feed.requests().len();
            owner.refresh_remote(tab);
            wait(owner, "a check", |owner| {
                feed.requests().len() > before
                    && poll_status(owner, tab).activity == Activity::Idle
                    && last_outcome(owner, tab).is_some()
            });
            let outcome = last_outcome(owner, tab).unwrap();
            assert!(
                std::mem::discriminant(&outcome) == std::mem::discriminant(&expected),
                "{outcome:?}"
            );
        };
        check(&mut owner, Outcome::Unchanged);
        assert!(
            message(&owner).starts_with("Remote | Certificate not verified | Checked "),
            "{}",
            message(&owner)
        );

        // A failed check keeps the unverified text, so it keeps the warning.
        owner.apply_remote_settings(RemoteSettings {
            policy: skipping(false),
            poll: false,
            delay: Duration::from_secs(60),
        });
        check(&mut owner, Outcome::Failed(String::new()));
        assert!(
            message(&owner).starts_with("Remote | Certificate not verified | Check failed "),
            "{}",
            message(&owner)
        );
        owner.apply_remote_settings(RemoteSettings {
            policy: skipping(true),
            poll: false,
            delay: Duration::from_secs(60),
        });

        direct.store(1, Ordering::Release);
        check(&mut owner, Outcome::Updated);
        assert_eq!(text(&owner, tab), "second\n");
        assert!(
            message(&owner).starts_with("Remote | Updated "),
            "a verified body clears the warning: {}",
            message(&owner)
        );

        direct.store(0, Ordering::Release);
        owner.apply_remote_settings(RemoteSettings {
            policy: skipping(false),
            poll: false,
            delay: Duration::from_secs(60),
        });
        check(&mut owner, Outcome::Failed(String::new()));
        assert_eq!(
            text(&owner, tab),
            "second\n",
            "a failed check keeps the text"
        );
        assert!(
            message(&owner).starts_with("Remote | Check failed "),
            "{}",
            message(&owner)
        );
        assert!(
            message(&owner).contains("certificate"),
            "{}",
            message(&owner)
        );
    }

    /// Without validators, an identical body is detected by its digest.
    #[test]
    fn identical_body_without_validators_is_unchanged() {
        let server = Server::http(vec![Route::ok("/same.txt", None, b"same\n")]);
        let (mut owner, tab) = open(&server, "/same.txt", true, Duration::from_millis(10));
        let first = document(&owner, tab);
        wait(&mut owner, "two checks", |_| server.requests().len() >= 3);
        wait(&mut owner, "the check to finish", |owner| {
            poll_status(owner, tab).activity == Activity::Idle
        });
        assert_eq!(last_outcome(&owner, tab), Some(Outcome::Unchanged));
        assert_eq!(document(&owner, tab), first);
    }

    /// A failed or truncated check keeps the text, and polling continues.
    #[test]
    fn failed_checks_keep_text_and_polling_continues() {
        let count = Arc::new(AtomicU64::new(0));
        let seen = count.clone();
        let server =
            Server::scripted(
                move |request: &Seen| match seen.fetch_add(1, Ordering::AcqRel) {
                    0 => Route::ok(&request.target, None, b"good\n"),
                    1 => Route::status(&request.target, 503),
                    2 => Route {
                        declared: Some(100),
                        ..Route::ok(&request.target, None, b"partial")
                    },
                    _ => Route::ok(&request.target, None, b"fresh\n"),
                },
            );
        let (mut owner, tab) = open(&server, "/f", true, Duration::from_millis(10));
        wait(
            &mut owner,
            "a 503",
            |owner| matches!(last_outcome(owner, tab), Some(Outcome::Failed(reason)) if reason.contains("503")),
        );
        assert_eq!(text(&owner, tab), "good\n");
        assert!(
            owner
                .tab
                .screen
                .message
                .starts_with("Remote | Check failed "),
            "{}",
            owner.tab.screen.message
        );
        let stream = owner.tab.screen.stream.as_ref().unwrap();
        assert!(stream.failure().unwrap().contains("503"));
        wait(&mut owner, "a truncated body", |_| {
            count.load(Ordering::Acquire) >= 3
        });
        wait(&mut owner, "the truncated check to end", |owner| {
            poll_status(owner, tab).activity == Activity::Idle && count.load(Ordering::Acquire) == 3
        });
        assert!(matches!(
            last_outcome(&owner, tab),
            Some(Outcome::Failed(_))
        ));
        assert_eq!(
            text(&owner, tab),
            "good\n",
            "a partial body never replaces text"
        );
        wait(&mut owner, "recovery", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Updated)
        });
        assert_eq!(text(&owner, tab), "fresh\n");
    }

    /// Closing a tab while its check runs frees the slot and stops polling.
    #[test]
    fn closing_a_tab_during_a_check_frees_its_slot() {
        let (server, _) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", true, Duration::from_millis(5));
        // A 5 ms check of the poll's own may already have finished, and the
        // poll that receives it shows Idle: poll until a check is running.
        let end = crate::test_support::deadline();
        while poll_status(&owner, tab).activity != Activity::Checking {
            assert!(Instant::now() < end, "no check started");
            owner.refresh_remote(tab);
            owner.poll_remote().unwrap();
        }
        owner.retire_shared_tab(tab).unwrap();
        owner.remove_tab(tab).unwrap();
        let end = crate::test_support::deadline();
        while owner.reader_slots.load(Ordering::Acquire) != 0 {
            assert!(Instant::now() < end, "the check kept its slot");
            thread::sleep(Duration::from_millis(2));
        }
        let requests = server.requests().len();
        let end = Instant::now() + Duration::from_millis(60);
        while Instant::now() < end {
            owner.poll_streams().unwrap();
            owner.poll_remote().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.requests().len(), requests);
        assert!(requests <= 2);
    }

    /// A complete check after an incomplete first download clears the
    /// failure that Tab Details would otherwise keep showing.
    #[test]
    fn an_update_supersedes_an_incomplete_first_download() {
        let count = Arc::new(AtomicU64::new(0));
        let seen = count.clone();
        let server = Server::scripted(move |request: &Seen| {
            if seen.fetch_add(1, Ordering::AcqRel) == 0 {
                let mut route = Route {
                    declared: Some(100),
                    ..Route::ok(&request.target, None, b"part")
                };
                route.headers.push(("ETag".into(), "\"1\"".into()));
                route
            } else if request.header("if-none-match").is_some() {
                // Would keep the partial text if validators were sent.
                Route::status(&request.target, 304)
            } else {
                Route::ok(&request.target, None, b"whole\n")
            }
        });
        let (mut owner, tab) = open(&server, "/f", false, Duration::from_secs(3600));
        assert_eq!(status(&owner, tab).unwrap().phase, "Incomplete download");
        owner.refresh_remote(tab);
        wait(&mut owner, "the update", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Updated)
        });
        assert_eq!(text(&owner, tab), "whole\n");
        let status = status(&owner, tab).unwrap();
        assert_eq!((status.phase, status.detail), ("Downloaded", None));
    }

    /// Checks never overlap, and each starts at least one delay after the
    /// previous one finished.
    #[test]
    fn checks_are_serial_and_spaced_by_the_delay() {
        use std::sync::atomic::AtomicUsize;
        let active = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let (inside, peak) = (active.clone(), most.clone());
        let server = Server::scripted(move |seen: &Seen| {
            let now = inside.fetch_add(1, Ordering::AcqRel) + 1;
            peak.fetch_max(now, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(60));
            inside.fetch_sub(1, Ordering::AcqRel);
            Route::ok(&seen.target, None, b"slow\n")
        });
        let delay = Duration::from_millis(40);
        let (mut owner, _tab) = open(&server, "/slow", true, delay);
        wait(&mut owner, "four checks", |_| server.requests().len() >= 5);
        assert_eq!(most.load(Ordering::Acquire), 1, "requests overlapped");
        let arrivals: Vec<_> = server.requests().iter().map(|seen| seen.at).collect();
        for pair in arrivals.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                gap >= delay + Duration::from_millis(60),
                "a check started {gap:?} after the previous one"
            );
        }
    }

    /// The master switch turns every tab off; turning it on changes no tab;
    /// a tab's toggle refuses while it is off.
    #[test]
    fn master_switch_turns_tabs_off_and_tabs_opt_back_in() {
        let (server, _) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", true, Duration::from_secs(3600));
        assert!(poll_status(&owner, tab).enabled);
        assert!(poll_status(&owner, tab).next.is_some());
        let settings = |poll| RemoteSettings {
            policy: policy(),
            poll,
            delay: Duration::from_secs(3600),
        };
        owner.apply_remote_settings(settings(false));
        assert!(!poll_status(&owner, tab).enabled);
        assert_eq!(poll_status(&owner, tab).next, None);
        owner.toggle_poll(tab);
        assert!(!poll_status(&owner, tab).enabled);
        assert_eq!(owner.tab.screen.message, POLL_OFF);
        owner.apply_remote_settings(settings(true));
        assert!(
            !poll_status(&owner, tab).enabled,
            "turning it on changes no tab"
        );
        owner.toggle_poll(tab);
        assert!(poll_status(&owner, tab).enabled);
        owner.toggle_poll(tab);
        assert!(!poll_status(&owner, tab).enabled);
    }

    /// Refresh checks once with Poll off and is refused while a check runs.
    #[test]
    fn refresh_checks_once_and_refuses_while_running() {
        let (server, version) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", false, Duration::from_millis(10));
        assert!(!poll_status(&owner, tab).enabled);
        thread::sleep(Duration::from_millis(30));
        owner.poll_remote().unwrap();
        assert_eq!(server.requests().len(), 1, "Poll off makes no timed checks");
        version.store(2, Ordering::Release);
        owner.refresh_remote(tab);
        owner.poll_remote().unwrap();
        assert_eq!(poll_status(&owner, tab).activity, Activity::Checking);
        owner.refresh_remote(tab);
        assert_eq!(owner.tab.screen.message, CHECK_RUNNING);
        wait(&mut owner, "the refresh", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Updated)
        });
        thread::sleep(Duration::from_millis(30));
        owner.poll_remote().unwrap();
        assert_eq!(server.requests().len(), 2, "one Refresh makes one request");
    }

    /// A due check waits for a free live slot, shows it, and runs once one frees.
    #[test]
    fn due_check_waits_for_a_free_live_slot() {
        let (server, _) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", false, Duration::from_secs(3600));
        // The reader shows the end of the download just before its thread
        // exits and frees the slot; take the count over only after that.
        wait(&mut owner, "the download's slot", |owner| {
            owner.reader_slots.load(Ordering::Acquire) == 0
        });
        owner.reader_slots.store(4, Ordering::Release);
        owner.refresh_remote(tab);
        owner.poll_remote().unwrap();
        assert_eq!(poll_status(&owner, tab).activity, Activity::Waiting);
        assert_eq!(
            owner.tab.screen.message,
            "Remote | Waiting for a free live slot"
        );
        owner.refresh_remote(tab);
        assert_eq!(owner.tab.screen.message, CHECK_RUNNING);
        assert_eq!(server.requests().len(), 1);
        owner.reader_slots.store(3, Ordering::Release);
        // The check's thread frees its slot just after its result is shown.
        wait(&mut owner, "the waiting check and its slot", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Unchanged)
                && owner.reader_slots.load(Ordering::Acquire) == 3
        });
        assert_eq!(server.requests().len(), 2);
    }

    /// A delay change applies to open tabs from their last finish time.
    #[test]
    fn delay_change_reschedules_open_tabs() {
        let (server, _) = versioned();
        let (mut owner, _tab) = open(&server, "/feed.txt", true, Duration::from_secs(3600));
        thread::sleep(Duration::from_millis(20));
        owner.poll_remote().unwrap();
        assert_eq!(server.requests().len(), 1);
        owner.apply_remote_settings(RemoteSettings {
            policy: policy(),
            poll: true,
            delay: Duration::from_millis(10),
        });
        wait(&mut owner, "a check at the new delay", |_| {
            server.requests().len() >= 2
        });
    }

    /// Closing a tab cancels its timer and any waiting check.
    #[test]
    fn closing_a_tab_stops_its_checks() {
        let (server, _) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", true, Duration::from_millis(30));
        owner.reader_slots.store(4, Ordering::Release);
        owner.refresh_remote(tab);
        owner.poll_remote().unwrap();
        owner.retire_shared_tab(tab).unwrap();
        owner.remove_tab(tab).unwrap();
        owner.reader_slots.store(0, Ordering::Release);
        let end = Instant::now() + Duration::from_millis(120);
        while Instant::now() < end {
            owner.poll_streams().unwrap();
            owner.poll_remote().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.requests().len(), 1);
    }
    /// A window on the shared profile at `options`, polling hourly.
    fn shared_window(options: &crate::recovery::Options) -> Coordinator {
        let mut local = super::super::tests::coordinator(OpenOptions::default());
        local.shared = Some(super::super::shared::Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local.apply_remote_settings(RemoteSettings {
            policy: policy(),
            poll: true,
            delay: Duration::from_secs(3600),
        });
        local
    }

    /// Finalized objects in the recovery store, ignoring staged writes.
    fn objects(options: &crate::recovery::Options) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(options.root.join("objects"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("session-object-stage")
            })
            .map(|entry| entry.path())
            .collect()
    }

    /// Tab grouping stage 08: a remote tab is pinned like a file, here by
    /// another window. The window that has it follows with the cached copy that
    /// it publishes, before it looks for changes. The tab is still pinned when
    /// it comes back from that copy.
    #[test]
    fn a_pinned_remote_tab_comes_back_pinned() {
        use crate::{editor::shared::PlacementRequest, recovery::catalog::Placement};
        let (server, _version) = versioned();
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let check = |local: &mut Coordinator| {
            local.summarize();
            let [first, last] = &local.tab.screen.tabs[..] else {
                panic!("two tabs");
            };
            assert_eq!(&*first.label, "feed.txt");
            assert_eq!(first.placement, Placement::Pinned);
            assert_eq!(last.placement, Placement::Ungrouped);
        };
        let mut first = shared_window(&options);
        first.action(Action::New).unwrap();
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        first
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = first.tab.screen.tab.unwrap();
        let mut peer = shared_window(&options);
        peer.summarize();
        let there = peer.tab.screen.tabs[1].id;
        let request = PlacementRequest::TogglePin(there);
        peer.action(Action::Placement(request)).unwrap();
        drop(peer);
        assert!(!first.remote_cache_saved(tab));
        wait(&mut first, "the cached copy", |first| {
            first.remote_cache_saved(tab)
        });
        check(&mut first);
        first.guard(After::Quit).unwrap();
        assert!(first.remote_cache_saved(tab));
        drop(first);

        let mut second = shared_window(&options);
        check(&mut second);
        let tab = second.tab.screen.tabs[0].id;
        second.switch_tab(tab).unwrap();
        wait(&mut second, "the cached text", |second| {
            status(second, tab).is_some_and(|status| status.stopped)
        });
        assert_eq!(text(&second, tab), "line one\nversion 1\n");
    }

    /// A remote tab comes back after its window exits: the cached text with
    /// Poll off, its validators for the next check, and a cache that follows
    /// updates and is deleted when the tab closes.
    #[test]
    fn remote_tabs_restore_from_their_cache_after_a_restart() {
        let (server, version) = versioned();
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut first = shared_window(&options);
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        first
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = first.tab.screen.tab.unwrap();
        wait(&mut first, "the download", |first| {
            status(first, tab).is_some_and(|status| status.stopped)
        });
        assert!(first.tab.screen.message.contains("19 bytes"));
        // Quit right away: it finishes the cache write before deciding.
        let (events, inbox) = std::sync::mpsc::sync_channel(16);
        first.events = events;
        first.guard(After::Quit).unwrap();
        assert!(first.remote_cache_saved(tab));
        assert_eq!(objects(&options).len(), 1);
        assert!(
            !inbox
                .try_iter()
                .any(|event| matches!(event, Event::StreamGuard(..))),
            "Quit does not warn about a remote tab that will come back"
        );
        drop(first);

        let mut second = shared_window(&options);
        let tab = second.tab.screen.tab.expect("the remote tab is back");
        wait(&mut second, "the cached text", |second| {
            status(second, tab).is_some_and(|status| status.stopped)
        });
        assert_eq!(text(&second, tab), "line one\nversion 1\n");
        let poll = poll_status(&second, tab);
        assert!(!poll.enabled, "a restored tab does not poll");
        assert!(poll.cached.is_some());
        assert!(
            second
                .tab
                .screen
                .message
                .starts_with("Remote | Cached copy · saved "),
            "{}",
            second.tab.screen.message
        );
        let entry = second.tabs.with_id(tab).unwrap();
        assert_eq!(&*entry.label, "feed.txt");
        assert_eq!(server.requests().len(), 1, "nothing is fetched on restore");

        second.refresh_remote(tab);
        wait(&mut second, "a 304", |second| {
            last_outcome(second, tab) == Some(Outcome::Unchanged)
        });
        assert_eq!(
            server.requests()[1].header("if-none-match"),
            Some("\"1\""),
            "the cached validators are sent"
        );

        let cached = objects(&options);
        version.store(2, Ordering::Release);
        second.refresh_remote(tab);
        wait(&mut second, "an update", |second| {
            last_outcome(second, tab) == Some(Outcome::Updated)
        });
        assert_eq!(text(&second, tab), "line one\nversion 2\n");
        wait(&mut second, "the new cache to replace the old", |_| {
            let now = objects(&options);
            now.len() == 1 && now != cached
        });

        second.retire_shared_tab(tab).unwrap();
        second.remove_tab(tab).unwrap();
        assert!(objects(&options).is_empty(), "closing deletes the cache");
    }

    /// A tab with an address moves to another session with its text, its
    /// checks and its cached copy, also while that is still written.
    #[test]
    fn an_address_moves_to_another_session() {
        let (server, version) = versioned();
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut owner = shared_window(&options);
        let home = owner.session_scope().unwrap();
        owner.action(Action::NewSession("Other".into())).unwrap();
        let other = owner.session_scope().unwrap();
        owner.attach_session(Some(home)).unwrap();
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        let refused = move_to(&mut owner, tab, other).unwrap_err();
        assert_eq!(refused.to_string(), "Tab busy. Retry Move when ready.");
        wait(&mut owner, "the download", |owner| {
            status(owner, tab).is_some_and(|status| status.stopped)
        });
        assert!(!owner.remote_cache_saved(tab));
        move_to(&mut owner, tab, other).unwrap();
        assert_eq!(owner.tab.screen.tab, None);
        owner.attach_session(Some(other)).unwrap();
        owner.switch_tab(tab).unwrap();
        assert_eq!(text(&owner, tab), "line one\nversion 1\n");
        wait(&mut owner, "the cached copy", |owner| {
            owner.remote_cache_saved(tab)
        });
        move_to(&mut owner, tab, home).unwrap();
        owner.attach_session(Some(home)).unwrap();
        owner.switch_tab(tab).unwrap();
        version.store(2, Ordering::Release);
        owner.refresh_remote(tab);
        wait(&mut owner, "an update", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Updated)
        });
        owner.guard(After::Quit).unwrap();
        assert!(owner.remote_cache_saved(tab));
        assert_eq!(objects(&options).len(), 1);
        drop(owner);

        let mut owner = shared_window(&options);
        owner.attach_session(Some(home)).unwrap();
        let tab = owner.tab.screen.tab.expect("the remote tab is back");
        wait(&mut owner, "the cached text", |owner| {
            status(owner, tab).is_some_and(|status| status.stopped)
        });
        move_to(&mut owner, tab, other).unwrap();
        owner.attach_session(Some(other)).unwrap();
        owner.switch_tab(tab).unwrap();
        assert_eq!(text(&owner, tab), "line one\nversion 2\n");
        owner.refresh_remote(tab);
        wait(&mut owner, "a 304", |owner| {
            last_outcome(owner, tab) == Some(Outcome::Unchanged)
        });
    }

    fn move_to(owner: &mut Coordinator, tab: TabId, session: Id) -> Result<(), Error> {
        let profile = owner.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let at = |id| {
            let session = sessions.iter().find(|session| session.id == id);
            (id, session.unwrap().membership)
        };
        let request = MoveRequest {
            source: at(owner.session_scope().unwrap()),
            destination: at(session),
            tabs: vec![tab],
            group: None,
            gate: Arc::default(),
        };
        owner.move_tabs(&request)
    }

    /// A restored tab says its copy was not checked until a check connects.
    /// A `304` over a skipped certificate then shows the warning, as any
    /// check that skipped verification does.
    #[test]
    fn a_not_modified_check_reports_how_it_connected() {
        let server = Server::https_scripted(|seen: &Seen| {
            if seen.header("if-none-match") == Some("\"1\"") {
                return Route::status(&seen.target, 304);
            }
            let mut route = Route::ok(&seen.target, Some("text/plain"), b"cached body\n");
            route.headers.push(("ETag".into(), "\"1\"".into()));
            route
        });
        let skipping = RemoteSettings {
            policy: Arc::new(Policy {
                domains: vec!["localhost".into()],
                skip_verification: true,
                skip_domains: vec!["localhost".into()],
                ..(*policy()).clone()
            }),
            poll: false,
            delay: Duration::from_secs(3600),
        };
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut first = shared_window(&options);
        first.apply_remote_settings(skipping.clone());
        let request = Request {
            url: Url::parse(&server.url("localhost", "/feed.txt")).unwrap(),
            policy: skipping.policy.clone(),
            env_proxy: false,
            validators: Validators::default(),
        };
        first
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = first.tab.screen.tab.unwrap();
        wait(&mut first, "the download", |first| {
            status(first, tab).is_some_and(|status| status.stopped)
        });
        let (events, _inbox) = std::sync::mpsc::sync_channel(16);
        first.events = events;
        first.guard(After::Quit).unwrap();
        assert!(first.remote_cache_saved(tab));
        drop(first);

        let mut second = shared_window(&options);
        second.apply_remote_settings(skipping);
        let tab = second.tab.screen.tab.expect("the remote tab is back");
        wait(&mut second, "the cached text", |second| {
            status(second, tab).is_some_and(|status| status.stopped)
        });
        let details = |owner: &Coordinator| status(owner, tab).unwrap().remote.unwrap().details();
        assert!(
            details(&second).contains("Certificate: Cached copy (not checked since restart)"),
            "{}",
            details(&second)
        );
        assert!(
            second
                .tab
                .screen
                .message
                .starts_with("Remote | Cached copy · saved ")
        );

        second.refresh_remote(tab);
        wait(&mut second, "a 304", |second| {
            last_outcome(second, tab) == Some(Outcome::Unchanged)
        });
        assert_eq!(
            server.requests().last().unwrap().header("if-none-match"),
            Some("\"1\"")
        );
        assert!(
            second
                .tab
                .screen
                .message
                .starts_with("Remote | Certificate not verified | Checked "),
            "{}",
            second.tab.screen.message
        );
        let text = details(&second);
        assert!(text.contains("Certificate: Not verified"), "{text}");
        assert!(
            text.contains("Content-Type: text/plain"),
            "the shown body's type stays: {text}"
        );
    }

    /// A cached copy that cannot be read leaves the tab, its row, and
    /// Refresh in place rather than deleting them.
    #[test]
    fn an_unreadable_cache_keeps_the_restored_tab() {
        let (server, _) = versioned();
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut first = shared_window(&options);
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        first
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = first.tab.screen.tab.unwrap();
        wait(&mut first, "the cache to be saved", |first| {
            first.remote_cache_saved(tab)
        });
        drop(first);
        let cached = objects(&options);
        // The object vanishes, as if the read failed.
        std::fs::remove_file(&cached[0]).unwrap();

        let mut second = shared_window(&options);
        let tab = second.tab.screen.tab.expect("the remote tab is back");
        wait(&mut second, "the failed read", |second| {
            status(second, tab).is_some_and(|status| status.stopped)
        });
        assert!(
            second
                .tab
                .screen
                .message
                .starts_with("Remote | Cached copy unavailable"),
            "{}",
            second.tab.screen.message
        );
        assert!(second.remote_cache_saved(tab), "the row is kept");
        second.refresh_remote(tab);
        wait(&mut second, "a refresh", |second| {
            last_outcome(second, tab).is_some()
        });
        assert_eq!(text(&second, tab), "line one\nversion 1\n");
    }

    /// Without a cached body, a remote row is reaped like a 0.2.4 stream.
    #[test]
    fn remote_rows_without_a_cache_are_not_restored() {
        let server = Server::http(vec![Route::status("/gone.txt", 404)]);
        let root = tempfile::tempdir().unwrap();
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut first = shared_window(&options);
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/gone.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        // The failed open removes the tab; a crash could leave the row.
        first
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        drop(first);
        let second = shared_window(&options);
        assert!(
            second
                .catalog_rows()
                .iter()
                .all(|row| !matches!(row.kind, crate::recovery::catalog::TabKind::Stream { .. })),
            "the remote row was reaped"
        );
        assert!(objects(&options).is_empty());
    }

    /// A web page's tab is read-only, so Replace All skips it: its matches
    /// are not counted for the confirmation, and a check that replaces its
    /// text while the folder is still being scanned leaves the count
    /// complete. A polled page must not block Replace All in its session.
    #[test]
    fn an_updated_page_does_not_make_the_replace_all_count_incomplete() {
        use crate::editor::search::{Counts, Operation, SearchRequest, folder};
        let (server, version) = versioned();
        let (mut owner, tab) = open(&server, "/feed.txt", true, Duration::from_millis(20));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one two\n").unwrap();
        let (step, steps) = std::sync::mpsc::channel::<()>();
        owner.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        owner
            .action(Action::Search(SearchRequest {
                replacement_scope: None,
                navigation: None,
                query: crate::search::Query {
                    literal: "one".into(),
                    ..Default::default()
                },
                replacement: "1".into(),
                all: true,
                operation: Operation::List,
                browse: true,
                expected: None,
                folder: Some(folder::Scope {
                    root: dir.path().to_path_buf(),
                    show_hidden: false,
                    server: None,
                }),
                count: Some(3),
            }))
            .unwrap();
        // The page's tab is searched ("line one"); the folder walk is held.
        let end = crate::test_support::deadline();
        while !owner
            .search
            .status
            .outcomes
            .iter()
            .any(|outcome| outcome.tab == tab && outcome.count == 1)
        {
            assert!(Instant::now() < end, "the page was not searched");
            owner.poll_background();
            thread::yield_now();
        }
        version.store(22, Ordering::Release);
        while text(&owner, tab) != "line one\nversion 22\n" {
            assert!(Instant::now() < end, "the page was not updated");
            owner.poll_background();
            thread::yield_now();
        }
        assert!(owner.search.scanning(), "the walk is still held");
        drop(step);
        while owner.search.status.counted.is_none() {
            assert!(Instant::now() < end, "the count did not finish");
            owner.poll_background();
            thread::yield_now();
        }
        assert_eq!(
            owner.search.status.counted,
            Some((
                3,
                Counts {
                    tabs: 0,
                    tab_matches: 0,
                    files: 1,
                    file_matches: 1,
                    complete: true,
                    limited: None,
                    only_tabs: false,
                }
            )),
            "{:?}",
            owner.search.status.outcomes
        );
    }

    /// Holds the next remote-cache write before it syncs, once armed.
    #[derive(Debug, Default)]
    struct CacheGate {
        armed: AtomicBool,
        /// (a write is held, the test released it)
        state: std::sync::Mutex<(bool, bool)>,
        wake: std::sync::Condvar,
    }

    impl CacheGate {
        fn arm(&self) {
            *self.state.lock().unwrap() = (false, false);
            self.armed.store(true, Ordering::Release);
        }

        fn wait_until_held(&self) {
            let (state, wait) = self
                .wake
                .wait_timeout_while(
                    self.state.lock().unwrap(),
                    crate::test_support::timeout(),
                    |state| !state.0,
                )
                .unwrap();
            assert!(!wait.timed_out() && state.0, "no cache write was held");
        }

        fn release(&self) {
            self.state.lock().unwrap().1 = true;
            self.wake.notify_all();
        }
    }

    impl document::FaultInjector for CacheGate {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point != document::IoPoint::Sync
                || thread::current().name() != Some("ede-remote-cache")
                || !self.armed.swap(false, Ordering::AcqRel)
            {
                return Ok(());
            }
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            self.wake.notify_all();
            let (_state, wait) = self
                .wake
                .wait_timeout_while(state, crate::test_support::timeout(), |state| !state.1)
                .unwrap();
            assert!(!wait.timed_out(), "the test never released the cache write");
            Ok(())
        }
    }

    /// F14: text that arrives while the cache is being written is written
    /// again once that write ends, both when the window polls it and when
    /// Quit flushes the writes, so the cache never keeps the older text.
    #[test]
    fn text_arriving_during_a_cache_write_is_saved_again() {
        let (server, version) = versioned();
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(CacheGate::default());
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            faults: Some(gate.clone()),
            ..Default::default()
        };
        let mut owner = shared_window(&options);
        let request = Request {
            url: Url::parse(&server.url("127.0.0.1", "/feed.txt")).unwrap(),
            policy: policy(),
            env_proxy: false,
            validators: Validators::default(),
        };
        owner
            .add_stream(Source::Remote(Box::new(request)), true)
            .unwrap();
        let tab = owner.tab.screen.tab.unwrap();
        let poll = |owner: &Coordinator| {
            owner
                .state(tab)
                .and_then(|state| state.live.as_ref())
                .and_then(|live| live.poll.as_deref())
                .map(|poll| (poll.save.is_some(), poll.save_again))
                .unwrap()
        };
        let cached = |options: &crate::recovery::Options| {
            let objects = objects(options);
            (objects.len() == 1).then(|| std::fs::read_to_string(&objects[0]).unwrap())
        };
        let body = |version: u64| format!("line one\nversion {version}\n");
        wait(&mut owner, "the first cache write", |owner| {
            poll(owner) == (false, false) && cached(&options).as_deref() == Some(&body(1))
        });
        // Fetch `version` and wait until the tab shows it.
        let update = |owner: &mut Coordinator, to: u64| {
            version.store(to, Ordering::Release);
            owner.refresh_remote(tab);
            wait(owner, "the update", |owner| text(owner, tab) == body(to));
        };

        // Polled: the write of version 2 is held while version 3 arrives.
        gate.arm();
        update(&mut owner, 2);
        gate.wait_until_held();
        update(&mut owner, 3);
        assert_eq!(poll(&owner), (true, true), "the newer text waits its turn");
        gate.release();
        wait(&mut owner, "the newer text to be cached", |owner| {
            poll(owner) == (false, false) && cached(&options).as_deref() == Some(&body(3))
        });

        // Quit: the same, finished by the flush alone.
        gate.arm();
        update(&mut owner, 4);
        gate.wait_until_held();
        update(&mut owner, 5);
        assert_eq!(poll(&owner), (true, true));
        gate.release();
        owner.guard(After::Quit).unwrap();
        assert_eq!(poll(&owner), (false, false));
        assert_eq!(cached(&options).as_deref(), Some(body(5).as_str()));
        assert!(owner.remote_cache_saved(tab));
    }
}
