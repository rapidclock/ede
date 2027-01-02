//! Session-wide search coordination; all scanning and batch preparation is off-owner.
//!
//! A search of the session reads every tab, and a session can have thousands of
//! them, most of them asleep or not loaded. It leaves those as they are: one
//! that sleeps is read from its closed files, and one that is not loaded from
//! its file or its stored text ([`unread`]). A tab is loaded or woken only when
//! there is something to do in it, a match to go to or text to replace, or when
//! its file is too large to read like that. This is one tab at a time, it does
//! not count as a use of the tab, and the tab sleeps again afterwards
//! ([`Coordinator::borrow_tab`]).
use super::*;
use crate::app::folder::tree::Identity;
use crate::search::{Progress, Query, ScanOptions, validate_field};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};
#[cfg(test)]
mod changed_tests;
pub(crate) mod folder;
#[cfg(test)]
mod many_tests;
pub(crate) mod results;
mod server;
pub(super) mod unread;
use folder::{Cut, FileMatches, Left, Limit, Scan, Scope, Way, grouped, plural};
use results::{Index, JumpTo, Keep, Matches, Origin, PageRequest, Results, Rows, Writer};
use unread::{Followed, Refusal, Source, Unread};

/// Named search intent, independent of keyboard, mouse, and panel focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    First,
    Next,
    Previous,
    ReplaceNext,
    ReplaceAll,
    Decorate,
    List,
}

/// Bounded captured fields; all-open membership is captured when admitted.
#[derive(Clone, Debug)]
pub(crate) struct SearchRequest {
    pub replacement_scope: Option<ReplacementScope>,
    pub navigation: Option<u64>,
    pub query: Query,
    pub replacement: String,
    pub all: bool,
    pub operation: Operation,
    pub browse: bool,
    pub expected: Option<(u64, u64)>,
    /// The folder of a folder session. With `all` (Current session), its
    /// unopened files are searched too.
    pub folder: Option<Scope>,
    /// A [`Operation::List`] that counts matches for the Replace All
    /// confirmation; the token comes back in [`Status::counted`].
    pub count: Option<u64>,
}

/// Replacement authority at queue admission, including streams that must be skipped.
#[derive(Clone, Debug)]
pub(crate) struct ReplacementScope {
    pub current: Option<TabId>,
    pub tabs: Vec<(TabId, bool)>,
}

/// Exact search range is separate from the grapheme-safe ordinary caret/selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Found {
    pub tab: TabId,
    pub document: DocumentId,
    pub revision: document::Revision,
    pub range: Range<u64>,
    extent: u64,
}

/// A bounded, accessible per-target report; partial counts never become final silently.
#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    pub tab: TabId,
    pub count: u64,
    pub revision: Option<document::Revision>,
    pub message: String,
}

/// What a search says of a tab that has no text to search: it is still
/// loading, or its file cannot be opened.
const UNAVAILABLE: &str = "loading, closed or unavailable";
/// What comes before the reason why a tab was left out.
const SKIPPED: &str = "Skipped: ";

/// Why a Replace All that was confirmed is not done.
const CHANGED: &str = "Results changed; press Replace All again";

/// What a Replace All says of a tab without a match.
const UNCHANGED: &str = "Completed without text changes";

/// What a Replace All says of a tab that nobody can edit.
const READ_ONLY: &str = "Skipped: read-only retained history";

/// What a Replace All says of a tab with a match that the user was not told of.
const NOT_READ: &str = "Skipped: the search could not read it; press Find again";

/// What a search says of a tab whose text is not the one that was searched.
const STALE: &str = "Stale; search again";

/// The outcome of a tab that was searched whole.
const COMPLETE: &str = "Complete";

/// Independent logical lines for the Search Details dialog.
#[derive(Clone, Debug)]
pub(crate) struct Summary {
    pub headline: String,
    pub tabs: Vec<String>,
    /// Per-file counts of unopened folder files.
    pub files: Vec<String>,
    pub replacements: Vec<String>,
    pub notices: Vec<String>,
}

/// The status message after the search is invalidated: an instruction for
/// the search fields, shown only while the Find window is open.
pub(crate) const IDLE_MESSAGE: &str = "Enter search text or press Find";

/// Small prepared UI data; no snapshot, matcher, or document text crosses this boundary.
#[derive(Clone, Debug, Default)]
pub(crate) struct Status {
    /// A tab search, a replacement, a Replace All opening its files or the
    /// folder scan is in progress. A highlight pass alone is not.
    pub busy: bool,
    pub replacing: bool,
    pub message: String,
    pub current: Option<Found>,
    /// Completed explicit Find invocation, correlated with UI admission.
    pub find_submission: Option<u64>,
    pub outcomes: Vec<Outcome>,
    pub progress: Progress,
    pub decorations: Vec<Range<u64>>,
    pub decorated: Option<(TabId, document::Revision, u64, u64, u64)>,
    pub partial_highlighting: bool,
    pub processed: u64,
    pub changed: usize,
    /// One completed ReplaceNext remains distinct from its follow-up match counts.
    pub replacement_ack: Option<Outcome>,
    replacement_outcomes: Vec<Outcome>,
    pub rows: Rows,
    /// The scan of a folder session's unopened files, when there is one.
    pub folder: Option<FolderStatus>,
    /// A finished count for the Replace All confirmation, with its token.
    pub counted: Option<(u64, Counts)>,
    /// Extra Search Details lines, such as files that changed since the search.
    pub notices: Vec<String>,
    /// Files of tabs that are not loaded and could not be read.
    skipped: folder::Skipped,
}

/// Progress of the folder scan, for the status line and Search Details.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderStatus {
    pub scanning: bool,
    pub cancelled: bool,
    pub examined: u64,
    /// Unopened files with matches, with their counts.
    pub files: Vec<(Arc<str>, u64)>,
    pub matches: u64,
    pub skipped: folder::Skipped,
    pub limited: Option<Limit>,
    pub truncated: bool,
    pub error: Option<String>,
    /// The name of the server that has the folder.
    pub server: Option<String>,
    pub way: Way,
    /// Files and folders that the programs of the server could not look at.
    pub unread: u64,
    /// The programs of the server ended early.
    pub is_part: bool,
    pub cut: Option<Cut>,
}

impl FolderStatus {
    /// How a scan stands, without the files that it found.
    fn of(progress: &folder::Progress, server: Option<String>) -> Self {
        Self {
            scanning: !progress.done,
            cancelled: progress.cancelled,
            examined: progress.examined,
            files: Vec::new(),
            matches: 0,
            skipped: progress.skipped,
            limited: progress.limited,
            truncated: progress.truncated,
            error: progress.error.clone(),
            server,
            way: progress.way,
            unread: progress.unread,
            is_part: progress.is_part,
            cut: progress.cut,
        }
    }

    fn server_name(&self) -> &str {
        self.server.as_deref().unwrap_or_default()
    }

    /// The status line while only the folder scan runs.
    fn progress_message(&self) -> String {
        let files = format!(
            "{} {}",
            grouped(self.examined),
            plural(self.examined, "file", "files")
        );
        match self.way {
            Way::Here | Way::Picked => format!("Searching {files}…"),
            Way::Picking => format!("Searching on {}…", self.server_name()),
            Way::Every => format!(
                "Searching {files} on {} (reading each file)…",
                self.server_name()
            ),
        }
    }

    /// The summary when only unopened files matched: their counts first,
    /// then that the open tabs had none, then what limited the search.
    fn describe_unopened_only(&self) -> String {
        format!("{}; none in open tabs{}", self.found(), self.bounds())
    }

    /// `N matches in M unopened files`, with what limited the search.
    fn describe(&self) -> String {
        if self.cut == Some(Cut::Before) {
            return format!("not connected to {}", self.server_name());
        }
        self.found() + &self.bounds()
    }

    fn found(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let files = self.files.len() as u64;
        format!(
            "{} {} in {} unopened {}",
            grouped(self.matches),
            plural(self.matches, "match", "matches"),
            grouped(files),
            plural(files, "file", "files")
        )
    }

    fn bounds(&self) -> String {
        let mut text = String::new();
        if let Some(limit) = self.limited {
            text.push_str(&format!("; {}", limit.notice()));
        }
        if self.cut.is_some() {
            text.push_str(&format!("; not connected to {}", self.server_name()));
        }
        text
    }

    /// Whether every file was searched that ought to be. Without a connection,
    /// none ought to be.
    fn is_whole(&self) -> bool {
        !self.cancelled && self.error.is_none() && !self.is_part && self.cut != Some(Cut::During)
    }

    /// What Search Details say of a folder on a server.
    fn server_notices(&self) -> Vec<String> {
        let mut notices = Vec::new();
        let server = self.server_name();
        if self.unread != 0 {
            notices.push(format!(
                "{} {} could not be read on {server}",
                grouped(self.unread),
                plural(self.unread, "folder or file", "folders or files")
            ));
        }
        if self.is_part {
            notices.push(format!(
                "The search on {server} ended early: some files may be missing"
            ));
        }
        match self.way {
            Way::Picked => notices.push(
                "Files without a possible match were not read (picked by the server's grep)".into(),
            ),
            Way::Every if self.is_whole() => {
                notices.push("Every file was read over the connection".into());
            }
            _ => {}
        }
        if self.cut.is_some() {
            notices.push(format!(
                "Files that are not open were not searched: not connected to {server}"
            ));
        }
        notices
    }
}

/// What Replace All would change, for its confirmation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Counts {
    /// Editable tabs with matches.
    pub tabs: u64,
    pub tab_matches: u64,
    /// Unopened folder files with matches.
    pub files: u64,
    pub file_matches: u64,
    /// The count ran to the end (not cancelled or stopped by an error).
    pub complete: bool,
    /// Later files are neither counted nor replaced.
    pub limited: Option<Limit>,
    /// The server of the folder is not connected, so its files that are not
    /// open are neither counted nor replaced.
    pub only_tabs: bool,
}
impl Status {
    pub(crate) fn total(&self) -> u64 {
        self.outcomes.iter().map(|o| o.count).sum()
    }
    pub(crate) fn summary(&self, tabs: &[TabSummary]) -> Summary {
        let labels: HashMap<TabId, &TabSummary> = tabs.iter().map(|tab| (tab.id, tab)).collect();
        let label = |id: TabId| {
            labels.get(&id).map_or_else(
                || format!("Closed tab {}", id.0),
                |tab| tab.label.to_string(),
            )
        };
        let mut notices = Vec::new();
        if self.rows.feedback_incomplete {
            notices.push("Replacement feedback incomplete".into());
        }
        if let Some(error) = &self.rows.error {
            notices.push(error.clone());
        }
        notices.extend(self.notices.iter().cloned());
        let mut files = Vec::new();
        let mut skipped = self.skipped;
        if let Some(folder) = &self.folder {
            files.extend(folder.files.iter().map(|(label, count)| {
                format!("{label} · {count} {}", plural(*count, "match", "matches"))
            }));
            if let Some(error) = &folder.error {
                notices.push(error.clone());
            }
            if folder.cancelled {
                notices.push(format!(
                    "Folder search cancelled after {} files",
                    grouped(folder.examined)
                ));
            }
            if let Some(limit) = folder.limited {
                notices.push(limit.notice());
            }
            if folder.truncated {
                notices.push(format!(
                    "The list shows the first {} matches in unopened files",
                    grouped(folder::Limits::default().rows as u64)
                ));
            }
            skipped.add_all(&folder.skipped);
        }
        notices.extend(skipped.lines());
        if let Some(folder) = &self.folder {
            notices.extend(folder.server_notices());
        }
        Summary {
            files,
            headline: self.message.clone(),
            tabs: self
                .outcomes
                .iter()
                .map(|outcome| {
                    let matches = if outcome.count == 1 {
                        "match"
                    } else {
                        "matches"
                    };
                    format!(
                        "{} · {} {matches} · {}",
                        label(outcome.tab),
                        outcome.count,
                        outcome.message
                    )
                })
                .collect(),
            replacements: self
                .replacement_ack
                .iter()
                .chain(&self.replacement_outcomes)
                .map(|outcome| {
                    format!(
                        "{} · {} processed · {}",
                        label(outcome.tab),
                        outcome.count,
                        outcome.message
                    )
                })
                .collect(),
            notices,
        }
    }
}

/// Live work remains singly owned, with one coalesced future search intention.
#[derive(Default)]
pub(super) struct State {
    stream_anchor: Option<Found>,
    metadata: Option<document::Permit>,
    pub(super) status: Status,
    query: Option<Query>,
    run: Option<Run>,
    pending: Option<Run>,
    deferred: Option<(Action, u64)>,
    decorations_enabled: bool,
    targets: Vec<TabId>,
    active_target: Option<TabId>,
    operation: Option<Operation>,
    maintenance: Vec<(TabId, Option<u64>)>,
    maintaining: Option<Maintenance>,
    results: Results,
    result_scope: Option<(bool, Option<TabId>)>,
    /// The scan of a folder session's unopened files for the last query.
    folder: Option<FolderSearch>,
    /// A result from an unopened file, waiting for its tab to load.
    reveal: Option<Reveal>,
    /// The tab search's final message, completed once the folder scan ends.
    tab_message: Option<String>,
    /// A Replace All count waiting for both searches to finish.
    count: Option<u64>,
    /// Tabs the last Replace All count left out because Replace All could
    /// not change them then (read-only, or their load failed). When one of
    /// them can be changed by the time the confirmed Replace All arrives
    /// (a stream reached its end and became editable), its matches were
    /// never counted and the request is refused.
    uncounted: Vec<TabId>,
    /// The matches that the last Find found in each tab that was asleep or not
    /// loaded, until they are replaced. Nothing shows that the file of such a
    /// tab changes, so what a Replace All replaced is compared with this. After
    /// a count that the user confirms, the matches of every tab are here.
    found: HashMap<TabId, u64>,
    /// Tabs that were not loaded when they were searched, or slept with an older text
    /// than their files had, with the text that was searched. Once such a tab is awake
    /// and has that, its results are of its document.
    unread: HashMap<TabId, Arc<Unread>>,
    /// Tabs whose files the last search found that ede cannot open. They are
    /// not loaded, so nothing else tells.
    unopenable: HashSet<TabId>,
    /// Tabs whose texts a search could not read, for whatever reason. The user was
    /// not told of matches in them, so no Replace All of that search changes them
    /// until the same search has read them.
    left_out: HashSet<TabId>,
    /// Tabs in which every match that the last search found is this text already.
    same: (String, HashSet<TabId>),
    /// When all results were compared with their tabs, and what the tabs that
    /// are awake were like ([`Coordinator::awake_state`]).
    checked: Option<(Instant, u64)>,
    /// The selected row of an unopened file's match and the match it
    /// revealed, kept across result pages.
    file_selection: Option<(u64, Option<u64>, Found)>,
    notices: Vec<String>,
    /// Tests only: folder scan limits in place of the defaults.
    #[cfg(test)]
    pub(super) limits: Option<folder::Limits>,
    /// Tests only: the disk does not take the results of the next searches.
    #[cfg(test)]
    sync_fails: bool,
}

/// The folder scan behind the current results.
struct FolderSearch {
    query: Query,
    scope: Scope,
    scan: Scan,
    /// The files that were open when it started, which it left to the tabs.
    known: HashSet<PathBuf>,
    /// Files taken from the scan's progress so far.
    seen: usize,
    /// When progress was last published without new results.
    published: Option<std::time::Instant>,
    examined: u64,
    /// No poll has seen the walk end yet. This, not the walk's own state,
    /// keeps the window busy, so the status never says idle before the
    /// scan's final message and count are in place.
    walking: bool,
}

/// Files that are open in tabs.
#[derive(Default)]
struct OpenFiles {
    paths: HashMap<PathBuf, TabId>,
    identities: HashMap<Identity, TabId>,
}

impl OpenFiles {
    /// The tab that has `file` open, by its path or, through another path such as
    /// a link, by its identity.
    fn tab_of(&self, file: &FileMatches) -> Option<TabId> {
        let by_identity = || self.identities.get(file.identity.as_ref()?);
        self.paths.get(&file.path).or_else(by_identity).copied()
    }

    fn has(&self, file: &FileMatches) -> bool {
        self.tab_of(file).is_some()
    }
}

/// An unopened file's result being opened.
struct Reveal {
    tab: TabId,
    label: Arc<str>,
    hit: folder::Hit,
    /// The search matched whole words only: the hit is valid only while
    /// the text around it still makes it a whole word.
    whole_word: bool,
    row: u64,
    ordinal: Option<u64>,
    navigation: u64,
}

/// One private reclamation shares the search worker budget and yields to user work.
struct Maintenance {
    tab: TabId,
    cancel: Cancellation,
    handle: JoinHandle<Result<document::PreparedEdit, Error>>,
    _permit: document::Permit,
}
struct Run {
    _permit: Option<document::Permit>,
    request: SearchRequest,
    targets: Vec<TabId>,
    anchor: usize,
    bound: u64,
    next: usize,
    cancel: Cancellation,
    navigation: u64,
    submission: Option<u64>,
    worker: Option<Worker>,
    candidates: Vec<Candidate>,
    held_stream: Option<TabId>,
    wrap: bool,
    exact: Option<Found>,
    stream_resume: Option<Found>,
    read_only: Vec<TabId>,
    progress: Arc<Mutex<Progress>>,
    receipts_started: bool,
    /// The target that this run had loaded or woken. One that is not at hand
    /// after that is skipped.
    asked: Option<TabId>,
    /// The target that cannot be read where its text lies.
    load: Option<TabId>,
    /// Where the matches of all targets go.
    keep: Keep,
    /// A Replace All that has not changed anything yet.
    plan: Option<Plan>,
    /// What this Replace All is to find, and is compared with what it replaced.
    expect: Vec<Expected>,
}

/// A file that was not open when the matches for a Replace All were counted.
struct Expected {
    /// The tab that it is in now: Replace All opened it, or it came meanwhile.
    tab: Option<TabId>,
    label: Arc<str>,
    count: u64,
}

/// The first pass of a Replace All: which tabs it is going to change.
#[derive(Default)]
struct Plan {
    /// Tabs that have a match, or that were not looked at because they are at
    /// hand.
    tabs: Vec<TabId>,
    /// Look at every tab: together they may be more than can have unsaved
    /// changes.
    count: bool,
    /// Tabs with a match that have no unsaved changes yet.
    new: usize,
}

/// A match to go to, by its rank.
struct Candidate {
    rank: usize,
    wrapped: bool,
    tab: TabId,
    of: Origin,
    range: Range<u64>,
    extent: u64,
}
struct Worker {
    tab: TabId,
    handle: JoinHandle<Result<Finished, Error>>,
}
enum Finished {
    Scanned(ScanResult),
    Looked(Vec<Looked>),
    Prepared(Box<document::PreparedEdit>, u64, Receipt),
    Mapped(Box<document::PreparedEdit>, u64, Mapping, Receipt),
}
type Receipt = (Option<Index>, bool);
struct ScanResult {
    document: DocumentId,
    revision: document::Revision,
    extent: u64,
    tally: Tally,
    decorations: Vec<Range<u64>>,
    partial: bool,
    layout: u64,
    top: u64,
    left: u64,
    index: Receipt,
    /// Whether the replacement changes one of the matches.
    changes: bool,
}

/// What the matches of one tab, in their order, come to.
#[derive(Default)]
struct Tally {
    /// Where Next and Previous go on from, in the tab that they start in.
    bound: u64,
    /// Search backwards.
    backwards: bool,
    /// The match of a stream that was shown last.
    resume: Option<Range<u64>>,
    count: u64,
    first: Option<Range<u64>>,
    last: Option<Range<u64>>,
    penultimate: Option<Range<u64>>,
    eligible: Option<Range<u64>>,
    preceding_eligible: Option<Range<u64>>,
}

impl Tally {
    fn add(&mut self, range: &Range<u64>) {
        self.count += 1;
        if self.first.is_none() {
            self.first = Some(range.clone());
        }
        self.penultimate = self.last.replace(range.clone());
        let bound = self.bound;
        if self.backwards {
            if self.resume.as_ref().map_or(range.end <= bound, |prior| {
                range.start <= prior.start && range != prior
            }) {
                self.preceding_eligible = self.eligible.replace(range.clone());
            }
        } else if self.resume.as_ref().map_or(range.start >= bound, |prior| {
            range.start >= prior.start && range != prior
        }) && self.eligible.is_none()
        {
            self.eligible = Some(range.clone());
        }
    }
}

/// A tab whose text is searched where it lies.
struct Lying {
    /// Its place among the targets.
    place: usize,
    tab: TabId,
    text: LyingText,
}
enum LyingText {
    Open(Snapshot),
    /// That of a tab that sleeps, with its file when the text comes from there and
    /// nobody has changed it here.
    Closed(Box<document::ClosedText>, Option<Followed>),
    Unread(Source),
}

/// What there is in such a tab.
struct Looked {
    place: usize,
    tab: TabId,
    found: Result<Seen, Unseen>,
}
struct Seen {
    of: Origin,
    extent: u64,
    tally: Tally,
    index: Receipt,
    /// Whether replacing the matches would change the text.
    changes: bool,
}
enum Unseen {
    /// It has no text to search, or not one that can be read like this.
    Refused(Refusal),
    /// It rests, and its text cannot be read: the search passes it by.
    Passed(Error),
    /// The search ends here.
    Failed(Error),
}

/// How many tabs one worker looks at, and for how long, before their results
/// are shown.
const LOOK_AT: usize = 64;
const LOOK_FOR: Duration = Duration::from_millis(50);

/// What the list says when results are missing from it.
const INCOMPLETE: &str = "Occurrence index incomplete";

/// How often all results are compared with their tabs when nothing seems to have
/// happened to these. A change by another window to a tab that rests is only
/// noticed then. No result is used without a check of its own.
const CHECK_AGAIN: Duration = Duration::from_millis(250);

