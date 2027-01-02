//! Tab ownership and asynchronous file, save, and close coordination.

use super::shared::{PendingSave, SaveReservation, SaveSettlement};
use super::*;
use crate::{
    recovery::catalog::{
        Placement,
        registry::{KeptId, TabAuthority},
    },
    ssh::{address::Server, connections::Away, schedule::Cause},
};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
};
mod conflicts;
mod rest;
mod tabs;
mod undo_views;
mod view_file;
use conflicts::Reopen;
pub(super) use rest::{Borrowed, LOAD_WAIT, Rest, WAITING};
pub(super) use tabs::Tabs;
use undo_views::UndoViews;

/// What a tab in use reserves from [`document::StorageLimits::tab_bytes`],
/// whether it is active or parked. One that rests needs far less (see
/// [`rest`]).
///
/// It bounds what the editor keeps for the tab itself: the queue of undo
/// views at its largest (1,024 steps of 80 bytes), and 16 KiB for the tab's
/// state, its strings and their allocation overhead. The test
/// `tab_charge_covers_a_full_undo_history` checks the sum. Not included are
/// the path copies ([`Coordinator::reserve_path`]), the document's own
/// buffers, and the extra selections of multi-caret edits.
pub(super) const TAB_CHARGE: usize = 96 << 10;

/// Stable session identity, allocated before a document has finished loading.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct TabId(pub(crate) u64);

/// Effective insertion line ending advertised by the footer and Tab Details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineEndingStatus {
    Hidden,
    Detecting,
    Known(document::Newline),
    Unavailable,
}

impl LineEndingStatus {
    /// Resolve the first LF or CRLF for a revision known to contain multiple lines.
    fn detect(snapshot: &Snapshot, cancel: &Cancellation) -> Self {
        snapshot
            .first_line_ending(cancel)
            .ok()
            .flatten()
            .map_or(Self::Unavailable, Self::Known)
    }
}

/// Counts for a committed buffer revision, including any unsaved edits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DocumentCounts {
    pub lines: u64,
    pub bytes: u64,
}

/// Bounded data shared with the terminal for tab rendering and hit-testing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TabSummary {
    pub id: TabId,
    pub label: Arc<str>,
    pub path_hint: Option<Arc<str>>,
    /// The tab's file path, native and unescaped; `None` for scratches.
    pub path: Option<PathBuf>,
    pub modified: bool,
    pub waiting: bool,
    pub loading: bool,
    pub saving: bool,
    pub queued_save: bool,
    pub attention: bool,
    pub scratch: bool,
    pub retention: &'static str,
    pub warning: Option<Arc<str>>,
    pub language: Option<&'static syntax::Language>,
    pub language_auto: bool,
    pub line_ending: LineEndingStatus,
    pub counts: Option<DocumentCounts>,
    pub stream: Option<super::StreamStatus>,
    /// Zero-based logical line and display column for an inactive tab.
    pub parked_cursor: Option<(u64, u64)>,
    /// Pinned, in one of the screen's groups, or neither.
    pub placement: Placement,
    /// Other windows of the session show the tab too, so it can be pinned and
    /// grouped. A saved-version comparison stays in this window.
    pub shared: bool,
}

/// A tab of the window in another session than the one on screen. Quit and
/// messages can still be about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HiddenTab {
    pub id: TabId,
    pub label: Arc<str>,
    pub path_hint: Option<Arc<str>>,
    pub path: Option<PathBuf>,
    /// The server that its session is on.
    pub server: Option<Arc<Server>>,
}

/// A group of the session as the terminal shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GroupSummary {
    pub id: crate::recovery::Id,
    pub name: Arc<str>,
    /// An index into the group colors.
    pub color: u8,
    /// How many of the screen's tabs are in it; at least one.
    pub tabs: usize,
    /// This window shows only the group's chip, not its tabs.
    pub collapsed: bool,
}

#[cfg(test)]
impl TabSummary {
    /// A clean, loaded named tab for layout and interaction tests.
    pub(crate) fn sample(id: TabId, label: &str) -> Self {
        Self {
            id,
            label: Arc::from(label),
            path_hint: None,
            path: None,
            modified: false,
            waiting: false,
            loading: false,
            saving: false,
            queued_save: false,
            attention: false,
            scratch: false,
            retention: "",
            warning: None,
            language: None,
            language_auto: true,
            line_ending: LineEndingStatus::Hidden,
            counts: None,
            stream: None,
            parked_cursor: None,
            placement: Placement::Ungrouped,
            shared: true,
        }
    }
}

/// The active or a parked document's editor state. Only the active tab has a layout.
#[derive(Default)]
pub(super) struct TabState {
    /// Whether the content is at hand.
    pub(super) rest: Rest,
    /// When the storage worker last refused to put the tab to sleep.
    pub(super) refused: Option<Instant>,
    pub(super) live: Option<super::streams::LiveTab>,
    pub(super) syntax_attempt: u64,
    pub(super) syntax_failure: Option<syntax_state::Failure>,
    pub(super) syntax_effective: Option<&'static syntax::Language>,
    pub(super) capability: crate::search::Capability,
    pub(super) input: Arc<InputEpoch>,
    pub screen: Screen,
    /// Keep the caret coordinates after dropping the inactive tab's viewport.
    pub(super) parked_cursor: Option<(u64, u64)>,
    pub info: Option<DocumentInfo>,
    line_ending: Option<(DocumentId, document::Revision, LineEndingStatus)>,
    pub uncertain: Option<JobId>,
    /// The text of a save to the tab's own file on a server that is over, although nobody
    /// knows whether the server has it, and the document with that text. The next save
    /// looks for it first: ede's own text would look like a change by somebody else.
    given_up: Option<(DocumentId, document::Revision)>,
    /// The selection sets before and after each retained edit.
    pub(super) undo_views: UndoViews,
    pub pending_edit: Option<CommittedEdit>,
    pub top: u64,
    pub left: u64,
    pub preferred: Option<u64>,
    /// Preferred columns of every selection in document order during a run
    /// of vertical moves with several carets. Valid only while `preferred`
    /// is set and its length equals the number of selections.
    pub(super) preferred_all: Vec<u64>,
    /// The selection set was built by an occurrence command expanding a bare
    /// caret, so occurrence searches match whole words (see [`Selections`]).
    pub(super) whole_word: bool,
    /// The selected word behind the tab's occurrence hints, cached.
    pub(super) hint: super::carets::HintState,
    pub(super) attention: bool,
    pub(super) scratch: Option<RetainedScratch>,
    pub(super) watch: Watch,
    pub(super) view_retry: Option<std::time::Instant>,
    /// A caret reveal was asked for while the document had no rows or
    /// columns (a window too small to draw it). Revealing then would pin the
    /// caret to the top-left corner, so the next layout with room reveals it.
    pub(super) reveal_pending: crate::text::Reveal,
    /// Gutter width of the tab's last completed layout.
    pub(super) gutter: u16,
    /// Whether the caret was inside the text columns of that layout.
    pub(super) caret_visible: bool,
    pub(super) reopen: Option<Reopen>,
    pub(super) pending_shared_save: Option<PendingSave>,
    /// The tab's document failed to load: it will not get document info,
    /// so work waiting for it to load (a Replace All opening its files)
    /// stops waiting. Cleared when document info arrives.
    pub(super) open_failed: bool,
    /// The status to show when the pending load finishes, instead of
    /// "Ready": the report of what replaced the tab, such as a remote
    /// tab's saved local copy, which can arrive before its load ends.
    pub(super) loaded_message: Option<String>,
    /// The kept edits that this window has in its own text: it has brought them
    /// back, or has stored them. The row of the tab has one of them at most.
    pub(super) own_kept: Vec<super::kept::OwnKept>,
    /// The kept edits on the row that this window could not read. They stay there
    /// until the user keeps newer ones.
    pub(super) unreadable_kept: Option<KeptId>,
    /// The document is lost with its working files. Its unsaved edits are opened again
    /// from what the backup list names of them.
    pub(super) is_in_backup: bool,
    /// What the tab is opened from again does not have the newest edits. Its status text
    /// says so when it has loaded.
    pub(super) lacks_newest: bool,
    /// The user has not been told of that yet. See [`Coordinator::need_newest`].
    pub(super) is_loss_untold: bool,
    /// Why the row still has some that are over, as far as the user was told.
    pub(super) kept_told: String,
    /// While no tab is shown, the status text that says so. Any other message
    /// reports something else and stays.
    pub(super) idle: String,
}

impl TabState {
    /// The tab's whole selection set.
    pub(super) fn selections(&self) -> Selections {
        Selections {
            primary: self.screen.position,
            extra: self.screen.extra.clone(),
            whole_word: self.whole_word,
        }
    }

    /// Replace the tab's selection set, including its whole-word mode.
    pub(super) fn set_selections(&mut self, set: Selections) {
        self.screen.position = set.primary;
        self.screen.extra = set.extra;
        self.whole_word = set.whole_word;
    }

    /// Keep only the primary selection and leave whole-word mode.
    ///
    /// Every action that places one caret or selection calls this, as does
    /// any change to the text that did not come from the tab's own carets.
    pub(super) fn single(&mut self) {
        if !self.screen.extra.is_empty() {
            self.screen.extra = Arc::default();
        }
        self.whole_word = false;
        self.preferred_all.clear();
    }
}

/// One open tab. A session's tabs are kept in display order: pinned tabs,
/// groups, then the rest. The active entry's state lives in the coordinator.
pub(super) struct Tab {
    pub(super) id: TabId,
    pub(super) label: Arc<str>,
    pub(super) path_hint: Option<Arc<str>>,
    /// Named on the command line, while none of those files has been shown yet.
    pub(super) startup: bool,
    /// This window's user opened the file, and it was no tab before.
    opened_here: bool,
    pub(super) comparison_of: Option<TabId>,
    pub(super) scope: Option<crate::recovery::Id>,
    /// The server that its session is on: files that the tab opens or saves
    /// are there. A tab with a file never comes to another computer.
    pub(super) server: Option<Arc<Server>>,
    pub(super) shared: Option<super::shared::AttachedTab>,
    /// What the tab on screen has is in [`Coordinator::tab`] instead.
    pub(super) state: Option<Box<TabState>>,
    /// For the copies of the path that a tab in use keeps.
    path_charge: Option<document::Permit>,
    charge: document::Permit,
}

/// What to open next: for which tab, from which path, and which of the three
/// special cases it is, if any: a backup to restore, a file to open again, or a
/// tab of the shared session to load.
type NextOpen = (
    TabId,
    PathBuf,
    Option<crate::recovery::Entry>,
    Option<Reopen>,
    Option<super::shared::LoadAuthority>,
);

pub(super) struct OpenJob {
    tab: TabId,
    job: Job,
    request: u64,
    released: Option<Tab>,
    reopen: Option<Reopen>,
    shared: Option<super::shared::LoadAuthority>,
    /// The kept edits that go into the document.
    kept: Option<KeptId>,
    /// The user canceled the loading: whatever comes of it is dropped.
    abandoned: bool,
}

/// How often a save waiting for the profile's file-save lock tries again.
const SAVE_RETRY: Duration = Duration::from_millis(20);

/// The destination and its charge are retained until the save outcome is reconciled.
pub(super) struct SaveIntent {
    pub(super) tab: TabId,
    /// The server to write to, or `None` for this computer.
    pub(super) server: Option<Arc<Server>>,
    destination: Option<(Arc<Path>, document::Permit)>,
    copy: Option<NamedConflict>,
    close_membership: Option<(u64, TabAuthority)>,
    /// The text captured when the save was first admitted but had to wait
    /// for the profile's file-save lock; the save writes this revision.
    captured: Option<Snapshot>,
    /// The tab's content was not at hand when the save was asked for: it waits
    /// until the tab has loaded.
    loads: bool,
    /// The text to save to a server, from when the save was asked for. The
    /// document keeps it, as the server can be away for long.
    kept: Option<document::Revision>,
    /// The last try had no answer to its last step, or could not look what became of
    /// that, so that the server can have the text already.
    was_cut: bool,
    /// How often its server stopped answering while it ran.
    unanswered: u32,
    /// What the tab said last about this save waiting for its server.
    told: String,
    /// The user wants the text over the file that the warning with this number
    /// was about. That is for this moment: it does not wait for a server.
    overwrites: Option<u64>,
}

pub(super) struct RunningSave {
    pub job: Job,
    request: u64,
    /// The files of the server that it writes to.
    files: Option<crate::ssh::files::Files>,
    pub(super) intent: SaveIntent,
    reservation: Option<SaveReservation>,
    /// The tab's authority while peers see this save in place.
    in_place: Option<TabAuthority>,
    /// It only looks for the text of a save that was given up, and the intent has its
    /// turn after that. See [`TabState::given_up`].
    looks: bool,
}

impl RunningSave {
    fn is_of(&self, completion: &document::Completion) -> bool {
        self.job.id == completion.job
            && self.job.document == completion.document
            && self.request == completion.request
    }
}

/// The saves that run. Those to one computer run one after another, and none of
/// them waits for another computer.
#[derive(Default)]
pub(super) struct Saving(Vec<RunningSave>);

impl Saving {
    pub(super) fn is_none(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn is_some(&self) -> bool {
        !self.is_none()
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, RunningSave> {
        self.0.iter()
    }

    pub(super) fn for_tab(&self, id: TabId) -> Option<&RunningSave> {
        self.iter().find(|save| save.intent.tab == id)
    }

    /// Whether a save writes to `server`, or to this computer.
    fn writes_to(&self, server: Option<&Server>) -> bool {
        self.iter().any(|save| save.intent.goes_to(server))
    }

    #[cfg(test)]
    pub(super) fn as_ref(&self) -> Option<&RunningSave> {
        self.0.first()
    }
}

impl SaveIntent {
    /// Whether a newer text can take the place of the one that it saves.
    fn is_replaceable(&self) -> bool {
        self.copy.is_none() && !self.was_cut
    }

    /// Whether it writes to `server`, or to this computer.
    fn goes_to(&self, server: Option<&Server>) -> bool {
        is_same_computer(self.server.as_deref(), server)
    }

    /// Whether it writes the file that the tab has.
    fn is_to_own_file(&self) -> bool {
        self.destination.is_none() && self.copy.is_none()
    }

    /// The same, and only as long as nobody else has changed that file.
    fn is_plain(&self) -> bool {
        self.is_to_own_file() && self.overwrites.is_none()
    }

    /// What the last try can have left.
    fn earlier(&self) -> document::Earlier {
        document::Earlier::of(self.was_cut, self.unanswered)
    }
}

/// Whether both are the same server, or both are this computer.
pub(super) fn is_same_computer(one: Option<&Server>, other: Option<&Server>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => one.is_same(other),
        (one, other) => one.is_none() && other.is_none(),
    }
}

pub(super) struct WaitingGuard {
    after: After,
    sequence: u64,
    tab: TabId,
    decision: WaitForSave,
}

impl WaitingGuard {
    /// Whether it waits for a save of tab `id`.
    pub(super) fn is_for(&self, id: TabId) -> bool {
        self.tab == id
    }
}

enum WaitForSave {
    Clean,
    Save,
    /// The edits are to be kept, once this save has ended.
    Keep,
    Discard(Option<JobId>),
}

impl After {
    pub(crate) fn target(self) -> Option<TabId> {
        match self {
            Self::Close(tab) | Self::QuitTab(tab) | Self::CloseSession(tab) => Some(tab),
            Self::Quit => None,
        }
    }

    /// Whether it is a question of Quit.
    pub(crate) fn quits(self) -> bool {
        matches!(self, Self::Quit | Self::QuitTab(_))
    }
}

/// Join native path spellings without normalizing separators, dots, or symlink aliases.
pub(crate) fn absolute(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    }
}

/// Compare the supplied spellings without Path's component normalization.
pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str()
}

/// Limit display expansion independently of the native path and storage admission.
pub(super) fn path_label(path: &Path) -> Arc<str> {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    crate::text::safe(&name.chars().take(256).collect::<String>()).into()
}

/// Prepare the path display once for details and close confirmations.
pub(super) fn tab_path_hint(path: &Path) -> Arc<str> {
    crate::text::safe(&path.to_string_lossy()).into()
}

impl Coordinator {
    /// Forget a close guard that is still waiting, after its plan was canceled.
    pub(super) fn drop_close_guards(&mut self) {
        if self
            .waiting_guard
            .as_ref()
            .is_some_and(|guard| matches!(guard.after, After::CloseSession(_)))
        {
            self.waiting_guard = None;
        }
        if matches!(self.stream_guard, Some(After::CloseSession(_))) {
            self.stream_guard = None;
        }
        self.drop_save_all_guards(|after| matches!(after, After::CloseSession(_)));
    }