/// How many documents that are awake one worker looks at. Each takes three more
/// open files.
const AWAKE_AT_ONCE: usize = 4;

#[derive(Clone, Copy, PartialEq)]
struct ViewState {
    position: Position,
    top: u64,
    left: u64,
    preferred: Option<u64>,
    generation: u64,
    width: u16,
    height: u16,
    numbers: bool,
}
struct Mapping {
    before: ViewState,
    position: Position,
    cursor: Option<(u64, u64)>,
    top: u64,
    left: u64,
}

/// Navigation ownership is revoked at admission, before a delayed worker can steal focus.
pub(super) fn revokes_navigation(action: &Action) -> bool {
    !matches!(
        action,
        Action::Size { .. }
            | Action::FieldPaste(..)
            | Action::Save(_)
            | Action::SaveGuard(..)
            | Action::RetryRefresh(_)
            | Action::Command(Command::Copy)
            | Action::Clipboard { cut: false, .. }
            | Action::NativeCopy { cut: false, .. }
            | Action::RecoveryPage { .. }
            | Action::SearchPage(PageRequest { jump: None, .. })
    )
}
pub(super) fn clears_anchor(action: &Action) -> bool {
    matches!(
        action,
        Action::Insert(_)
            | Action::Paste(_)
            | Action::Clipboard { cut: true, .. }
            | Action::NativeCopy { cut: true, .. }
            | Action::NativePaste { .. }
            | Action::Hit { .. }
            | Action::GoTo(_)
            | Action::ClearSelection
            | Action::ToggleFollow(_)
            | Action::Switch(_)
            | Action::CycleTab(_)
            | Action::Command(
                Command::Move(..)
                    | Command::SelectAll
                    | Command::SelectNextOccurrence
                    | Command::SkipOccurrence
                    | Command::SelectAllOccurrences
                    | Command::Undo
                    | Command::Redo
                    | Command::Cut
                    | Command::Paste
                    | Command::Backspace
                    | Command::Delete
                    | Command::Tab
                    | Command::Newline
            )
    )
}
/// Stream history permits navigation/copy/search, but no user mutation path.
pub(super) fn mutates(action: &Action) -> bool {
    matches!(
        action,
        Action::Insert(_)
            | Action::Paste(_)
            | Action::Clipboard { cut: true, .. }
            | Action::NativeCopy { cut: true, .. }
            | Action::NativePaste { .. }
            | Action::Command(
                Command::Cut
                    | Command::Paste
                    | Command::Undo
                    | Command::Redo
                    | Command::Backspace
                    | Command::Delete
                    | Command::Tab
                    | Command::Newline
            )
    )
}

impl State {
    pub(super) fn page(&mut self, request: PageRequest) {
        self.results.request(request, &self.status.rows);
    }

    pub(super) fn holds_stream(&self, tab: TabId) -> bool {
        self.run.as_ref().is_some_and(|run| {
            !run.cancel.is_cancelled()
                && matches!(
                    run.request.operation,
                    Operation::First | Operation::Next | Operation::Previous
                )
                && run.held_stream == Some(tab)
        })
    }

    pub(super) fn clear_stream_anchor(&mut self) {
        self.stream_anchor = None;
    }

    /// Forget the current match, which belongs to the tab that was shown.
    pub(super) fn leave_match(&mut self) {
        self.status.current = None;
        self.clear_stream_anchor();
    }

    /// At most one stream can hold publication. If All Open had to release an
    /// earlier extent, only its former EOF boundary can change an accepted match.
    fn navigation_candidate(
        &self,
        owner: &mut Coordinator,
        run: &mut Run,
    ) -> Result<Option<(bool, Found)>, Error> {
        run.candidates.sort_by_key(|candidate| candidate.rank);
        for candidate in run.candidates.drain(..) {
            let wrapped = candidate.wrapped;
            let Origin::Document(document, revision) = candidate.of else {
                continue;
            };
            let mut found = Found {
                tab: candidate.tab,
                document,
                revision,
                range: candidate.range,
                extent: candidate.extent,
            };
            let Some(state) = owner.state(found.tab) else {
                continue;
            };
            if state.screen.document != Some(found.document) {
                continue;
            }
            let Some(info) = &state.info else {
                continue;
            };
            if info.revision != found.revision {
                if state.live.is_none() || info.len < found.extent {
                    continue;
                }
                if found.range.end == found.extent && info.len > found.extent {
                    let snapshot = owner.background_snapshot(found.tab, found.document)?;
                    let next = snapshot.read_window(ByteOffset(found.extent), 4)?;
                    let following = next.text().chars().next();
                    if run.request.query.whole_word
                        && following.is_some_and(regex_syntax::is_word_character)
                    {
                        continue;
                    }
                    if following == Some('\n') && found.extent > 0 {
                        let at = snapshot.floor_scalar(ByteOffset(found.extent - 1))?;
                        if snapshot.read_window(at, 4)?.text().starts_with('\r') {
                            continue;
                        }
                    }
                }
                found.revision = owner
                    .state(found.tab)
                    .and_then(|state| state.info.as_ref())
                    .ok_or(Error::Closed)?
                    .revision;
            }
            return Ok(Some((wrapped, found)));
        }
        Ok(None)
    }

    pub(super) fn stream_advanced(&mut self, tab: TabId, revision: document::Revision) {
        if self
            .status
            .current
            .as_ref()
            .is_some_and(|found| found.tab == tab && found.revision != revision)
        {
            self.status.current = None;
        }
        if self
            .status
            .decorated
            .is_some_and(|(target, previous, ..)| target == tab && previous != revision)
        {
            self.status.decorations.clear();
            self.status.decorated = None;
        }
    }

    pub(super) fn stream_promoted(&mut self, tab: TabId) {
        if self
            .stream_anchor
            .as_ref()
            .is_some_and(|found| found.tab == tab)
        {
            self.clear_stream_anchor();
        }
        self.stream_advanced(tab, document::Revision(u64::MAX));
    }

    pub(super) fn busy(&self) -> bool {
        self.run.is_some() || self.pending.is_some() || self.maintaining.is_some()
    }

    /// Whether the folder scan is still walking.
    #[cfg(test)]
    pub(super) fn scanning(&self) -> bool {
        self.folder
            .as_ref()
            .is_some_and(|search| !search.scan.read(|progress| progress.done))
    }

    /// Stop the folder scan, keeping what it found (Cancel search, Escape).
    pub(super) fn stop_folder(&mut self) {
        if let Some(search) = &self.folder {
            search.scan.stop();
        }
    }

    /// Whether a tab search (not a highlight pass) is running.
    fn searching_tabs(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.request.operation != Operation::Decorate)
    }

    /// Whether the Find window has work in progress: a tab search or
    /// replacement, or the folder scan until a poll has seen it end. A
    /// highlight pass is not such work.
    fn working(&self) -> bool {
        self.searching_tabs() || self.folder.as_ref().is_some_and(|search| search.walking)
    }

    /// Publish [`Self::working`] as [`Status::busy`]. Every change to the
    /// work in progress ends here instead of setting the flag itself, so
    /// one kind of work starting or finishing (a highlight pass, a refused
    /// Replace All) cannot hide another that is still running.
    fn refresh_busy(&mut self) {
        self.status.busy = self.working();
    }

    /// Forget the folder scan and its results.
    fn clear_folder(&mut self) {
        if let Some(search) = self.folder.take() {
            search.scan.stop();
        }
        self.results.files.clear();
        self.status.folder = None;
        self.file_selection = None;
        // Only the scan may have kept the window busy.
        self.refresh_busy();
    }

    /// Revoke a document-dependent search without creating idle status text.
    pub(super) fn invalidate_documents(&mut self) {
        let idle = !self.busy() && self.status.message.is_empty();
        self.cancel(true);
        if idle {
            self.status.message.clear();
        }
    }
    pub(super) fn cancel(&mut self, invalidate: bool) {
        if invalidate {
            self.stream_anchor = None;
        }
        self.decorations_enabled = false;
        self.pending = None;
        if let Some(work) = &self.maintaining {
            work.cancel.cancel();
        }
        if let Some(run) = &self.run {
            run.cancel.cancel();
            if run.request.operation != Operation::Decorate {
                self.status.message = "Cancelling search".into();
            }
        }
        if invalidate {
            self.status.current = None;
            self.status.find_submission = None;
            self.status.decorations.clear();
            self.status.decorated = None;
            self.query = None;
            self.result_scope = None;
            self.results.live.clear();
            self.results.changes.clear();
            self.unread.clear();
            self.unopenable.clear();
            self.left_out.clear();
            self.same.1.clear();
            self.clear_folder();
            self.reveal = None;
            self.tab_message = None;
            self.count = None;
            self.uncounted.clear();
            if let Some(run) = &mut self.run {
                run.expect.clear();
            }
            self.found.clear();
            self.notices.clear();
            self.status.counted = None;
            self.status.notices.clear();
            self.status.rows.error = None;
            self.status.rows.feedback_incomplete = false;
            self.results.reset_page(&mut self.status.rows);
            self.status.outcomes.clear();
            self.status.message = IDLE_MESSAGE.into();
        }
    }
    /// Whether the search has read the newer text of `tab` already, or has asked for it:
    /// that is no reason to start anew once the tab has it.
    pub(super) fn expects(&self, tab: TabId) -> bool {
        let asked = self.run.as_ref().and_then(|run| run.asked);
        self.unread.contains_key(&tab) || asked == Some(tab)
    }
    /// Whether a replacement goes on, so that more tabs can change.
    pub(super) fn is_replacing(&self) -> bool {
        self.busy() && self.status.replacing
    }
    /// Lifecycle decisions wait for every possible publication to be reconciled. They end
    /// a replacement, unless a Save All waits for it: that would save half of it then.
    pub(super) fn defer_lifecycle(
        &mut self,
        action: &Action,
        sequence: u64,
        is_awaited: bool,
    ) -> bool {
        if self.is_replacing()
            && matches!(
                action,
                Action::Guard(_)
                    | Action::GuardInSection(..)
                    | Action::RemoveTab(_)
                    | Action::FinishQuit
            )
        {
            if !is_awaited {
                self.cancel(false);
            }
            self.deferred = Some((action.clone(), sequence));
            return true;
        }
        if matches!(action, Action::CancelGuard) {
            self.deferred = None;
        }
        false
    }
    pub(super) fn shutdown(&mut self) {
        if let Some(search) = &mut self.folder {
            search.scan.join();
        }
        self.cancel(true);
        self.results.shutdown();
        if let Some(work) = self.maintaining.take() {
            let _ = work.handle.join();
        }
        if let Some(run) = self.run.take()
            && let Some(worker) = run.worker
        {
            let _ = worker.handle.join();
        }
    }
    fn start(
        &mut self,
        owner: &mut Coordinator,
        request: SearchRequest,
        wrap: bool,
    ) -> Result<(), Error> {
        validate_field(&request.query.literal)?;
        validate_field(&request.replacement)?;
        if request.operation == Operation::ReplaceNext
            && let Some((generation, row)) = request.expected
            && (self.status.rows.generation != generation || self.status.rows.current != Some(row))
        {
            return Err(Error::StaleRevision);
        }
        if self.metadata.is_none() {
            self.metadata = Some(owner.service.reserve_interaction(256 << 10)?);
        }
        if self.run.is_some() && self.status.replacing {
            return Err(Error::Busy);
        }
        let mut request = request;
        let mut expect = Vec::new();
        if request.operation == Operation::ReplaceAll && request.all && request.folder.is_some() {
            match self.open_for_replace(owner, &mut request)? {
                Ok(expected) => expect = expected,
                Err(refusal) => {
                    self.refuse(refusal);
                    return Ok(());
                }
            }
        }
        let current = self
            .status
            .current
            .as_ref()
            .filter(|found| {
                self.query.as_ref() == Some(&request.query)
                    && owner
                        .state(found.tab)
                        .and_then(|s| s.info.as_ref())
                        .is_some_and(|i| i.revision == found.revision)
            })
            .cloned();
        if self.query.as_ref() != Some(&request.query) {
            self.clear_stream_anchor();
        }
        let scope = request.replacement_scope.as_ref();
        let selected = scope.map_or(owner.tab.screen.tab, |scope| scope.current);
        let read_only = |id| {
            scope.is_some_and(|scope| scope.tabs.contains(&(id, true)))
                || owner
                    .state(id)
                    .is_some_and(|state| state.capability == crate::search::Capability::ReadOnly)
        };
        if !request.all
            && matches!(
                request.operation,
                Operation::ReplaceNext | Operation::ReplaceAll
            )
            && selected.is_some_and(read_only)
        {
            return Err(Error::ReadOnly);
        }
        let exact = (request.operation == Operation::ReplaceNext)
            .then_some(current.clone())
            .flatten()
            .filter(|found| (request.all || Some(found.tab) == selected) && !read_only(found.tab));
        let active = exact.as_ref().map(|f| f.tab).or(selected);
        let targets: Vec<_> = scope.map_or_else(
            || {
                owner
                    .tabs
                    .iter()
                    .filter(|tab| tab.scope == owner.session_scope())
                    .map(|tab| tab.id)
                    .filter(|id| request.all || Some(*id) == active)
                    .collect()
            },
            |scope| {
                scope
                    .tabs
                    .iter()
                    .map(|(tab, _)| *tab)
                    .filter(|id| {
                        owner
                            .tabs
                            .with_id(*id)
                            .is_some_and(|tab| tab.scope == owner.session_scope())
                    })
                    .filter(|id| request.all || Some(*id) == active)
                    .collect()
            },
        );
        let read_only = targets
            .iter()
            .copied()
            .filter(|id| read_only(*id))
            .collect();
        if request.operation == Operation::ReplaceNext && exact.is_none() {
            request.operation = Operation::Next;
        }
        let first = request.operation == Operation::First;
        let anchor = if first {
            0
        } else {
            targets
                .iter()
                .position(|id| Some(*id) == active)
                .unwrap_or(0)
        };
        let backwards = request.operation == Operation::Previous;
        let bound = if first {
            0
        } else {
            current
                .as_ref()
                .filter(|found| Some(found.tab) == active)
                .map_or(owner.tab.screen.position.caret, |found| {
                    if backwards {
                        found.range.start
                    } else {
                        found.range.end
                    }
                })
        };
        let cancel = Cancellation::default();
        let navigation = request
            .navigation
            .unwrap_or_else(|| owner.view_cancel.search_navigation.load(Ordering::Acquire));
        let stream_resume = self.stream_anchor.clone().filter(|found| {
            Some(found.tab) == active
                && matches!(request.operation, Operation::Next | Operation::Previous)
        });
        let run = Run {
            _permit: None,
            request,
            targets,
            anchor,
            bound,
            next: 0,
            cancel,
            navigation,
            submission: first.then_some(owner.active_sequence),
            worker: None,
            candidates: Vec::new(),
            held_stream: None,
            wrap,
            exact,
            stream_resume,
            read_only,
            progress: Arc::new(Mutex::new(Progress::default())),
            receipts_started: false,
            asked: None,
            load: None,
            keep: Keep::Nothing,
            plan: None,
            expect,
        };
        if self.run.is_some() || self.maintaining.is_some() {
            self.cancel(false);
            self.pending = Some(run);
            Ok(())
        } else {
            self.admit(owner, run)
        }
    }
    /// Acquire resources only after prior work releases them. Scope and anchor
    /// were captured at dispatch and cannot drift while cancellation drains.
    fn admit(&mut self, owner: &mut Coordinator, mut run: Run) -> Result<(), Error> {
        let permit = if run.request.query.literal.is_empty() {
            None
        } else {
            Some(
                owner
                    .service
                    .reserve_interaction(crate::search::WORK_BYTES - (256 << 10))?,
            )
        };
        self.targets = run.targets.clone();
        self.operation = Some(run.request.operation);
        if run.request.browse && run.request.operation != Operation::Decorate {
            let folder = owner.working_folder()?;
            run.keep = Matches::new(folder).map_or(Keep::Failed, Keep::In);
            #[cfg(test)]
            if let Keep::In(matches) = &run.keep {
                matches.sync_fails.store(self.sync_fails, Ordering::Release);
            }
        }
        if run.request.operation == Operation::ReplaceAll && run.request.all {
            let room = owner.room_for_unsaved()?;
            run.plan = Some(Plan {
                count: room.is_some_and(|room| run.targets.len() > room),
                ..Plan::default()
            });
        }
        let replacing = matches!(
            run.request.operation,
            Operation::ReplaceNext | Operation::ReplaceAll
        );
        if run.request.operation == Operation::Decorate {
            self.status.replacing = false;
        } else {
            self.update_folder(owner, &run.request)?;
            self.file_selection = None;
            self.tab_message = None;
            if run.request.operation != Operation::List {
                self.notices.clear();
            }
            self.count = run.request.count;
            self.status.counted = None;
            self.uncounted.clear();
            let scope = (
                run.request.all,
                (!run.request.all)
                    .then(|| run.targets.first().copied())
                    .flatten(),
            );
            let same_search =
                self.query.as_ref() == Some(&run.request.query) && self.result_scope == Some(scope);
            // Replace and Replace All keep their Replaced rows for the same
            // search; pressing Find starts a new search with live matches only.
            let fresh = !same_search || run.submission.is_some();
            if fresh {
                self.results.changes.clear();
            }
            self.result_scope = Some(scope);
            if !same_search || !replacing {
                self.results.live.clear();
                self.unread.clear();
                self.unopenable.clear();
                self.same = (run.request.replacement.clone(), HashSet::new());
                self.found.clear();
            }
            if !same_search {
                self.left_out.clear();
            }
            if same_search && replacing {
                // Others may have gone to sleep since the Find.
                self.remember_found(owner);
            }
            let mut rows = std::mem::take(&mut self.status.rows);
            rows.error = None;
            rows.feedback_incomplete &= !fresh;
            self.results.reset_page(&mut rows);
            self.status = Status {
                replacing,
                message: "Searching".into(),
                rows,
                ..Status::default()
            };
        }
        self.query = Some(run.request.query.clone());
        if run.request.query.literal.is_empty() {
            self.status.message = "Enter search text".into();
            self.refresh_busy();
            return Ok(());
        }
        run._permit = permit;
        self.decorations_enabled = true;
        owner
            .view_cancel
            .search_replacing
            .store(replacing, Ordering::Release);
        *owner
            .view_cancel
            .search
            .lock()
            .map_err(|_| Error::CorruptStorage)? = run.cancel.clone();
        self.run = Some(run);
        self.refresh_busy();
        Ok(())
    }
    fn finish(
        &mut self,
        owner: &mut Coordinator,
        mut run: Run,
        reason: Option<String>,
    ) -> Result<(), Error> {
        // The folder scan may still be in progress.
        self.refresh_busy();
        self.status.replacing = false;
        owner.give_back_tab();
        owner
            .view_cancel
            .search_replacing
            .store(false, Ordering::Release);
        let successful = reason.is_none() && !run.cancel.is_cancelled();
        if !successful {
            self.decorations_enabled = false;
        }
        // The disk may have failed in a tab that was not finished, but the
        // results of the tabs before it are in the same file.
        let (live, changes) = self.results.drop_lost();
        if live || changes {
            if live {
                self.status.rows.error = Some(INCOMPLETE.into());
            }
            self.status.rows.feedback_incomplete |= changes;
            self.results.reset_page(&mut self.status.rows);
        }
        let decorating = run.request.operation == Operation::Decorate;
        if !decorating {
            self.complete_outcomes(|_| "Unprocessed".into());
        }
        let replaced = matches!(
            run.request.operation,
            Operation::ReplaceAll | Operation::ReplaceNext
        );
        let listing = run.request.operation == Operation::List;
        let changed_scope = !run.request.all && self.result_scope.is_none() && self.query.is_some();
        // The user has gone elsewhere before the tab with the match was loaded.
        let unreached = run
            .candidates
            .iter()
            .any(|candidate| matches!(candidate.of, Origin::Unread(_)));
        let candidate = if successful && !replaced && !decorating && !listing && !changed_scope {
            self.navigation_candidate(owner, &mut run)?
        } else {
            None
        };
        self.status.message = if decorating {
            // Highlighting owns decorations. An edit may have invalidated the
            // list and changed its message while this pass was still reading.
            if !run.cancel.is_cancelled()
                && let Some(reason) = reason
            {
                owner.event(Event::Failure(reason));
            }
            std::mem::take(&mut self.status.message)
        } else if run.cancel.is_cancelled() {
            self.status.current = None;
            self.status.decorations.clear();
            self.status.decorated = None;
            format!(
                "Cancelled; {} processed; {} changed documents",
                self.status.processed, self.status.changed
            )
        } else if let Some(reason) = reason {
            format!(
                "Stopped: {reason}; {} processed, {} changed documents",
                self.status.processed, self.status.changed
            )
        } else if replaced {
            format!(
                "{} occurrences processed; {} changed documents",
                self.status.processed, self.status.changed
            )
        } else if let Some((wrapped, found)) = candidate {
            let revealed = owner.reveal_search_result(&found, None, run.navigation, &run.cancel)?;
            if revealed {
                self.stream_anchor = owner.tab.live.is_some().then(|| found.clone());
                self.status.current = Some(found);
                if self.status.rows.count != 0 {
                    self.results.reset_page(&mut self.status.rows);
                }
            }
            format!(
                "{} matches{}{}",
                self.status.total(),
                if wrapped && revealed { "; Wrapped" } else { "" },
                if revealed {
                    "; exact match differs from ordinary selection"
                } else {
                    ""
                },
            )
        } else if (listing || unreached) && self.status.total() != 0 {
            format!("{} matches", self.status.total())
        } else if run.wrap || listing {
            "No matches".into()
        } else {
            "No further matches".into()
        };
        if !decorating && run.cancel.is_cancelled() {
            self.status.message = format!(
                "Cancelled; {} processed; {} changed documents",
                self.status.processed, self.status.changed
            );
        }
        if let Some(submission) = run.submission {
            self.status.find_submission = Some(submission);
        }
        if !replaced
            && !decorating
            && !run.cancel.is_cancelled()
            && self
                .status
                .outcomes
                .iter()
                .any(|outcome| outcome.message != COMPLETE)
        {
            self.status.message = if self.status.current.is_none() {
                "Search incomplete/stale; inspect Search summary".into()
            } else {
                format!("{}; Incomplete/stale", self.status.message)
            };
        }
        if !replaced && !decorating && successful && self.status.processed != 0 {
            self.status.message = format!(
                "{}{} processed; {} changed documents; {}",
                self.status.processed,
                if listing { " occurrences" } else { "" },
                self.status.changed,
                self.status.message
            );
        }
        if changed_scope && !replaced && !decorating {
            self.status.message = "Current tab changed; press Find".into();
        }
        if !decorating {
            self.tab_message = Some(self.status.message.clone());
            if !successful && let Some(token) = self.count.take() {
                // The confirmation says the count stopped.
                self.status.counted = Some((token, Counts::default()));
            }
        }
        if !replaced && !decorating {
            self.remember_found(owner);
            // One that the same search did not come to this time stays as it is.
            for outcome in &self.status.outcomes {
                if outcome.message.starts_with(SKIPPED) {
                    self.left_out.insert(outcome.tab);
                } else if outcome.message == COMPLETE {
                    self.left_out.remove(&outcome.tab);
                }
            }
        }
        if run.request.operation == Operation::ReplaceAll {
            for outcome in &self.status.outcomes {
                // The others were not reached, or say themselves why they
                // were left as they are.
                let reached = outcome.count != 0 || outcome.message == UNCHANGED;
                if let Some(expected) = self.found.get(&outcome.tab)
                    && reached
                    && *expected != outcome.count
                {
                    let label = owner.label_of(outcome.tab);
                    self.notices
                        .push(changed_since(&label, outcome.count, *expected));
                }
            }
        }
        if replaced {
            // These have another text now.
            for outcome in self.status.outcomes.iter().filter(|done| done.count != 0) {
                self.found.remove(&outcome.tab);
            }
        }
        if run.request.operation == Operation::ReplaceAll {
            let expect = std::mem::take(&mut run.expect);
            let outcomes = self.status.outcomes.iter().filter(|_| !expect.is_empty());
            let reached: HashMap<TabId, (u64, &str)> = outcomes
                .map(|outcome| (outcome.tab, (outcome.count, &*outcome.message)))
                .collect();
            for file in expect {
                let (label, expected) = (file.label, file.count);
                // A tab whose file cannot be opened was never searched.
                let replaced = file
                    .tab
                    .filter(|tab| {
                        owner.state(*tab).is_some_and(|state| !state.open_failed)
                            && !self.unopenable.contains(tab)
                    })
                    .and_then(|tab| reached.get(&tab).copied());
                let left = replaced.and_then(|(_, message)| message.strip_prefix(SKIPPED));
                match replaced.map(|(count, _)| count) {
                    Some(count) if count == expected => {}
                    _ if let Some(reason) = left => self
                        .notices
                        .push(format!("{label} was not changed: {reason}")),
                    // A run that was cancelled or stopped never reached
                    // the file: nothing says it changed.
                    Some(0) if !successful => self
                        .notices
                        .push(format!("{label} was not changed: Replace All stopped")),
                    Some(count) => self.notices.push(changed_since(&label, count, expected)),
                    None => self
                        .notices
                        .push(format!("{label} was not changed: it could not be opened")),
                }
            }
        }
        let auto = replaced
            && successful
            && run.request.operation == Operation::ReplaceNext
            && !run.cancel.is_cancelled()
            && run.navigation == owner.view_cancel.search_navigation.load(Ordering::Acquire);
        let refresh_list = replaced
            && successful
            && run.request.browse
            && matches!(
                run.request.operation,
                Operation::ReplaceAll | Operation::ReplaceNext
            )
            && !auto
            && self.query.as_ref() == Some(&run.request.query)
            && self.result_scope.is_some()
            && self.status.changed != 0
            && self.deferred.is_none();
        // The completed worker is joined and publication reconciled. Its full
        // reservation must be released before admitting a continuation/retry.
        drop(run._permit);
        if let Some((action, sequence)) = self.deferred.take() {
            let prior = owner.active_sequence;
            owner.active_sequence = sequence;
            let result = owner.action(action);
            owner.active_sequence = prior;
            result?;
        } else if auto {
            let processed = self.status.processed;
            let changed = self.status.changed;
            let acknowledged = run.exact.as_ref().and_then(|exact| {
                self.status
                    .outcomes
                    .iter()
                    .find(|outcome| outcome.tab == exact.tab)
                    .cloned()
            });
            run.request.operation = Operation::Next;
            let mut request = run.request;
            // The continuation is installed as an exact anchor, even for a no-op.
            self.status.current = run.exact;
            request.operation = Operation::Next;
            self.start(owner, request, false)?;
            self.status.processed = processed;
            self.status.changed = changed;
            self.status.replacement_ack = acknowledged;
        } else if refresh_list {
            let processed = self.status.processed;
            let changed = self.status.changed;
            let outcomes = self.status.outcomes.clone();
            let mut request = run.request;
            request.operation = Operation::List;
            self.start(owner, request, false)?;
            self.status.processed = processed;
            self.status.changed = changed;
            self.status.replacement_outcomes = outcomes;
        } else if let Some(run) = self.pending.take() {
            self.admit(owner, run)?;
        }
        self.start_maintenance(owner);
        Ok(())
    }

    /// Remember at most one reclamation request per open tab. Failed attempts
    /// wait for a new acknowledged action instead of spinning on an I/O error.
    pub(super) fn queue_maintenance(&mut self, tab: TabId) {
        if !self.maintenance.iter().any(|entry| entry.0 == tab) {
            self.maintenance.push((tab, None));
        }
    }

    fn start_maintenance(&mut self, owner: &mut Coordinator) {
        if self.busy() || owner.saving.is_some() || !owner.saves.is_empty() {
            return;
        }
        self.maintenance.retain(|(tab, _)| {
            owner
                .state(*tab)
                .and_then(|s| s.info.as_ref())
                .is_some_and(|i| i.compaction_pending)
        });
        let Some(entry) = self.maintenance.iter_mut().find(|(tab, attempted)| {
            *attempted != Some(owner.acknowledged)
                && owner.state(*tab).is_some_and(|s| {
                    s.rest == super::session::Rest::Awake
                        && s.pending_edit.is_none()
                        && !s.screen.loading
                })
        }) else {
            return;
        };
        let tab = entry.0;
        entry.1 = Some(owner.acknowledged);
        let result = (|| {
            let permit = owner
                .service
                .reserve_interaction(crate::search::WORK_BYTES - (256 << 10))?;
            let document = owner
                .state(tab)
                .and_then(|s| s.screen.document)
                .ok_or(Error::Closed)?;
            let task = match owner.call_background(Request::PrepareEdit(document))? {
                Response::EditTask(task) => task,
                _ => return Err(Error::CorruptStorage),
            };
            let cancel = Cancellation::default();
            *owner
                .view_cancel
                .search
                .lock()
                .map_err(|_| Error::CorruptStorage)? = cancel.clone();
            let token = cancel.clone();
            let handle = thread::Builder::new()
                .name("ede-search-maintain".into())
                .spawn(move || task.compact(&token))?;
            Ok(Maintenance {
                tab,
                cancel,
                handle,
                _permit: permit,
            })
        })();
        match result {
            Ok(work) => self.maintaining = Some(work),
            Err(error) => owner.event(Event::Failure(format!("Storage cleanup: {error}"))),
        }
    }

    /// Publication changes storage only. Text revision, selection and undo views
    /// remain valid, and save-baseline/lease guards are checked on the owner.
    fn poll_maintenance(&mut self, owner: &mut Coordinator) -> Result<bool, Error> {
        let Some(work) = self.maintaining.take() else {
            return Ok(false);
        };
        if !work.handle.is_finished() {
            self.maintaining = Some(work);
            return Ok(true);
        }
        let result = work
            .handle
            .join()
            .map_err(|_| Error::CorruptStorage)
            .and_then(|r| r)
            .and_then(|prepared| {
                work.cancel.check()?;
                let document = prepared.before().document();
                match owner.call_background(Request::FinishEdit {
                    document,
                    prepared: Box::new(prepared),
                })? {
                    Response::Edited(report) => Ok(report),
                    _ => Err(Error::CorruptStorage),
                }
            });
        match result {
            Ok(report) => {
                if let Some(target) = owner.state_mut(work.tab) {
                    target.apply_info(report.info);
                }
                self.maintenance.retain(|entry| entry.0 != work.tab);
            }
            Err(Error::Cancelled | Error::Busy | Error::StaleRevision | Error::Closed) => {}
            Err(error) => owner.event(Event::Failure(format!("Storage cleanup: {error}"))),
        }
        drop(work._permit);
        if let Some(run) = self.pending.take() {
            self.admit(owner, run)?;
        }
        Ok(true)
    }
}

impl Coordinator {
    /// Resolve the target and viewport before committing a navigation action. The
    /// terminal can revoke authority while storage reads or view preparation wait.
    fn reveal_search_result(
        &mut self,
        found: &Found,
        caret: Option<u64>,
        navigation: u64,
        cancel: &Cancellation,
    ) -> Result<bool, Error> {
        let authority = cancel.for_epoch(self.view_cancel.search_navigation.clone(), navigation);
        if authority.is_cancelled() || self.parked_action {
            return Ok(false);
        }
        let snapshot = self.background_snapshot(found.tab, found.document)?;
        if snapshot.revision() != found.revision || authority.is_cancelled() {
            return Ok(false);
        }
        let mut text = Text::new(&snapshot, &authority);
        let position = match caret.map_or_else(
            || {
                let ceil = text.ceil(found.range.start)?;
                if ceil == found.range.start {
                    Ok(ceil)
                } else {
                    text.previous(ceil)
                }
            },
            Ok,
        ) {
            Ok(caret) => Position {
                caret,
                anchor: caret,
            },
            Err(Error::Cancelled) if authority.is_cancelled() => return Ok(false),
            Err(error) => return Err(error),
        };
        let target = self.state(found.tab).ok_or(Error::Closed)?;
        let request = ViewRequest {
            position,
            top: target.top,
            left: target.left,
            width: self.width,
            height: self.height,
            reveal: crate::text::Reveal::Caret,
            generation: self.generation,
            gutter: self.gutter_for(&snapshot),
        };
        let same_tab = self.tab.screen.tab == Some(found.tab);
        let mut cache = if same_tab {
            std::mem::take(&mut self.cache)
        } else {
            Checkpoints::default()
        };
        // As in ordinary layout, retain at most the displayed view and one in flight.
        self.tab.screen.view = None;
        if let Ok(mut slot) = self.output.lock() {
            slot.take();
        }
        let result = text.view_revealing_match(
            request,
            &mut cache,
            (self.search_cover != 0)
                .then_some((self.search_cover, found.range.end.saturating_sub(1))),
            &self.layouts,
        );
        let default = self.default_line_ending;
        if result.is_ok()
            && let Some(target) = self.state_mut(found.tab)
        {
            target.detect_line_ending(&snapshot, default, &authority);
        }
        drop(snapshot);
        match result {
            Ok(view) if !authority.is_cancelled() => {
                self.activate(found.tab);
                self.tab.pause_follow();
                self.tab.single();
                self.tab.screen.position = position;
                self.tab.preferred = None;
                self.tab.top = view.top;
                self.tab.left = view.left;
                self.tab.gutter = view.gutter;
                self.tab.caret_visible = view.cursor.is_some();
                self.tab.screen.view = Some(Arc::new(view));
                self.tab.view_retry = None;
                self.cache = cache;
                Ok(true)
            }
            result => {
                let error = result.err();
                if same_tab {
                    self.cache = cache;
                }
                self.layout(false)?;
                match error {
                    Some(Error::Cancelled) | None => Ok(false),
                    Some(error) => Err(error),
                }
            }
        }
    }

    pub(super) fn start_search(&mut self, request: SearchRequest) -> Result<(), Error> {
        // The pane can be open when such a session comes on screen.
        if let Some(server) = self.waiting_server() {
            self.search.cancel(true);
            self.search.refuse(super::servers::not_connected(&server));
            return Ok(());
        }
        let mut state = std::mem::take(&mut self.search);
        let result = state.start(self, request, true);
        self.search = state;
        result
    }
    fn search_view(&self, tab: TabId) -> Result<ViewState, Error> {
        let state = self.state(tab).ok_or(Error::Closed)?;
        Ok(ViewState {
            position: state.screen.position,
            top: state.top,
            left: state.left,
            preferred: state.preferred,
            generation: self.generation,
            width: self.width,
            height: self.height,
            numbers: self.numbers,
        })
    }
    pub(super) fn poll_search(&mut self) -> Result<bool, Error> {
        let mut state = std::mem::take(&mut self.search);
        let result = state.poll(self);
        if let Err(error) = &result {
            let decorating = state.operation == Some(Operation::Decorate);
            state.cancel(false);
            // The folder scan goes on; a cancelled run is still to be reaped.
            state.refresh_busy();
            state.status.replacing = false;
            self.give_back_tab();
            self.view_cancel
                .search_replacing
                .store(false, Ordering::Release);
            if !decorating {
                state.status.message = format!(
                    "Stopped: {error}; {} processed, {} changed documents",
                    state.status.processed, state.status.changed
                );
                let active = state.active_target;
                state.complete_outcomes(|tab| {
                    if active == Some(tab) {
                        error.to_string()
                    } else {
                        "Unprocessed".into()
                    }
                });
                // Kept for the final message once the folder scan ends, so
                // the reason is not lost behind the scan's progress.
                state.tab_message = Some(state.status.message.clone());
            }
            if let Some((action, sequence)) = state.deferred.take() {
                let previous = self.active_sequence;
                self.active_sequence = sequence;
                let deferred = self.action(action);
                self.active_sequence = previous;
                if let Err(error) = deferred {
                    self.event(Event::Failure(error.to_string()));
                }
            }
        }
        self.search = state;
        result
    }
}

impl State {
    fn poll(&mut self, owner: &mut Coordinator) -> Result<bool, Error> {
        let revealed = self.poll_reveal(owner)?;
        let run = self.poll_run(owner)?;
        let folder = self.poll_folder(owner);
        if self.status.notices != self.notices {
            self.status.notices = self.notices.clone();
        }
        Ok(revealed | run | folder)
    }

    /// Say of every target without an outcome why it has none, and list the
    /// outcomes in the order of the tabs.
    fn complete_outcomes(&mut self, message: impl Fn(TabId) -> String) {
        let places: HashMap<TabId, usize> = self.targets.iter().copied().zip(0..).collect();
        let mut missing: HashSet<TabId> = self.targets.iter().copied().collect();
        for outcome in &self.status.outcomes {
            missing.remove(&outcome.tab);
        }
        self.status
            .outcomes
            .extend(missing.into_iter().map(|tab| Outcome {
                tab,
                count: 0,
                revision: None,
                message: message(tab),
            }));
        self.status
            .outcomes
            .sort_by_key(|outcome| places.get(&outcome.tab).copied());
    }

    /// Tabs whose texts were searched without them, and that are awake by now: what
    /// was found belongs to the document, once that has the text that was searched.
    /// Returns whether results were lost because it has another one.
    fn settle_unread(&mut self, owner: &Coordinator) -> bool {
        if self.unread.is_empty() {
            return false;
        }
        let mut lost = false;
        for id in owner.awake_tabs() {
            let Some(unread) = self.unread.get(&id) else {
                continue;
            };
            let Some(state) = owner.state(id).filter(|state| !state.screen.loading) else {
                continue;
            };
            let (Some(document), Some(info)) = (state.screen.document, &state.info) else {
                continue;
            };
            let is_changed =
                owner.may_have_unsaved(id) || state.screen.path.is_some() && state.screen.modified;
            let same = (info.revision == document::Revision(0) || !is_changed)
                && unread.is_loaded_from(info.file_observation.as_ref(), owner.loaded_content(id));
            if !same && owner.catches_up(id) {
                continue;
            }
            self.unread.remove(&id);
            if !same {
                lost = true;
                self.lose_results(id);
                continue;
            }
            let of = Origin::Document(document, info.revision);
            for index in self.results.live.iter_mut().filter(|index| index.tab == id) {
                index.of = of.clone();
            }
            let candidates = self.run.iter_mut().flat_map(|run| &mut run.candidates);
            for candidate in candidates.filter(|candidate| candidate.tab == id) {
                candidate.of = of.clone();
            }
            for outcome in &mut self.status.outcomes {
                if outcome.tab == id && outcome.message == COMPLETE {
                    outcome.revision = Some(info.revision);
                }
            }
        }
        lost
    }

    /// Keep how many matches were found in the tabs that are asleep or not
    /// loaded now, for [`Self::found`].
    fn remember_found(&mut self, owner: &Coordinator) {
        let found = self.status.outcomes.iter().filter(|outcome| {
            let state = owner.state(outcome.tab);
            outcome.message == COMPLETE
                && state.is_some_and(|state| state.rest != super::session::Rest::Awake)
        });
        self.found
            .extend(found.map(|found| (found.tab, found.count)));
    }

    /// What was found in tab `id` is of a text that is gone.
    fn lose_results(&mut self, id: TabId) {
        self.unread.remove(&id);
        self.results.live.retain(|index| index.tab != id);
        if let Some(run) = &mut self.run {
            run.candidates.retain(|candidate| candidate.tab != id);
        }
        for outcome in &mut self.status.outcomes {
            if outcome.tab == id {
                outcome.message = STALE.into();
                outcome.count = 0;
            }
        }
    }

    /// Whether to compare all results with the tabs that they are of now. There
    /// can be thousands, and most polls find that nothing has happened.
    fn is_check_due(&mut self, owner: &Coordinator) -> bool {
        let state = owner.awake_state();
        let same = self
            .checked
            .is_some_and(|(at, checked)| checked == state && at.elapsed() < CHECK_AGAIN);
        if same && self.run.is_none() {
            return false;
        }
        self.checked = Some((Instant::now(), state));
        true
    }