    #[cfg(test)]
    pub(super) fn open_and_switch(&mut self, path: &Path) -> Result<(), Error> {
        self.begin();
        self.add_named(path, false)?;
        if let Some(id) = self.session_tab_at(path) {
            self.need(id)?;
        }
        self.poll_opens()?;
        let deadline = crate::test_support::deadline();
        while self.opening.is_some() {
            // A foreground service wait may already hold this job's
            // completion; `receive` settles only when another one arrives.
            self.settle_completions()?;
            self.receive()?;
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let id = self
            .tabs
            .iter()
            .find(|tab| {
                self.state_of(tab)
                    .and_then(|state| state.screen.path.as_deref())
                    .is_some_and(|p| same_path(p, path))
            })
            .map(|tab| tab.id)
            .ok_or(Error::Closed)?;
        self.switch_tab(id)
    }

    /// Establish startup order before admitting the first named preparation.
    pub(super) fn start(&mut self, directory: PathBuf, paths: Vec<PathBuf>) {
        self.launch_directory = directory;
        let named = paths.first().cloned();
        let name = |path: &PathBuf| absolute(&self.launch_directory, path).into_os_string();
        let wanted: HashSet<OsString> = paths.iter().map(name).collect();
        // The session can be one that had other tabs before. Those of named files are
        // loaded when the user looks at them, like the new ones.
        let had = self.session_files();
        let is_new = |path: &PathBuf| !had.contains_key(&*name(path));
        let new = paths.into_iter().filter(is_new).collect();
        self.add_files(new);
        let files = self.session_files().into_iter();
        let others = files.filter(|(path, _)| !wanted.contains(*path));
        let others: HashSet<TabId> = others.map(|(_, id)| id).collect();
        for tab in self.tabs.iter_mut() {
            // Nobody has asked what became of the other files of the session. Input and
            // what is downloaded or followed were asked for.
            let is_live = |state: &TabState| state.live.is_some();
            tab.startup = !others.contains(&tab.id) || tab.state.as_deref().is_some_and(is_live);
        }
        self.check_startup_files();
        if self.tab.live.is_none()
            && let Some(named) = named
            && let Err(error) = self.show_file(&named)
        {
            self.event(Event::Failure(error.to_string()));
        }
        let opens = |tab: &&Tab| {
            let state = self.state_of(tab);
            self.visible(tab) && state.is_some_and(|state| !state.open_failed)
        };
        let first = self.tabs.iter().find(opens).map(|tab| tab.id);
        if self.tab.screen.tab.is_none()
            && let Some(first) = first.or_else(|| self.first_visible())
            && let Err(error) = self.switch_tab(first)
        {
            self.event(Event::Failure(error.to_string()));
        }
        if let Err(error) = self.restore_startup() {
            self.event(Event::OpenFailed(format!("Scratch recovery: {error}")));
        }
        if self.tab.screen.tab.is_none() {
            self.tab = self.nothing_shown();
        }
    }

    /// Show the file of this computer in the session on screen, if it opens.
    fn show_file(&mut self, path: &Path) -> Result<(), Error> {
        let path = absolute(&self.launch_directory, path);
        let Some(id) = self.session_files().get(path.as_os_str()).copied() else {
            return Ok(());
        };
        match self.state(id) {
            Some(state) if !state.open_failed => self.switch_tab(id),
            _ => Ok(()),
        }
    }

    /// Resolve a tab to its active or parked state without disturbing the active view.
    pub(super) fn state(&self, id: TabId) -> Option<&TabState> {
        if self.tab.screen.tab == Some(id) {
            Some(&self.tab)
        } else {
            self.tabs.with_id(id)?.state.as_deref()
        }
    }

    /// The state of an entry of the tab list: [`Self::state`] for loops over all
    /// tabs, without looking for the entry again.
    pub(super) fn state_of<'a>(&'a self, entry: &'a Tab) -> Option<&'a TabState> {
        if self.tab.screen.tab == Some(entry.id) {
            Some(&self.tab)
        } else {
            entry.state.as_deref()
        }
    }

    pub(super) fn state_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        if self.tab.screen.tab == Some(id) {
            Some(&mut self.tab)
        } else {
            self.tabs.with_id_mut(id)?.state.as_deref_mut()
        }
    }

    /// Inspect the requested tab's current revision without activating it.
    pub(super) fn inspect_line_ending(&mut self, id: TabId) {
        if let Err(error) = self.need(id) {
            return self.event(Event::Notice(error.to_string()));
        }
        let Some(state) = self.state(id) else {
            return;
        };
        if !matches!(
            state.line_ending_status(self.default_line_ending),
            LineEndingStatus::Detecting | LineEndingStatus::Unavailable
        ) {
            return;
        }
        let Some((document, info)) = state.screen.document.zip(state.info.as_ref()) else {
            return;
        };
        let revision = info.revision;
        let status = self
            .snapshot_of(document)
            .ok()
            .filter(|snapshot| snapshot.revision() == revision)
            .map_or(LineEndingStatus::Unavailable, |snapshot| {
                LineEndingStatus::detect(&snapshot, &self.cancel)
            });
        if let Some(state) = self.state_mut(id)
            && state.screen.document == Some(document)
            && state
                .info
                .as_ref()
                .is_some_and(|info| info.revision == revision)
        {
            state.line_ending = Some((document, revision, status));
        }
    }

    /// Apply input to its original document, even when a paste finishes after a switch.
    pub(super) fn tab_action(&mut self, id: TabId, action: Action) -> Result<(), Error> {
        if self
            .tabs
            .with_id(id)
            .is_some_and(|tab| tab.scope != self.session_scope())
        {
            return Err(Error::Cancelled);
        }
        if let Action::Save(path) = action {
            return self.queue_save(id, path);
        }
        if self.tab.screen.tab == Some(id) {
            return if self.tab.screen.document.is_some() {
                self.action(action)
            } else {
                Ok(())
            };
        }
        // Pointer hits are valid only for the active viewport. A paste owns the
        // document it started in and has no dependency on pointer geometry.
        if matches!(
            action,
            Action::Hit { .. }
                | Action::Scroll(..)
                | Action::NativeCopy { cut: true, .. }
                | Action::NativePaste { .. }
        ) {
            return Ok(());
        }
        let has_document = |this: &Self| {
            let state = this.state(id);
            state.is_some_and(|state| state.screen.document.is_some())
        };
        let had_document = has_document(self);
        self.need(id)?;
        if had_document && !has_document(self) {
            return Err(self.opened_again(id));
        }
        let Some(index) = self.tabs.place(id) else {
            return Ok(());
        };
        let Some(mut parked) = self.tabs[index].state.take() else {
            return Ok(());
        };
        if parked.screen.document.is_none() {
            self.tabs[index].state = Some(parked);
            return Ok(());
        }
        std::mem::swap(&mut self.tab, &mut *parked);
        let cache = std::mem::take(&mut self.cache);
        let caret = self.tab.screen.position.caret;
        let revision = self.tab.info.as_ref().map(|info| info.revision);
        self.parked_action = true;
        let result = self.action(action);
        self.parked_action = false;
        if self.tab.pending_edit.is_some()
            || self.tab.screen.position.caret != caret
            || self.tab.info.as_ref().map(|info| info.revision) != revision
        {
            self.tab.parked_cursor = self.cursor_without_view();
        }
        self.cache = cache;
        std::mem::swap(&mut self.tab, &mut *parked);
        self.tabs[index].state = Some(parked);
        result
    }

    /// Publish compact summaries, reusing the Arc for ordinary input and progress frames.
    pub(super) fn summarize(&mut self) {
        let scope = self.session_scope();
        let summaries = self
            .tabs
            .iter()
            .filter(|tab| tab.scope == scope)
            .map(|tab| {
                let state = tab.state.as_deref().unwrap_or(&self.tab);
                let opening = self.opening.as_ref().is_some_and(|job| job.tab == tab.id);
                TabSummary {
                    id: tab.id,
                    label: tab.label.clone(),
                    path_hint: tab.path_hint.clone(),
                    path: state.screen.path.clone(),
                    // Kept edits are in the tab once it is loaded.
                    modified: state.screen.modified
                        || state.screen.document.is_none()
                            && tab.shared.as_ref().is_some_and(|shared| shared.is_kept()),
                    waiting: state.screen.loading && !opening,
                    loading: state.screen.loading && opening,
                    saving: self.saving.for_tab(tab.id).is_some(),
                    queued_save: self.saves.iter().any(|save| save.tab == tab.id),
                    attention: state.attention
                        || state.uncertain.is_some()
                        || state.watch.warning.is_some(),
                    scratch: state.screen.path.is_none() && state.live.is_none(),
                    retention: if self
                        .retention
                        .as_ref()
                        .is_some_and(|retention| retention.checkpointing(tab.id))
                    {
                        "Checkpointing"
                    } else {
                        state.scratch.as_ref().map_or("", |scratch| {
                            scratch.status(state.info.as_ref().map(|info| info.revision))
                        })
                    },
                    warning: state
                        .scratch
                        .as_ref()
                        .and_then(|scratch| scratch.warning.as_deref())
                        .or(state.watch.warning.as_deref())
                        .map(Arc::from)
                        .or_else(|| self.backup_warning(tab).map(Arc::from))
                        .or_else(|| {
                            (state.attention || state.uncertain.is_some())
                                .then(|| Arc::from(state.screen.message.as_str()))
                        }),
                    language: state.screen.syntax_language.effective(
                        state.screen.detection_path(&self.tab.screen.syntax_config),
                        &self.tab.screen.syntax_config,
                    ),
                    language_auto: state.screen.syntax_language == syntax::Choice::Auto,
                    line_ending: state.line_ending_status(self.default_line_ending),
                    counts: state.info.as_ref().map(|info| DocumentCounts {
                        lines: info.lines,
                        bytes: info.len,
                    }),
                    stream: state.screen.stream.clone(),
                    parked_cursor: tab.state.as_deref().and_then(|state| state.parked_cursor),
                    placement: self.shown_placement(tab),
                    shared: tab.shared.is_some(),
                }
            });
        // Compared in place: this runs for every change, over every tab.
        let mut shown = self.summaries.iter();
        let same = (summaries.clone()).all(|new| shown.next() == Some(&new));
        if !same || shown.next().is_some() {
            self.summaries = summaries.collect();
        }
        self.tab.screen.tabs = self.summaries.clone();
        let hidden = self.tabs.iter().filter(|tab| tab.scope != scope);
        let hidden = hidden.map(|tab| HiddenTab {
            id: tab.id,
            label: tab.label.clone(),
            path_hint: tab.path_hint.clone(),
            path: self.state_of(tab).and_then(|tab| tab.screen.path.clone()),
            server: tab.server.clone(),
        });
        if !hidden.clone().eq(self.hidden.iter().cloned()) {
            self.hidden = hidden.collect();
        }
        self.tab.screen.hidden = self.hidden.clone();
        let groups = self.summarize_groups();
        if *groups != *self.tab.screen.groups {
            self.tab.screen.groups = groups.into();
        }
        let here = self.shared.as_ref().and_then(|shared| shared.server());
        let reserved = self
            .saves
            .iter()
            .chain(self.saving.iter().map(|save| &save.intent))
            .filter(|intent| intent.goes_to(here))
            .filter_map(|intent| intent.destination.as_ref().map(|(path, _)| path.clone()))
            .chain(
                self.export
                    .as_ref()
                    .filter(|export| is_same_computer(export.server.as_deref(), here))
                    .and_then(|export| export.destination())
                    .cloned(),
            );
        if self.tab.screen.reserved_paths.len() != reserved.clone().count()
            || reserved
                .clone()
                .zip(self.tab.screen.reserved_paths.iter())
                .any(|(current, previous)| !Arc::ptr_eq(&current, previous))
        {
            self.tab.screen.reserved_paths = reserved.collect();
        }
        self.tab.screen.acknowledged = self.acknowledged;
    }

    /// Add a tab that is used at once: what it needs for that is reserved up
    /// front.
    pub(super) fn admit_tab(&mut self, path: Option<PathBuf>) -> Result<TabId, Error> {
        self.admit_awake_tab(path, self.session_scope(), self.session_server())
    }

    /// Add a tab to `scope` that is in use from now on.
    pub(super) fn admit_awake_tab(
        &mut self,
        path: Option<PathBuf>,
        scope: Option<crate::recovery::Id>,
        server: Option<Arc<Server>>,
    ) -> Result<TabId, Error> {
        let id = self.admit_tab_in_scope(path, scope, server)?;
        if let Err(error) = self.charge_in_use(id) {
            self.remove_tab(id)?;
            return Err(error);
        }
        if let Some(state) = self.state_mut(id) {
            state.rest = Rest::Awake;
            state.screen.loading = true;
        }
        self.used(id);
        Ok(id)
    }

    /// Add a tab to `scope` whose content is loaded when somebody
    /// [needs](Self::need) it.
    pub(super) fn admit_tab_in_scope(
        &mut self,
        path: Option<PathBuf>,
        scope: Option<crate::recovery::Id>,
        server: Option<Arc<Server>>,
    ) -> Result<TabId, Error> {
        // A window still switching to `default` after its session closed has no
        // session to protect new work; refuse it until the attach succeeds.
        if scope.is_none() && self.stranded() {
            return Err(Error::Busy);
        }
        let charge = self.reserve_room(path.as_deref())?;
        self.next_tab += 1;
        let id = TabId(self.next_tab);
        let label = path.as_ref().map_or_else(
            || {
                self.next_untitled += 1;
                Arc::from(format!("Untitled {}", self.next_untitled))
            },
            |p| path_label(p),
        );
        let path_hint = path.as_deref().map(tab_path_hint);
        let state = TabState {
            rest: Rest::NotLoaded,
            screen: Screen {
                tab: Some(id),
                path,
                loading: false,
                message: WAITING.into(),
                ..Screen::default()
            },
            ..TabState::default()
        };
        let mut targets = self
            .view_cancel
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Arc::make_mut(&mut targets).push((id, state.input.clone()));
        drop(targets);
        self.tabs.push(Tab {
            id,
            label,
            path_hint,
            startup: false,
            opened_here: false,
            comparison_of: None,
            scope,
            server,
            shared: None,
            state: Some(Box::new(state)),
            path_charge: None,
            charge,
        });
        Ok(id)
    }

    /// Rename tab `id` after `path` and reset its state so the open queue
    /// loads that file into the same tab, in the same place in the strip.
    ///
    /// The caller has already detached anything that owned the old state
    /// (a live source, a catalog row) and reserved `charge` for the path
    /// (see [`Self::reserve_path`]), so only a vanished tab can fail here. The
    /// old document is closed. The input epoch is kept because the view
    /// canceller holds it; it is made writable and advanced.
    pub(super) fn reload_tab_as(
        &mut self,
        id: TabId,
        path: PathBuf,
        charge: document::Permit,
    ) -> Result<(), Error> {
        let entry = self.tabs.with_id_mut(id).ok_or(Error::Closed)?;
        entry.label = path_label(&path);
        entry.path_hint = Some(tab_path_hint(&path));
        entry.path_charge = Some(charge);
        if let Some(document) = self.state(id).and_then(|state| state.screen.document) {
            self.service.close(document);
        }
        let active = self.tab.screen.tab == Some(id);
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        let input = state.input.clone();
        input.read_only.store(false, Ordering::Release);
        // Revoke view work started for the old document, as a reload does.
        input.value.fetch_add(2, Ordering::AcqRel);
        *state = TabState {
            input,
            screen: Screen {
                tab: Some(id),
                path: Some(path),
                message: WAITING.into(),
                ..Screen::default()
            },
            ..TabState::default()
        };
        if active {
            self.cache = Checkpoints::default();
        }
        Ok(())
    }

    /// Memory for one more tab that is not loaded yet, or why there is none.
    pub(super) fn reserve_room(&self, path: Option<&Path>) -> Result<document::Permit, Error> {
        self.service.reserve_tab(Self::idle_charge(path))
    }

    pub(super) fn reserve_path(&self, path: &Path) -> Result<document::Permit, Error> {
        self.service
            .reserve_interaction(4096 + path.as_os_str().len().saturating_mul(8))
    }

    /// Name tab `id` after `path` in the strip and in Close and Quit
    /// prompts, moving its path charge to the new path. If the larger
    /// charge cannot be reserved, the old charge is kept: the tab still works
    /// and only the accounting is approximate until it is reopened.
    pub(super) fn rename_tab_path(&mut self, id: TabId, path: &Path) {
        let resting = self.state(id).is_some_and(|state| !state.in_use());
        if resting {
            self.charge_at_rest(id);
        }
        let charge = (!resting).then(|| self.reserve_path(path).ok()).flatten();
        if let Some(tab) = self.tabs.with_id_mut(id) {
            tab.label = path_label(path);
            tab.path_hint = Some(tab_path_hint(path));
            if charge.is_some() {
                tab.path_charge = charge;
            }
        }
    }