    fn poll_run(&mut self, owner: &mut Coordinator) -> Result<bool, Error> {
        let all = self.is_check_due(owner);
        let different_target = self
            .result_scope
            .is_some_and(|(all, tab)| !all && tab != owner.tab.screen.tab);
        let mut results_changed = if different_target {
            self.result_scope = None;
            self.results.live.clear();
            self.results.changes.clear();
            self.status.outcomes.clear();
            self.status.current = None;
            self.status.rows.feedback_incomplete = false;
            self.status.message = "Current tab changed; press Find".into();
            true
        } else if all {
            let lost = self.settle_unread(owner);
            self.results.prune(owner) | lost
        } else {
            false
        };
        if results_changed {
            self.results.reset_page(&mut self.status.rows);
        }
        let mut page = self
            .results
            .poll(owner, &mut self.status, self.run.is_none())?;
        if let Some(tab) = page.stale {
            self.lose_results(tab);
            self.results.reset_page(&mut self.status.rows);
            results_changed = true;
        }
        let page_changed = page.changed;
        match page
            .jump
            .take()
            .map(|jump| (jump.to, jump.row, jump.ordinal, jump.navigation))
        {
            Some((JumpTo::Tab { found, caret }, row, ordinal, navigation)) => {
                if owner.reveal_search_result(
                    &found,
                    Some(caret),
                    navigation,
                    &Cancellation::default(),
                )? {
                    self.stream_anchor = owner.tab.live.is_some().then(|| found.clone());
                    self.status.current = Some(found);
                    self.status.rows.current = Some(row);
                    self.status.rows.ordinal = ordinal;
                    self.file_selection = None;
                }
            }
            Some((JumpTo::Unread { tab, hit }, row, ordinal, navigation)) => {
                owner.switch_tab(tab)?;
                self.reveal = Some(Reveal {
                    tab,
                    label: owner.label_of(tab),
                    hit: *hit,
                    whole_word: self.query.as_ref().is_some_and(|query| query.whole_word),
                    row,
                    ordinal,
                    navigation,
                });
            }
            Some((JumpTo::File { file, hit }, row, ordinal, navigation)) => {
                self.open_result(owner, &file, hit, row, ordinal, navigation)?;
            }
            None => {}
        }
        // A page cannot tell an unopened file's selected row; keep it while
        // its revealed match is still the current one.
        if let Some((row, ordinal, found)) = &self.file_selection {
            if self.status.current.as_ref() == Some(found) {
                if self.status.rows.current.is_none() && *row < self.status.rows.count {
                    self.status.rows.current = Some(*row);
                    self.status.rows.ordinal = *ordinal;
                }
            } else {
                self.file_selection = None;
            }
        }
        if self.maintaining.is_some() {
            return self.poll_maintenance(owner);
        }
        // Refresh/undo/edit invalidate counts without ever applying old ranges.
        let mut invalidated = results_changed;
        for outcome in self.status.outcomes.iter_mut().filter(|_| all) {
            if outcome.revision.is_some_and(|revision| {
                owner
                    .state(outcome.tab)
                    .and_then(|s| s.info.as_ref())
                    .is_none_or(|i| i.revision != revision)
            }) {
                invalidated |= outcome.message != STALE;
                outcome.message = STALE.into();
                outcome.count = 0;
            }
        }
        if invalidated {
            self.status.message = "Results stale/incomplete; search again".into();
        }
        if self.status.current.as_ref().is_some_and(|found| {
            owner
                .state(found.tab)
                .and_then(|s| s.info.as_ref())
                .is_none_or(|i| i.revision != found.revision)
        }) {
            self.status.current = None;
        }
        if self.status.current.is_none() && self.status.rows.current.take().is_some() {
            self.status.rows.ordinal = None;
            invalidated = true;
        }
        let Some(mut run) = self.run.take() else {
            self.start_maintenance(owner);
            if self.maintaining.is_some() {
                return Ok(true);
            }
            if self.decorations_enabled
                && let (Some(query), Some(tab), Some(info), Some(view)) = (
                    self.query.clone(),
                    owner.tab.screen.tab,
                    owner.tab.info.as_ref(),
                    owner.tab.screen.view.as_ref(),
                )
            {
                let key = (tab, info.revision, owner.generation, view.top, view.left);
                if self.status.decorated != Some(key) {
                    self.start(
                        owner,
                        SearchRequest {
                            replacement_scope: None,
                            navigation: None,
                            query,
                            replacement: String::new(),
                            all: false,
                            operation: Operation::Decorate,
                            browse: false,
                            expected: None,
                            folder: None,
                            count: None,
                        },
                        false,
                    )?;
                    return Ok(true);
                }
            }
            return Ok(invalidated || page_changed);
        };
        self.status.progress = *run.progress.lock().map_err(|_| Error::CorruptStorage)?;
        if let Some(worker) = run.worker.take() {
            if !worker.handle.is_finished() {
                run.worker = Some(worker);
                self.run = Some(run);
                return Ok(true);
            }
            let tab = worker.tab;
            let finished = worker
                .handle
                .join()
                .map_err(|_| Error::CorruptStorage)
                .and_then(|r| r);
            match finished {
                Err(error) => {
                    if run.request.operation != Operation::Decorate {
                        self.status.outcomes.push(Outcome {
                            tab,
                            count: 0,
                            revision: None,
                            message: error.to_string(),
                        });
                    }
                    self.finish(owner, run, Some(error.to_string()))?;
                    return Ok(true);
                }
                Ok(Finished::Scanned(scan)) => {
                    if run.cancel.is_cancelled() {
                        self.finish(owner, run, None)?;
                        return Ok(true);
                    }
                    let valid = owner
                        .state(tab)
                        .and_then(|s| s.info.as_ref())
                        .is_some_and(|i| i.revision == scan.revision);
                    if run.request.operation == Operation::Decorate {
                        if valid && owner.tab.screen.tab == Some(tab) {
                            self.status.decorated =
                                Some((tab, scan.revision, scan.layout, scan.top, scan.left));
                            self.status.decorations = scan.decorations;
                            self.status.partial_highlighting = scan.partial;
                        }
                        self.finish(owner, run, None)?;
                        return Ok(true);
                    }
                    self.status.outcomes.push(Outcome {
                        tab,
                        count: if valid { scan.tally.count } else { 0 },
                        revision: Some(scan.revision),
                        message: if valid { COMPLETE } else { STALE }.into(),
                    });
                    if valid {
                        let place = run.next - 1;
                        let seen = Seen {
                            of: Origin::Document(scan.document, scan.revision),
                            extent: scan.extent,
                            tally: scan.tally,
                            index: scan.index,
                            changes: scan.changes,
                        };
                        self.take_matches(owner, &mut run, tab, place, seen);
                        if owner.tab.screen.tab == Some(tab) {
                            self.status.decorated =
                                Some((tab, scan.revision, scan.layout, scan.top, scan.left));
                            self.status.decorations = scan.decorations;
                            self.status.partial_highlighting = scan.partial;
                        }
                    }
                }
                Ok(Finished::Looked(looked)) => {
                    if run.cancel.is_cancelled() {
                        self.finish(owner, run, None)?;
                        return Ok(true);
                    }
                    for looked in looked {
                        run.next = looked.place + 1;
                        match looked.found {
                            Ok(seen) => {
                                self.take_seen(owner, &mut run, looked.tab, looked.place, seen)
                            }
                            Err(Unseen::Refused(Refusal::Left(left))) => {
                                self.leave_out(looked.tab, left);
                            }
                            Err(Unseen::Refused(Refusal::Load)) => {
                                // The tabs after it are looked at again.
                                run.next = looked.place;
                                run.load = Some(looked.tab);
                                break;
                            }
                            Err(Unseen::Passed(error)) => {
                                self.status.outcomes.push(Outcome {
                                    tab: looked.tab,
                                    count: 0,
                                    revision: None,
                                    message: format!("{SKIPPED}{error}"),
                                });
                            }
                            Err(Unseen::Failed(error)) => {
                                self.status.outcomes.push(Outcome {
                                    tab: looked.tab,
                                    count: 0,
                                    revision: None,
                                    message: error.to_string(),
                                });
                                self.finish(owner, run, Some(error.to_string()))?;
                                return Ok(true);
                            }
                        }
                    }
                }
                Ok(Finished::Prepared(prepared, count, receipt)) => {
                    if run.cancel.is_cancelled() {
                        self.finish(owner, run, Some("Cancelled before publication".into()))?;
                        return Ok(true);
                    }
                    let before = owner.search_view(tab)?;
                    let cancel = run.cancel.clone();
                    let handle =
                        thread::Builder::new()
                            .name("ede-search-map".into())
                            .spawn(move || {
                                let mut offsets = [
                                    before.position.caret,
                                    before.position.anchor,
                                    prepared
                                        .before()
                                        .locate_line(
                                            before.top.min(prepared.before().line_count() - 1),
                                            &cancel,
                                        )?
                                        .0,
                                ];
                                prepared.map_offsets(&mut offsets, &cancel)?;
                                let snapshot = prepared.snapshot()?;
                                let mut text = Text::new(&snapshot, &cancel);
                                let position = Position {
                                    caret: text.ceil(offsets[0].min(snapshot.len()))?,
                                    anchor: text.ceil(offsets[1].min(snapshot.len()))?,
                                };
                                let cursor = text
                                    .coordinates(position.caret, &mut Checkpoints::default())
                                    .ok();
                                let top = snapshot
                                    .line_of_offset(ByteOffset(offsets[2].min(snapshot.len())))?;
                                let left = text.clamp_left(
                                    top,
                                    before.height,
                                    before.left,
                                    &mut Checkpoints::default(),
                                )?;
                                Ok(Finished::Mapped(
                                    prepared,
                                    count,
                                    Mapping {
                                        before,
                                        position,
                                        cursor,
                                        top,
                                        left,
                                    },
                                    receipt,
                                ))
                            })?;
                    run.worker = Some(Worker { tab, handle });
                    self.run = Some(run);
                    return Ok(true);
                }
                Ok(Finished::Mapped(prepared, count, mapping, receipt)) => {
                    if owner.state(tab).is_none_or(|target| {
                        target.capability == crate::search::Capability::ReadOnly
                    }) {
                        self.status.outcomes.push(Outcome {
                            tab,
                            count: 0,
                            revision: None,
                            message: "Skipped: read-only or closed".into(),
                        });
                        self.finish(owner, run, Some("Target became unavailable".into()))?;
                        return Ok(true);
                    }
                    if owner.search_view(tab)? != mapping.before {
                        let handle =
                            thread::spawn(move || Ok(Finished::Prepared(prepared, count, receipt)));
                        run.worker = Some(Worker { tab, handle });
                        self.run = Some(run);
                        return Ok(true);
                    }
                    let document = prepared.before().document();
                    let expected = prepared.before().revision();
                    // A tab whose text stays needs no room among those with
                    // unsaved changes.
                    let admitted = if prepared.changes_text() {
                        owner.admit_shared_edit(tab)
                    } else {
                        Ok(())
                    };
                    let result = admitted.and_then(|()| {
                        owner.call_background(Request::FinishEdit { document, prepared })
                    });
                    let report = match result {
                        Ok(Response::Edited(report)) => report,
                        Ok(_) => return Err(Error::CorruptStorage),
                        Err(error) => {
                            self.status.outcomes.push(Outcome {
                                tab,
                                count: 0,
                                revision: Some(expected),
                                message: error.to_string(),
                            });
                            self.finish(owner, run, Some(error.to_string()))?;
                            return Ok(true);
                        }
                    };
                    // A scratch whose text stays has not changed since it was stored.
                    if report.changed
                        && let Some(target) = owner.state_mut(tab)
                    {
                        let before = target.selections();
                        target.apply_info(report.info.clone());
                        target.single();
                        target.screen.position = mapping.position;
                        target.parked_cursor = mapping.cursor;
                        target.top = mapping.top;
                        target.left = mapping.left;
                        target.preferred = mapping.before.preferred;
                        target.undo_views.record(
                            before,
                            mapping.position.into(),
                            report.history_pruned,
                        );
                        target.screen.view = None;
                    }
                    if report.info.compaction_pending {
                        self.queue_maintenance(tab);
                    }
                    self.status.processed = self
                        .status
                        .processed
                        .checked_add(count)
                        .ok_or(Error::ResourceLimit("replacement count overflow"))?;
                    self.status.changed += usize::from(report.changed);
                    if report.changed
                        && run.request.browse
                        && self.query.as_ref() == Some(&run.request.query)
                        && self.result_scope.is_some()
                    {
                        if !run.receipts_started {
                            self.results.changes.clear();
                            self.status.rows.feedback_incomplete = false;
                            run.receipts_started = true;
                        }
                        self.results.live.retain(|index| index.tab != tab);
                        let (index, failed) = receipt;
                        if let (Some(mut index), Some(replaced)) = (index, report.before) {
                            index.of = Origin::Document(document, report.info.revision);
                            self.results.add_change(index, replaced);
                        }
                        self.status.rows.feedback_incomplete |= failed;
                        self.results.reset_page(&mut self.status.rows);
                    }
                    self.status.outcomes.push(Outcome {
                        tab,
                        count,
                        revision: Some(report.info.revision),
                        message: if report.changed {
                            format!("Replaced; {} history entries pruned", report.history_pruned)
                        } else {
                            UNCHANGED.into()
                        },
                    });
                    if let Some(exact) = &mut run.exact {
                        exact.revision = report.info.revision;
                        exact.range.end = exact.range.start + run.request.replacement.len() as u64;
                    }
                    if owner.tab.screen.tab == Some(tab) {
                        owner.cache = Checkpoints::default();
                        owner.layout(false)?;
                    }
                }
            }
        }
        if run.cancel.is_cancelled() {
            self.finish(owner, run, None)?;
            return Ok(true);
        }
        if run.plan.is_some() {
            return self.plan(owner, run);
        }
        if run.request.operation == Operation::ReplaceNext {
            // The other tabs only have the next match.
            let only = run.exact.as_ref().map(|exact| exact.tab);
            while run.next < run.targets.len() && Some(run.targets[run.next]) != only {
                run.next += 1;
            }
        }
        if run.next == run.targets.len() {
            if !self.reach_candidate(owner, &mut run)? {
                self.run = Some(run);
                return Ok(false);
            }
            self.finish(owner, run, None)?;
            return Ok(true);
        }
        let tab = run.targets[run.next];
        self.announce(owner, &run, tab);
        let looks = !matches!(
            run.request.operation,
            Operation::Decorate | Operation::ReplaceNext | Operation::ReplaceAll
        );
        if looks && self.look(owner, &mut run)? {
            self.run = Some(run);
            return Ok(true);
        }
        let mut unavailable = None;
        if run.request.operation != Operation::Decorate {
            if run.asked != Some(tab) {
                if !owner.may_borrow(tab) {
                    self.run = Some(run);
                    return Ok(false);
                }
                run.asked = Some(tab);
                unavailable = owner.borrow_tab(tab).err().map(|error| error.to_string());
            }
            if owner.arrives(tab) || owner.catches_up(tab) {
                self.run = Some(run);
                return Ok(false);
            }
            unavailable = unavailable.or_else(|| owner.held_up(tab));
        }
        run.next += 1;
        let eligible = owner.state(tab).filter(|s| {
            s.rest == super::session::Rest::Awake
                && s.info.is_some()
                && !s.screen.loading
                && s.pending_edit.is_none()
        });
        let Some(target) = eligible else {
            self.status.outcomes.push(Outcome {
                tab,
                count: 0,
                revision: None,
                message: format!("{SKIPPED}{}", unavailable.as_deref().unwrap_or(UNAVAILABLE)),
            });
            self.run = Some(run);
            return Ok(true);
        };
        let document = target.screen.document.ok_or(Error::Busy)?;
        if matches!(
            run.request.operation,
            Operation::ReplaceNext | Operation::ReplaceAll
        ) && (run.read_only.contains(&tab)
            || target.capability == crate::search::Capability::ReadOnly)
        {
            self.status.outcomes.push(Outcome {
                tab,
                count: 0,
                revision: None,
                message: READ_ONLY.into(),
            });
            self.run = Some(run);
            return Ok(true);
        }
        let revision = target.info.as_ref().ok_or(Error::Busy)?.revision;
        let visible = target
            .screen
            .view
            .as_ref()
            .map(|view| {
                let start = view
                    .rows
                    .first()
                    .and_then(|r| r.spans.first())
                    .map_or(0, |s| s.bytes.start);
                start..view.rows.last().map_or(start, |r| r.end)
            })
            .unwrap_or(0..0);
        let layout = owner.generation;
        let (top, left) = (target.top, target.left);
        let request = run.request.clone();
        let bound = run.bound;
        let cancel = run.cancel.clone();
        let progress = run.progress.clone();
        let replacing = matches!(
            request.operation,
            Operation::ReplaceAll | Operation::ReplaceNext
        );
        if replacing {
            let task = match owner.call_background(Request::PrepareEdit(document))? {
                Response::EditTask(task) => task,
                _ => return Err(Error::CorruptStorage),
            };
            let mut transaction = match owner.call_background(Request::BeginTransaction {
                document,
                expected: revision,
            })? {
                Response::Transaction(t) => t,
                _ => return Err(Error::CorruptStorage),
            };
            let exact = run.exact.clone();
            let keep = run.keep.clone();
            let handle = thread::Builder::new()
                .name("ede-search-plan".into())
                .spawn(move || {
                    let mut index = Writer::new(&keep);
                    let record_change = |index: &mut Writer, range: TextRange| {
                        if request.browse {
                            match replacement_changes(task.snapshot(), &request, range, &cancel) {
                                Ok(true) => index.push(&(range.start().0..range.end().0)),
                                Ok(false) => {}
                                Err(_) => index.failed = true,
                            }
                        }
                    };
                    let count = if let Some(exact) = exact {
                        if exact.document != document || exact.revision != revision {
                            return Err(Error::StaleRevision);
                        }
                        let range = TextRange::new(exact.range.start, exact.range.end)?;
                        record_change(&mut index, range);
                        transaction.replace(range, request.replacement.as_bytes(), &cancel)?;
                        1
                    } else {
                        request
                            .query
                            .compile()?
                            .scan_admitted(
                                task.snapshot(),
                                &cancel,
                                ScanOptions::default(),
                                |range| {
                                    record_change(&mut index, range);
                                    transaction.replace(
                                        range,
                                        request.replacement.as_bytes(),
                                        &cancel,
                                    )?;
                                    Ok(true)
                                },
                                |p| {
                                    if let Ok(mut slot) = progress.lock() {
                                        *slot = p;
                                    }
                                },
                            )?
                            .matches
                    };
                    let change = if request.replacement.is_empty() {
                        "Removed"
                    } else {
                        "Replaced"
                    };
                    let of = Origin::Document(document, revision);
                    let receipt = index.finish(tab, of, Some(change));
                    let mut prepared = task.run(transaction, &cancel)?;
                    if receipt.is_some() {
                        prepared.keep_before();
                    }
                    Ok(Finished::Prepared(
                        Box::new(prepared),
                        count,
                        (receipt, index.failed),
                    ))
                })?;
            run.worker = Some(Worker { tab, handle });
        } else {
            let change_start = self.results.single_change_start(tab);
            let snapshot = owner.snapshot_for_search(tab, document)?;
            let resume = run
                .stream_resume
                .as_ref()
                .filter(|found| found.tab == tab && found.document == document)
                .map(|found| found.range.clone());
            if target_is_stream(owner, tab) && request.operation != Operation::Decorate {
                run.held_stream = Some(tab);
                self.status.message = format!(
                    "Retained history · {} bytes · ingestion continues",
                    snapshot.len()
                );
            }
            let keep = run.keep.clone();
            let handle = thread::Builder::new()
                .name("ede-search-scan".into())
                .spawn(move || {
                    let mut index = Writer::new(&keep);
                    let mut before_change = 0;
                    let mut result = ScanResult {
                        document,
                        revision,
                        extent: snapshot.len(),
                        tally: Tally {
                            bound,
                            backwards: request.operation == Operation::Previous,
                            resume,
                            ..Tally::default()
                        },
                        decorations: Vec::with_capacity(256),
                        partial: false,
                        layout,
                        top,
                        left,
                        index: (None, false),
                        changes: false,
                    };
                    request
                        .query
                        .compile()?
                        .scan_admitted(
                            &snapshot,
                            &cancel,
                            ScanOptions {
                                stop_after: (request.operation == Operation::Decorate)
                                    .then_some(visible.end),
                                ..ScanOptions::default()
                            },
                            |range| {
                                result.changes = result.changes
                                    || replacement_changes(&snapshot, &request, range, &cancel)?;
                                let range = range.start().0..range.end().0;
                                if change_start.is_some_and(|start| range.start < start) {
                                    before_change += 1;
                                }
                                index.push(&range);
                                result.tally.add(&range);
                                if range.start < visible.end && range.end > visible.start {
                                    if result.decorations.len() < 256 {
                                        result.decorations.push(range);
                                    } else {
                                        result.partial = true;
                                    }
                                }
                                Ok(true)
                            },
                            |p| {
                                if let Ok(mut slot) = progress.lock() {
                                    *slot = p;
                                }
                            },
                        )
                        .map(|p| result.tally.count = p.matches)?;
                    let of = Origin::Document(document, revision);
                    let finished = index.finish(tab, of, None).map(|mut index| {
                        index.before_change = change_start.map(|_| before_change);
                        index
                    });
                    result.index = (finished, index.failed);
                    Ok(Finished::Scanned(result))
                })?;
            run.worker = Some(Worker { tab, handle });
        }
        self.run = Some(run);
        Ok(true)
    }
}

/// Tabs that are searched where their texts lie, and what comes of a search.
impl State {
    fn announce(&mut self, owner: &Coordinator, run: &Run, tab: TabId) {
        self.active_target = Some(tab);
        if run.request.operation == Operation::Decorate {
            return;
        }
        let doing = if self.status.replacing {
            "Replacing"
        } else {
            "Searching"
        };
        self.status.message = format!("{doing} {}", owner.label_of(tab));
    }

    /// Say why nothing was done, and leave everything as it is.
    fn refuse(&mut self, message: String) {
        self.refresh_busy();
        self.status.replacing = false;
        self.status.rows.error = Some(message.clone());
        self.status.message = message;
    }

    /// Have a worker look at the next targets where their texts lie, as far as
    /// they need not be loaded or woken for it. Returns whether there are any.
    fn look(&mut self, owner: &mut Coordinator, run: &mut Run) -> Result<bool, Error> {
        let mut texts = Vec::new();
        let mut unread = Vec::new();
        let mut open = 0;
        let ahead = run.targets.iter().copied().zip(0..);
        for (tab, place) in ahead.skip(run.next).take(LOOK_AT) {
            let Some(state) = owner.state(tab) else {
                break;
            };
            if run.plan.is_some() && !run.is_editable(tab, state) {
                break;
            }
            let document = state.screen.document;
            let text = match state.rest {
                super::session::Rest::Awake => {
                    let counts = run.plan.as_ref().is_some_and(|plan| plan.count)
                        || self.left_out.contains(&tab);
                    let (Some(document), true) = (document, counts && open < AWAKE_AT_ONCE) else {
                        break;
                    };
                    // It is waited for when it is the next one.
                    let is_coming = owner.arrives(tab) || owner.catches_up(tab);
                    if is_coming || !state.is_searchable() {
                        break;
                    }
                    open += 1;
                    Some(LyingText::Open(owner.snapshot_for_search(tab, document)?))
                }
                _ if run.load == Some(tab) => break,
                // Another window has stored a newer text than it has.
                super::session::Rest::Asleep if owner.awaits_refresh(tab) => {
                    unread.push(tab);
                    None
                }
                super::session::Rest::Asleep => {
                    let file = state
                        .followed()
                        .filter(|_| owner.file_server(tab).is_none());
                    let text = document.ok_or(Error::Closed);
                    match text.and_then(|document| owner.closed_text(document)) {
                        Ok(text) => Some(LyingText::Closed(text, file)),
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        // Waking it says what is wrong with this tab alone.
                        Err(_) => {
                            run.load.get_or_insert(tab);
                            break;
                        }
                    }
                }
                super::session::Rest::NotLoaded => {
                    unread.push(tab);
                    None
                }
            };
            texts.push((place, tab, text));
        }
        let mut sources = owner.unread_sources(&unread)?.into_iter();
        let mut lying = Vec::with_capacity(texts.len());
        for (place, tab, text) in texts {
            let text = match text {
                Some(text) => text,
                None => match sources.next().flatten() {
                    Some(source) => LyingText::Unread(source),
                    None => {
                        run.load.get_or_insert(tab);
                        break;
                    }
                },
            };
            lying.push(Lying { place, tab, text });
        }
        let Some(first) = lying.first() else {
            return Ok(false);
        };
        run.load = None;
        let tab = first.tab;
        let looker = Looker {
            request: run.request.clone(),
            bound: run.bound,
            resume: run.stream_resume.as_ref().map(|found| found.range.clone()),
            keep: if run.plan.is_some() {
                Keep::Nothing
            } else {
                run.keep.clone()
            },
            limit: self.limits().size,
            cancel: run.cancel.clone(),
            progress: run.progress.clone(),
        };
        let handle = thread::Builder::new()
            .name("ede-search-look".into())
            .spawn(move || looker.look(lying))?;
        run.worker = Some(Worker { tab, handle });
        Ok(true)
    }

    /// The first pass of a Replace All, which finds out what tabs have a match
    /// and changes nothing. Tabs without one stay as they are, asleep or not
    /// loaded.
    fn plan(&mut self, owner: &mut Coordinator, mut run: Run) -> Result<bool, Error> {
        loop {
            let Some(tab) = run.targets.get(run.next).copied() else {
                return self.finish_plan(owner, run);
            };
            let state = owner.state(tab);
            let editable = state.is_some_and(|state| run.is_editable(tab, state));
            let is_left_out = self.left_out.contains(&tab);
            let Some(plan) = &mut run.plan else {
                return Err(Error::CorruptStorage);
            };
            if state.is_none_or(|state| state.rest == super::session::Rest::Awake) {
                if (plan.count || is_left_out) && editable {
                    if owner.arrives(tab) || owner.catches_up(tab) {
                        self.run = Some(run);
                        return Ok(false);
                    }
                    if state.is_some_and(TabState::is_searchable) {
                        self.announce(owner, &run, tab);
                        self.look(owner, &mut run)?;
                        self.run = Some(run);
                        return Ok(true);
                    }
                }
                let has_failed = state.is_some_and(|state| state.open_failed);
                if is_left_out && editable && !has_failed {
                    // It is being edited, so its matches are not known.
                    self.pass_left_out(tab);
                } else {
                    // It is at hand, and says for itself what there is to change.
                    plan.tabs.push(tab);
                }
                run.next += 1;
                continue;
            }
            if !editable {
                self.status.outcomes.push(Outcome {
                    tab,
                    count: 0,
                    revision: None,
                    message: READ_ONLY.into(),
                });
                run.next += 1;
                continue;
            }
            if run.load != Some(tab) {
                self.announce(owner, &run, tab);
                if self.look(owner, &mut run)? {
                    self.run = Some(run);
                    return Ok(true);
                }
                run.load = Some(tab);
                continue;
            }
            if !plan.count && !is_left_out {
                plan.tabs.push(tab);
                run.next += 1;
                continue;
            }
            if owner.may_borrow(tab)
                && let Err(error) = owner.borrow_tab(tab)
            {
                self.status.outcomes.push(Outcome {
                    tab,
                    count: 0,
                    revision: None,
                    message: format!("{SKIPPED}{error}"),
                });
                run.next += 1;
                continue;
            }
            self.run = Some(run);
            return Ok(false);
        }
    }

    /// Go on to change the tabs that have a match, unless they are more than
    /// can have unsaved changes.
    fn finish_plan(&mut self, owner: &mut Coordinator, mut run: Run) -> Result<bool, Error> {
        let plan = run.plan.take().unwrap_or_default();
        if plan.count
            && let Some(room) = owner.room_for_unsaved()?
            && plan.new > room
        {
            let refusal = too_many(plan.new, room);
            self.finish(owner, run, Some(refusal.clone()))?;
            self.tab_message = None;
            self.refuse(refusal);
            return Ok(true);
        }
        run.targets = plan.tabs;
        run.next = 0;
        run.load = None;
        self.run = Some(run);
        Ok(true)
    }

    /// Take what a worker has found in a tab that it looked at.
    fn take_seen(
        &mut self,
        owner: &Coordinator,
        run: &mut Run,
        tab: TabId,
        place: usize,
        seen: Seen,
    ) {
        let revision = match &seen.of {
            Origin::Document(_, revision) => Some(*revision),
            Origin::Unread(unread) => {
                self.unread.insert(tab, unread.clone());
                None
            }
        };
        if let Some(plan) = &mut run.plan
            && seen.tally.count != 0
        {
            if self.left_out.contains(&tab) {
                self.pass_left_out(tab);
                return;
            }
            plan.tabs.push(tab);
            plan.new += usize::from(seen.changes && !owner.may_have_unsaved(tab));
            return;
        }
        let valid = owner.state(tab).is_some_and(|state| {
            let now = state.info.as_ref().map(|info| info.revision);
            revision.is_none() || revision == now
        });
        self.status.outcomes.push(Outcome {
            tab,
            count: if valid { seen.tally.count } else { 0 },
            revision,
            message: match (valid, &run.plan) {
                (true, None) => COMPLETE,
                (true, Some(_)) => UNCHANGED,
                (false, _) => STALE,
            }
            .into(),
        });
        if valid && run.plan.is_none() {
            self.take_matches(owner, run, tab, place, seen);
        }
    }

    /// List the matches of the target at `place`, and consider them to go to.
    fn take_matches(
        &mut self,
        owner: &Coordinator,
        run: &mut Run,
        tab: TabId,
        place: usize,
        seen: Seen,
    ) {
        if seen.changes {
            self.same.1.remove(&tab);
        } else {
            self.same.1.insert(tab);
        }
        let (index, failed) = seen.index;
        if self.query.as_ref() == Some(&run.request.query) && self.result_scope.is_some() {
            if let Some(index) = index {
                self.results.live.push(index);
                self.results.reset_page(&mut self.status.rows);
            }
            if failed {
                self.status.rows.error = Some(INCOMPLETE.into());
            }
        }
        let tally = seen.tally;
        let previous = run.request.operation == Operation::Previous;
        let n = run.targets.len();
        let (rank, wrapped, range) = if place == run.anchor {
            if tally.eligible.is_some() {
                (0, false, tally.eligible)
            } else {
                (n, true, if previous { tally.last } else { tally.first })
            }
        } else if previous {
            ((run.anchor + n - place) % n, place > run.anchor, tally.last)
        } else {
            (
                (place + n - run.anchor) % n,
                place < run.anchor,
                tally.first,
            )
        };
        if let Some(range) = range
            && (run.wrap || !wrapped)
        {
            let fallback = if previous && range.end == seen.extent {
                if place == run.anchor && !wrapped {
                    tally.preceding_eligible
                } else {
                    tally.penultimate
                }
            } else {
                None
            };
            for range in std::iter::once(range).chain(fallback) {
                run.candidates.push(Candidate {
                    rank,
                    wrapped,
                    tab,
                    of: seen.of.clone(),
                    range,
                    extent: seen.extent,
                });
            }
        }
        run.held_stream = run
            .candidates
            .iter()
            .min_by_key(|candidate| candidate.rank)
            .map(|candidate| candidate.tab)
            .filter(|tab| target_is_stream(owner, *tab));
    }

    /// Pass by a tab that has no text to search. It is not loaded for that: ede
    /// cannot open its file either.
    fn leave_out(&mut self, tab: TabId, left: Left) {
        if matches!(left, Left::Special | Left::Unreadable) {
            self.status.skipped.add(left);
        }
        self.unopenable.insert(tab);
        self.status.outcomes.push(Outcome {
            tab,
            count: 0,
            revision: None,
            message: format!("Skipped: {UNAVAILABLE}"),
        });
    }

    /// Pass by a tab that the search left out ([`Self::left_out`]). It has a text by
    /// now, but nobody was told of the matches in that.
    fn pass_left_out(&mut self, tab: TabId) {
        self.status.outcomes.push(Outcome {
            tab,
            count: 0,
            revision: None,
            message: NOT_READ.into(),
        });
    }

    /// Have the tab loaded that has the match to go to. Returns whether that is
    /// done, or there is nothing to load.
    fn reach_candidate(&mut self, owner: &mut Coordinator, run: &mut Run) -> Result<bool, Error> {
        loop {
            let best = run.candidates.iter().min_by_key(|candidate| candidate.rank);
            let Some(best) = best.filter(|best| matches!(best.of, Origin::Unread(_))) else {
                return Ok(true);
            };
            let tab = best.tab;
            if run.navigation != owner.view_cancel.search_navigation.load(Ordering::Acquire) {
                return Ok(true);
            }
            if run.asked != Some(tab) {
                run.asked = Some(tab);
                if owner.need(tab).is_ok() {
                    return Ok(false);
                }
            }
            let has_document = |state: &TabState| state.screen.document.is_some();
            if owner.arrives(tab) || owner.state(tab).is_some_and(has_document) {
                // The next poll sees that it is loaded.
                return Ok(false);
            }
            run.candidates.retain(|candidate| candidate.tab != tab);
        }
    }
}

impl Run {
    /// Whether a replacement can change `tab`, which is in `state`.
    fn is_editable(&self, tab: TabId, state: &TabState) -> bool {
        !self.read_only.contains(&tab) && state.capability != crate::search::Capability::ReadOnly
    }
}

impl TabState {
    /// Whether the text of a tab that is awake is there to be searched.
    fn is_searchable(&self) -> bool {
        self.rest == super::session::Rest::Awake
            && self.info.is_some()
            && !self.screen.loading
            && self.pending_edit.is_none()
    }
}

/// What a worker needs to look at tabs where their texts lie.
struct Looker {
    request: SearchRequest,
    bound: u64,
    resume: Option<Range<u64>>,
    keep: Keep,
    limit: u64,
    cancel: Cancellation,
    progress: Arc<Mutex<Progress>>,
}

impl Looker {
    /// Look at `lying`, one after another. Those that there was no time for
    /// are not in the answer.
    fn look(self, lying: Vec<Lying>) -> Result<Finished, Error> {
        let literal = self.request.query.compile()?;
        let began = std::time::Instant::now();
        let mut looked = Vec::with_capacity(lying.len());
        for Lying { place, tab, text } in lying {
            if !looked.is_empty() && began.elapsed() >= LOOK_FOR {
                break;
            }
            self.cancel.check()?;
            let found = self.look_at(tab, text, &literal);
            let goes_on = !matches!(
                found,
                Err(Unseen::Failed(_) | Unseen::Refused(Refusal::Load))
            );
            looked.push(Looked { place, tab, found });
            if !goes_on {
                break;
            }
        }
        Ok(Finished::Looked(looked))
    }

    fn look_at(
        &self,
        tab: TabId,
        text: LyingText,
        literal: &crate::search::Literal,
    ) -> Result<Seen, Unseen> {
        let rests = !matches!(text, LyingText::Open(_));
        let failed = |error| match error {
            Error::Cancelled => Unseen::Failed(error),
            error if rests => Unseen::Passed(error),
            error => Unseen::Failed(error),
        };
        let snapshot = match text {
            LyingText::Unread(source) => {
                let read = Unread::read(source, self.limit).map_err(Unseen::Refused)?;
                return self.look_in(tab, read, literal).map_err(failed);
            }
            LyingText::Open(snapshot) => snapshot,
            LyingText::Closed(text, file) => {
                let newer = file.map_or(Ok(None), |file| file.newer(self.limit));
                if let Some(read) = newer.map_err(Unseen::Refused)? {
                    return self.look_in(tab, read, literal).map_err(failed);
                }
                // The document has woken and gone to other files since. A wake
                // reports it when they are lost.
                text.open().map_err(|error| match error {
                    Error::WorkingCopyLost => Unseen::Refused(Refusal::Load),
                    error => failed(error),
                })?
            }
        };
        let (mut index, mut tally, mut changes) = (Writer::new(&self.keep), self.tally(), false);
        let of = Origin::Document(snapshot.document(), snapshot.revision());
        literal
            .scan_admitted(
                &snapshot,
                &self.cancel,
                ScanOptions::default(),
                |range| {
                    changes = changes
                        || replacement_changes(&snapshot, &self.request, range, &self.cancel)?;
                    let range = range.start().0..range.end().0;
                    index.push(&range);
                    tally.add(&range);
                    Ok(true)
                },
                |progress| {
                    if let Ok(mut slot) = self.progress.lock() {
                        *slot = progress;
                    }
                },
            )
            .map_err(failed)?;
        Ok(Seen {
            index: (index.finish(tab, of.clone(), None), index.failed),
            of,
            extent: snapshot.len(),
            tally,
            changes,
        })
    }

    /// Look in a text that no document has.
    fn look_in(
        &self,
        tab: TabId,
        (unread, text): (Unread, String),
        literal: &crate::search::Literal,
    ) -> Result<Seen, Error> {
        let (mut index, mut tally, mut changes) = (Writer::new(&self.keep), self.tally(), false);
        literal.find_in(&text, &self.cancel, |range| {
            changes = changes || text[range.clone()] != self.request.replacement;
            let range = range.start as u64..range.end as u64;
            index.push(&range);
            tally.add(&range);
            true
        })?;
        let of = Origin::Unread(Arc::new(unread));
        Ok(Seen {
            index: (index.finish(tab, of.clone(), None), index.failed),
            of,
            extent: text.len() as u64,
            tally,
            changes,
        })
    }

    fn tally(&self) -> Tally {
        Tally {
            bound: self.bound,
            backwards: self.request.operation == Operation::Previous,
            resume: self.resume.clone(),
            ..Tally::default()
        }
    }
}

/// Why a Replace All changes nothing: it would change `new` tabs or files that
/// have no unsaved changes yet, and only `room` more can have some.
fn too_many(new: usize, room: usize) -> String {
    format!(
        "Too many files: {} would be changed, {} more can hold unsaved changes. \
         Save tabs or narrow the search.",
        grouped(new as u64),
        grouped(room as u64)
    )
}

/// What to say when a Replace All did not find what the search before it did.
fn changed_since(label: &str, count: u64, expected: u64) -> String {
    format!(
        "{label} changed since the search: replaced {count} of {expected} {}",
        plural(expected, "match", "matches")
    )
}

/// Case-folded matches may use the same bytes as the replacement.
fn replacement_changes(
    snapshot: &Snapshot,
    request: &SearchRequest,
    range: TextRange,
    cancel: &Cancellation,
) -> Result<bool, Error> {
    let length = range.end().0 - range.start().0;
    if length != request.replacement.len() as u64 {
        return Ok(true);
    }
    if request.query.match_case {
        return Ok(request.query.literal != request.replacement);
    }
    snapshot
        .read_window_with_cancel(range.start(), (length as usize).max(4), cancel)
        .map(|window| {
            window.text().as_bytes().get(..length as usize) != Some(request.replacement.as_bytes())
        })
}

fn target_is_stream(owner: &Coordinator, tab: TabId) -> bool {
    owner.state(tab).is_some_and(|state| state.live.is_some())
}

/// How long folder scan progress may wait before it is published again.
const FOLDER_PUBLISH: Duration = Duration::from_millis(100);

/// Current session search of a folder session's unopened files.
impl State {
    /// Start, keep or drop the folder scan for a newly admitted search.
    ///
    /// The scan runs only for Current session in a folder session. Find and
    /// the Replace All count always scan afresh; Previous and Next reuse the
    /// scan of the same query and scope; any other query or scope drops it.
    /// Files that are now open in tabs leave the folder results, since the
    /// tab search lists them from their tabs.
    fn update_folder(&mut self, owner: &Coordinator, request: &SearchRequest) -> Result<(), Error> {
        let scope = request
            .folder
            .clone()
            .filter(|_| request.all && !request.query.literal.is_empty());
        let Some(scope) = scope else {
            self.clear_folder();
            return Ok(());
        };
        let same = self
            .folder
            .as_ref()
            .is_some_and(|search| search.query == request.query && search.scope == scope);
        let rescan = match request.operation {
            Operation::First => true,
            Operation::List => request.count.is_some(),
            Operation::Next | Operation::Previous => !same,
            _ => false,
        };
        if rescan {
            self.clear_folder();
            let scan = self.scan(owner, &scope, &request.query)?;
            self.folder = Some(FolderSearch {
                query: request.query.clone(),
                scope,
                scan,
                known: owner.session_paths().into_iter().collect(),
                seen: 0,
                published: None,
                examined: 0,
                walking: true,
            });
        } else if let Some(search) = self.folder.as_ref().filter(|_| same) {
            let opened = owner.opened_since(&search.known);
            self.results.files.retain(|file| !opened.has(file));
        } else {
            self.clear_folder();
        }
        Ok(())
    }

    fn scan(&self, owner: &Coordinator, scope: &Scope, query: &Query) -> Result<Scan, Error> {
        let (open, limits) = (owner.session_paths(), self.limits());
        let Some(server) = &scope.server else {
            return Scan::start(scope.clone(), query, open, limits);
        };
        match owner.files_of(server) {
            Ok(Some(files)) => Scan::on_server(files, scope.clone(), query, open, limits),
            // Nothing waits for a login or a reconnect.
            Ok(None) | Err(_) => Ok(Scan::not_connected()),
        }
    }

    fn limits(&self) -> folder::Limits {
        #[cfg(test)]
        if let Some(limits) = &self.limits {
            return limits.clone();
        }
        folder::Limits::default()
    }

    /// Take new scan results, publish progress, and complete the status
    /// message and Replace All count when both searches have finished.
    fn poll_folder(&mut self, owner: &Coordinator) -> bool {
        let Some(search) = &mut self.folder else {
            if self.run.is_none()
                && let Some(token) = self.count.take()
            {
                self.publish_count(owner, token, true);
                return true;
            }
            return false;
        };
        let server = search.scope.server.as_ref();
        let (new, mut status) = search.scan.read(|progress| {
            (
                progress.files[search.seen..].to_vec(),
                FolderStatus::of(progress, server.map(|server| server.name.clone())),
            )
        });
        let (done, examined) = (!status.scanning, status.examined);
        search.seen += new.len();
        // This poll is the first to see the walk end.
        let finished = search.walking && done;
        search.walking = !done;
        let mut changed = false;
        let before = self.results.files.len();
        if !new.is_empty() {
            let opened = owner.opened_since(&search.known);
            let added = new.into_iter().filter(|file| !opened.has(file));
            self.results.files.extend(added);
        }
        if self.results.files.len() != before {
            let added = self.results.files[before..].iter();
            let rows: u64 = added.map(|file| file.hits.len() as u64).sum();
            // Unopened files are listed after every tab, so earlier rows keep
            // their places and the page generation stays valid.
            self.status.rows.count += rows;
            self.status.rows.live += rows;
            changed = true;
        }
        let now = std::time::Instant::now();
        if examined != search.examined
            && search
                .published
                .is_none_or(|at| now.duration_since(at) >= FOLDER_PUBLISH)
        {
            search.examined = examined;
            search.published = Some(now);
            changed = true;
        }
        changed |= self.status.folder.is_none() || finished;
        if !done {
            status.examined = search.examined;
        }
        // A highlight pass does not hold the status line or the count.
        let idle = !self.searching_tabs();
        // The tab search finished: show the scan's progress, or complete the
        // message and count if the scan finished first.
        let searching = (idle && !done).then(|| status.progress_message());
        changed |= idle
            && if done {
                self.tab_message.is_some() || self.count.is_some()
            } else {
                searching.as_ref() != Some(&self.status.message)
            };
        if !changed {
            return false;
        }
        let files = self.results.files.iter();
        status.files = files.map(|file| (file.label.clone(), file.count)).collect();
        status.matches = self.results.files.iter().map(|file| file.count).sum();
        if idle {
            if let Some(searching) = searching {
                self.status.message = searching;
            } else if let Some(base) = self.tab_message.take() {
                self.status.message = if status.cancelled {
                    format!(
                        "{base}; Folder search cancelled; {} so far",
                        status.describe()
                    )
                } else if base == "No matches" && status.error.is_none() && status.matches != 0 {
                    // Lead with what was found; “No matches” described only the tabs.
                    status.describe_unopened_only()
                } else {
                    format!("{base}; {}", status.describe())
                };
            }
        }
        let is_whole = status.is_whole();
        self.status.folder = Some(status);
        self.refresh_busy();
        if done
            && idle
            && let Some(token) = self.count.take()
        {
            // A failed scan (the folder is gone or unreadable) did not count
            // the whole session any more than a cancelled one did.
            self.publish_count(owner, token, is_whole);
        }
        true
    }

    /// Publish a finished Replace All count for the confirmation, and remember
    /// it for each tab, and the tabs it left out as unchangeable.
    fn publish_count(&mut self, owner: &Coordinator, token: u64, complete: bool) {
        self.status.counted = Some((token, self.counts(owner, complete)));
        let counted = self.status.outcomes.iter();
        let counted = counted.filter(|outcome| outcome.message == COMPLETE);
        self.found
            .extend(counted.map(|outcome| (outcome.tab, outcome.count)));
        self.uncounted = self
            .status
            .outcomes
            .iter()
            .map(|outcome| outcome.tab)
            .filter(|tab| owner.state(*tab).is_some() && !owner.replaceable(*tab))
            .collect();
    }

    /// What a Replace All of the current results would change.
    ///
    /// The count is complete when the folder scan was (`complete`) and every
    /// tab Replace All can change was searched to its end. Replace All
    /// skips a tab whose file cannot be opened (`!`), a read-only tab (a stream, a web
    /// page, a saved-version comparison) and a tab closed since, so their
    /// outcomes do not make the count incomplete: a failed tab, or a log
    /// that keeps growing, would otherwise block every Replace All of the
    /// session. A tab that is still loading does: it may hold matches.
    fn counts(&self, owner: &Coordinator, complete: bool) -> Counts {
        let tabs = self
            .status
            .outcomes
            .iter()
            .filter(|outcome| outcome.count != 0 && owner.replaceable(outcome.tab));
        Counts {
            tabs: tabs.clone().count() as u64,
            tab_matches: tabs.map(|outcome| outcome.count).sum(),
            files: self.results.files.len() as u64,
            file_matches: self.results.files.iter().map(|file| file.count).sum(),
            complete: complete
                && self.status.outcomes.iter().all(|outcome| {
                    outcome.message == COMPLETE
                        || !owner.replaceable(outcome.tab)
                        || self.unopenable.contains(&outcome.tab)
                }),
            limited: self
                .status
                .folder
                .as_ref()
                .and_then(|folder| folder.limited),
            only_tabs: self
                .status
                .folder
                .as_ref()
                .is_some_and(|folder| folder.cut == Some(Cut::Before)),
        }
    }