    pub(super) fn label_tab(&mut self, id: TabId, label: Arc<str>) {
        if let Some(tab) = self.tabs.with_id_mut(id) {
            tab.label = label;
        }
    }

    pub(super) fn startup_tab(&self, id: TabId) -> bool {
        self.tabs.with_id(id).is_some_and(|tab| tab.startup)
    }

    /// Create an unnamed tab without joining the named-file preparation queue.
    pub(super) fn add_new(&mut self) -> Result<(), Error> {
        let id = self.admit_tab(None)?;
        match self.call(Request::New) {
            Ok(Response::Ready { document, .. }) => {
                if let Err(error) =
                    self.publish_shared_tab(id, super::shared::NewMembership::EmptyScratch)
                {
                    self.service.close(document);
                    self.remove_tab(id)?;
                    return Err(error);
                }
                self.activate(id);
                self.tab.screen.document = Some(document);
                self.tab.screen.loading = false;
                self.tab.screen.message = READY.into();
                self.tab.scratch = self.fresh_scratch()?;
                self.refresh()?;
                self.acknowledge_shared_open(id);
                self.layout(true)
            }
            response => {
                self.remove_tab(id)?;
                Err(response.err().unwrap_or(Error::CorruptStorage))
            }
        }
    }

    /// Focus an exact duplicate or append a new named tab in admission order.
    pub(super) fn add_named(&mut self, path: &Path, focus: bool) -> Result<(), Error> {
        self.add_named_in_scope(path, focus, self.session_scope(), self.session_server())
    }

    /// Open `path` for the user and show it. Escape right after it takes the new
    /// tab away again, also when the file has loaded before Escape arrives.
    pub(super) fn open_and_show(&mut self, path: &Path) -> Result<(), Error> {
        let next = self.next_tab;
        self.add_named(path, true)?;
        if (self.tab.screen.loading || self.next_tab != next)
            && let Some(tab) = self.tab.screen.tab
        {
            self.active_open_admission = Some((tab, self.active_sequence));
        }
        Ok(())
    }

    /// The path of the file that `tab` stands for: opening that file shows it.
    pub(super) fn file_of<'a>(&'a self, tab: &'a Tab) -> Option<&'a Path> {
        let state = self.state_of(tab)?;
        let opens = tab.comparison_of.is_none() && state.live.is_none();
        state.screen.path.as_deref().filter(|_| opens)
    }

    /// The files that this session has open, each with its tab. Two spellings of a path
    /// are two files here ([`same_path`]), which they would not be as a [`Path`].
    pub(super) fn session_files(&self) -> HashMap<&OsStr, TabId> {
        let scope = self.session_scope();
        let tabs = self.tabs.iter().filter(|tab| tab.scope == scope);
        tabs.filter_map(|tab| Some((self.file_of(tab)?.as_os_str(), tab.id)))
            .collect()
    }

    /// Open `paths` without showing or loading them. Their rows are published
    /// together, however many there are.
    pub(super) fn add_files(&mut self, paths: Vec<PathBuf>) {
        let (scope, server) = (self.session_scope(), self.session_server());
        let open = self.session_files().into_iter();
        let mut open: HashMap<OsString, TabId> =
            open.map(|(path, id)| (path.to_owned(), id)).collect();
        let mut added = Vec::new();
        for path in paths {
            let path = absolute(&self.launch_directory, &path);
            if let Some(id) = open.get(path.as_os_str()) {
                self.retry_shared_open(*id);
                continue;
            }
            match self.admit_file(path.clone(), scope, server.clone()) {
                Ok(id) => {
                    open.insert(path.clone().into_os_string(), id);
                    added.push((id, path));
                }
                Err(error) => self.open_error(&path, &error),
            }
        }
        let refused = self.publish_files(&added).unwrap_or_else(|error| {
            // Nothing was published: each file is refused for the same reason.
            let same = |(id, _): &(TabId, _)| (*id, Error::Io(io::Error::other(error.to_string())));
            added.iter().map(same).collect()
        });
        let paths: HashMap<TabId, PathBuf> = added.into_iter().collect();
        for (id, error) in refused {
            self.open_error(&paths[&id], &error);
            if let Err(error) = self.remove_tab(id) {
                self.event(Event::Failure(error.to_string()));
            }
        }
    }

    /// A tab for `path`, which has none yet, and has no row for it yet either.
    fn admit_file(
        &mut self,
        path: PathBuf,
        scope: Option<crate::recovery::Id>,
        server: Option<Arc<Server>>,
    ) -> Result<TabId, Error> {
        if self.reserved(server.as_deref(), &path) {
            return Err(Error::ResourceLimit("path busy with Save As"));
        }
        let id = self.admit_tab_in_scope(Some(path), scope, server)?;
        self.tabs.last_mut().expect("admitted tab").opened_here = true;
        Ok(id)
    }

    pub(super) fn add_named_in_scope(
        &mut self,
        path: &Path,
        focus: bool,
        scope: Option<crate::recovery::Id>,
        server: Option<Arc<Server>>,
    ) -> Result<(), Error> {
        let path = absolute(&self.launch_directory, path);
        if self.reserved(server.as_deref(), &path) {
            return Err(Error::ResourceLimit("path busy with Save As"));
        }
        let mut tabs = self.tabs.iter().filter(|tab| tab.scope == scope);
        let shows = |tab: &&Tab| self.file_of(tab).is_some_and(|open| same_path(open, &path));
        let existing = tabs.find(shows).map(|tab| tab.id);
        let id = match existing {
            Some(id) => {
                self.retry_shared_open(id);
                id
            }
            None => {
                let id = self.admit_file(path.clone(), scope, server)?;
                if let Err(error) =
                    self.publish_shared_tab(id, super::shared::NewMembership::Named(path))
                {
                    self.remove_tab(id)?;
                    return Err(error);
                }
                id
            }
        };
        if focus {
            self.switch_tab(id)?;
        }
        Ok(())
    }