    /// Add a tab for each unopened file that a confirmed Replace All will
    /// change, and to the tabs that `request` is for. The answer is an error
    /// when it cannot be done, and then nothing has changed.
    ///
    /// The request must match the folder search whose count was confirmed:
    /// when that search is gone (invalidated since) or is for another query
    /// or folder, the request is refused rather than run on the open tabs
    /// alone. It is also refused when a tab can be changed now whose matches were
    /// not counted: the count left it out as unchangeable, or it came after the
    /// count ([`Self::came_since`]).
    fn open_for_replace(
        &mut self,
        owner: &mut Coordinator,
        request: &mut SearchRequest,
    ) -> Result<Result<Vec<Expected>, String>, Error> {
        // Without them only the tabs would be replaced: the counted results
        // were invalidated after the confirmation was shown.
        let Some(search) = self.folder.as_ref().filter(|search| {
            search.query == request.query && Some(&search.scope) == request.folder.as_ref()
        }) else {
            return Ok(Err(CHANGED.into()));
        };
        if !search.scan.read(|progress| progress.done) {
            return Ok(Err("Wait for the search to finish".into()));
        }
        if self.uncounted.iter().any(|tab| owner.replaceable(*tab)) {
            return Ok(Err(CHANGED.into()));
        }
        let Some(came) = self.came_since(owner) else {
            return Ok(Err(CHANGED.into()));
        };
        // A file open in a tab, under any path, is replaced there.
        let opened = owner.opened_since(&search.known);
        let files = self.results.files.iter().cloned();
        let (mut open, closed): (Vec<_>, Vec<_>) = files.partition(|file| opened.has(file));
        // Without files to open, the replacement itself finds out what there is
        // room for before it changes anything.
        if !closed.is_empty()
            && let Some(room) = owner.room_for_unsaved()?
        {
            let (same, stay) = &self.same;
            let stays = |tab: &TabId| *same == request.replacement && stay.contains(tab);
            let counted = self.status.outcomes.iter().filter(|outcome| {
                outcome.count != 0
                    && owner.replaceable(outcome.tab)
                    && !owner.may_have_unsaved(outcome.tab)
                    && !stays(&outcome.tab)
            });
            let changes = |file: &FileMatches| file.changes(&request.replacement);
            let came = came.iter();
            let came = came.filter(|(tab, file)| changes(file) && !owner.may_have_unsaved(*tab));
            let closed = closed.iter().filter(|file| changes(file));
            let new = counted.count() + came.count() + closed.count();
            if new > room {
                return Ok(Err(too_many(new, room)));
            }
        }
        // They are searched as tabs now. A file that has no tab after this was
        // refused, which the open itself reports, and so does the Summary once
        // the replacement finishes.
        self.results.files.clear();
        if !closed.is_empty() {
            owner.add_files(closed.iter().map(|file| file.path.clone()).collect());
        }
        let tabs = owner.session_files();
        let closed = closed.into_iter();
        let closed = closed.map(|file| (tabs.get(file.path.as_os_str()).copied(), file));
        // The rest of those that are open is in tabs that cannot be changed, which
        // the user is told.
        open.retain(|file| !came.iter().any(|(_, came)| Arc::ptr_eq(came, file)));
        // One that was moved over the file of such a tab is not in a place of its own.
        let is_other = |tab: &TabId| !came.iter().any(|(came, _)| came == tab);
        let open = open.into_iter();
        let open = open.map(|file| (opened.tab_of(&file).filter(is_other), file));
        let open: Vec<_> = open.collect();
        let came = came.into_iter().map(|(tab, file)| (Some(tab), file));
        let expect = came.chain(open).chain(closed).map(|(tab, file)| Expected {
            tab,
            label: file.label.clone(),
            count: file.count,
        });
        let expect: Vec<_> = expect.collect();
        // A request bound to the tabs that existed at dispatch covers these too.
        if let Some(scope) = &mut request.replacement_scope {
            let mut bound: HashSet<TabId> = scope.tabs.iter().map(|(tab, _)| *tab).collect();
            let added = expect.iter().filter_map(|file| file.tab);
            let added = added.filter(|tab| bound.insert(*tab));
            scope.tabs.extend(added.map(|tab| (tab, false)));
        }
        Ok(Ok(expect))
    }

    /// The tabs that Replace All can change and that came after the count, each with
    /// its file, which was counted as one that is not open. There is no answer when
    /// the file of one was not counted, such as that of a tab that another window
    /// moved here.
    fn came_since(&self, owner: &Coordinator) -> Option<Vec<(TabId, Arc<FileMatches>)>> {
        let counted = self.status.outcomes.iter().map(|outcome| outcome.tab);
        let counted: HashSet<TabId> = counted.collect();
        let scope = owner.session_scope();
        let tabs = owner.tabs.iter().filter(|tab| tab.scope == scope);
        let came = tabs.filter(|tab| !counted.contains(&tab.id) && owner.replaceable(tab.id));
        let came: Vec<TabId> = came.map(|tab| tab.id).collect();
        let files = self.results.files.iter().filter(|_| !came.is_empty());
        let paths = files.clone().map(|file| (file.path.as_path(), file));
        let paths: HashMap<&Path, &Arc<FileMatches>> = paths.collect();
        let identities = files.filter_map(|file| Some((file.identity.as_ref()?, file)));
        let identities: HashMap<&Identity, &Arc<FileMatches>> = identities.collect();
        let file_of = |tab: TabId| {
            let state = owner.state(tab)?;
            let path = state.screen.path.as_deref()?;
            let file = match paths.get(path) {
                Some(file) => file,
                None => identities.get(&owner.identity_of(state)?)?,
            };
            Some((tab, Arc::clone(file)))
        };
        came.into_iter().map(file_of).collect()
    }

    /// Open the file of an unopened file's result in this session and
    /// reveal the match once it has loaded.
    fn open_result(
        &mut self,
        owner: &mut Coordinator,
        file: &Arc<FileMatches>,
        hit: usize,
        row: u64,
        ordinal: Option<u64>,
        navigation: u64,
    ) -> Result<(), Error> {
        let tab = match owner.session_tab_at(&file.path) {
            Some(tab) => tab,
            None => {
                if let Err(error) = owner.add_named(&file.path, false) {
                    self.status.rows.error = Some(format!("Cannot open {}: {error}", file.label));
                    return Ok(());
                }
                owner.session_tab_at(&file.path).ok_or(Error::Closed)?
            }
        };
        owner.switch_tab(tab)?;
        let whole_word = self
            .folder
            .as_ref()
            .is_some_and(|search| search.query.whole_word);
        self.reveal = Some(Reveal {
            tab,
            label: file.label.clone(),
            hit: file.hits[hit].clone(),
            whole_word,
            row,
            ordinal,
            navigation,
        });
        Ok(())
    }

    /// Move to an opened result's match, or to its line with a notice when
    /// the file changed and the match is no longer there.
    fn poll_reveal(&mut self, owner: &mut Coordinator) -> Result<bool, Error> {
        let Some(reveal) = self.reveal.take() else {
            return Ok(false);
        };
        let Some(state) = owner.state(reveal.tab) else {
            // Closed, or the open failed (reported by the open).
            return Ok(true);
        };
        if state.screen.loading || state.pending_edit.is_some() || owner.catches_up(reveal.tab) {
            self.reveal = Some(reveal);
            return Ok(false);
        }
        let (Some(document), Some(info)) = (state.screen.document, state.info.as_ref()) else {
            return Ok(true);
        };
        let revision = info.revision;
        let snapshot = owner.background_snapshot(reveal.tab, document)?;
        let range = reveal.hit.range.clone();
        let present = (|| -> Result<bool, Error> {
            if range.end > snapshot.len()
                || snapshot.floor_scalar(ByteOffset(range.start))?.0 != range.start
            {
                return Ok(false);
            }
            let length = (range.end - range.start) as usize;
            // Read a scalar either side too, for the word boundaries.
            let before = snapshot
                .floor_scalar(ByteOffset(range.start.saturating_sub(4)))?
                .0;
            let lead = (range.start - before) as usize;
            let window = snapshot.read_window(ByteOffset(before), (lead + length + 4).max(4))?;
            let text = window.text();
            if text.as_bytes().get(lead..lead + length) != Some(reveal.hit.exact.as_bytes()) {
                return Ok(false);
            }
            let word = |ch: Option<char>| ch.is_some_and(regex_syntax::is_word_character);
            Ok(!reveal.whole_word
                || (!word(text.get(..lead).and_then(|t| t.chars().next_back()))
                    && !word(text.get(lead + length..).and_then(|t| t.chars().next()))))
        })()
        .unwrap_or(false);
        let extent = snapshot.len();
        drop(snapshot);
        if present {
            let found = Found {
                tab: reveal.tab,
                document,
                revision,
                range,
                extent,
            };
            if owner.reveal_search_result(
                &found,
                None,
                reveal.navigation,
                &Cancellation::default(),
            )? {
                self.status.current = Some(found.clone());
                self.status.rows.current = Some(reveal.row);
                self.status.rows.ordinal = reveal.ordinal;
                self.file_selection = Some((reveal.row, reveal.ordinal, found));
            }
        } else {
            if owner.tab.screen.tab == Some(reveal.tab) {
                owner.go_to_line(reveal.hit.line.saturating_sub(1))?;
            }
            self.status.rows.error = Some(format!(
                "{} changed since the search. Search again to update.",
                reveal.label
            ));
        }
        Ok(true)
    }
}