    /// Say at launch which of the files named on the command line cannot be
    /// opened, without loading them.
    fn check_startup_files(&mut self) {
        let named: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.startup)
            // Unsaved edits come back whatever became of their file.
            .filter(|tab| !tab.shared.as_ref().is_some_and(|tab| tab.is_kept()))
            .filter_map(|tab| Some((tab.id, tab.state.as_deref()?)))
            .filter(|(_, state)| state.rest == Rest::NotLoaded)
            .filter_map(|(id, state)| Some((id, state.screen.path.clone()?)))
            .collect();
        for (id, path) in named {
            let Err(error) = document::open_regular(&path) else {
                continue;
            };
            if self.shared.is_some() {
                self.shared_open_failed(id, &error);
            } else if self.remove_tab(id).is_ok() {
                self.open_error(&path, &error);
            }
        }
    }

    /// Drop the outgoing layout, preserving the exact viewport coordinates and selection.
    pub(super) fn activate(&mut self, id: TabId) -> bool {
        if self.tab.screen.tab == Some(id) {
            return false;
        }
        let Some(next) = self.tabs.with_id_mut(id).and_then(|t| t.state.take()) else {
            return false;
        };
        self.set_active(*next);
        true
    }

    pub(super) fn set_active(&mut self, next: TabState) {
        let id = next.screen.tab;
        let cursor = self
            .tab
            .screen
            .cursor_coordinates()
            .or_else(|| self.cursor_without_view());
        let mut old = std::mem::replace(&mut self.tab, next);
        *self
            .view_cancel
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = id;
        if let Some(retention) = &mut self.retention
            && let Some(scratch) = &self.tab.scratch
        {
            retention.active = Some(scratch.id);
        }
        old.parked_cursor = cursor;
        old.screen.session = None;
        old.screen.view = None;
        old.screen.syntax_projection = None;
        old.screen.syntax_config = Arc::default();
        old.screen.syntax_notice = None;
        old.screen.tabs = Arc::default();
        old.screen.hidden = Arc::default();
        old.screen.groups = Arc::default();
        old.screen.reserved_paths = Arc::default();
        old.screen.pointer_press = None;
        let cache = std::mem::take(&mut self.cache);
        if let Some(live) = &mut old.live {
            live.parked_checkpoints = cache;
        }
        if let Some(live) = &mut self.tab.live {
            self.cache = std::mem::take(&mut live.parked_checkpoints);
        }
        if let Some(entry) = old.screen.tab.and_then(|id| self.tabs.with_id_mut(id)) {
            entry.state = Some(Box::new(old));
        }
        if let Some(id) = id {
            self.used(id);
        }
    }

    pub(super) fn switch_tab(&mut self, id: TabId) -> Result<(), Error> {
        let scope = self.session_scope();
        if !self.tabs.with_id(id).is_some_and(|tab| tab.scope == scope) {
            return Ok(());
        }
        if self.activate(id) || self.tab.rest != Rest::Awake {
            self.show_content()?;
        }
        Ok(())
    }

    /// Previous or Next tab: walk the visible tabs in display order and wrap.
    pub(super) fn cycle_tab(&mut self, backwards: bool) -> Result<(), Error> {
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| self.visible(tab))
            .map(|tab| tab.id)
            .collect();
        if let Some(index) = tabs.iter().position(|id| Some(*id) == self.tab.screen.tab) {
            let count = tabs.len();
            let next = if backwards {
                (index + count - 1) % count
            } else {
                (index + 1) % count
            };
            self.switch_tab(tabs[next])?;
        } else if let Some(&tab) = tabs.first() {
            self.switch_tab(tab)?;
        }
        Ok(())
    }

    /// Remove a tab that the user agreed to close. When it is the active one,
    /// a batch that closes the tabs beside another tab shows that tab next.
    pub(super) fn remove_guarded_tab(&mut self, id: TabId) -> Result<(), Error> {
        self.remove_tab_for(id, self.close_beside)
    }

    /// Remove only the indicated entry. A running open remains charged until it settles.
    pub(super) fn remove_tab(&mut self, id: TabId) -> Result<(), Error> {
        self.remove_tab_for(id, None)
    }

    /// Remove a tab. When it is the active one, show `next` if that is visible,
    /// and otherwise a visible neighbor.
    fn remove_tab_for(&mut self, id: TabId, next: Option<TabId>) -> Result<(), Error> {
        let Some(index) = self.tabs.place(id) else {
            return Ok(());
        };
        let active = self.tab.screen.tab == Some(id);
        if let Some(document) = self.state(id).and_then(|state| state.screen.document) {
            self.service.close(document);
        }
        let removed = self.tabs.remove(index);
        self.awake.retain(|tab| *tab != id);
        let mut targets = self
            .view_cancel
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Arc::make_mut(&mut targets).retain(|(tab, _)| *tab != id);
        drop(targets);
        if let Some(opening) = self.opening.as_mut().filter(|job| job.tab == id) {
            opening.job.cancel();
            self.service.close(opening.job.document);
            opening.released = Some(removed);
        }
        if active {
            *self
                .view_cancel
                .current
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = None;
            self.tab = self.nothing_shown();
            self.cache = Checkpoints::default();
            let next = next.filter(|next| {
                let next = self.tabs.with_id(*next);
                next.is_some_and(|tab| self.visible(tab))
            });
            if let Some(next) = next.or_else(|| self.visible_beside(index)) {
                self.switch_tab(next)?;
            }
        }
        Ok(())
    }

    pub(super) fn cancel_open(&mut self, id: TabId) -> Result<(), Error> {
        // A save that waits for the content keeps the load: without it the
        // save could never run, nor any that is queued behind it.
        if self.saving_for(id) || self.queued_for(id) {
            return Ok(());
        }
        if self.loads_file(id) && self.give_up_new(id, &Error::Cancelled)? {
            return Ok(());
        }
        // A tab that the session had before is not dropped: it waits until it
        // is needed again.
        if self
            .tabs
            .with_id(id)
            .is_some_and(|tab| tab.shared.is_some() && !tab.opened_here)
        {
            let state = self.state(id).filter(|state| state.live.is_none());
            if state.is_some_and(|state| state.screen.loading) {
                self.unload(id);
            }
            return Ok(());
        }
        if self.state(id).is_some_and(|state| {
            state.live.is_none()
                && (state.screen.loading
                    || state.info.as_ref().is_some_and(|info| info.revision.0 == 0))
        }) {
            let startup = self.startup_tab(id);
            self.remove_tab(id)?;
            if startup && self.opening.as_ref().is_none_or(|job| job.tab != id) {
                self.restore_startup()?;
            }
        }
        Ok(())
    }

    /// A pending Open can become ready before its immediate Escape reaches the coordinator.
    pub(super) fn cancel_active_open(&mut self, switch: Option<u64>) -> Result<(), Error> {
        if let Some(tab) = self.tab.screen.tab
            && (self.tab.screen.loading
                || switch
                    .is_some_and(|sequence| self.active_open_admission == Some((tab, sequence))))
        {
            self.cancel_open(tab)?;
        }
        Ok(())
    }

    /// The tabs whose content somebody has needed, the one on screen first.
    fn wanted(&self) -> impl Iterator<Item = &Tab> {
        let shown = self.tab.screen.tab;
        let parked = self.tabs_in_use().into_iter();
        let parked = parked.filter(move |id| Some(*id) != shown);
        let wanted = shown.into_iter().chain(parked);
        wanted.filter_map(|id| self.tabs.with_id(id)).filter(|tab| {
            self.state_of(tab)
                .is_some_and(|state| state.rest == Rest::Awake)
        })
    }

    /// The tabs that wait for their file to come from a server, the one on
    /// screen first.
    pub(super) fn wanted_files(&self) -> Vec<TabId> {
        let opening = self.opening.as_ref().filter(|job| !job.abandoned);
        let opening = opening.map(|job| job.tab);
        let wanted = self.wanted().filter(|tab| {
            let state = tab.state.as_deref().unwrap_or(&self.tab);
            let waits = state.screen.loading && state.live.is_none();
            Some(tab.id) != opening
                && (waits || state.reopen.is_some() || self.pending_shared_load(tab).is_some())
                && self.file_on_server(tab).is_some()
        });
        wanted.map(|tab| tab.id).collect()
    }

    /// The next tab whose content is needed and not being opened yet.
    fn next_open(&self) -> Option<NextOpen> {
        self.wanted().filter(|tab| self.is_here(tab)).find_map(|t| {
            let state = t.state.as_deref().unwrap_or(&self.tab);
            if let Some(reopen) = state.reopen.clone() {
                return state
                    .screen
                    .path
                    .clone()
                    .map(|path| (t.id, path, None, Some(reopen), None));
            }
            if let Some(shared) = self.pending_shared_load(t) {
                return Some((t.id, PathBuf::new(), None, None, Some(shared)));
            }
            if state.screen.loading && state.live.is_none() {
                if let Some(scratch) = &state.scratch
                    && let Some((entry, path)) = &scratch.restore
                {
                    Some((t.id, path.clone(), Some(*entry), None, None))
                } else {
                    state
                        .screen
                        .path
                        .clone()
                        .map(|path| (t.id, path, None, None, None))
                }
            } else {
                None
            }
        })
    }

    /// Run one named preparation. New and ready-document requests stay independent.
    pub(super) fn poll_opens(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        if let Some(opening) = self.opening.as_ref() {
            // A canceled load may still have reported something: the tab says
            // that it was canceled.
            let tab = (!opening.abandoned).then_some(opening.tab);
            while let Some(progress) = self
                .opening
                .as_ref()
                .and_then(|open| open.job.take_progress())
            {
                if let Some(state) = tab.and_then(|tab| self.state_mut(tab)) {
                    let message = match progress {
                        OpenProgress::Preview { text, raw_bytes } => {
                            state.screen.preview = Some(text);
                            format!("Loading {raw_bytes} bytes (read-only preview)")
                        }
                        OpenProgress::Preparing { completed, total } => {
                            format!("Preparing {completed}/{total} bytes")
                        }
                    };
                    state.screen.report_routine(message);
                    changed = true;
                }
            }
        } else if let Some((tab, path, restore, reopen, shared)) = self.next_open() {
            if let Some(state) = self.state_mut(tab) {
                state.reopen = None;
            }
            if shared.is_some() {
                self.clear_shared_load(tab);
            }
            self.counter += 1;
            let request = if shared.is_some() {
                match self.shared_load(tab) {
                    Ok(request) => request,
                    Err(error) => {
                        self.shared_open_failed(tab, &error);
                        return Ok(true);
                    }
                }
            } else {
                restore.map_or_else(
                    || Request::Open(path.clone()),
                    |entry| Request::Restore {
                        path: path.clone(),
                        format: entry.format,
                        len: entry.len,
                    },
                )
            };
            // Its path is one of the server, where the file came from.
            let there = self.take_download(tab).map(|there| *there);
            let from = match shared {
                None => there
                    .map_or(Ok(request), kept::fetched)
                    .map(|it| (it, None)),
                Some(_) => self.kept_or_file(tab, there, request),
            };
            let (request, kept) = match from {
                Ok(from) => from,
                Err(error) => {
                    self.shared_open_failed(tab, &error);
                    return Ok(true);
                }
            };
            match self.service.submit(self.counter, request) {
                Ok(job) => {
                    self.opening = Some(OpenJob {
                        tab,
                        job,
                        request: self.counter,
                        released: None,
                        reopen,
                        shared,
                        kept,
                        abandoned: false,
                    });
                    if let Some(state) = self.state_mut(tab) {
                        state.screen.report_routine("Preparing document");
                    }
                }
                Err(error) => {
                    if shared.is_some() {
                        self.shared_open_failed(tab, &error.error);
                    } else if reopen.is_none() {
                        self.remove_tab(tab)?;
                    }
                    if shared.is_none() {
                        self.open_error(&path, &error.error);
                    }
                }
            }
            changed = true;
        }
        Ok(changed)
    }

    pub(super) fn open_error(&self, path: &Path, error: &Error) {
        self.event(Event::OpenFailed(open_error_message(path, error)));
    }

    /// Recognize completion even if the originating tab was closed in the meantime.
    pub(super) fn open_completed(&mut self, completion: document::Completion) -> Result<(), Error> {
        let opening = self.opening.take().expect("matching open job");
        let id = opening.tab;
        if opening.abandoned {
            self.service.close(completion.document);
            return Ok(());
        }
        if let Some(reopen) = opening.reopen {
            return self.finish_reopen(id, reopen, completion);
        }
        if let Some(shared) = opening.shared {
            return self.finish_shared_load(id, shared, opening.kept, completion);
        }
        let startup = self.tabs.with_id(id).is_some_and(|tab| tab.startup);
        let failed = completion.result.is_err();
        let Some(state) = self.state_mut(id) else {
            self.service.close(completion.document);
            if opening.released.is_some_and(|tab| tab.startup) {
                self.restore_startup()?;
            }
            return Ok(());
        };
        match completion.result {
            Ok(Response::Ready { document, .. }) => {
                let info = match self.read_info(document) {
                    Ok(info) => info,
                    Err(error) => {
                        self.service.close(document);
                        self.record_restore_error(id, &error);
                        let path = self
                            .state(id)
                            .and_then(|state| {
                                state.screen.path.clone().or_else(|| {
                                    state
                                        .scratch
                                        .as_ref()
                                        .and_then(|scratch| scratch.restore.as_ref())
                                        .map(|(_, path)| path.clone())
                                })
                            })
                            .unwrap_or_default();
                        self.remove_tab(id)?;
                        self.open_error(&path, &error);
                        if startup {
                            self.restore_startup()?;
                        }
                        return Ok(());
                    }
                };
                let state = self.state_mut(id).expect("open tab still exists");
                state.screen.document = Some(document);
                state.screen.loading = false;
                state.screen.preview = None;
                state.screen.message = state.loaded_message.take().unwrap_or_else(|| READY.into());
                state.info = Some(info);
                state.open_failed = false;
                state.parked_cursor = Some((0, 0));
                self.used(id);
                let restored = self.restore_view(id)?;
                self.acknowledge_shared_open(id);
                if self.tab.screen.tab == Some(id) {
                    self.layout(!restored)?;
                }
            }
            result => {
                let path = state
                    .screen
                    .path
                    .clone()
                    .or_else(|| {
                        state
                            .scratch
                            .as_ref()
                            .and_then(|scratch| scratch.restore.as_ref())
                            .map(|(_, path)| path.clone())
                    })
                    .unwrap_or_default();
                let error = result.err().unwrap_or(Error::CorruptStorage);
                if !matches!(error, Error::Cancelled) {
                    self.record_restore_error(id, &error);
                }
                self.remove_tab(id)?;
                if !matches!(error, Error::Cancelled) {
                    self.open_error(&path, &error);
                }
            }
        }
        if startup && failed {
            self.restore_startup()?;
        }
        Ok(())
    }

    pub(super) fn receive(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        while let Some(completion) = self.service.try_recv()? {
            self.route_completion(completion);
            changed |= self.settle_completions()?;
        }
        Ok(changed)
    }

    /// Foreground calls may encounter a completed background job. Defer reconciliation.
    pub(super) fn route_completion(&mut self, completion: document::Completion) {
        if self.opening.as_ref().is_some_and(|job| {
            job.job.id == completion.job
                && job.job.document == completion.document
                && job.request == completion.request
        }) {
            self.completed_open = Some(completion);
        } else if self.saving.iter().any(|save| save.is_of(&completion)) {
            self.completed_saves.push_back(completion);
        } else {
            self.syntax.receive(completion);
        }
    }

    pub(super) fn settle_completions(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        // Reconciliation may receive another completion through a foreground Info call.
        while self.completed_open.is_some() || !self.completed_saves.is_empty() {
            if let Some(completion) = self.completed_open.take() {
                self.open_completed(completion)?;
            }
            if let Some(completion) = self.completed_saves.pop_front() {
                self.save_completed(completion)?;
            }
            changed = true;
        }
        Ok(changed)
    }

    /// Whether a save or a copy that is under way creates `path` on `server`, or
    /// on this computer.
    pub(super) fn reserved(&self, server: Option<&Server>, path: &Path) -> bool {
        self.saves
            .iter()
            .chain(self.saving.iter().map(|save| &save.intent))
            .filter(|intent| intent.goes_to(server))
            .any(|intent| {
                intent
                    .destination
                    .as_ref()
                    .is_some_and(|(reserved, _)| same_path(path, reserved))
            })
            || self
                .export
                .as_ref()
                .filter(|export| is_same_computer(export.server.as_deref(), server))
                .and_then(|export| export.destination())
                .is_some_and(|reserved| same_path(path, reserved))
    }

    /// Retain at most one pending intent per tab and reserve Save As immediately.
    pub(super) fn queue_save(&mut self, id: TabId, path: Option<PathBuf>) -> Result<(), Error> {
        self.queue_save_intent(id, path, None, None)
    }

    pub(super) fn saving_for(&self, id: TabId) -> bool {
        self.saving.for_tab(id).is_some()
    }

    pub(super) fn queued_for(&self, id: TabId) -> bool {
        self.saves.iter().any(|save| save.tab == id)
    }

    /// Whether tab `id` has no file yet, and a Save As that waits or runs is to give it
    /// one. What was typed since that was asked for is in no file then.
    pub(super) fn is_getting_a_file(&self, id: TabId) -> bool {
        let running = self.saving.iter().map(|save| &save.intent);
        let mut saves = running.chain(&self.saves);
        saves.any(|save| save.tab == id && save.copy.is_none()) && self.tab_path(id).is_none()
    }

    /// Whether the only saves of tab `id` are such as wait for a server that is
    /// away. That can take for ever, so nothing waits for them: the tab counts
    /// as one with unsaved changes.
    pub(super) fn waits_for_server(&self, id: TabId) -> bool {
        let is_away = |save: &SaveIntent| {
            let server = save.server.as_deref();
            server.is_some_and(|server| self.servers.away(server).is_some())
        };
        let mut saves = self.saves.iter().filter(|save| save.tab == id).peekable();
        !self.saving_for(id) && saves.peek().is_some() && saves.all(is_away)
    }

    /// Give up the saves of tab `id` that wait. The user has decided what
    /// becomes of its text.
    pub(super) fn drop_waiting_saves(&mut self, id: TabId) -> Result<(), Error> {
        let was_cut = self.saves.iter().any(|save| save.tab == id && save.was_cut);
        self.drop_saves(id);
        if was_cut {
            if let Some(state) = self.state_mut(id) {
                state.uncertain = None;
            }
            self.settle_pending_save(id, true)?;
        }
        Ok(())
    }

    /// The same for those that did not reach the server, to go on with them if the
    /// user decides anew.
    pub(super) fn take_waiting_saves(&mut self, id: TabId) -> Vec<SaveIntent> {
        let saves = std::mem::take(&mut self.saves);
        let (waiting, others): (Vec<_>, Vec<_>) = saves
            .into_iter()
            .partition(|save| save.tab == id && !save.was_cut);
        self.saves = others.into();
        waiting
    }

    /// Take the saves of tab `id` out of the queue.
    fn drop_saves(&mut self, id: TabId) {
        self.drop_those_saves(id, |_| true);
    }

    /// A save of tab `id` is over, and its text is not in the file. Those behind it that
    /// are for the file of the tab go with it. A Save As and the copy of a conflict are for
    /// another file, and still have their turn.
    fn drop_saves_behind(&mut self, id: TabId) {
        self.drop_those_saves(id, SaveIntent::is_to_own_file);
    }

    fn drop_those_saves(&mut self, id: TabId, goes: impl Fn(&SaveIntent) -> bool) {
        let saves = std::mem::take(&mut self.saves);
        let (dropped, left): (Vec<_>, Vec<_>) = saves
            .into_iter()
            .partition(|save| save.tab == id && goes(save));
        self.saves = left.into();
        for save in &dropped {
            self.note_given_up(save);
        }
    }

    /// The server can have the text of a save that was cut off and is given up now.
    fn note_given_up(&mut self, save: &SaveIntent) {
        let text = save.kept.filter(|_| save.was_cut && save.is_plain());
        if let Some(text) = text
            && let Some(state) = self.state_mut(save.tab)
        {
            let text = state.screen.document.map(|document| (document, text));
            state.given_up = text.or(state.given_up);
        }
    }

    /// The text of a save of tab `id` that is over, as long as the server can have it.
    pub(super) fn given_up_text(&self, id: TabId) -> Option<document::Revision> {
        let state = self.state(id)?;
        let (document, text) = state.given_up?;
        (state.screen.document == Some(document)).then_some(text)
    }

    fn queue_save_intent(
        &mut self,
        id: TabId,
        path: Option<PathBuf>,
        copy: Option<NamedConflict>,
        close_membership: Option<(u64, TabAuthority)>,
    ) -> Result<(), Error> {
        let Some(state) = self.state(id) else {
            return Ok(());
        };
        if state.capability == crate::search::Capability::ReadOnly {
            return Err(Error::ReadOnly);
        }
        self.need_newest(id)?;
        let loads = self.settling(id);
        let server = self.tabs.with_id(id).and_then(|tab| tab.server.clone());
        // The file of a Save As that was cut off is that of the tab.
        let gives_name = |save: &&SaveIntent| save.tab == id && save.was_cut && save.copy.is_none();
        let mut named = self.saves.iter().filter(gives_name);
        let named = named.find_map(|save| save.destination.as_ref());
        let named = named.map(|(path, _)| path.clone());
        let is_away = |server: &Server| self.servers.away(server).is_some();
        let is_away = server.as_deref().is_some_and(is_away);
        // That can wait for long. The new name takes the place of the old.
        let replaces = path.is_some() && is_away;
        let is_replaced = |save: &SaveIntent| replaces && save.tab == id && save.is_replaceable();
        let state = self.state(id).ok_or(Error::Closed)?;
        let mut queued = self.saves.iter().filter(|save| save.tab == id);
        // One that was cut off is looked at first, and this one comes after it. So does a
        // save behind a copy, which is another file.
        let counts = |save: &SaveIntent| path.is_some() || save.copy.is_none();
        let pending = queued.any(|save| !save.was_cut && !is_replaced(save) && counts(save));
        let running_as = self.running_save_as(id);
        let destination = if let Some(path) = path {
            if pending || running_as {
                return Err(Error::ResourceLimit(
                    "tab already has a queued save or running Save As",
                ));
            }
            let path = absolute(&self.launch_directory, &path);
            let goes_there = |save: &SaveIntent| {
                let there = save.destination.as_ref();
                there.is_some_and(|(there, _)| same_path(there, &path))
            };
            let is_own = named.is_some_and(|named| same_path(&named, &path));
            let mut replaced = self.saves.iter().filter(|save| is_replaced(save));
            if is_own {
                // A plain save, behind the one that was cut off.
                self.saves.retain(|save| !is_replaced(save));
                None
            } else if (self.reserved(server.as_deref(), &path) && !replaced.any(goes_there))
                || self.tabs.iter().any(|tab| {
                    tab.id != id
                        && is_same_computer(tab.server.as_deref(), server.as_deref())
                        && self
                            .state_of(tab)
                            .and_then(|s| s.screen.path.as_deref())
                            .is_some_and(|p| same_path(p, &path))
                })
            {
                return Err(Error::ResourceLimit(
                    "Save As destination is busy in another tab or save",
                ));
            } else {
                let charge = self.reserve_path(&path)?;
                self.saves.retain(|save| !is_replaced(save));
                Some((path.into(), charge))
            }
        } else {
            if self.goes_into_copy(id) {
                return match &server {
                    Some(server) => self.go_on_with(id, server),
                    None => Ok(()),
                };
            }
            if pending {
                // A save still waiting for the file-save lock saves the
                // latest text once it runs, as this request asks.
                let is_it = |save: &&mut SaveIntent| save.tab == id && save.is_replaceable();
                for save in self.saves.iter_mut().filter(is_it) {
                    save.captured = None;
                    save.kept = None;
                    save.told.clear();
                }
                return match &server {
                    Some(server) => self.go_on_with(id, server),
                    None => Ok(()),
                };
            }
            if state.screen.path.is_none() && !running_as && named.is_none() {
                self.event(Event::NeedSaveAs(self.active_sequence, id));
                return Ok(());
            }
            None
        };
        // A save into a folder that is being deleted could be removed by
        // the deletion right after it reports success.
        let written: Option<PathBuf> = destination
            .as_ref()
            .map(|(path, _): &(Arc<Path>, document::Permit)| path.to_path_buf())
            .or_else(|| self.state(id).and_then(|state| state.screen.path.clone()));
        if written.is_some_and(|path| self.deleting(server.as_deref(), &path)) {
            return Err(Error::being_deleted());
        }
        self.saves.push_back(SaveIntent {
            tab: id,
            server: server.clone(),
            destination,
            copy,
            close_membership,
            captured: None,
            loads,
            kept: None,
            was_cut: false,
            unanswered: 0,
            told: String::new(),
            overwrites: None,
        });
        match &server {
            Some(server) => self.go_on_with(id, server),
            None => self.start_next_save(),
        }
    }

    /// The copies of a conflict of tab `id` that wait or are being written, and the one
    /// after which the tab is about to get the text of the others.
    fn copies_of(&self, id: TabId) -> impl Iterator<Item = NamedConflict> {
        let running = self.saving.iter().map(|save| &save.intent);
        let saves = running.chain(&self.saves);
        let saves = saves.filter_map(move |save| save.copy.filter(|_| save.tab == id));
        let opening = self.opening.as_ref();
        let opening = opening.filter(|job| job.tab == id && !job.abandoned);
        let opening = opening.and_then(|job| job.reopen.as_ref());
        let waiting = self.state(id).and_then(|state| state.reopen.as_ref());
        let reopens = opening.into_iter().chain(waiting);
        saves.chain(reopens.filter_map(|reopen| match reopen {
            Reopen::ResolvedConflict(conflict, _) => Some(*conflict),
            Reopen::Comparison => None,
        }))
    }

    /// Whether one of them has all that tab `id` has. Then nothing is left to save.
    fn goes_into_copy(&self, id: TabId) -> bool {
        self.copies_of(id)
            .any(|copy| self.conflict_path(copy).is_ok())
    }

    /// Whether there is one. Until that is over nobody knows what is left to save.
    pub(super) fn is_copying(&self, id: TabId) -> bool {
        self.copies_of(id).next().is_some()
    }

    /// The user wants tab `id` saved to `server`. Connect to it if need be, and
    /// keep the text for as long as that takes.
    fn go_on_with(&mut self, id: TabId, server: &Server) -> Result<(), Error> {
        let is_new = |save: &SaveIntent| save.tab == id && save.kept.is_none();
        let result = self.log_in(server).and_then(|hold| {
            hold.restart(Cause::Save);
            let document = self.state(id).and_then(|state| state.screen.document);
            // One that loads has no text yet.
            let Some(document) = document else {
                return Ok(());
            };
            // A Save and a Save As can both wait.
            while let Some(place) = self.saves.iter().position(is_new) {
                self.saves[place].kept = Some(self.keep_text(id, document)?);
            }
            Ok(())
        });
        if let Err(error) = result {
            self.saves.retain(|save| !is_new(save));
            return Err(error);
        }
        self.start_next_save()
    }

    /// Have the `document` of tab `id` keep its text as it is now for a save to
    /// a server.
    fn keep_text(&mut self, id: TabId, document: DocumentId) -> Result<document::Revision, Error> {
        let running = self.saving.iter().map(|save| &save.intent);
        let saves = running.chain(&self.saves).filter(|save| save.tab == id);
        let beside = saves.filter_map(|save| save.kept);
        let beside = beside.chain(self.given_up_text(id)).collect();
        self.need_document(document)?;
        match self.call(Request::KeepText { document, beside })? {
            Response::TextKept(revision) => Ok(revision),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// The text that `document` has kept for a save, or the one it has now.
    fn text_to_save(
        &mut self,
        document: DocumentId,
        kept: Option<document::Revision>,
    ) -> Result<Snapshot, Error> {
        let Some(revision) = kept else {
            return self.snapshot_of(document);
        };
        self.need_document(document)?;
        match self.call(Request::KeptText { document, revision })? {
            Response::Snapshot(snapshot) => Ok(snapshot),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// Have each tab whose save waits for `server` say so, once for each way in
    /// which that stands. The drop itself is told first.
    fn say_that_they_wait(&mut self, server: &Server, away: &Away) {
        if !self.servers.is_lost(server) {
            return;
        }
        let mut saves = std::mem::take(&mut self.saves);
        for intent in saves.iter_mut().filter(|it| it.goes_to(Some(server))) {
            let name = self.name_of(intent);
            let server = &server.name;
            let text = if !intent.was_cut {
                away.holds_up(&name, server)
            } else {
                let user = if away.rests() { " Use Reconnect." } else { "" };
                format!("Save of {name} was cut off. ede checks it when {server} is back.{user}")
            };
            if intent.told != text {
                // The window says what a Save All waits for.
                let is_for_all = self.has_save_all_turn(intent.tab);
                if let Some(state) = self.state_mut(intent.tab) {
                    if is_for_all {
                        state.screen.report_routine(text.clone());
                    } else {
                        state.screen.report_news(text.clone());
                    }
                }
                intent.told = text;
            }
        }
        self.saves = saves;
    }

    /// The name of the file that this save writes.
    fn name_of(&self, intent: &SaveIntent) -> String {
        match (&intent.destination, self.tabs.with_id(intent.tab)) {
            (Some((path, _)), _) => path_label(path).to_string(),
            (None, Some(tab)) => tab.label.to_string(),
            (None, None) => "File".into(),
        }
    }

    /// Where this window's running and queued saves, and a running export
    /// or remote-tab copy, write to on `server`, or on this computer: a Save As
    /// destination, or the tab's own path.
    pub(super) fn save_destinations(&self, server: Option<&Server>) -> Vec<PathBuf> {
        let export = self
            .export
            .as_ref()
            .filter(|export| is_same_computer(export.server.as_deref(), server))
            .map(|export| export.written().to_path_buf());
        self.saving
            .iter()
            .map(|save| &save.intent)
            .chain(self.saves.iter())
            .filter(|intent| intent.goes_to(server))
            .filter_map(|intent| match &intent.destination {
                Some((path, _)) => Some(path.to_path_buf()),
                None => self
                    .state(intent.tab)
                    .and_then(|state| state.screen.path.clone()),
            })
            .chain(export)
            .collect()
    }

    fn running_save_as(&self, id: TabId) -> bool {
        let save = self.saving.for_tab(id);
        save.is_some_and(|save| save.intent.destination.is_some())
    }

    /// Continue the specific close/quit decision through the save queue.
    pub(super) fn save_for_guard(
        &mut self,
        after: After,
        path: Option<PathBuf>,
    ) -> Result<(), Error> {
        let Some(id) = after.target().or(self.tab.screen.tab) else {
            return Ok(());
        };
        if self.skip_departed_close(after, self.active_sequence) {
            return Ok(());
        }
        if let After::CloseSession(tab) = after
            && self.refuse_changed_close_save(tab)
        {
            return Ok(());
        }
        // A cancelled close may have left a save queued for an old
        // membership. It cannot satisfy this guard or suppress its picker.
        let membership = self.tab_membership(id);
        self.saves.retain(|save| {
            save.tab != id
                || save
                    .close_membership
                    .is_none_or(|(_, at)| Some(at) == membership)
        });
        let Some(state) = self.state(id) else {
            // A guarded target that is already gone has nothing left to
            // save here; answer the guard so the close, a batch or a quit
            // continues, as `check_guard` does for a missing target.
            if after.target().is_some() {
                self.event(Event::Proceed(self.active_sequence, after));
            }
            return Ok(());
        };
        if state.capability == crate::search::Capability::ReadOnly {
            return Err(Error::ReadOnly);
        }
        // The user picks a path meanwhile.
        self.need_newest(id)?;
        let state = self.state(id).ok_or(Error::Closed)?;
        if path.is_none()
            && state.screen.path.is_none()
            && !self.running_save_as(id)
            && !self
                .saves
                .iter()
                .any(|save| save.tab == id && save.destination.is_some())
        {
            self.event(Event::NeedGuardSaveAs(self.active_sequence, after, id));
            return Ok(());
        }
        self.waiting_guard = Some(WaitingGuard {
            after,
            sequence: self.active_sequence,
            tab: id,
            decision: WaitForSave::Save,
        });
        let close_membership = if matches!(after, After::Close(_)) {
            self.captured_close_membership(id)
                .map(|at| (self.active_sequence, at))
        } else {
            None
        };
        let result = self.queue_save_intent(id, path, None, close_membership);
        if result.is_err() {
            self.waiting_guard = None;
        }
        result
    }

    /// The next save of tab `id` that ends says that the edits can be kept.
    pub(super) fn wait_to_keep(&mut self, after: After, id: TabId, sequence: u64) {
        self.waiting_guard = Some(WaitingGuard {
            after,
            sequence,
            tab: id,
            decision: WaitForSave::Keep,
        });
    }

    /// The text of a save of tab `id` to its own file that was cut off, so that
    /// the server can have it, also when that save was given up.
    pub(super) fn cut_off_text(&self, id: TabId) -> Option<document::Revision> {
        let mut saves = self.saves.iter();
        let cut = saves.find(|save| save.tab == id && save.was_cut && save.is_to_own_file());
        cut.map_or_else(|| self.given_up_text(id), |save| save.kept)
    }

    /// Put the text of a tab with kept edits over the file that the user was just
    /// warned about.
    pub(super) fn overwrite(&mut self, conflict: NamedConflict) -> Result<(), Error> {
        let id = conflict.tab;
        self.focus_conflict_tab(id)?;
        let path = self.conflict_path(conflict)?;
        let server = self.file_server(id).ok_or(Error::StaleRevision)?;
        if self.deleting(Some(&server), &path) {
            return Err(Error::being_deleted());
        }
        let mut intent = SaveIntent {
            tab: id,
            server: Some(server),
            destination: None,
            copy: None,
            close_membership: None,
            captured: None,
            loads: false,
            kept: None,
            was_cut: false,
            unanswered: 0,
            told: String::new(),
            overwrites: Some(conflict.warning),
        };
        intent.kept = Some(self.keep_text(id, conflict.document)?);
        self.saves.push_back(intent);
        self.start_next_save()
    }

    /// The press was for one file at one moment, so that no such save waits for
    /// its server. One that was cut off is only looked at again.
    fn give_up_overwriting(&mut self) -> Result<(), Error> {
        let is_over = |of: &Self, save: &SaveIntent| {
            let server = save.server.as_deref();
            let is_there = server.is_some_and(|server| {
                let state = of.servers.state(server);
                matches!(state, crate::ssh::connections::State::LoggedIn(..))
            });
            save.overwrites.is_some() && !save.was_cut && !is_there
        };
        while let Some(place) = self.saves.iter().position(|save| is_over(self, save)) {
            let save = self.saves.remove(place).expect("a place in the queue");
            self.did_not_overwrite(&save)?;
        }
        Ok(())
    }

    fn did_not_overwrite(&mut self, save: &SaveIntent) -> Result<(), Error> {
        let server = save.server.as_ref().map_or("", |server| &server.name);
        let text = format!(
            "Overwrite of {} did not happen: {server} is not connected. Save again when it is back.",
            self.name_of(save)
        );
        self.report_save(save.tab, SaveResult::Cancelled, text);
        self.resume_guard_after_skipped_save(save.tab)
    }

    /// Let go of a question whose answer waits for a server that is away: that
    /// can take for ever. To quit, the user decides anew. A tab stays open, and
    /// its save goes on waiting.
    fn let_go_of_guard(&mut self) -> Result<(), Error> {
        let waiting = self.waiting_guard.as_ref();
        let waiting = waiting.filter(|guard| !matches!(guard.decision, WaitForSave::Discard(_)));
        match waiting.map(|guard| guard.tab) {
            Some(id) if self.waits_for_server(id) => self.decide_anew(),
            _ => Ok(()),
        }
    }

    fn decide_anew(&mut self) -> Result<(), Error> {
        let guard = self.waiting_guard.take().expect("it was there");
        if matches!(guard.decision, WaitForSave::Keep) {
            self.start_keeping(guard.after, guard.tab, guard.sequence);
            return Ok(());
        }
        let quits = guard.after.quits();
        if matches!(guard.decision, WaitForSave::Save) && !quits {
            // It is a save like any other now.
            for save in self.saves.iter_mut().filter(|save| save.tab == guard.tab) {
                save.close_membership = None;
            }
            self.event(Event::GuardSaveStopped(guard.sequence));
            return Ok(());
        }
        // A close that thought the tab was clean has to ask.
        self.check_guard(guard.after, guard.sequence)
    }

    /// Go on with a close whose text went into the copy of a conflict, so that it has no
    /// save of its own. The tab is as it was until it has the text of the others.
    pub(super) fn poll_guard_of_copy(&mut self) -> Result<bool, Error> {
        let waiting = self.waiting_guard.as_ref();
        let waiting = waiting.filter(|guard| matches!(guard.decision, WaitForSave::Save));
        let Some((id, after, sequence)) = waiting.map(|it| (it.tab, it.after, it.sequence)) else {
            return Ok(false);
        };
        if self.save_in_progress(id) {
            return Ok(false);
        }
        if self.is_copying(id) {
            let server = self.file_server(id);
            if server.is_none_or(|server| self.servers.away(&server).is_none()) {
                return Ok(false);
            }
            self.decide_anew()?;
        } else {
            self.waiting_guard = None;
            self.check_guard(after, sequence)?;
        }
        Ok(true)
    }

    /// The first save in the queue that nothing holds up: no other save to the
    /// same computer runs, and none before it has to wait.
    fn next_save(&self, waiting: &[Option<Arc<Server>>]) -> Option<usize> {
        self.saves.iter().position(|intent| {
            !self.saving.writes_to(intent.server.as_deref())
                && !waiting
                    .iter()
                    .any(|server| intent.goes_to(server.as_deref()))
        })
    }

    /// Capture the latest acknowledged state when the save worker of its computer
    /// becomes available.
    pub(super) fn start_next_save(&mut self) -> Result<(), Error> {
        self.give_up_overwriting()?;
        let mut held_up = Vec::new();
        while let Some(place) = self.next_save(&held_up) {
            let mut intent = self.saves.remove(place).expect("a place in the queue");
            if let Some((after, sequence)) = self
                .waiting_guard
                .as_ref()
                .filter(|guard| guard.tab == intent.tab)
                .map(|guard| (guard.after, guard.sequence))
                && self.skip_departed_close(after, sequence)
            {
                self.waiting_guard = None;
                continue;
            }
            // Recheck a Save Individually picker's scratch at admission.
            if self.waiting_guard.as_ref().is_some_and(|guard| {
                guard.tab == intent.tab && matches!(guard.after, After::CloseSession(_))
            }) && self.refuse_changed_close_save(intent.tab)
            {
                continue;
            }
            if let Some((sequence, at)) = intent.close_membership
                && !self.tab_has_membership(intent.tab, at)
                // A still-pending guard follows this window's own Save As.
                && !self.waiting_guard.as_ref().is_some_and(|guard| {
                    guard.sequence == sequence && guard.tab == intent.tab
                })
            {
                self.resume_guard_after_skipped_save(intent.tab)?;
                continue;
            }
            if intent.loads && self.settling(intent.tab) {
                held_up.push(intent.server.clone());
                self.saves.insert(place, intent);
                self.save_retry = Some(Instant::now() + SAVE_RETRY);
                continue;
            }
            // A tab that has just loaded has its text only now.
            if intent.server.is_some()
                && intent.kept.is_none()
                && let Some(document) = self
                    .state(intent.tab)
                    .and_then(|state| state.screen.document)
            {
                match self.keep_text(intent.tab, document) {
                    Ok(kept) => intent.kept = Some(kept),
                    Err(Error::Closed) => return Err(Error::Closed),
                    Err(error) => {
                        self.refuse_save(&intent, format!("Save failed: {error}."));
                        continue;
                    }
                }
            }
            let files = match intent.server.as_deref().map(|server| self.files_of(server)) {
                None => None,
                Some(Ok(Some(files))) => Some(files),
                // The login has yet to end, or a connection to come back.
                Some(Ok(None)) => {
                    let server = intent.server.clone().ok_or(Error::InvalidRange)?;
                    let tab = intent.tab;
                    self.saves.insert(place, intent);
                    match self.servers.away(&server) {
                        // They go on as soon as that changes.
                        Some(away) => self.say_that_they_wait(&server, &away),
                        None => {
                            if let Some(state) = self.state_mut(tab) {
                                let text = format!("Connecting to {}…", server.name);
                                state.screen.report_routine(text);
                            }
                            self.save_retry = Some(Instant::now() + SAVE_RETRY);
                        }
                    }
                    held_up.push(Some(server));
                    continue;
                }
                Some(Err(reason)) => {
                    self.refuse_save(&intent, format!("Save failed: {reason}"));
                    continue;
                }
            };
            // Its file, or a folder above that, may be getting another name.
            if let Some(server) = &intent.server
                && self.servers.renames_on(server)
            {
                held_up.push(intent.server.clone());
                self.saves.insert(place, intent);
                continue;
            }
            let Some(document) = self
                .state(intent.tab)
                .and_then(|state| state.screen.document)
            else {
                self.resume_guard_after_skipped_save(intent.tab)?;
                continue;
            };
            let target = match &intent.destination {
                Some((path, _)) => SaveTarget::New(path.to_path_buf()),
                None => intent
                    .overwrites
                    .map_or(SaveTarget::Current, SaveTarget::Overwrite),
            };
            let mut reservation = None;
            let mut in_place = None;
            let mut waiting = None;
            let given_up = self.given_up_text(intent.tab);
            let given_up = given_up.filter(|_| intent.is_plain() && !intent.was_cut);
            let looks = given_up.is_some();
            let earlier = if looks {
                document::Earlier::OnlyLook
            } else {
                intent.earlier()
            };
            let captured = intent.captured.take();
            // Before it replaces the file, a save waits for the backup of what it
            // writes. So ede knows this text when it finds it there after a crash.
            let (gate, backup) = mpsc::channel();
            let is_of_tab = intent.copy.is_none();
            let backup = is_of_tab.then_some(backup);
            let result = captured
                .map_or_else(|| self.text_to_save(document, given_up.or(intent.kept)), Ok)
                .and_then(|snapshot| {
                    self.settle_pending_save(intent.tab, intent.destination.is_some())?;
                    let Some(admitted) = self.admit_shared_save(
                        intent.tab,
                        intent
                            .destination
                            .as_ref()
                            .filter(|_| intent.copy.is_none())
                            .map(|(path, _)| path.to_path_buf()),
                        intent.copy.is_some(),
                    )?
                    else {
                        // Another window's save or rename holds the file-save
                        // lock: keep this revision and try again shortly,
                        // without stalling edits meanwhile.
                        waiting = Some(snapshot);
                        return Err(Error::Busy);
                    };
                    (reservation, in_place) = admitted;
                    self.counter += 1;
                    if let Some(copy) = intent.copy {
                        if copy.document != document || copy.revision != snapshot.revision() {
                            return Err(Error::StaleRevision);
                        }
                        let (path, _) = intent.destination.as_ref().ok_or(Error::InvalidRange)?;
                        return self.service.submit_save_copy(
                            self.counter,
                            snapshot,
                            path.to_path_buf(),
                            files.clone(),
                            earlier,
                        );
                    }
                    self.service.submit_save(
                        self.counter,
                        snapshot,
                        target,
                        files.clone(),
                        earlier,
                        backup,
                    )
                });
            if let Some(snapshot) = waiting {
                // The document keeps the text of a save to a server. That can
                // wait for longer than a snapshot may be held.
                intent.captured = intent.kept.is_none().then_some(snapshot);
                // Say so once; a retry leaves any newer message alone.
                let text = "Waiting for another save to finish";
                if intent.told != text
                    && let Some(state) = self.state_mut(intent.tab)
                {
                    state.screen.message = text.into();
                }
                intent.told = text.into();
                held_up.push(intent.server.clone());
                self.saves.insert(place, intent);
                self.save_retry = Some(Instant::now() + SAVE_RETRY);
                continue;
            }
            match result {
                Ok(job) => {
                    let tab = intent.tab;
                    if let Some(state) = self.state_mut(tab) {
                        state.screen.report_routine("Saving");
                    }
                    self.saving.0.push(RunningSave {
                        job,
                        intent,
                        files,
                        request: self.counter,
                        reservation,
                        in_place,
                        looks,
                    });
                    if is_of_tab {
                        self.back_up_for_save(tab, gate);
                    }
                }
                Err(Error::Closed) => return Err(Error::Closed),
                Err(error) => {
                    let pending = self.end_save_in_place(in_place).unwrap_or_default();
                    let release = reservation.and_then(|reservation| {
                        self.release_finished_save(intent.tab, reservation).err()
                    });
                    let mut message = match release {
                        // Another window is moving the file or working on
                        // the tab: saving again later works, Save As is not
                        // needed.
                        None if matches!(&error, Error::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock) =>
                        {
                            format!("Save failed: {error}.")
                        }
                        None => format!("Save failed: {error}. Use Save As (F4)."),
                        Some(release) => format!(
                            "Save failed: {error}. Save As reservation release pending: {release}."
                        ),
                    };
                    message.push_str(&pending);
                    self.refuse_save(&intent, message);
                }
            }
        }
        self.let_go_of_guard()
    }

    /// This save, which has left the queue, does not begin, or not again.
    fn refuse_save(&mut self, save: &SaveIntent, message: String) {
        let id = save.tab;
        self.note_given_up(save);
        if save.copy.is_some() {
            self.report_copy(id, SaveResult::Failed, message);
        } else {
            self.drop_saves_behind(id);
            self.report_save(id, SaveResult::Failed, message);
        }
        // One that is left answers the question of a close or a quit.
        if !self.queued_for(id) {
            self.waiting_guard.take_if(|guard| guard.tab == id);
        }
    }

    /// Admit a save that waited for the file-save lock, once it is due.
    /// Returns whether anything changed.
    pub(super) fn poll_save_retry(&mut self) -> Result<bool, Error> {
        if self.save_retry.is_none_or(|due| Instant::now() < due) {
            return Ok(false);
        }
        self.save_retry = None;
        self.start_next_save()?;
        Ok(self.save_retry.is_none())
    }

    /// Stop advertising an in-place save to peers. Returns the status
    /// suffix for a failed release, which leaves the advertisement until
    /// this window exits or saves the tab again: a peer's rename or delete
    /// above the file then waits, and nothing is lost.
    fn end_save_in_place(&self, in_place: Option<TabAuthority>) -> Option<String> {
        let error = self.release_save_in_place(in_place?).err()?;
        Some(format!(" Save reservation release pending: {error}"))
    }

    /// Answer a guard even when the queue drained without starting its save.
    fn resume_guard_after_skipped_save(&mut self, id: TabId) -> Result<(), Error> {
        if let Some(guard) = self.waiting_guard.take_if(|guard| guard.tab == id) {
            match guard.decision {
                WaitForSave::Clean => self.check_guard(guard.after, guard.sequence)?,
                WaitForSave::Save => self.event(Event::GuardSaveStopped(guard.sequence)),
                WaitForSave::Keep => self.start_keeping(guard.after, id, guard.sequence),
                WaitForSave::Discard(acknowledged) => {
                    self.finish_discard(guard.after, id, guard.sequence, acknowledged);
                }
            }
        }
        Ok(())
    }

    fn report_save(&mut self, id: TabId, result: SaveResult, message: String) {
        let is_for_all = self.note_for_save_all(id, &result, &message);
        self.tell_result(id, result, message, is_for_all);
    }

    /// The same for the copy of a conflict, which is not what a Save All is about.
    fn report_copy(&mut self, id: TabId, result: SaveResult, message: String) {
        self.tell_result(id, result, message, false);
    }

    fn tell_result(
        &mut self,
        id: TabId,
        result: SaveResult,
        mut message: String,
        is_for_all: bool,
    ) {
        if self.tab.screen.tab != Some(id)
            && let Some(tab) = self.tabs.with_id(id)
        {
            message = format!("{} — {message}", tab.label);
        }
        if let Some(state) = self.state_mut(id) {
            state.attention = matches!(
                result,
                SaveResult::Failed
                    | SaveResult::Conflict(_)
                    | SaveResult::ChangedMeanwhile(..)
                    | SaveResult::Uncertain
            ) || state.uncertain.is_some();
            if is_for_all {
                // The user reads what came of all of them when it is through.
                state.screen.report_routine(message.as_str());
            } else {
                state.screen.message.clone_from(&message);
            }
            state.watch.uncertain = (result == SaveResult::Uncertain).then(|| message.clone());
        }
        if !is_for_all {
            self.event(Event::Saved(id, result, message));
        }
    }

    /// Keep the exact reservation until its cleanup or membership acknowledgement succeeds.
    pub(super) fn settle_pending_save(
        &mut self,
        id: TabId,
        acknowledge_uncertain: bool,
    ) -> Result<(), Error> {
        let Some(pending) = self
            .state_mut(id)
            .and_then(|state| state.pending_shared_save.take())
        else {
            return Ok(());
        };
        let result = match &pending.settlement {
            // What the caller does next reads the catalog, which confirms it.
            SaveSettlement::ConfirmedCopy(path) => self
                .confirm_shared_save_as(id, pending.reservation, path)
                .map(drop),
            SaveSettlement::UncertainFile if !acknowledge_uncertain => Err(Error::SaveAsRequired(
                "an earlier Save As needs acknowledgement",
            )),
            SaveSettlement::Release | SaveSettlement::UncertainFile => {
                self.release_shared_save(pending.reservation)
            }
        };
        if result.is_err()
            && let Some(state) = self.state_mut(id)
        {
            state.pending_shared_save = Some(pending);
        }
        result
    }

    fn release_finished_save(
        &mut self,
        id: TabId,
        reservation: SaveReservation,
    ) -> Result<(), Error> {
        let result = self.release_shared_save(reservation);
        if result.is_err()
            && let Some(state) = self.state_mut(id)
        {
            state.pending_shared_save = Some(PendingSave {
                reservation,
                settlement: SaveSettlement::Release,
            });
        }
        result
    }

    /// Whether the user has given up the text of tab `id`, and the running save
    /// with it.
    fn is_discarding(&self, id: TabId) -> bool {
        self.waiting_guard.as_ref().is_some_and(|guard| {
            guard.tab == id && matches!(guard.decision, WaitForSave::Discard(_))
        })
    }

    /// The connection ended before this save had its answer. It goes first when
    /// the server is back. If it was at its last step, it then finds out what
    /// became of that.
    ///
    /// When it was not the network but the server that gave no answer, other
    /// saves go first, and it is not tried for ever. Only what was cut off at the
    /// last step is looked for as long as it takes: nobody but the server can tell
    /// which text the file has. Once that is not the new one, such a save ends too.
    fn save_was_cut_off(
        &mut self,
        saving: RunningSave,
        report: &document::SaveReport,
        completion: &document::Completion,
    ) -> Result<(), Error> {
        let RunningSave {
            mut intent,
            reservation,
            in_place,
            files,
            looks,
            ..
        } = saving;
        let id = intent.tab;
        let is_silent = files.is_some_and(|files| files.fell_silent());
        // What a look for a text that was given up leaves open is known without it.
        let is_unknown = !looks && report.outcome == SaveOutcome::CommittedDurabilityUncertain;
        let has_only_looked = matches!(report.error, Some(Error::DidNotArrive));
        // Whoever renames the file meanwhile does not wait for this. The save
        // looks at everything again.
        self.end_save_in_place(in_place);
        if let Some(reservation) = reservation {
            if is_unknown {
                if let Some(state) = self.state_mut(id) {
                    state.pending_shared_save = Some(PendingSave {
                        reservation,
                        settlement: SaveSettlement::UncertainFile,
                    });
                }
            } else {
                // What is left of it is settled before the next try.
                let _ = self.release_finished_save(id, reservation);
            }
        }
        // Otherwise it has seen that the text of the try before is not there.
        if intent.was_cut
            && !is_unknown
            && let Some(state) = self.state_mut(id)
        {
            state.uncertain = None;
        }
        if looks && has_only_looked {
            self.forget_given_up(id);
        }
        intent.was_cut = is_unknown;
        intent.told.clear();
        if intent.overwrites.is_some() && !intent.was_cut {
            let refreshed = self.refresh_tab(id, completion.document);
            self.did_not_overwrite(&intent)?;
            return refreshed;
        }
        if is_unknown && let Some(state) = self.state_mut(id) {
            state.uncertain = Some(completion.job);
            state.attention = true;
        }
        let is_replaced = self.is_replaced(&intent);
        intent.unanswered += u32::from(is_silent);
        let is_over = !is_unknown
            && (!looks && has_only_looked
                || is_silent && intent.unanswered >= document::UNANSWERED)
            && !is_replaced;
        let refreshed = self.refresh_tab(id, completion.document);
        if is_over {
            self.give_up_save(&intent);
        } else if !is_replaced {
            // Never behind a later save of the same tab.
            let next = self.saves.iter().position(|next| next.tab == id);
            let behind = next.unwrap_or(self.saves.len());
            self.saves
                .insert(if is_silent { behind } else { 0 }, intent);
        }
        refreshed
    }

    /// Whether a newer text of the tab waits to be saved in the place of this one, which
    /// has left the queue.
    fn is_replaced(&self, intent: &SaveIntent) -> bool {
        let mut saves = self.saves.iter();
        intent.is_replaceable()
            && intent.destination.is_none()
            && saves.any(|next| next.tab == intent.tab && next.is_to_own_file())
    }

    /// It is known now whether the server has the text of the save that was given up.
    fn forget_given_up(&mut self, id: TabId) {
        if let Some(state) = self.state_mut(id) {
            state.given_up = None;
            state.uncertain = None;
        }
    }

    /// The server has the text of a save that was given up. The save that looked for it
    /// has its turn now.
    fn found_given_up(
        &mut self,
        intent: SaveIntent,
        document: DocumentId,
        revision: document::Revision,
    ) -> Result<(), Error> {
        let id = intent.tab;
        self.forget_given_up(id);
        if let Some(state) = self.state_mut(id) {
            state.watch = Watch::default();
        }
        self.yield_refresh_for_edit(id)?;
        let refreshed = self.refresh_tab(id, document);
        self.end_saved_kept(id, document, Some(revision));
        if !self.is_replaced(&intent) {
            self.saves.push_front(intent);
        }
        refreshed
    }

    /// The server has stopped answering too often during this save, which is no longer in
    /// the queue.
    fn give_up_save(&mut self, save: &SaveIntent) {
        let server = save.server.as_deref();
        let text = format!(
            "Save failed: {} stopped answering twice. Your edits are still in this Tab.",
            server.map_or("the server", |server| &server.name)
        );
        self.refuse_save(save, text);
    }

    /// A save has ended, and the next one has its turn, whatever went wrong with what this
    /// one leaves.
    fn save_completed(&mut self, completion: document::Completion) -> Result<(), Error> {
        let ended = self.end_save(completion);
        self.start_next_save()?;
        ended
    }

    /// Apply the exact saved point and pathname only to the originating document.
    fn end_save(&mut self, completion: document::Completion) -> Result<(), Error> {
        let mut running = self.saving.0.iter();
        let place = running.position(|save| save.is_of(&completion));
        let saving = self.saving.0.remove(place.expect("matching save job"));
        let id = saving.intent.tab;
        let is_cut = |error: &Error| match error {
            Error::Disconnected => true,
            Error::DidNotArrive => saving.intent.overwrites.is_none(),
            _ => false,
        };
        if let Ok(Response::Saved(report)) = &completion.result
            && report.error.as_ref().is_some_and(is_cut)
            && saving.intent.server.is_some()
            && !self.is_discarding(id)
        {
            return self.save_was_cut_off(saving, report, &completion);
        }
        // Not when the save did not even begin.
        let is_settled = (saving.intent.was_cut || saving.looks)
            && matches!(&completion.result, Ok(Response::Saved(report))
                if report.outcome == SaveOutcome::NotCommitted);
        let server = saving.intent.server.as_deref().map(|on| on.name.clone());
        let name = self.name_of(&saving.intent);
        // Published or not, the file no longer needs peers to wait.
        let pending = self.end_save_in_place(saving.in_place);
        if saving.looks
            && let Ok(Response::Saved(report)) = &completion.result
            && report.outcome == SaveOutcome::Saved
            && !self.is_discarding(id)
        {
            return self.found_given_up(saving.intent, report.document, report.revision);
        }
        let text = saving.intent.kept;
        let text = text.filter(|_| saving.intent.is_plain() && !saving.looks);
        let current = self.state(id).and_then(|state| state.info.as_ref());
        let conflict = |report: &document::SaveReport| NamedConflict {
            tab: id,
            document: report.document,
            revision: current.map_or(report.revision, |info| info.revision),
            warning: match &report.error {
                Some(Error::ChangedMeanwhile(warning)) => warning.number,
                _ => 0,
            },
        };
        let mut revision = None;
        let (mut result, mut message) = match completion.result {
            Ok(Response::Saved(report)) => match report.outcome {
                SaveOutcome::Saved => {
                    revision = Some(report.revision);
                    let message = match &server {
                        None => "Saved".into(),
                        Some(server) if saving.intent.overwrites.is_some() => {
                            format!("Saved {name} to {server} over the changed file")
                        }
                        Some(server) => format!("Saved {name} to {server}"),
                    };
                    (SaveResult::Saved, message)
                }
                // Without its server a save goes on waiting, unless the user has
                // given it up.
                SaveOutcome::NotCommitted
                    if matches!(report.error, Some(Error::Cancelled | Error::Disconnected)) =>
                {
                    (SaveResult::Cancelled, "Save cancelled".into())
                }
                SaveOutcome::NotCommitted
                    if matches!(report.error, Some(Error::DidNotArrive))
                        && saving.intent.overwrites.is_none() =>
                {
                    (SaveResult::Cancelled, "Save cancelled".into())
                }
                SaveOutcome::NotCommitted if matches!(report.error, Some(Error::DidNotArrive)) => {
                    let text = format!(
                        "Overwrite of {name} did not happen. Save again to be asked again."
                    );
                    (SaveResult::Cancelled, text)
                }
                SaveOutcome::NotCommitted
                    if let Some(Error::ChangedMeanwhile(warning)) = &report.error =>
                {
                    let server = server.as_deref().unwrap_or("the server");
                    let lines = kept::warning_lines(warning, &name, server);
                    let text = format!("{} Your edits are still in this Tab.", lines[0]);
                    (
                        SaveResult::ChangedMeanwhile(conflict(&report), Arc::new(*warning.clone())),
                        text,
                    )
                }
                SaveOutcome::NotCommitted
                    if saving.intent.destination.is_none()
                        && matches!(report.error, Some(Error::SaveConflict)) =>
                {
                    // On this computer it takes no time to say which of the two.
                    let path = current.and_then(|info| info.path.as_ref());
                    let is_gone = |path: &PathBuf| {
                        let found = path.symlink_metadata();
                        found.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                    };
                    match server.as_deref() {
                        Some(server) => (
                            SaveResult::Conflict(conflict(&report)),
                            format!(
                                "{name} changed on {server}. Your edits are still in this Tab."
                            ),
                        ),
                        // There is no saved version to open.
                        None if path.is_some_and(is_gone) => (
                            SaveResult::Failed,
                            format!(
                                "{name} is gone from the disk. Your edits are still in this Tab. \
                                 Save As writes them to a file."
                            ),
                        ),
                        None => (
                            SaveResult::Conflict(conflict(&report)),
                            format!("{name} changed on disk. Your edits are still in this Tab."),
                        ),
                    }
                }
                SaveOutcome::NotCommitted => (
                    SaveResult::Failed,
                    match report.error {
                        Some(error) => format!("Save failed: {error}. Use Save As (F4)."),
                        None => "Save failed: Unknown error. Use Save As (F4).".into(),
                    },
                ),
                SaveOutcome::CommittedDurabilityUncertain => (
                    SaveResult::Uncertain,
                    format!(
                        "Destination may have changed; save is uncertain: {}",
                        report
                            .error
                            .map_or_else(|| "Unknown error".into(), |e| e.to_string())
                    ),
                ),
            },
            Err(Error::SaveWorkerPanicked) => {
                (SaveResult::Uncertain, Error::SaveWorkerPanicked.to_string())
            }
            Err(Error::Cancelled) => (SaveResult::Cancelled, "Save cancelled".into()),
            Err(error) => (
                SaveResult::Failed,
                format!("Save failed: {error}. Use Save As (F4)."),
            ),
            _ => (SaveResult::Failed, "Unexpected save response".into()),
        };
        let destination = saving.intent.destination;
        let written = destination.as_ref().map(|(path, _)| path.to_path_buf());
        if result == SaveResult::Saved
            && saving.intent.copy.is_none()
            && let Some((path, _)) = destination.as_ref()
            && let Some(tab) = self.tabs.with_id_mut(id)
        {
            tab.label = path_label(path);
            tab.path_hint = Some(tab_path_hint(path));
            tab.path_charge = destination.map(|(_, charge)| charge);
        } else if result == SaveResult::Saved
            && let Some(copy) = saving.intent.copy
            && let Some((path, _)) = destination
        {
            message = self.finish_conflict_copy(copy, &path);
        }
        if let Some(state) = self.state_mut(id) {
            match result {
                SaveResult::Saved => {
                    state.uncertain = None;
                    // The tab has the file it just wrote. What was seen of the
                    // file before, or of another path, is over.
                    if saving.intent.copy.is_none() {
                        state.watch = Watch::default();
                        state.given_up = None;
                    }
                }
                SaveResult::Uncertain => {
                    state.uncertain = Some(completion.job);
                    let text = text.map(|text| (completion.document, text));
                    state.given_up = text.or(state.given_up);
                }
                // The server's file has been looked at: the text is not there.
                _ if is_settled => state.uncertain = None,
                _ => {}
            }
        }
        if result == SaveResult::Saved && saving.intent.copy.is_none() {
            self.yield_refresh_for_edit(id)?;
        }
        // The save is over in any case, and others wait for what comes of it.
        let refreshed = self.refresh_tab(id, completion.document);
        let mut unconfirmed = None;
        if let Some(reservation) = saving.reservation {
            if result == SaveResult::Saved {
                let path = self.state(id).and_then(|state| state.screen.path.clone());
                let path = path.or(written).ok_or(Error::StaleRevision)?;
                match self.confirm_shared_save_as(id, reservation, &path) {
                    Ok(None) => {}
                    Ok(error) => {
                        message = format!("Saved {}", crate::text::safe(&path.to_string_lossy()));
                        unconfirmed = error;
                    }
                    Err(error) => {
                        result = SaveResult::Uncertain;
                        message = format!(
                            "Saved {}. Session membership could not be confirmed: {error}",
                            crate::text::safe(&path.to_string_lossy())
                        );
                        if let Some(state) = self.state_mut(id) {
                            state.uncertain = Some(completion.job);
                            state.pending_shared_save = Some(PendingSave {
                                reservation,
                                settlement: SaveSettlement::ConfirmedCopy(path),
                            });
                        }
                    }
                }
            } else if result != SaveResult::Uncertain {
                if let Err(error) = self.release_finished_save(id, reservation) {
                    result = SaveResult::Failed;
                    message.push_str(&format!(". Save As reservation release pending: {error}"));
                }
            } else if let Some(state) = self.state_mut(id) {
                state.pending_shared_save = Some(PendingSave {
                    reservation,
                    settlement: SaveSettlement::UncertainFile,
                });
            }
        }
        if result == SaveResult::Saved
            && saving.intent.copy.is_none()
            && self.state(id).is_some_and(|state| state.screen.modified)
        {
            message = "Saved captured revision; newer edits unsaved".into();
        }
        if let Some(error) = unconfirmed {
            message.push_str(&format!(
                ". Not confirmed on disk yet that the session has it: {error}"
            ));
        }
        if let Some(pending) = pending {
            message.push('.');
            message.push_str(&pending);
        }
        let is_copy = saving.intent.copy.is_some();
        if result != SaveResult::Saved && !is_copy {
            self.drop_saves_behind(id);
        }
        if is_copy {
            self.report_copy(id, result.clone(), message);
        } else {
            self.report_save(id, result.clone(), message);
        }
        if result == SaveResult::Saved {
            self.end_saved_kept(id, completion.document, revision);
            self.note_saved(id);
        }
        if let Some(guard) = self.waiting_guard.take_if(|guard| guard.tab == id) {
            match guard.decision {
                WaitForSave::Discard(acknowledged)
                    if !matches!(
                        result,
                        SaveResult::Failed
                            | SaveResult::Conflict(_)
                            | SaveResult::ChangedMeanwhile(..)
                    ) =>
                {
                    self.finish_discard(guard.after, id, guard.sequence, acknowledged);
                }
                WaitForSave::Clean
                    if matches!(result, SaveResult::Saved | SaveResult::Cancelled) =>
                {
                    self.check_guard(guard.after, guard.sequence)?;
                }
                WaitForSave::Save if result == SaveResult::Saved => {
                    if self.queued_for(id) || self.is_copying(id) {
                        self.waiting_guard = Some(guard);
                    } else {
                        self.check_guard(guard.after, guard.sequence)?;
                    }
                }
                WaitForSave::Save if result == SaveResult::Cancelled => {
                    self.event(Event::GuardSaveStopped(guard.sequence));
                }
                WaitForSave::Keep if result == SaveResult::Saved => {
                    self.check_guard(guard.after, guard.sequence)?;
                }
                WaitForSave::Keep if result == SaveResult::Cancelled => {
                    self.start_keeping(guard.after, id, guard.sequence);
                }
                _ => {}
            }
        }
        refreshed
    }

    /// Start quit as an ordered list of decisions. The UI commits only after all resolve.
    pub(super) fn guard(&mut self, after: After) -> Result<(), Error> {
        self.waiting_guard = None;
        self.drop_save_all_guards(|_| true);
        self.stop_keeping();
        self.stream_guard = None;
        self.close_beside = None;
        if !matches!(after, After::QuitTab(_)) {
            self.keep_all = None;
        }
        if after == After::Quit {
            self.quit_decided.clear();
            self.quit_discarded.clear();
        } else if let After::QuitTab(id) = after {
            self.quit_discarded.remove(&id);
        }
        self.go_on_after_quit();
        self.begin_questions(after);
        if let After::Close(id) = after
            && !self.close_target_in_scope(id)
        {
            self.capture_shared_close(None)?;
            self.event(Event::CloseSkipped(self.active_sequence, id));
            return Ok(());
        }
        self.capture_shared_close(Some(after))?;
        if after == After::Quit {
            self.flush_cache_saves();
        }
        let streams: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| {
                (after == After::Quit || after.target() == Some(tab.id))
                    && self
                        .state_of(tab)
                        .and_then(|state| state.screen.stream.as_ref())
                        .is_some_and(|status| !status.stopped || status.retained > 0)
                    // Quit keeps a remote tab whose body is cached: it comes back.
                    && !(after == After::Quit && self.remote_cache_saved(tab.id))
            })
            .collect();
        if !streams.is_empty() && !matches!(after, After::QuitTab(_)) {
            self.stream_guard = Some(after);
            let source = if streams.len() == 1 {
                streams[0].label.to_string()
            } else {
                format!("{} streams", streams.len())
            };
            self.event(Event::StreamGuard(
                self.active_sequence,
                after,
                format!("{source}\nStop capture and discard retained stream history?"),
            ));
            return Ok(());
        }
        self.guard_regular(after)
    }

    fn guard_regular(&mut self, after: After) -> Result<(), Error> {
        if after == After::Quit
            && (self.tabs.len() > 1 || (!self.tabs.is_empty() && self.tab.screen.tab.is_none()))
        {
            let asked = self.tabs.iter().filter(|tab| self.may_ask_to_quit(tab));
            let asked = asked
                .map(|tab| (tab.id, tab.path_hint.as_ref().unwrap_or(&tab.label).clone()))
                .collect();
            self.event(Event::QuitTabs(self.active_sequence, asked));
            Ok(())
        } else {
            self.check_guard(after, self.active_sequence)
        }
    }

    /// Whether a save of tab `id` is running or waits for its turn.
    pub(super) fn save_in_progress(&self, id: TabId) -> bool {
        self.saving_for(id) || self.queued_for(id)
    }

    /// Whether Quit has to check `tab`. A tab at rest without unsaved changes
    /// has nothing to ask about, and each check is a round trip to the UI.
    fn may_ask_to_quit(&self, tab: &Tab) -> bool {
        self.state_of(tab).is_none_or(|state| {
            state.rest == Rest::Awake
                || state.screen.modified
                || state.uncertain.is_some()
                || state.live.is_some()
        }) || self.save_in_progress(tab.id)
            || self.is_to_be_saved(tab)
    }

    pub(super) fn check_guard(&mut self, after: After, sequence: u64) -> Result<(), Error> {
        if self.skip_departed_close(after, sequence) {
            return Ok(());
        }
        let id = after.target().or(self.tab.screen.tab);
        let mut dirty = false;
        if let Some(id) = id
            && let Some(state) = self.state(id)
        {
            if state.live.is_some() {
                self.approve_close_guard(after);
                self.event(Event::Guard(sequence, after, false));
                return Ok(());
            }
            if let Some(document) = state.screen.document {
                self.refresh_tab(id, document)?;
            }
            let state = self.state(id).expect("checked tab");
            let shared_scratch = self.shared_scratch(id);
            dirty = (state.screen.modified || state.uncertain.is_some())
                && !(self.retention.is_some()
                    && state.screen.path.is_none()
                    && state.scratch.is_some()
                    && !matches!(after, After::Close(_)));
            if shared_scratch && state.uncertain.is_none() {
                dirty = matches!(after, After::Close(_));
            }
            if self.retention.is_some()
                && state.screen.path.is_none()
                && state.scratch.is_some()
                && matches!(after, After::Close(_))
            {
                dirty = true;
            }
            dirty |= self.waits_for_server(id);
            dirty |= !matches!(after, After::Close(_))
                && self
                    .tabs
                    .with_id(id)
                    .is_some_and(|tab| self.is_to_be_saved(tab));
            if !dirty && self.save_in_progress(id) {
                self.waiting_guard = Some(WaitingGuard {
                    after,
                    sequence,
                    tab: id,
                    decision: WaitForSave::Clean,
                });
                return Ok(());
            }
        }
        if !dirty {
            if let After::Close(id) = after
                && self.would_lose_kept(id, false)
            {
                self.ask_about_kept(id, after, sequence);
                return Ok(());
            }
            self.approve_close_guard(after);
        }
        if dirty && let Some(id) = id {
            if self.waits_for_save_all(after, id, sequence) {
                return Ok(());
            }
            if self.is_to_be_kept(after, id) {
                return self.keep_edits(after, sequence);
            }
            self.note_question(id);
            self.offer_all(after, sequence);
        }
        self.event(Event::Guard(sequence, after, dirty));
        Ok(())
    }

    pub(super) fn discard(&mut self, after: After, acknowledged: Option<JobId>) {
        if self.skip_departed_close(after, self.active_sequence) {
            self.stream_guard = None;
            return;
        }
        if self.stream_guard == Some(after) {
            self.stream_guard = None;
            let result = match after {
                After::Quit => self.guard_regular(after),
                After::Close(tab) if self.state(tab).is_some_and(|state| state.live.is_some()) => {
                    self.retire_shared_tab(tab)
                        .and_then(|()| self.remove_guarded_tab(tab))
                        .map(|()| self.event(Event::Proceed(self.active_sequence, after)))
                }
                _ => self.check_guard(after, self.active_sequence),
            };
            if let Err(error) = result {
                self.event(Event::Failure(error.to_string()));
            }
            return;
        }
        let Some(id) = after.target().or(self.tab.screen.tab) else {
            self.event(Event::Proceed(self.active_sequence, after));
            return;
        };
        // As long as the user may go back to the tab, its save goes on waiting.
        let uncertain = self.state(id).and_then(|state| state.uncertain);
        let waits = self.waits_for_server(id);
        if uncertain.is_none() || uncertain == acknowledged || !waits {
            // The next question can bring the user back to the tab.
            let given_up = self.saves.iter().find(|save| save.tab == id && waits);
            if let Some(name) = given_up.map(|save| self.name_of(save))
                && let Some(state) = self.state_mut(id)
            {
                let text = format!("Save of {name} was given up");
                state.screen.report_news(text);
            }
            self.drop_saves(id);
        }
        if let Some(save) = self.saving.for_tab(id) {
            save.job.cancel();
            self.waiting_guard = Some(WaitingGuard {
                after,
                sequence: self.active_sequence,
                tab: id,
                decision: WaitForSave::Discard(acknowledged),
            });
        } else {
            self.finish_discard(after, id, self.active_sequence, acknowledged);
        }
    }

    fn finish_discard(
        &mut self,
        after: After,
        id: TabId,
        sequence: u64,
        acknowledged: Option<JobId>,
    ) {
        if self.skip_departed_close(after, sequence) {
            return;
        }
        if let Some(job) = self
            .state(id)
            .and_then(|state| state.uncertain)
            .filter(|job| Some(*job) != acknowledged)
        {
            // That question begins on Cancel, so those after it do.
            self.quit_buttons.from_cancel |= after.quits();
            self.event(Event::Uncertain(sequence, after, job));
        } else {
            if let Err(error) = self.settle_pending_save(id, true) {
                self.event(Event::Failure(format!("Could not settle Save As: {error}")));
                return;
            }
            // The session closes with the tab, and nothing is left to find out.
            if matches!(after, After::CloseSession(_))
                && let Some(state) = self.state_mut(id)
            {
                state.uncertain = None;
            }
            if matches!(after, After::Close(_))
                && let Some(conflict) = self.shared_conflict_target(id)
            {
                match self
                    .authorize_scratch_conflict(conflict)
                    .and_then(|at| self.resolve_scratch_copy(id, at))
                {
                    Ok(()) => self.event(Event::GuardSaveStopped(sequence)),
                    Err(error) => self.event(Event::Failure(error.to_string())),
                }
                return;
            }
            if matches!(after, After::Close(_)) {
                // The text that was given up is not that of the kept edits.
                if self.would_lose_kept(id, true) {
                    self.ask_about_kept(id, after, sequence);
                    return;
                }
                if self.retire_before_close(id, after, sequence) {
                    return;
                }
            }
            // The text is given up for good only now.
            self.give_up_in_save_all(id);
            if after.quits() {
                // The user can still cancel. The kept edits in this text stay until
                // all is asked.
                self.quit_discarded.insert(id);
                self.quit_decided.insert(id);
            }
            self.approve_close_guard(after);
            self.event(Event::Proceed(sequence, after));
        }
    }

    /// The user gives up the kept edits of a tab that is to be closed.
    pub(super) fn discard_kept(&mut self, after: After) {
        let sequence = self.active_sequence;
        if self.skip_departed_close(after, sequence) {
            return;
        }
        if let Some(id) = after.target() {
            self.leave_out_of_save_all(id);
        }
        self.approve_close_guard(after);
        self.event(Event::Proceed(sequence, after));
    }

    /// A close belongs to the current session. A parked tab may still be
    /// loaded after a peer moves it, so its document alone cannot authorize it.
    pub(super) fn close_target_in_scope(&self, id: TabId) -> bool {
        let scope = self.session_scope();
        self.tabs.with_id(id).is_some_and(|tab| tab.scope == scope)
    }

    fn skip_departed_close(&mut self, after: After, sequence: u64) -> bool {
        if let After::Close(id) = after
            && !self.close_target_present(id)
        {
            self.event(Event::CloseSkipped(sequence, id));
            return true;
        }
        false
    }

    /// Have tab `id`, if it is still there, show what is known of its `document` now.
    pub(super) fn refresh_tab(&mut self, id: TabId, document: DocumentId) -> Result<(), Error> {
        if self.state(id).is_none() {
            return Ok(());
        }
        let info = self.read_info(document)?;
        let config = self.syntax.config();
        if let Some(state) = self.state_mut(id) {
            state.apply_info(info);
            state.resolve_syntax(&config);
        }
        Ok(())
    }
}

impl TabState {
    /// Resolve the insertion ending from the snapshot used to build a viewport.
    pub(super) fn detect_line_ending(
        &mut self,
        snapshot: &Snapshot,
        default: document::Newline,
        cancel: &Cancellation,
    ) {
        let document = snapshot.document();
        let revision = snapshot.revision();
        if self.line_ending_status(default) != LineEndingStatus::Detecting
            || self.screen.document != Some(document)
            || self
                .info
                .as_ref()
                .is_none_or(|info| info.revision != revision)
            || cancel.is_cancelled()
        {
            return;
        }
        let status = match snapshot.first_line_ending(cancel) {
            Ok(Some(ending)) => LineEndingStatus::Known(ending),
            // A later layout can retry once the shared buffer budget frees up.
            Err(Error::ResourceLimit(_) | Error::Cancelled) => return,
            Ok(None) | Err(_) => LineEndingStatus::Unavailable,
        };
        self.line_ending = Some((document, revision, status));
    }

    /// Only an editable document with a first LF needs an indexed lookup.
    fn line_ending_status(&self, default: document::Newline) -> LineEndingStatus {
        let Some((document, info)) = self.screen.document.zip(self.info.as_ref()) else {
            return LineEndingStatus::Hidden;
        };
        if self.capability != crate::search::Capability::Editable {
            return LineEndingStatus::Hidden;
        };
        if info.lines == 1 {
            return LineEndingStatus::Known(default);
        }
        self.line_ending
            .filter(|(id, revision, _)| *id == document && *revision == info.revision)
            .map_or(LineEndingStatus::Detecting, |(_, _, status)| status)
    }

    /// Retire a latched failure whenever the effective language changes.
    pub(super) fn resolve_syntax(&mut self, config: &syntax::Config) {
        let language = self
            .screen
            .syntax_language
            .effective(self.screen.detection_path(config), config);
        if self.syntax_effective != language {
            self.syntax_effective = language;
            self.syntax_attempt = self.syntax_attempt.wrapping_add(1);
            self.syntax_failure = None;
        }
    }

    pub(super) fn apply_info(&mut self, info: DocumentInfo) {
        self.screen.path = info.path.clone();
        self.screen.modified =
            info.dirty && (info.path.is_some() || info.len != 0 || self.uncertain.is_some());
        self.info = Some(info);
        if let Some(edit) = &mut self.pending_edit {
            edit.known = true;
        }
        // A tab whose document is in hand is no longer a failed open.
        self.open_failed = false;
    }
}

/// The alert text for a file that could not be opened.
pub(super) fn open_error_message(path: &Path, error: &Error) -> String {
    format!(
        "Open {}: {error} — {}",
        path_label(path),
        crate::text::safe(&path.to_string_lossy()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, time::Instant};

    /// A single fault boundary is held until the test releases it.
    #[derive(Debug)]
    struct Gate {
        point: document::IoPoint,
        entered: mpsc::SyncSender<()>,
        release: Mutex<Option<Receiver<()>>>,
    }

    impl document::FaultInjector for Gate {
        fn check(&self, point: document::IoPoint) -> io::Result<()> {
            if point != self.point {
                return Ok(());
            }
            let release = self.release.lock().unwrap().take();
            if let Some(release) = release {
                self.entered.send(()).unwrap();
                release
                    .recv_timeout(crate::test_support::timeout())
                    .map_err(io::Error::other)?;
            }
            Ok(())
        }
    }

    /// Build the production coordinator with a deterministically gated filesystem boundary.
    fn gated(point: document::IoPoint) -> (Coordinator, Receiver<()>, SyncSender<()>) {
        let (entered, started) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::sync_channel(1);
        let (_, inbox) = mpsc::sync_channel(16);
        let (events, _) = mpsc::sync_channel(16);
        let options = OpenOptions {
            faults: Some(Arc::new(Gate {
                point,
                entered,
                release: Mutex::new(Some(blocked)),
            })),
            ..OpenOptions::default()
        };
        let worker = Coordinator::new(
            StorageService::new(options).unwrap(),
            inbox,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        (worker, started, release)
    }

    fn until(worker: &mut Coordinator, ready: impl Fn(&Coordinator) -> bool) {
        let deadline = crate::test_support::deadline();
        while !ready(worker) {
            assert!(worker.poll_background());
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// F1: input addressed to a tab the window has just left (the UI had
    /// not yet drawn the switch, or a paste finished after it) lands in
    /// that tab, never in the newly active one. Pointer input for a parked
    /// tab is dropped, as its geometry is gone.
    #[test]
    fn input_for_a_parked_tab_lands_in_that_tab() {
        let temp = tempfile::tempdir().unwrap();
        let path_a = temp.path().join("a");
        let path_b = temp.path().join("b");
        std::fs::write(&path_a, "alpha").unwrap();
        std::fs::write(&path_b, "beta").unwrap();
        let mut worker = crate::editor::tests::coordinator(OpenOptions::default());
        worker.open_and_switch(&path_a).unwrap();
        let a = worker.tab.screen.tab.unwrap();
        worker.open_and_switch(&path_b).unwrap();
        let b = worker.tab.screen.tab.unwrap();
        worker
            .action(Action::ForTab(a, Box::new(Action::Insert("X".into()))))
            .unwrap();
        worker
            .action(Action::ForTab(a, Box::new(Action::Scroll(0, 3))))
            .unwrap();
        assert_eq!(
            worker.tab.screen.tab,
            Some(b),
            "the active tab is unchanged"
        );
        assert_eq!(crate::editor::tests::contents(&mut worker), "beta");
        worker.switch_tab(a).unwrap();
        until(&mut worker, |w| !w.tab.screen.loading);
        assert_eq!(crate::editor::tests::contents(&mut worker), "Xalpha");
    }

    /// F1: input for a parked tab that is still opening is dropped rather
    /// than applied to another document.
    #[test]
    fn input_for_a_parked_tab_still_opening_is_dropped() {
        let (mut worker, entered, release) = gated(document::IoPoint::Read);
        let temp = tempfile::tempdir().unwrap();
        let slow = temp.path().join("slow");
        std::fs::write(&slow, "blocked open").unwrap();
        worker.add_new().unwrap();
        let first = worker.tab.screen.tab.unwrap();
        worker.add_named(&slow, true).unwrap();
        let opening = worker.tab.screen.tab.unwrap();
        worker.poll_opens().unwrap();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker.switch_tab(first).unwrap();
        worker
            .action(Action::ForTab(
                opening,
                Box::new(Action::Insert("lost".into())),
            ))
            .unwrap();
        assert_eq!(crate::editor::tests::contents(&mut worker), "");
        release.send(()).unwrap();
        until(&mut worker, |w| !w.state(opening).unwrap().screen.loading);
        worker.switch_tab(opening).unwrap();
        until(&mut worker, |w| !w.tab.screen.loading);
        assert_eq!(crate::editor::tests::contents(&mut worker), "blocked open");
    }

    /// Active editing proceeds behind a blocked open; the removed tab cannot reappear.
    #[test]
    fn blocked_open_can_be_cancelled_without_losing_edits_or_reviving_tab() {
        let (mut worker, entered, release) = gated(document::IoPoint::Read);
        let temp = tempfile::tempdir().unwrap();
        let slow = temp.path().join("slow");
        let queued = temp.path().join("queued");
        std::fs::write(&slow, "blocked open").unwrap();
        std::fs::write(&queued, "queued body").unwrap();
        worker.add_new().unwrap();
        let first = worker.tab.screen.tab.unwrap();
        worker.add_named(&slow, true).unwrap();
        let doomed = worker.tab.screen.tab.unwrap();
        worker.add_named(&queued, true).unwrap();
        let third = worker.tab.screen.tab.unwrap();
        worker.poll_opens().unwrap();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker.switch_tab(first).unwrap();
        worker.action(Action::Insert("independent".into())).unwrap();
        worker.cancel_open(doomed).unwrap();
        assert_eq!(worker.tab.screen.tab, Some(first));
        assert!(worker.state(doomed).is_none());
        assert!(worker.state(third).unwrap().screen.loading);
        release.send(()).unwrap();
        until(&mut worker, |w| !w.state(third).unwrap().screen.loading);
        assert_eq!(worker.tab.screen.tab, Some(first));
        assert!(worker.state(doomed).is_none());
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "independent"
        );
    }

    /// Saves share one FIFO and acknowledge only the revision captured when each starts.
    #[test]
    fn queued_saves_stay_with_their_tab_and_latest_acknowledged_bytes() {
        let (mut worker, entered, release) = gated(document::IoPoint::Publish);
        let temp = tempfile::tempdir().unwrap();
        let path_a = temp.path().join("a");
        let path_b = temp.path().join("b");
        let path_c = temp.path().join("c");
        std::fs::write(&path_a, "A").unwrap();
        std::fs::write(&path_b, "B").unwrap();
        worker.open_and_switch(&path_a).unwrap();
        let a = worker.tab.screen.tab.unwrap();
        worker.open_and_switch(&path_b).unwrap();
        let b = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        let c = worker.tab.screen.tab.unwrap();
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.switch_tab(a).unwrap();
        worker.action(Action::Insert("first ".into())).unwrap();
        worker.queue_save(a, None).unwrap();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker.switch_tab(b).unwrap();
        worker.action(Action::Insert("early ".into())).unwrap();
        worker.queue_save(b, None).unwrap();
        worker.queue_save(b, None).unwrap();
        worker.action(Action::Insert("later ".into())).unwrap();
        worker.queue_save(c, Some(path_c.clone())).unwrap();
        worker.queue_save(c, None).unwrap();
        assert!(worker.add_named(&path_c, true).is_err());
        assert!(worker.queue_save(b, Some(path_c.clone())).is_err());
        worker.switch_tab(a).unwrap();
        worker.action(Action::Insert("unsaved ".into())).unwrap();
        worker.switch_tab(b).unwrap();

        release.send(()).unwrap();
        until(&mut worker, |w| w.saves.is_empty() && w.saving.is_none());
        let saved_tabs: Vec<_> = events
            .try_iter()
            .filter_map(|event| match event {
                Event::Saved(tab, SaveResult::Saved, _) => Some(tab),
                _ => None,
            })
            .collect();
        assert_eq!(saved_tabs, [a, b, c]);
        assert_eq!(std::fs::read_to_string(&path_a).unwrap(), "first A");
        assert_eq!(std::fs::read_to_string(path_b).unwrap(), "early later B");
        assert!(path_c.exists());
        assert!(worker.state(a).unwrap().screen.modified);
        assert!(!worker.state(b).unwrap().screen.modified);
        assert_eq!(
            worker.state(c).unwrap().screen.path.as_deref(),
            Some(path_c.as_path())
        );
        assert_eq!(worker.tab.screen.tab, Some(b));
    }

    /// A path that is open is not opened again, and raw path spelling decides.
    /// No number of tabs is too many.
    #[test]
    fn any_number_of_tabs_and_exact_native_spelling() {
        let (mut worker, _, _) = gated(document::IoPoint::Publish);
        worker.load_wait = Duration::ZERO;
        let temp = tempfile::tempdir().unwrap();
        worker.start(temp.path().to_owned(), vec![]);
        worker.add_named(Path::new("file"), true).unwrap();
        let first = worker.tab.screen.tab.unwrap();
        worker.add_named(&temp.path().join("file"), true).unwrap();
        assert_eq!(worker.tab.screen.tab, Some(first));
        worker.add_named(Path::new("./file"), true).unwrap();
        assert_ne!(worker.tab.screen.tab, Some(first));
        let second = worker.tab.screen.tab.unwrap();
        let files = worker.session_files();
        let tab = |name: &str| files.get(temp.path().join(name).as_os_str()).copied();
        assert_eq!((tab("file"), tab("./file")), (Some(first), Some(second)));
        for n in 2..400 {
            worker
                .add_named(Path::new(&format!("file-{n}")), false)
                .unwrap();
        }
        worker.add_named(Path::new("one-more"), true).unwrap();
        worker.cancel_open(first).unwrap();
        worker.add_new().unwrap();
        assert_eq!(worker.tabs.len(), 401);
        assert!(worker.tab.screen.document.is_some());
    }

    /// A start with two spellings of a path shows the first one, which the user has
    /// named first.
    #[test]
    fn a_start_tells_spellings_of_a_path_apart() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("file"), "text").unwrap();
        let names = ["file", "./file"];
        for order in [[0, 1], [1, 0]] {
            let (mut worker, _, _) = gated(document::IoPoint::Publish);
            let paths = order.map(|n| PathBuf::from(names[n]));
            worker.start(temp.path().to_owned(), paths.to_vec());
            assert_eq!(worker.tabs.len(), 2);
            let shown = worker.tab.screen.path.as_deref();
            let expected = temp.path().join(&paths[0]);
            assert!(
                shown.is_some_and(|shown| same_path(shown, &expected)),
                "{shown:?}"
            );
        }
    }

    /// C9: a full undo history and the tab's own state fit its charge.
    #[test]
    fn tab_charge_covers_a_full_undo_history() {
        let mut views = UndoViews::default();
        let limit = document::StorageLimits::default().undo_transactions;
        for step in 0..limit * 3 {
            views.record(
                Selections::default(),
                Selections::default(),
                u64::from(step >= limit),
            );
        }
        assert_eq!(views.undoable() as u64, limit);
        while views.undo().is_some() {}
        while views.redo().is_some() {}
        let state = size_of::<Tab>() + size_of::<TabSummary>();
        assert!(state <= 4 << 10, "{state}");
        // Everything but the queue has 16 KiB, four times its measured size.
        assert!(views.heap_bytes() + (16 << 10) <= TAB_CHARGE);
    }

    /// Escape accepted against an opening tab still wins if Ready arrives before dispatch.
    #[test]
    fn late_open_cancellation_respects_dispatch_and_leaves_empty_session() {
        let (mut worker, _, _) = gated(document::IoPoint::Publish);
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let next = temp.path().join("next");
        std::fs::write(&first, "startup").unwrap();
        std::fs::write(&next, "interactive").unwrap();
        worker.start(temp.path().to_owned(), vec![first]);
        let startup = worker.tab.screen.tab.unwrap();
        until(&mut worker, |w| !w.tab.screen.loading);
        worker.cancel_open(startup).unwrap();
        worker.poll_opens().unwrap();
        assert!(worker.tab.screen.tab.is_none());

        worker.active_sequence = 10;
        worker.action(Action::Open(next)).unwrap();
        let opening = worker.tab.screen.tab.unwrap();
        until(&mut worker, |w| !w.tab.screen.loading);
        worker.cancel_active_open(Some(9)).unwrap();
        assert_eq!(worker.tab.screen.tab, Some(opening));
        worker.cancel_active_open(Some(10)).unwrap();
        assert!(worker.tab.screen.tab.is_none());
        assert!(worker.tabs.is_empty());
    }

    /// Fails the next recovery-store sync once armed, on any thread.
    #[derive(Debug, Default)]
    struct FailSync(std::sync::atomic::AtomicBool);

    impl document::FaultInjector for FailSync {
        fn check(&self, point: document::IoPoint) -> io::Result<()> {
            if point == document::IoPoint::Sync && self.0.swap(false, Ordering::AcqRel) {
                return Err(io::Error::other("injected catalog failure"));
            }
            Ok(())
        }
    }

    /// A window attached to the shared profile at `options`.
    fn shared_window(options: &crate::recovery::Options) -> Coordinator {
        let mut local = crate::editor::tests::coordinator(OpenOptions::default());
        local.shared = Some(crate::editor::shared::Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local
    }

    /// The window's tab ids and active tab, to compare before and after a
    /// refused tab.
    fn tab_ids(local: &Coordinator) -> (Vec<TabId>, Option<TabId>) {
        (
            local.tabs.iter().map(|entry| entry.id).collect(),
            local.tab.screen.tab,
        )
    }

    /// F15: when the catalog refuses a new scratch, or a stdin tab's reader
    /// cannot start, the half-made tab is rolled back: the window's tabs
    /// and active tab are as before, the catalog has no row for it, and the
    /// next attempt works.
    #[test]
    fn a_refused_new_or_stream_tab_is_rolled_back() {
        let root = tempfile::tempdir().unwrap();
        let fault = Arc::new(FailSync::default());
        let options = crate::recovery::Options {
            root: root.path().join("state"),
            faults: Some(fault.clone()),
            ..Default::default()
        };
        let mut local = shared_window(&options);
        local.add_new().unwrap();
        let before = tab_ids(&local);
        let rows = local.catalog_rows().len();

        fault.0.store(true, Ordering::Release);
        let refused = local.add_new().unwrap_err();
        assert!(
            refused.to_string().contains("injected catalog failure"),
            "{refused}"
        );
        assert!(!fault.0.load(Ordering::Acquire), "the catalog was asked");
        assert_eq!(tab_ids(&local), before);
        assert_eq!(local.catalog_rows().len(), rows);

        // Every live-source slot is taken: the reader cannot start.
        local.reader_slots.store(4, Ordering::Release);
        let (read, _write) = nix::unistd::pipe().unwrap();
        let refused = local
            .add_stream(
                crate::stream::Source::Stdin(std::fs::File::from(read)),
                true,
            )
            .unwrap_err();
        assert!(matches!(refused, Error::ResourceLimit(_)), "{refused}");
        assert_eq!(tab_ids(&local), before);
        assert_eq!(
            local.catalog_rows().len(),
            rows,
            "the stream row was retired"
        );
        local.reader_slots.store(0, Ordering::Release);

        local.add_new().unwrap();
        assert_eq!(local.tabs.len(), before.0.len() + 1);
        assert_eq!(local.catalog_rows().len(), rows + 1);
    }
}