impl Coordinator {
    /// A snapshot for a search, of a document that is awake. Unlike
    /// [`Self::background_snapshot`], this is no use of the tab.
    fn snapshot_for_search(&mut self, id: TabId, document: DocumentId) -> Result<Snapshot, Error> {
        let live = self.state(id).and_then(|state| state.live.as_ref());
        if let Some(snapshot) = live.and_then(|live| live.snapshot.as_ref()) {
            return snapshot.duplicate_live();
        }
        match self.call_background(Request::BackgroundSnapshot(document))? {
            Response::Snapshot(snapshot) => Ok(snapshot),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// A number that is another one when tabs were opened or closed, or a tab that
    /// is awake has changed.
    fn awake_state(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut state = DefaultHasher::new();
        (self.next_tab, self.tabs.len()).hash(&mut state);
        for id in self.awake_tabs() {
            let info = self.state(id).and_then(|state| state.info.as_ref());
            (id.0, info.map(|info| info.revision.0)).hash(&mut state);
        }
        state.finish()
    }

    /// Where a document that sleeps has its text.
    fn closed_text(&mut self, document: DocumentId) -> Result<Box<document::ClosedText>, Error> {
        match self.call_background(Request::ClosedText(document))? {
            Response::ClosedText(text) => Ok(text),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// Whether `tab` is among those that count as having unsaved changes.
    fn may_have_unsaved(&self, tab: TabId) -> bool {
        let entry = self.tabs.with_id(tab);
        entry.is_some_and(|tab| tab.shared.as_ref().is_some_and(|shared| shared.claim))
    }

    /// What the tab strip calls `tab`.
    fn label_of(&self, tab: TabId) -> Arc<str> {
        let summary = self.summaries.iter().find(|summary| summary.id == tab);
        summary.map_or_else(
            || format!("Tab {}", tab.0).into(),
            |summary| summary.label.to_string().into(),
        )
    }

    /// Whether Replace All can change `tab`: it is open and editable and
    /// its load did not fail. A tab that is still loading counts, since it
    /// will be editable once loaded.
    fn replaceable(&self, tab: TabId) -> bool {
        self.state(tab).is_some_and(|state| {
            !state.open_failed && state.capability != crate::search::Capability::ReadOnly
        })
    }

    /// The tab of this session that has `path` open as an ordinary file.
    pub(super) fn session_tab_at(&self, path: &Path) -> Option<TabId> {
        let scope = self.session_scope();
        self.tabs
            .iter()
            .filter(|tab| tab.scope == scope && tab.comparison_of.is_none())
            .find(|tab| {
                self.state_of(tab).is_some_and(|state| {
                    state.live.is_none() && state.screen.path.as_deref() == Some(path)
                })
            })
            .map(|tab| tab.id)
    }

    /// The files of this session's tabs, except those whose paths are `known`:
    /// opened since a folder scan that left the known ones out.
    fn opened_since(&self, known: &HashSet<PathBuf>) -> OpenFiles {
        let mut opened = OpenFiles::default();
        let scope = self.session_scope();
        let tabs = self.tabs.iter().filter(|tab| tab.scope == scope);
        for (tab, state) in tabs.filter_map(|tab| Some((tab.id, self.state_of(tab)?))) {
            let path = state.screen.path.as_ref();
            let Some(path) = path.filter(|path| !known.contains(*path)) else {
                continue;
            };
            if let Some(identity) = self.identity_of(state) {
                opened.identities.insert(identity, tab);
            }
            opened.paths.insert(path.clone(), tab);
        }
        opened
    }

    /// What tells the file of a tab of this session from others.
    fn identity_of(&self, state: &TabState) -> Option<Identity> {
        if self.session_server().is_some() {
            // The server said it when it sent the file.
            let seen = state.info.as_ref()?.file_observation.as_ref()?;
            return Some(Identity::There(seen.leads_to().to_owned()));
        }
        let metadata = std::fs::metadata(state.screen.path.as_ref()?).ok()?;
        Some(folder::identity(&metadata))
    }

    /// Paths of this session's tabs, which the folder scan leaves to the tab search.
    fn session_paths(&self) -> Vec<PathBuf> {
        let scope = self.session_scope();
        self.tabs
            .iter()
            .filter(|tab| tab.scope == scope)
            .filter_map(|tab| {
                self.state_of(tab)
                    .and_then(|state| state.screen.path.clone())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::tests::{contents, coordinator};
    use std::fs;

    fn find(root: &Path, operation: Operation) -> SearchRequest {
        SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "one".into(),
                ..Query::default()
            },
            replacement: "1".into(),
            all: true,
            operation,
            browse: true,
            expected: None,
            folder: Some(Scope {
                root: root.to_path_buf(),
                show_hidden: false,
                server: None,
            }),
            count: None,
        }
    }

    /// Search Details for a folder search lists each unopened file with its
    /// count, then every folder notice in order: the scan error, a
    /// cancellation, the file limit, the truncated list, and one line per
    /// skip reason.
    #[test]
    fn summary_lists_unopened_files_and_every_folder_notice() {
        let status = Status {
            folder: Some(FolderStatus {
                examined: 1234,
                files: vec![("a.txt".into(), 1), ("sub/b.txt".into(), 2)],
                matches: 3,
                cancelled: true,
                limited: Some(Limit::Walked),
                truncated: true,
                error: Some("Folder unreadable".into()),
                skipped: folder::Skipped {
                    binary: 1,
                    large: 2,
                    encoding: 3,
                    special: 4,
                    unreadable: 5,
                },
                ..FolderStatus::default()
            }),
            ..Status::default()
        };
        let summary = status.summary(&[]);
        assert_eq!(summary.files, ["a.txt · 1 match", "sub/b.txt · 2 matches"]);
        assert_eq!(
            summary.notices,
            [
                "Folder unreadable".to_owned(),
                "Folder search cancelled after 1,234 files".into(),
                Limit::Walked.notice(),
                format!(
                    "The list shows the first {} matches in unopened files",
                    folder::grouped(folder::Limits::default().rows as u64)
                ),
                "Skipped 1 file: binary".into(),
                "Skipped 2 files: larger than 16 MiB".into(),
                "Skipped 3 files: not UTF-8 text".into(),
                "Skipped 4 files: not regular files".into(),
                "Skipped 5 files: unreadable".into(),
            ]
        );
        // Nothing to report: no notices.
        let quiet = Status {
            folder: Some(FolderStatus::default()),
            ..Status::default()
        };
        assert!(quiet.summary(&[]).notices.is_empty());
    }

    /// Poll until the tab search, the folder scan, any Replace All opening
    /// and any result being revealed have all finished.
    fn settle(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.search.busy() || worker.search.scanning() || worker.search.reveal.is_some() {
            assert!(Instant::now() < deadline, "search did not settle");
            worker.poll_background();
            thread::yield_now();
        }
        worker.poll_background();
    }

    fn folder_files(worker: &Coordinator) -> Vec<(String, u64)> {
        worker
            .search
            .status
            .folder
            .as_ref()
            .expect("folder status")
            .files
            .iter()
            .map(|(label, count)| (label.to_string(), *count))
            .collect()
    }

    /// A folder with `sub/b.txt` (two matches), `a.txt` (one) and a file without.
    fn sample() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/b.txt"), "x one one\n").unwrap();
        fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        fs::write(dir.path().join("c.txt"), "zzz\n").unwrap();
        dir
    }

    /// Open the row `row` of the results list and wait for it to be revealed.
    fn select(worker: &mut Coordinator, row: u64) {
        let generation = worker.search.status.rows.generation;
        let navigation = worker
            .view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        worker
            .action(Action::SearchPage(PageRequest {
                generation,
                start: row,
                jump: Some(row),
                navigation: Some(navigation),
            }))
            .unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.current != Some(row)
            && worker.search.status.rows.error.is_none()
        {
            assert!(Instant::now() < deadline, "row was not revealed");
            worker.poll_background();
            thread::yield_now();
        }
    }

    /// A window with the files `a`, `b` and `c`, in this order, that have `one`
    /// so many times.
    fn three_tabs(dir: &Path, counts: [usize; 3], loaded: bool) -> Coordinator {
        let paths = ["a", "b", "c"].map(|name| dir.join(name));
        for (path, count) in paths.iter().zip(counts) {
            fs::write(path, "one\n".repeat(count)).unwrap();
        }
        let mut worker = coordinator(OpenOptions::default());
        if loaded {
            for path in &paths {
                worker.open_and_switch(path).unwrap();
            }
        } else {
            worker.add_new().unwrap();
            worker.add_files(paths.to_vec());
        }
        worker
    }

    /// When the disk does not take the results of one tab, those of the tabs
    /// before it may be gone too. The search goes on and counts them, and says
    /// that the list is incomplete. That is so for tabs that are searched one by
    /// one, and for those that are not loaded, many of which are searched at a
    /// time.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_disk_error_empties_the_list_and_not_the_count() {
        let dir = tempfile::tempdir().unwrap();
        // The last tab has more than may wait for the disk.
        let counts = [3, 2, 600_000];
        for (loaded, operation) in [
            (true, Operation::First),
            (false, Operation::First),
            (false, Operation::List),
        ] {
            let mut worker = three_tabs(dir.path(), counts, loaded);
            for (fails, listed) in [(true, 0), (false, 600_005)] {
                worker.search.sync_fails = fails;
                let request = SearchRequest {
                    folder: None,
                    ..find(dir.path(), operation)
                };
                worker.action(Action::Search(request)).unwrap();
                settle(&mut worker);
                let status = &worker.search.status;
                assert_eq!((status.total(), status.rows.count), (600_005, listed));
                assert_eq!(status.rows.error.as_deref(), fails.then_some(INCOMPLETE));
                assert!(status.message.contains("600005 "), "{}", status.message);
            }
        }
    }

    /// The same when the user ends the search before the tab is finished in
    /// which the disk failed: the list must not get shorter without a word.
    #[test]
    fn a_cancelled_search_says_what_a_disk_error_took() {
        for operation in [Operation::First, Operation::ReplaceAll] {
            for lost in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let mut worker = three_tabs(dir.path(), [3, 2, 200_000], true);
                let request = SearchRequest {
                    folder: None,
                    ..find(dir.path(), operation)
                };
                worker.action(Action::Search(request)).unwrap();
                let deadline = crate::test_support::deadline();
                let done = |worker: &Coordinator| {
                    let results = &worker.search.results;
                    let done = results.live.first().or(results.changes.first()).cloned();
                    done.filter(|_| worker.search.run.is_some())
                };
                let first = loop {
                    if let Some(first) = done(&worker) {
                        break first;
                    }
                    assert!(Instant::now() < deadline, "the first tab was not listed");
                    worker.poll_background();
                };
                if lost {
                    first.lose();
                }
                worker.action(Action::CancelSearch).unwrap();
                settle(&mut worker);
                let status = &worker.search.status;
                assert!(
                    status.message.starts_with("Cancelled"),
                    "{}",
                    status.message
                );
                assert_eq!(status.rows.count == 0, lost);
                let says = if operation == Operation::First {
                    status.rows.error.is_some()
                } else {
                    status.rows.feedback_incomplete
                };
                assert_eq!(says, lost);
            }
        }
    }

    fn active_path(worker: &Coordinator) -> Option<PathBuf> {
        worker.tab.screen.path.clone()
    }

    /// S3, S4: tabs are listed first and searched on their unsaved text;
    /// unopened files follow in tree order, open at their match, and an
    /// opened file that changed goes to the line with a notice.
    #[test]
    fn current_session_lists_tabs_then_unopened_files_and_opens_them() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.open_and_switch(&root.join("c.txt")).unwrap();
        // Unsaved text is searched, not the file on disk.
        worker.action(Action::Insert("one ".into())).unwrap();
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(
            folder_files(&worker),
            [("sub/b.txt".to_owned(), 2), ("a.txt".to_owned(), 1)]
        );
        let rows = &worker.search.status.rows;
        assert_eq!((rows.count, rows.live), (4, 4));
        assert!(
            worker
                .search
                .status
                .message
                .ends_with("; 3 matches in 2 unopened files"),
            "{}",
            worker.search.status.message
        );

        // Row 1 is the first match of sub/b.txt.
        select(&mut worker, 1);
        assert_eq!(active_path(&worker), Some(root.join("sub/b.txt")));
        let current = worker.search.status.current.clone().unwrap();
        assert_eq!(current.range, 2..5);
        assert_eq!(worker.tab.screen.position.caret, 2);
        assert_eq!(worker.search.status.rows.ordinal, Some(2));

        // a.txt changes on disk after the scan; its match moved.
        fs::write(root.join("a.txt"), "zz\nzz\n").unwrap();
        select(&mut worker, 3);
        assert_eq!(active_path(&worker), Some(root.join("a.txt")));
        assert_eq!(
            worker.search.status.rows.error.as_deref(),
            Some("a.txt changed since the search. Search again to update.")
        );
        assert_eq!(worker.tab.screen.position.caret, 0);

        // Searching again lists the opened files from their tabs, once.
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        assert!(folder_files(&worker).is_empty());
        assert_eq!(worker.search.status.rows.count, 3);
    }

    /// S3: open tabs are searched and replaced whatever their name, place or
    /// size, in both scopes, with hidden files off.
    #[test]
    fn open_hidden_git_and_large_files_are_searched_as_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".hidden"), "one\n").unwrap();
        fs::write(root.join(".git/config"), "one\n").unwrap();
        let mut large = "z".repeat((16 << 20) + 10);
        large.push_str(" one\n");
        fs::write(root.join("large.txt"), &large).unwrap();
        let mut worker = coordinator(OpenOptions::default());
        for name in [".hidden", ".git/config", "large.txt"] {
            worker.open_and_switch(&root.join(name)).unwrap();
        }
        let mut current = find(root, Operation::List);
        current.all = false;
        worker.action(Action::Search(current.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 1, "Current tab: large.txt");
        let mut session = find(root, Operation::List);
        session.count = Some(1);
        worker.action(Action::Search(session)).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 3);
        assert!(folder_files(&worker).is_empty());
        let skipped = worker.search.status.folder.as_ref().unwrap().skipped;
        assert_eq!(
            skipped,
            folder::Skipped::default(),
            "open files are not skipped"
        );

        current.operation = Operation::ReplaceAll;
        worker.action(Action::Search(current)).unwrap();
        settle(&mut worker);
        assert!(contents(&mut worker).ends_with(" 1\n"));
        // Current session counts before it replaces, as the window does.
        let mut session = find(root, Operation::List);
        session.count = Some(2);
        worker.action(Action::Search(session)).unwrap();
        settle(&mut worker);
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        for name in [".hidden", ".git/config"] {
            worker.open_and_switch(&root.join(name)).unwrap();
            assert_eq!(contents(&mut worker), "1\n");
            assert_eq!(fs::read_to_string(root.join(name)).unwrap(), "one\n");
        }
    }

    /// A count stopped by the file limit is still complete (it can be
    /// confirmed) but says it was limited, so the confirmation can say so.
    #[test]
    fn a_count_stopped_at_the_file_limit_is_marked_limited() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.search.limits = Some(folder::Limits {
            files: 1,
            ..folder::Limits::default()
        });
        worker.add_new().unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(7);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let Some((7, counts)) = worker.search.status.counted else {
            panic!("no count: {:?}", worker.search.status.counted);
        };
        assert!(counts.complete && counts.limited.is_some(), "{counts:?}");
    }

    /// S5: the count for the confirmation, then Replace All opens each
    /// affected file as a tab with one unsaved Undo step, writing nothing.
    #[test]
    fn replace_all_opens_unopened_files_with_unsaved_changes() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(7);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.counted,
            Some((
                7,
                Counts {
                    tabs: 1,
                    tab_matches: 1,
                    files: 2,
                    file_matches: 3,
                    complete: true,
                    limited: None,
                    only_tabs: false,
                }
            ))
        );
        let tabs = worker.tabs.len();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.tabs.len(), tabs + 2);
        assert_eq!(contents(&mut worker), "1", "the scratch tab stays active");
        for (name, before, after) in [
            ("sub/b.txt", "x one one\n", "x 1 1\n"),
            ("a.txt", "one\n", "1\n"),
        ] {
            let path = root.join(name);
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                before,
                "nothing is saved"
            );
            worker.open_and_switch(&path).unwrap();
            assert_eq!(contents(&mut worker), after);
            assert!(worker.tab.info.as_ref().unwrap().dirty);
            worker.action(Action::Command(Command::Undo)).unwrap();
            assert_eq!(contents(&mut worker), before, "one Undo step per file");
        }
        assert!(worker.search.status.notices.is_empty());
        assert!(folder_files(&worker).is_empty());
    }

    /// Folders A9 (live): the app binds a Replace All to the tabs that exist
    /// when it is dispatched. The files it opens are added to that scope, so
    /// they are changed too instead of being reported as not opened.
    #[test]
    fn replace_all_changes_the_files_it_opens_when_its_scope_was_bound() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(3);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let mut replace = find(root, Operation::ReplaceAll);
        replace.replacement_scope = Some(ReplacementScope {
            current: worker.tab.screen.tab,
            tabs: worker.tabs.iter().map(|tab| (tab.id, false)).collect(),
        });
        worker.action(Action::Search(replace)).unwrap();
        settle(&mut worker);
        assert!(
            worker.search.status.notices.is_empty(),
            "{:?}",
            worker.search.status.notices
        );
        assert_eq!(contents(&mut worker), "1");
        for (name, after) in [("sub/b.txt", "x 1 1\n"), ("a.txt", "1\n")] {
            worker.open_and_switch(&root.join(name)).unwrap();
            assert_eq!(contents(&mut worker), after, "{name}");
            assert!(worker.tab.info.as_ref().unwrap().dirty);
        }
    }

    /// S5: a file that changed between the count and Replace All is rescanned
    /// when opened, and the difference is reported.
    #[test]
    fn replace_all_reports_files_that_changed_since_the_search() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        fs::write(root.join("sub/b.txt"), "one\n").unwrap();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.notices,
            ["sub/b.txt changed since the search: replaced 1 of 2 matches"]
        );
        worker.open_and_switch(&root.join("sub/b.txt")).unwrap();
        assert_eq!(contents(&mut worker), "1\n");
    }

    /// F5: when only unopened files match, the footer leads with those
    /// matches instead of “No matches”, and says the open tabs had none.
    #[test]
    fn unopened_matches_are_not_reported_as_no_matches() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.open_and_switch(&root.join("c.txt")).unwrap();
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.message,
            "3 matches in 2 unopened files; none in open tabs"
        );
    }

    /// F10: Replace All keeps its Replaced rows, but pressing Find again for
    /// the same text is a new search that lists only live matches.
    #[test]
    fn find_after_replace_all_drops_the_replaced_rows() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one two one".into())).unwrap();
        let tab_only = |operation| SearchRequest {
            folder: None,
            ..find(root, operation)
        };
        worker
            .action(Action::Search(tab_only(Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert!(
            !worker.search.results.changes.is_empty(),
            "Replace All shows what it changed"
        );
        // Moving between results is not a new search.
        worker
            .action(Action::Search(tab_only(Operation::Next)))
            .unwrap();
        settle(&mut worker);
        assert!(!worker.search.results.changes.is_empty(), "Next keeps them");
        worker
            .action(Action::Search(tab_only(Operation::First)))
            .unwrap();
        settle(&mut worker);
        assert!(
            worker.search.results.changes.is_empty(),
            "a new Find lists only live matches"
        );
        assert_eq!(worker.search.status.rows.live, 0);
    }

    /// F5: with the file limit applied, the limit notice stays last.
    #[test]
    fn unopened_only_summary_keeps_the_limit_notice_last() {
        let mut status = FolderStatus {
            files: vec![(Arc::from("a.txt"), 2)],
            matches: 2,
            ..FolderStatus::default()
        };
        assert_eq!(
            status.describe_unopened_only(),
            "2 matches in 1 unopened file; none in open tabs"
        );
        status.limited = Some(Limit::Walked);
        assert_eq!(
            status.describe_unopened_only(),
            format!(
                "2 matches in 1 unopened file; none in open tabs; {}",
                Limit::Walked.notice()
            )
        );
    }

    /// Replace All opens every file it changes, however many tabs there are,
    /// and writes nothing.
    #[test]
    fn replace_all_opens_files_beside_many_tabs() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        for _ in 0..160 {
            worker.add_new().unwrap();
        }
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let tabs = worker.tabs.len();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.rows.error, None);
        assert_eq!(worker.tabs.len(), tabs + 2, "both files opened");
        for (name, after) in [("sub/b.txt", "x 1 1\n"), ("a.txt", "1\n")] {
            let path = root.join(name);
            worker.open_and_switch(&path).unwrap();
            assert_eq!(contents(&mut worker), after);
        }
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
    }

    /// F11: a confirmed count applies only to the search it counted: a
    /// Replace All with another query or folder is refused, and one sent
    /// while the counted scan is still walking waits for it.
    #[test]
    fn replace_all_refuses_another_query_or_an_unfinished_scan() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let tabs = worker.tabs.len();
        let mut other = find(root, Operation::ReplaceAll);
        other.query.literal = "zzz".into();
        worker.action(Action::Search(other)).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.rows.error.as_deref(),
            Some("Results changed; press Replace All again")
        );
        let elsewhere = tempfile::tempdir().unwrap();
        let mut moved = find(root, Operation::ReplaceAll);
        moved.folder = Some(Scope {
            root: elsewhere.path().to_path_buf(),
            show_hidden: false,
            server: None,
        });
        worker.action(Action::Search(moved)).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.rows.error.as_deref(),
            Some("Results changed; press Replace All again")
        );
        assert_eq!(worker.tabs.len(), tabs, "no file was opened");

        // A count whose walk is held: Replace All waits for it.
        let (step, steps) = std::sync::mpsc::channel();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        let mut count = find(root, Operation::List);
        count.count = Some(2);
        worker.action(Action::Search(count)).unwrap();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.error.as_deref() != Some("Wait for the search to finish") {
            assert!(
                Instant::now() < deadline,
                "{:?}",
                worker.search.status.rows.error
            );
            worker.poll_background();
            thread::yield_now();
        }
        drop(step);
        settle(&mut worker);
        assert_eq!(worker.tabs.len(), tabs, "no file was opened");
        for (name, before) in [("sub/b.txt", "x one one\n"), ("a.txt", "one\n")] {
            assert_eq!(fs::read_to_string(root.join(name)).unwrap(), before);
        }
    }

    /// F12: choosing an unopened file's result with no memory for a tab
    /// reports why under the list and leaves the active tab; a result whose
    /// tab is closed before it loads is dropped quietly.
    #[test]
    fn opening_a_result_without_memory_or_after_its_tab_closed() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        let (_, free) = worker.service.headroom();
        let held = worker.service.reserve_tab(free).unwrap();
        let active = worker.tab.screen.tab;
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        select(&mut worker, 0);
        let error = worker.search.status.rows.error.clone().unwrap_or_default();
        assert!(error.starts_with("Cannot open sub/b.txt: "), "{error:?}");
        assert_eq!(worker.tab.screen.tab, active, "the active tab stays");
        assert_eq!(worker.search.status.rows.current, None);

        // With memory for it, close the result's tab before it is revealed.
        drop(held);
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        let generation = worker.search.status.rows.generation;
        let navigation = worker
            .view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        worker
            .action(Action::SearchPage(PageRequest {
                generation,
                start: 0,
                jump: Some(0),
                navigation: Some(navigation),
            }))
            .unwrap();
        let deadline = crate::test_support::deadline();
        let opened = loop {
            if let Some(tab) = worker.session_tab_at(&root.join("sub/b.txt")) {
                break tab;
            }
            assert!(
                Instant::now() < deadline,
                "the result's file was not opened"
            );
            worker.poll_background();
            thread::yield_now();
        };
        assert!(
            worker.search.reveal.is_some(),
            "the reveal waits for the load"
        );
        worker.action(Action::RemoveTab(opened)).unwrap();
        settle(&mut worker);
        assert!(worker.search.reveal.is_none());
        assert_eq!(worker.search.status.rows.error, None);
        assert_eq!(worker.search.status.rows.current, None);
    }

    /// F7: shutting down (Quit) while the folder scan walks stops the walk
    /// and waits for its thread, rather than for the rest of the folder.
    /// The walk takes one file per step from a rendezvous channel, so the
    /// steps taken count the files it examined.
    #[test]
    fn shutdown_during_a_folder_scan_stops_the_walk() {
        use std::sync::atomic::AtomicU64;
        let dir = tempfile::tempdir().unwrap();
        let total = 3000;
        for index in 0..total {
            fs::write(dir.path().join(format!("f{index:04}.txt")), "one\n").unwrap();
        }
        let (step, steps) = std::sync::mpsc::sync_channel(0);
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        let taken = Arc::new(AtomicU64::new(0));
        let pacer = {
            let taken = taken.clone();
            thread::spawn(move || {
                while step.send(()).is_ok() {
                    taken.fetch_add(1, Ordering::AcqRel);
                }
            })
        };
        worker
            .action(Action::Search(find(dir.path(), Operation::First)))
            .unwrap();
        let deadline = crate::test_support::deadline();
        while taken.load(Ordering::Acquire) < 3 {
            assert!(Instant::now() < deadline, "the walk did not start");
            thread::yield_now();
        }
        worker.search.shutdown();
        let at_shutdown = taken.load(Ordering::Acquire);
        assert!(
            at_shutdown < total,
            "shutdown waited for the whole walk: {at_shutdown} files"
        );
        assert!(worker.search.folder.is_none());
        // The receiver goes with the coordinator; the pacer then stops.
        drop(worker);
        pacer.join().unwrap();
    }

    /// F13: unopened files whose names are not UTF-8, or hold a control
    /// character, are listed by a safe label and replaced in a tab opened at
    /// their exact path. (macOS does not allow such names.)
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_and_control_names_are_listed_safely_and_replaced_at_their_path() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let latin = root.join(OsStr::from_bytes(b"caf\xe9.txt"));
        let tab = root.join("a\tb.txt");
        fs::write(&latin, "one\n").unwrap();
        fs::write(&tab, "one one\n").unwrap();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(3);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let mut files = folder_files(&worker);
        files.sort();
        assert_eq!(
            files,
            [
                ("a\u{fffd}b.txt".to_owned(), 2),
                ("caf\u{fffd}.txt".to_owned(), 1)
            ]
        );
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.rows.error, None);
        for (path, before, after) in [(&latin, "one\n", "1\n"), (&tab, "one one\n", "1 1\n")] {
            let opened = worker
                .session_tab_at(path)
                .expect("opened at its exact path");
            worker.switch_tab(opened).unwrap();
            assert_eq!(active_path(&worker).as_deref(), Some(path.as_path()));
            assert_eq!(contents(&mut worker), after);
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                before,
                "nothing is saved"
            );
        }
    }

    /// S6: the scan runs beside the editor, shows progress, and Cancel stops
    /// it keeping what it found.
    #[test]
    fn cancelling_a_scan_keeps_its_results_and_input_stays_responsive() {
        let dir = sample();
        let root = dir.path();
        let (step, steps) = std::sync::mpsc::channel();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        // One file (sub/b.txt) is searched; the walk then waits.
        step.send(()).unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.count != 2 {
            assert!(Instant::now() < deadline, "first file was not listed");
            worker.poll_background();
            thread::yield_now();
        }
        assert!(worker.search.status.busy);
        assert!(worker.search.status.message.starts_with("Searching "));
        // Editing does not wait for the scan.
        worker.action(Action::Insert("typed".into())).unwrap();
        assert_eq!(contents(&mut worker), "typed");
        worker.action(Action::CancelSearch).unwrap();
        drop(step);
        settle(&mut worker);
        let folder = worker.search.status.folder.clone().unwrap();
        assert!(folder.cancelled && !folder.scanning);
        assert_eq!(folder_files(&worker), [("sub/b.txt".to_owned(), 2)]);
        assert!(!worker.search.status.busy);
        assert!(
            worker
                .search
                .status
                .message
                .contains("Folder search cancelled; 2 matches in 1 unopened file so far"),
            "{}",
            worker.search.status.message
        );
    }

    /// An ordinary session, or Current tab, never scans a folder.
    #[test]
    fn no_folder_scan_outside_current_session_of_a_folder() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut request = find(root, Operation::First);
        request.folder = None;
        worker.action(Action::Search(request)).unwrap();
        settle(&mut worker);
        assert!(worker.search.status.folder.is_none());
        assert!(worker.search.status.message.starts_with("1 matches"));
        let mut request = find(root, Operation::First);
        request.all = false;
        worker.action(Action::Search(request)).unwrap();
        settle(&mut worker);
        assert!(worker.search.status.folder.is_none());
    }

    /// Count, then confirm a folder Replace All without polling, so none of
    /// the files that it has added as tabs is loaded or changed yet.
    fn start_replacing(root: &Path) -> (Coordinator, TabId) {
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        let other = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        assert!(worker.search.run.is_some() && worker.search.status.replacing);
        assert!(worker.search.status.busy);
        (worker, other)
    }

    /// Cancel before the first change: nothing is replaced, the window is idle
    /// again, and a later Replace All reports nothing stale.
    #[test]
    fn cancelling_replace_all_before_its_first_change_changes_nothing() {
        let dir = sample();
        let root = dir.path();
        let (mut worker, _) = start_replacing(root);
        worker.action(Action::CancelSearch).unwrap();
        settle(&mut worker);
        assert!(!worker.search.status.busy && !worker.search.status.replacing);
        assert_eq!(
            worker.search.tab_message.as_deref(),
            None,
            "the last message is out"
        );
        assert!(
            worker
                .search
                .status
                .message
                .starts_with("Cancelled; 0 processed; 0 changed documents"),
            "{}",
            worker.search.status.message
        );
        assert_eq!(contents(&mut worker), "one");
        for (name, text) in [("sub/b.txt", "x one one\n"), ("a.txt", "one\n")] {
            worker.open_and_switch(&root.join(name)).unwrap();
            assert_eq!(contents(&mut worker), text);
        }
        let mut current = find(root, Operation::ReplaceAll);
        current.all = false;
        worker.action(Action::Search(current)).unwrap();
        settle(&mut worker);
        assert!(
            worker.search.status.notices.is_empty(),
            "{:?}",
            worker.search.status.notices
        );
    }

    /// Closing a tab ends a Replace All, which has not changed anything yet, and
    /// happens as soon as its worker is done.
    #[test]
    fn closing_a_tab_ends_a_replace_all_that_has_just_begun() {
        let dir = sample();
        let (mut worker, other) = start_replacing(dir.path());
        worker.action(Action::RemoveTab(other)).unwrap();
        settle(&mut worker);
        assert!(worker.tabs.with_id(other).is_none());
        assert!(worker.search.run.is_none() && !worker.search.status.busy);
        assert_eq!(contents(&mut worker), "one");
    }

    /// Editing the query while only the scan runs leaves the window idle.
    #[test]
    fn invalidating_during_a_scan_clears_busy() {
        let dir = sample();
        let (step, steps) = std::sync::mpsc::channel();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        worker
            .action(Action::Search(find(dir.path(), Operation::First)))
            .unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.run.is_some() || !worker.search.status.message.ends_with(" files…") {
            assert!(Instant::now() < deadline, "scan progress was not shown");
            worker.poll_background();
            thread::yield_now();
        }
        worker.action(Action::InvalidateSearch).unwrap();
        drop(step);
        worker.poll_background();
        assert!(!worker.search.status.busy);
        assert_eq!(
            worker.search.status.message,
            "Enter search text or press Find"
        );
    }

    /// F06 / T09: a count whose folder scan failed (the root is gone) is
    /// incomplete, so the confirmation cannot apply a partial replacement
    /// as if the whole session had been counted. The scratch is unchanged.
    #[test]
    fn a_failed_folder_count_is_reported_incomplete() {
        let dir = sample();
        let gone = dir.path().join("gone");
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(&gone, Operation::List);
        count.count = Some(4);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let folder = worker.search.status.folder.as_ref().unwrap();
        assert!(folder.error.is_some(), "{folder:?}");
        let (token, counts) = worker.search.status.counted.unwrap();
        assert_eq!((token, counts.tab_matches), (4, 1));
        assert!(!counts.complete, "{counts:?}");
        assert_eq!(contents(&mut worker), "one");
    }

    /// F02 / T09: a counted file that cannot be opened when Replace All is
    /// confirmed does not stall the batch: the other files and tabs change
    /// as unsaved, undoable edits and Summary names the file.
    #[test]
    fn replace_all_finishes_when_a_counted_file_cannot_open() {
        let dir = sample();
        let root = dir.path();
        replace_all_with_a_vanished_file(root, coordinator(OpenOptions::default()));
        // A window on a shared profile, as the application runs: its open
        // fails later, on the catalog load.
        let dir = sample();
        let options = crate::recovery::Options {
            root: dir.path().join(".state"),
            ..Default::default()
        };
        let worker = crate::editor::shared::tests::window(&options);
        replace_all_with_a_vanished_file(dir.path(), worker);
    }

    fn replace_all_with_a_vanished_file(root: &Path, mut worker: Coordinator) {
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let scratch = worker.tab.screen.tab.unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(5);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let (_, counts) = worker.search.status.counted.unwrap();
        assert_eq!((counts.files, counts.complete), (2, true));
        fs::remove_file(root.join("a.txt")).unwrap();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert!(!worker.search.status.busy);
        assert!(
            worker
                .search
                .status
                .notices
                .contains(&"a.txt was not changed: it could not be opened".to_owned()),
            "{:?}",
            worker.search.status.notices
        );
        assert_eq!(contents(&mut worker), "1", "the scratch changed");
        let survivor = root.join("sub/b.txt");
        worker.open_and_switch(&survivor).unwrap();
        assert_eq!(contents(&mut worker), "x 1 1\n");
        assert!(worker.tab.info.as_ref().unwrap().dirty);
        assert_eq!(fs::read_to_string(&survivor).unwrap(), "x one one\n");
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut worker), "x one one\n", "one Undo step");
        worker.switch_tab(scratch).unwrap();
        assert_eq!(contents(&mut worker), "1");
    }

    /// F03 / T10: opening a Whole Word result checks the word boundaries
    /// again, not only the matched bytes. When the text around the match
    /// changed (`one` became `ones` or `pone`), the row reports the change
    /// and Replace Next does not use the stale range.
    #[test]
    fn opening_a_whole_word_result_rechecks_its_boundaries() {
        for changed in ["x ones\n", "x pone\n"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let file = root.join("a.txt");
            fs::write(&file, "x one\n").unwrap();
            let mut worker = coordinator(OpenOptions::default());
            let mut request = find(root, Operation::First);
            request.query.whole_word = true;
            worker.action(Action::Search(request.clone())).unwrap();
            settle(&mut worker);
            assert_eq!(folder_files(&worker), [("a.txt".to_owned(), 1)]);
            fs::write(&file, changed).unwrap();
            select(&mut worker, 0);
            assert_eq!(active_path(&worker), Some(file.clone()));
            assert_eq!(
                worker.search.status.rows.error.as_deref(),
                Some("a.txt changed since the search. Search again to update."),
                "{changed:?}"
            );
            assert!(worker.search.status.current.is_none(), "{changed:?}");
            request.operation = Operation::ReplaceNext;
            worker.action(Action::Search(request)).unwrap();
            settle(&mut worker);
            assert_eq!(contents(&mut worker), changed, "nothing replaced");
            assert_eq!(fs::read_to_string(&file).unwrap(), changed);
        }
    }

    /// F28 / T08: Previous and Next reuse the scan of the same query, and
    /// drop its row for a file opened since, also when it was opened
    /// through a link with another name.
    #[test]
    fn cached_rows_drop_a_file_opened_through_an_alias() {
        for operation in [Operation::Next, Operation::Previous] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::write(root.join("a.txt"), "one\n").unwrap();
            std::os::unix::fs::symlink("a.txt", root.join("z-alias.txt")).unwrap();
            let mut worker = coordinator(OpenOptions::default());
            worker
                .action(Action::Search(find(root, Operation::First)))
                .unwrap();
            settle(&mut worker);
            assert_eq!(folder_files(&worker), [("a.txt".to_owned(), 1)]);
            worker.open_and_switch(&root.join("z-alias.txt")).unwrap();
            let tabs = worker.tabs.len();
            worker
                .action(Action::Search(find(root, operation)))
                .unwrap();
            settle(&mut worker);
            assert!(
                folder_files(&worker).is_empty(),
                "{operation:?}: {:?}",
                folder_files(&worker)
            );
            assert_eq!(worker.search.status.rows.count, 1, "{operation:?}");
            select(&mut worker, 0);
            assert_eq!(worker.tabs.len(), tabs, "{operation:?}");
            assert_eq!(active_path(&worker), Some(root.join("z-alias.txt")));
        }
        // Replace All after opening the alias changes the file once, in its
        // tab, without opening it again under the scanned path.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("z-alias.txt")).unwrap();
        let mut worker = coordinator(OpenOptions::default());
        let mut count = find(root, Operation::List);
        count.count = Some(9);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        worker.open_and_switch(&root.join("z-alias.txt")).unwrap();
        let tabs = worker.tabs.len();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.tabs.len(), tabs);
        assert_eq!(contents(&mut worker), "1\n");
        assert!(worker.search.status.notices.is_empty());
    }

    /// A count whose tab search is cancelled says so, so the confirmation
    /// cannot wait forever.
    #[test]
    fn a_cancelled_count_is_reported_incomplete() {
        let dir = sample();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(dir.path(), Operation::List);
        count.count = Some(3);
        worker.action(Action::Search(count)).unwrap();
        worker.action(Action::CancelSearch).unwrap();
        settle(&mut worker);
        let (token, counts) = worker.search.status.counted.unwrap();
        assert_eq!(token, 3);
        assert!(!counts.complete);
    }

    // ---- review repros (area-e) ----

    /// Poll until the tab search is done and the status line shows the
    /// folder scan's progress, with the walk held by its step channel.
    fn wait_for_scan_progress(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.search.run.is_some()
            || !(worker.search.status.message.starts_with("Searching ")
                && worker.search.status.message.ends_with('…'))
        {
            assert!(Instant::now() < deadline, "scan progress was not shown");
            worker.poll_background();
            thread::yield_now();
        }
        assert!(worker.search.scanning(), "the walk is held");
    }

    /// A page asked for again because unopened files' rows arrived is not
    /// dropped as a duplicate of the page still being prepared without
    /// them: the list would keep showing the tabs' rows only, while the
    /// counter already includes the files.
    #[test]
    fn a_page_in_flight_does_not_swallow_the_request_for_new_file_rows() {
        let dir = sample();
        let root = dir.path();
        let (step, steps) = std::sync::mpsc::channel::<()>();
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("one".into())).unwrap();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        wait_for_scan_progress(&mut worker);
        assert_eq!(worker.search.status.rows.count, 1, "only the tab's row");
        let generation = worker.search.status.rows.generation;
        let page = PageRequest {
            generation,
            start: 0,
            jump: None,
            navigation: None,
        };
        // The window asks for the first page. Its preparation starts and
        // is held.
        let gate = Arc::new(Mutex::new(()));
        worker.search.results.gate = Some(gate.clone());
        let held = gate.lock().unwrap();
        worker.action(Action::SearchPage(page)).unwrap();
        let deadline = crate::test_support::deadline();
        while !worker.search.results.preparing() {
            assert!(Instant::now() < deadline, "the page did not start");
            worker.poll_background();
            thread::yield_now();
        }
        // The walk finishes: the files' rows join the same generation.
        drop(step);
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.count != 4 {
            assert!(Instant::now() < deadline, "file rows did not arrive");
            worker.poll_background();
            thread::yield_now();
        }
        assert_eq!(worker.search.status.rows.generation, generation);
        assert!(worker.search.status.rows.page.is_empty());
        // The window sees the larger count and asks again.
        worker.action(Action::SearchPage(page)).unwrap();
        drop(held);
        let deadline = crate::test_support::deadline();
        while worker.search.results.preparing() || worker.search.status.rows.page.is_empty() {
            assert!(Instant::now() < deadline, "no page arrived");
            worker.poll_background();
            thread::yield_now();
        }
        assert_eq!(worker.search.status.rows.page.len(), 4);
    }

    /// E-5: `busy` stays set while the folder scan runs, also while a
    /// highlight pass for the active tab starts and finishes (the user
    /// scrolls). Otherwise the window shows its idle layout and Escape
    /// closes Find instead of stopping the walk.
    #[test]
    fn busy_stays_set_while_the_scan_runs_through_a_highlight_pass() {
        let dir = sample();
        let root = dir.path();
        let (step, steps) = std::sync::mpsc::channel::<()>();
        let mut worker = coordinator(OpenOptions::default());
        fs::write(root.join("c.txt"), "zzz\n".repeat(400)).unwrap();
        worker.open_and_switch(&root.join("c.txt")).unwrap();
        worker
            .action(Action::Size {
                width: 80,
                height: 24,
                generation: 1,
                search_cover: 0,
                numbers: false,
            })
            .unwrap();
        assert!(worker.tab.screen.view.is_some(), "fixture needs a view");
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        wait_for_scan_progress(&mut worker);
        assert!(worker.search.status.busy);
        let highlighted = worker.search.status.decorated;
        // The user scrolls the long file while the walk is held: the new
        // viewport needs a highlight pass.
        worker.action(Action::Scroll(5, 0)).unwrap();
        let mut passes = 0;
        let mut idle = Vec::new();
        let deadline = crate::test_support::deadline();
        while worker.search.status.decorated == highlighted || worker.search.run.is_some() {
            assert!(
                Instant::now() < deadline,
                "the viewport was not highlighted"
            );
            worker.poll_background();
            let pass = worker
                .search
                .run
                .as_ref()
                .is_some_and(|run| run.request.operation == Operation::Decorate);
            passes += u32::from(pass);
            if !worker.search.status.busy {
                idle.push((pass, worker.search.status.message.clone()));
            }
            thread::yield_now();
        }
        assert_ne!(passes, 0, "fixture: a highlight pass was seen running");
        assert!(worker.search.scanning(), "the walk is still held");
        assert!(
            idle.is_empty(),
            "busy was cleared during the scan: {idle:?}"
        );
        assert!(worker.search.status.busy);
        drop(step);
        settle(&mut worker);
        assert!(!worker.search.status.busy);
        assert_eq!(
            worker.search.status.message,
            "3 matches in 2 unopened files; none in open tabs"
        );
    }

    /// E-6: a Replace All cancelled after its files opened, before any was
    /// reached, says it stopped. It must not say the files changed since
    /// the search: they did not.
    #[test]
    fn a_cancelled_replace_all_does_not_say_its_files_changed() {
        let dir = sample();
        let root = dir.path();
        let (mut worker, _) = start_replacing(root);
        worker.action(Action::CancelSearch).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.notices,
            [
                "sub/b.txt was not changed: Replace All stopped",
                "a.txt was not changed: Replace All stopped"
            ]
        );
        for (name, text) in [("sub/b.txt", "x one one\n"), ("a.txt", "one\n")] {
            worker.open_and_switch(&root.join(name)).unwrap();
            assert_eq!(contents(&mut worker), text);
        }
    }

    /// E-7: a confirmed folder Replace All that arrives after the search
    /// was invalidated (a peer refreshed a tab, a rename finished) is
    /// refused. Running it on the open tabs alone would change fewer
    /// documents than the confirmation counted, without saying so.
    #[test]
    fn a_replace_all_after_the_search_was_invalidated_is_refused() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let mut count = find(root, Operation::List);
        count.count = Some(7);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let (_, counts) = worker.search.status.counted.unwrap();
        assert_eq!((counts.files, counts.complete), (2, true));
        let tabs = worker.tabs.len();
        worker.search.invalidate_documents();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(
            contents(&mut worker),
            "one",
            "a partial Replace All ran on the tabs only"
        );
        assert_eq!(worker.tabs.len(), tabs, "no file was opened");
        assert_eq!(
            worker.search.status.rows.error.as_deref(),
            Some("Results changed; press Replace All again")
        );
        assert!(!worker.search.status.busy && !worker.search.status.replacing);
        // Counting again, as pressing Replace All does, makes it work.
        let mut count = find(root, Operation::List);
        count.count = Some(8);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(contents(&mut worker), "1");
        assert_eq!(worker.tabs.len(), tabs + 2);
    }

    /// E-1: a read-only stream tab that receives data while the folder is
    /// still being scanned goes stale, but Replace All skips it anyway: it
    /// must not make the count incomplete, or a log being followed would
    /// block every Replace All of the session.
    #[test]
    fn a_growing_stream_does_not_make_the_count_incomplete() {
        use std::io::Write;
        let dir = sample();
        let root = dir.path();
        let (step, steps) = std::sync::mpsc::channel::<()>();
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("one".into())).unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = fs::File::from(write);
        worker
            .add_stream(crate::stream::Source::Stdin(fs::File::from(read)), false)
            .unwrap();
        let stream = worker.tabs.last().unwrap().id;
        let wait_len = |worker: &mut Coordinator, len: u64| {
            let deadline = crate::test_support::deadline();
            while worker
                .state(stream)
                .and_then(|state| state.info.as_ref())
                .is_none_or(|info| info.len != len)
            {
                assert!(Instant::now() < deadline, "stream did not reach {len}");
                worker.poll_background();
                thread::yield_now();
            }
        };
        writer.write_all(b"one log\n").unwrap();
        wait_len(&mut worker, 8);
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        wait_for_scan_progress(&mut worker);
        // The stream grows after its tab was searched, before the scan ends.
        writer.write_all(b"more\n").unwrap();
        wait_len(&mut worker, 13);
        drop(step);
        settle(&mut worker);
        let outcomes = &worker.search.status.outcomes;
        assert!(
            outcomes
                .iter()
                .any(|outcome| outcome.tab == stream && outcome.message == "Stale; search again"),
            "fixture: the stream went stale: {outcomes:?}"
        );
        assert_eq!(
            worker.search.status.counted,
            Some((
                1,
                Counts {
                    tabs: 1,
                    tab_matches: 1,
                    files: 2,
                    file_matches: 3,
                    complete: true,
                    limited: None,
                    only_tabs: false,
                }
            )),
            "{outcomes:?}"
        );
    }

    /// E-1: a tab the count left out because Replace All could not change
    /// it (a stream) may become editable before the confirmation is
    /// accepted (stdin reached its end). Its matches were not counted, so
    /// the Replace All is refused rather than change more than was shown.
    #[test]
    fn a_tab_that_became_editable_after_the_count_is_not_replaced_uncounted() {
        use std::io::Write;
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("one".into())).unwrap();
        let scratch = worker.tab.screen.tab.unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = fs::File::from(write);
        worker
            .add_stream(crate::stream::Source::Stdin(fs::File::from(read)), false)
            .unwrap();
        let stream = worker.tabs.last().unwrap().id;
        writer.write_all(b"one log\n").unwrap();
        let editable = |worker: &Coordinator| {
            worker.state(stream).is_some_and(|state| {
                state.info.is_some() && state.capability == crate::search::Capability::Editable
            })
        };
        let deadline = crate::test_support::deadline();
        while worker
            .state(stream)
            .and_then(|state| state.info.as_ref())
            .is_none_or(|info| info.len != 8)
        {
            assert!(Instant::now() < deadline, "the stream was not read");
            worker.poll_background();
            thread::yield_now();
        }
        assert!(!editable(&worker), "fixture: a live stream is read-only");
        let mut count = find(root, Operation::List);
        count.count = Some(1);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let (_, counts) = worker.search.status.counted.unwrap();
        assert_eq!(
            (counts.tabs, counts.tab_matches, counts.complete),
            (1, 1, true)
        );
        // Standard input ends: the stream becomes an editable scratch.
        drop(writer);
        let deadline = crate::test_support::deadline();
        while !editable(&worker) {
            assert!(
                Instant::now() < deadline,
                "the stream did not become editable"
            );
            worker.poll_background();
            thread::yield_now();
        }
        let tabs = worker.tabs.len();
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.rows.error.as_deref(),
            Some("Results changed; press Replace All again")
        );
        assert_eq!(worker.tabs.len(), tabs, "no file was opened");
        worker.switch_tab(stream).unwrap();
        assert_eq!(contents(&mut worker), "one log\n", "replaced uncounted");
        worker.switch_tab(scratch).unwrap();
        assert_eq!(contents(&mut worker), "one");
        // Counting again includes the tab, and Replace All then changes it.
        let mut count = find(root, Operation::List);
        count.count = Some(2);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let (_, counts) = worker.search.status.counted.unwrap();
        assert_eq!(
            (counts.tabs, counts.tab_matches, counts.complete),
            (2, 2, true)
        );
        worker
            .action(Action::Search(find(root, Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(contents(&mut worker), "1");
        worker.switch_tab(stream).unwrap();
        assert_eq!(contents(&mut worker), "1 log\n");
    }

    /// E-1: a tab whose load failed (`!`) holds nothing Replace All could
    /// change. It must not make every count of the session incomplete,
    /// which only closing the tab would cure.
    #[test]
    fn a_failed_tab_does_not_make_the_count_incomplete() {
        let dir = sample();
        let root = dir.path();
        fs::write(root.join("blob.bin"), b"\0one\0").unwrap();
        let options = crate::recovery::Options {
            root: root.join(".state"),
            ..Default::default()
        };
        let mut worker = crate::editor::shared::tests::window(&options);
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        worker.add_named(&root.join("blob.bin"), false).unwrap();
        let failed = worker.tabs.last().unwrap().id;
        worker.need(failed).unwrap();
        let deadline = crate::test_support::deadline();
        while !worker.state(failed).is_some_and(|state| state.open_failed) {
            assert!(
                Instant::now() < deadline,
                "the binary file's tab did not fail"
            );
            worker.poll_background();
            thread::yield_now();
        }
        let mut count = find(root, Operation::List);
        count.count = Some(2);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        let outcomes = &worker.search.status.outcomes;
        assert!(
            outcomes
                .iter()
                .any(|outcome| outcome.tab == failed && outcome.message != "Complete"),
            "fixture: the failed tab was not searched: {outcomes:?}"
        );
        let (_, counts) = worker.search.status.counted.unwrap();
        assert!(counts.complete, "{counts:?} {outcomes:?}");
        assert_eq!((counts.tabs, counts.files), (1, 2));
    }

    /// E-1: a tab that has not loaded may hold matches that Replace All would
    /// change. Where the count has to have it loaded, it waits for it, and is not
    /// finished before that. When its loading is canceled meanwhile, the count skips it,
    /// stays incomplete and cannot be confirmed.
    #[test]
    fn a_count_waits_for_a_tab_that_has_not_loaded() {
        let dir = sample();
        let root = dir.path();
        // Its file is too large to be searched where it is.
        fs::write(root.join("a.txt"), format!("one\n{}\n", "x".repeat(20))).unwrap();
        let mut worker = coordinator(OpenOptions::default());
        worker.search.limits = Some(folder::Limits {
            size: 16,
            ..folder::Limits::default()
        });
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        worker.add_named(&root.join("a.txt"), false).unwrap();
        let loading = worker.tabs.last().unwrap().id;
        let is_loading = |worker: &Coordinator| {
            worker
                .state(loading)
                .is_some_and(|state| state.info.is_none() && !state.open_failed)
        };
        assert!(is_loading(&worker), "fixture: the tab has not loaded");
        assert!(!worker.loads_file(loading), "nobody has asked for it");
        let mut count = find(root, Operation::List);
        count.count = Some(5);
        worker.action(Action::Search(count)).unwrap();
        // Only the search is polled, so the tab's load makes no progress.
        let deadline = crate::test_support::deadline();
        while !worker.loads_file(loading) {
            assert!(Instant::now() < deadline, "the count did not ask for it");
            worker.poll_search().unwrap();
            thread::yield_now();
        }
        for _ in 0..100 {
            worker.poll_search().unwrap();
        }
        assert_eq!(worker.search.status.counted, None, "it has not loaded");
        worker.unload(loading);
        settle(&mut worker);
        let (token, counts) = worker.search.status.counted.unwrap();
        assert_eq!(token, 5);
        assert!(!counts.complete, "{counts:?}");
        assert!(is_loading(&worker), "it was asked for once");

        let mut count = find(root, Operation::List);
        count.count = Some(6);
        worker.action(Action::Search(count)).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.search.status.counted,
            Some((
                6,
                Counts {
                    tabs: 2,
                    tab_matches: 2,
                    files: 1,
                    file_matches: 2,
                    complete: true,
                    limited: None,
                    only_tabs: false,
                }
            ))
        );
    }

    /// E-2: a tab search stopped by an error while the folder scan still
    /// runs leaves the window busy only until the scan ends, and the final
    /// message keeps the reason it stopped.
    #[test]
    fn a_stopped_tab_search_ends_with_the_scan_and_keeps_its_reason() {
        let dir = sample();
        let root = dir.path();
        let (step, steps) = std::sync::mpsc::channel::<()>();
        let mut options = OpenOptions::default();
        options.limits.leases = 1;
        let mut worker = coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        // The tab search cannot take its snapshot while this one is held.
        let held = worker.snapshot().unwrap();
        worker.search.limits = Some(folder::Limits {
            step: Some(Arc::new(Mutex::new(steps))),
            ..folder::Limits::default()
        });
        let mut count = find(root, Operation::First);
        count.count = Some(4);
        worker.action(Action::Search(count)).unwrap();
        assert!(matches!(worker.poll_search(), Err(Error::Busy)));
        drop(held);
        let stopped = worker.search.status.message.clone();
        assert!(stopped.starts_with("Stopped: "), "{stopped}");
        assert!(worker.search.status.busy, "the scan is still running");
        wait_for_scan_progress(&mut worker);
        assert!(worker.search.status.busy);
        drop(step);
        settle(&mut worker);
        assert!(
            !worker.search.status.busy,
            "still busy: {:?}",
            worker.search.status.message
        );
        assert_eq!(
            worker.search.status.message,
            format!("{stopped}; 3 matches in 2 unopened files")
        );
        // The stopped tab search did not count the scratch tab.
        let (token, counts) = worker.search.status.counted.unwrap();
        assert_eq!(token, 4);
        assert!(!counts.complete, "{counts:?}");
    }

    /// Replace Next on the selected row of an unopened file's match
    /// replaces that match in the tab the row opened, leaving it unsaved
    /// and the file on disk as it was.
    #[test]
    fn replace_next_on_an_unopened_files_row_replaces_in_its_tab() {
        let dir = sample();
        let root = dir.path();
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Search(find(root, Operation::First)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.rows.count, 3);
        // Row 1 is the second match of sub/b.txt ("x one one").
        select(&mut worker, 1);
        assert_eq!(active_path(&worker), Some(root.join("sub/b.txt")));
        let rows = &worker.search.status.rows;
        let mut replace = find(root, Operation::ReplaceNext);
        replace.expected = Some((rows.generation, 1));
        worker.action(Action::Search(replace)).unwrap();
        settle(&mut worker);
        assert_eq!(contents(&mut worker), "x one 1\n");
        assert!(worker.tab.info.as_ref().unwrap().dirty);
        assert_eq!(
            fs::read_to_string(root.join("sub/b.txt")).unwrap(),
            "x one one\n"
        );
        assert_eq!(folder_files(&worker), [("a.txt".to_owned(), 1)]);
    }

    /// The scan's progress line counts one file as `1 file`.
    #[test]
    fn scan_progress_uses_the_singular_for_one_file() {
        let message = |examined, way| {
            let server = Some("web1".into());
            let status = FolderStatus {
                examined,
                way,
                server,
                ..FolderStatus::default()
            };
            status.progress_message()
        };
        assert_eq!(message(0, Way::Here), "Searching 0 files…");
        assert_eq!(message(1, Way::Here), "Searching 1 file…");
        assert_eq!(message(1_240, Way::Picked), "Searching 1,240 files…");
        assert_eq!(message(0, Way::Picking), "Searching on web1…");
        assert_eq!(
            message(1_240, Way::Every),
            "Searching 1,240 files on web1 (reading each file)…"
        );
    }
}
