//! Ordered interactive coordinator over StorageService, running away from the terminal.
//!
//! Storage commits remain authoritative. Caret/history changes publish only after
//! successful mutations. One bounded input queue and one coalescing screen slot
//! prevent slow storage or a slow terminal from growing resident state.
use crate::{
    command::{Command, Movement},
    document::{
        self, ByteOffset, Cancellation, DocumentId, DocumentInfo, Error, Job, JobId, OpenOptions,
        OpenProgress, Request, Response, SaveOutcome, SaveTarget, Snapshot, StorageService,
        TextRange,
    },
    recovery::catalog::registry::{KeptElsewhere, OtherKept},
    spool::Spool,
    ssh::{address::Server, connections::Hold, schedule::Cause},
    syntax,
    text::{
        self, Checkpoints, MAX_SELECTIONS, Position, Reveal, Selections, Text, View, ViewRequest,
    },
    working_folder::WorkingFolder,
};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
mod backup;
mod carets;
mod clipboard;
mod kept;
pub(crate) mod polling;
mod recovered;
mod recovery;
mod refresh;
pub(crate) mod remote_copy;
use refresh::{Monitor, Watch};
mod save_all;
pub(crate) use save_all::{Buttons, NotSaved, SaveAllProgress, SaveAllReport, Unsaved};
pub(crate) mod search;
mod servers;
pub(crate) use servers::{Unconnected, noted, refused_without_connection};
mod session;
pub(crate) mod shared;
mod streams;
pub(crate) use streams::{INCOMPLETE_DOWNLOAD, StreamStatus};
#[path = "editor/syntax.rs"]
mod syntax_state;
pub(crate) use kept::{ShortWarning, warning_lines};
pub(crate) use recovery::RecoveryPage;
#[cfg(test)]
pub(crate) use recovery::RecoveryRow;
use recovery::{RetainedScratch, Retention};
#[cfg(test)]
pub(crate) use session::DocumentCounts;
pub(crate) use session::absolute;
pub(crate) use session::{GroupSummary, HiddenTab, LineEndingStatus, TabId, TabSummary};
use session::{OpenJob, SaveIntent, Saving, TabState, Tabs, WaitingGuard};
/// Tab-local input revokes prepared refreshes while queued intentions retain their charge.
#[derive(Default)]
struct InputEpoch {
    value: Arc<AtomicU64>,
    pending: AtomicUsize,
    read_only: AtomicBool,
}
impl InputEpoch {
    /// Input for the tab enters the queue.
    fn admit(&self) {
        self.pending.fetch_add(1, Ordering::AcqRel);
        self.value.fetch_add(2, Ordering::AcqRel);
    }
}

/// The tabs of the window, each with its epoch.
type Targets = Vec<(TabId, Arc<InputEpoch>)>;

/// The epochs of the tabs that an action is input for. It keeps them as long as
/// it is queued, and there can be hundreds of actions and thousands of tabs, so
/// one that is for every tab shares the list of the window.
enum Epochs {
    One(Option<Arc<InputEpoch>>),
    All(Arc<Targets>),
}

impl Epochs {
    fn iter(&self) -> impl Iterator<Item = &InputEpoch> {
        let (one, all) = match self {
            Self::One(epoch) => (epoch.as_deref(), &[][..]),
            Self::All(targets) => (None, targets.as_slice()),
        };
        one.into_iter().chain(all.iter().map(|(_, epoch)| &**epoch))
    }
}

/// Shared tab admission state is small and never holds a lock during filesystem I/O.
#[derive(Default)]
struct ViewControl {
    syntax: Arc<syntax::ProcessControl>,
    active: Mutex<Cancellation>,
    layout: Arc<AtomicU64>,
    navigation: Arc<AtomicU64>,
    targets: Mutex<Arc<Targets>>,
    current: Mutex<Option<TabId>>,
    receiving: Mutex<Option<TabId>>,
    search: Mutex<Cancellation>,
    search_navigation: Arc<AtomicU64>,
    search_replacing: AtomicBool,
    streamed: AtomicBool,
    /// The coordinator has backed up what is unsaved, and goes.
    has_left: AtomicBool,
    /// It was told to go, or has said why it can not start. Without this its thread has
    /// ended by itself.
    is_expected_to_end: AtomicBool,
    export: Mutex<Option<Cancellation>>,
    clipboard: Mutex<Option<ClipboardTransfer>>,
    /// Serializes successful copies with admission to the terminal clipboard transport.
    clipboard_generation: Arc<Mutex<u64>>,
}

/// One prepared terminal clipboard write, tied to the dispatch authorization.
pub(crate) struct ClipboardTransfer {
    pub epoch: u64,
    pub cut: bool,
    pub sequence: u64,
    pub spool: Arc<Spool>,
    pub settings: crate::settings::Values,
    pub generation: u64,
    pub authority: Arc<Mutex<u64>>,
}

impl ClipboardTransfer {
    /// Admit a tty write or start a clipboard helper only for the latest successful copy.
    /// The caller releases the lock before waiting on the transport.
    pub(crate) fn admit<T>(
        &self,
        start: impl FnOnce() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let generation = self
            .authority
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *generation != self.generation {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        start()
    }
}

/// How long editor teardown waits for cancelled capture threads to end and
/// hand their working files to the storage reclaimer. They poll their
/// cancellation every 20 ms; the bound only matters for one blocked in I/O.
/// It stays under the runtime's 250 ms wait for this worker at a streamed
/// exit, so a blocked source still cannot hold the exit.
const CAPTURE_EXIT_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

/// The message of a tab with nothing to report.
pub(crate) const READY: &str = "Ready";
pub(crate) const COPIED_INTERNALLY: &str = "Copied internally";
pub(crate) const CUT_INTERNALLY: &str = "Cut internally";
impl ViewControl {
    /// Bind a queued replacement to the current tab and the capabilities visible at dispatch.
    fn replacement_scope(&self) -> search::ReplacementScope {
        let current = *self.current.lock().unwrap_or_else(|e| e.into_inner());
        let targets = self.targets.lock().unwrap_or_else(|e| e.into_inner());
        search::ReplacementScope {
            current,
            tabs: targets
                .iter()
                .map(|(tab, epoch)| (*tab, epoch.read_only.load(Ordering::Acquire)))
                .collect(),
        }
    }

    fn expect_end(&self) {
        self.is_expected_to_end.store(true, Ordering::Release);
    }

    /// The epochs of the Tabs that `action` is input for.
    fn epochs(&self, action: &Action) -> Epochs {
        let current = *self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let all = matches!(
            action,
            Action::Size { .. }
                | Action::Switch(_)
                | Action::CycleTab(_)
                | Action::CollapseGroup { .. }
                | Action::New
                | Action::Open(_)
                | Action::OpenRetained { .. }
                | Action::Guard(After::Quit)
                | Action::FinishQuit
        );
        let target = match action {
            Action::ForTab(tab, _)
            | Action::RetryRefresh(tab)
            | Action::RemoveTab(tab)
            | Action::CancelOpen(tab) => Some(*tab),
            Action::Guard(after)
            | Action::SaveGuard(after, _)
            | Action::SaveAllGuard(after)
            | Action::KeepEdits(after)
            | Action::KeepAllEdits(after)
            | Action::DiscardKept(after)
            | Action::Discard(after, _) => after.target().or(current),
            Action::GuardInSection(tab, ..) => Some(*tab),
            Action::RecoveryPage { .. }
            | Action::DiscardRetained { .. }
            | Action::SetLanguage(..)
            | Action::RetryHighlighting(..)
            | Action::InspectLineEnding(_)
            | Action::SyntaxTheme(..)
            | Action::ReloadHighlighting
            | Action::FieldPaste(..)
            | Action::SaveAll
            | Action::StopSaveAll
            | Action::CancelGuard => None,
            _ => current,
        };
        let targets = self
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if all {
            return Epochs::All(targets.clone());
        }
        let mut epochs = targets.iter().filter(|(tab, _)| Some(*tab) == target);
        Epochs::One(epochs.next().map(|(_, epoch)| epoch.clone()))
    }

    fn set_receiving(&self, tab: Option<TabId>) {
        let mut receiving = self
            .receiving
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if *receiving == tab {
            return;
        }
        let targets = self
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let changed: Vec<_> = targets
            .iter()
            .filter(|(id, _)| Some(*id) == *receiving || Some(*id) == tab)
            .map(|(_, epoch)| epoch.clone())
            .collect();
        for epoch in &changed {
            epoch.value.fetch_add(1, Ordering::AcqRel);
        }
        *receiving = tab;
        for epoch in &changed {
            epoch.value.fetch_add(1, Ordering::AcqRel);
        }
    }
    fn receiving_for(&self, tab: TabId) -> bool {
        self.receiving
            .lock()
            .map_or(true, |receiving| *receiving == Some(tab))
    }
    /// Inspect or replace the current read token without changing its generation.
    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, Cancellation>> {
        self.active.lock()
    }
}

/// Follow-up protected by the unsaved-content guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum After {
    Quit,
    QuitTab(TabId),
    Close(TabId),
    /// One tab's guard while closing its whole session; Proceed continues the close plan.
    CloseSession(TabId),
}

/// Exact working buffer offered the known-file-change actions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NamedConflict {
    pub(crate) tab: TabId,
    document: DocumentId,
    revision: document::Revision,
    /// The number of the warning about a file that changed while edits were
    /// kept, if it is about one. **Overwrite** is for the file of that warning.
    warning: u64,
}

#[cfg(test)]
impl NamedConflict {
    /// A conflict on `tab` for app-level tests that never reach the editor.
    pub(crate) fn sample(tab: TabId) -> Self {
        Self {
            tab,
            document: DocumentId(0),
            revision: document::Revision(0),
            warning: 0,
        }
    }
}

/// Ordered intent submitted by the terminal shell.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    Search(search::SearchRequest),
    SearchPage(search::results::PageRequest),
    CancelSearch,
    InvalidateSearch,
    InvalidateReplacement,
    RevokeSearch,
    Command(Command),
    Clipboard {
        cut: bool,
        system: Option<u64>,
    },
    NativeCopy {
        cut: bool,
        access: crate::clipboard::Access,
    },
    NativePaste {
        access: crate::clipboard::Access,
        observed: u64,
    },
    Insert(String),
    Paste(Arc<Spool>),
    FieldPaste(Arc<Spool>, u64),
    Open(PathBuf),
    /// Open a file of a server, whose path leads to the second one there. It
    /// comes into the session on screen when that is on the same server, and
    /// otherwise into a new one.
    OpenOnServer(Hold, PathBuf, PathBuf),
    /// Open a folder of a server in a new session.
    OpenFolderOnServer(Hold, PathBuf),
    /// Connect this session to its server now, whatever ede tries by itself.
    Reconnect(crate::recovery::Id),
    /// End the connection to a server, until the user wants it again.
    Disconnect(Server),
    Follow(PathBuf),
    /// Follow a file of a server. It comes where one that is opened comes.
    FollowOnServer(Hold, PathBuf),
    /// Open a read-only remote tab; the request carries the policy in force.
    OpenUrl(Box<crate::remote::Request>),
    ToggleFollow(TabId),
    /// Flip a remote tab's Poll toggle.
    TogglePoll(TabId),
    /// Check a remote tab now.
    RefreshRemote(TabId),
    RetryFinish(TabId),
    ExportRetained(TabId, PathBuf),
    /// Save or Save As on a remote tab: write its text to a new file, then
    /// turn the tab into that file.
    SaveRemoteCopy(TabId, PathBuf),
    /// Write the text of a tab of a server's session to a new file on this
    /// computer.
    SaveCopy(TabId, PathBuf),
    /// The same with the kept edits of the tab, whatever its text is now. The
    /// question that has asked about them goes on with [`Event::KeptCopied`].
    SaveKeptCopy(TabId, PathBuf),
    New,
    Switch(TabId),
    CycleTab(bool),
    RemoveTab(TabId),
    CancelOpen(TabId),
    CancelActiveOpen(Option<u64>),
    CancelGuard,
    FinishQuit,
    RetryRefresh(TabId),
    InspectLineEnding(TabId),
    SetLanguage(TabId, syntax::Choice),
    RetryHighlighting(TabId),
    SyntaxTheme(Arc<str>),
    ReloadHighlighting,
    /// Settings values, the Remote policy built from the same revision, and its generation.
    ApplySettings(crate::settings::Values, Arc<crate::remote::Policy>, u64),
    RecoveryPage {
        generation: u64,
        cursor: Option<(u64, crate::recovery::Id)>,
        previous: bool,
    },
    ListSessions(Option<crate::recovery::catalog::registry::Cursor>),
    DismissSessions,
    MoveTabs(shared::MoveRequest),
    /// Pin, unpin or group tabs, or change a group.
    Placement(shared::PlacementRequest),
    /// Collapse or expand a group in this window. It can change the active
    /// tab, so it is ordered and admitted like a tab switch.
    CollapseGroup {
        session: crate::recovery::Id,
        id: crate::recovery::Id,
        collapsed: bool,
    },
    CloseSession(shared::CloseCommand),
    SelectSession(crate::recovery::Id),
    NewSession(String),
    /// Open a folder as a new folder session and switch to it.
    OpenFolder(PathBuf),
    RenameSession(crate::recovery::Id, Option<String>, String),
    /// Create or rename an entry from a folder session's side panel; answered
    /// by [`Event::FolderEntry`].
    FolderEntry(shared::EntryRequest),
    /// A confirmed delete from the folder side panel, answered by
    /// [`Event::FolderDelete`].
    FolderDelete(shared::DeleteRequest),
    /// Save a folder session's side panel state (debounced by the shell).
    SaveFolderPanel(crate::recovery::Id, crate::recovery::catalog::FolderPanel),
    OpenRetained {
        generation: u64,
        scratch: crate::recovery::Id,
    },
    DiscardRetained {
        generation: u64,
        scratch: crate::recovery::Id,
    },
    ForTab(TabId, Box<Action>),
    OpenSavedVersion(NamedConflict),
    /// Put the text of the tab over the file that the user was warned about.
    Overwrite(NamedConflict),
    SaveConflictCopy(NamedConflict, PathBuf),
    KeepSeparateScratch(NamedConflict),
    DiscardScratchEdits(NamedConflict),
    FocusConflictTab(TabId),
    Save(Option<PathBuf>),
    /// Save every tab of the session on screen that has unsaved changes.
    SaveAll,
    /// Save no more of them.
    StopSaveAll,
    SaveGuard(After, Option<PathBuf>),
    /// Save the unsaved files of the session that the question is about, and go on.
    SaveAllGuard(After),
    /// Store the edits of the tab in the profile, as its server is not
    /// connected, and go on.
    KeepEdits(After),
    /// The same for this file and for all further ones of its session.
    KeepAllEdits(After),
    /// Go on, although the tab has kept edits that go with it.
    DiscardKept(After),
    Guard(After),
    /// Guard the close of a tab that a batch closes because of where it sits.
    /// The tab is skipped when another window has put it elsewhere. The last
    /// tab, if any, is the one beside which the batch closes tabs: the window
    /// shows it when its own tab is closed.
    GuardInSection(TabId, crate::recovery::catalog::Placement, Option<TabId>),
    Discard(After, Option<JobId>),
    Size {
        width: u16,
        height: u16,
        generation: u64,
        search_cover: u16,
        /// Whether this window shows line numbers (when there is room).
        numbers: bool,
    },
    Scroll(i64, i64),
    Hit {
        caret: u64,
        extend: bool,
        generation: u64,
        document: DocumentId,
        revision: document::Revision,
        top: u64,
        left: u64,
        gesture: PointerGesture,
    },
    ClearSelection,
    /// Go To from the prompt, resolved against the caret and document when
    /// it runs (see [`crate::go_to`]).
    GoTo(crate::go_to::Target),
}
/// Follow-up gestures require a press that established a caret in a valid viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PointerGesture {
    Press(u64),
    Drag(u64),
    Select(u64, ClickSelection),
    /// A press or drag on the line-number gutter: select whole lines from
    /// the anchor's line to the line holding `caret`. `start` marks the
    /// press that begins the gesture; later events continue it.
    Lines {
        press: u64,
        start: bool,
    },
    /// An add-caret click: add a bare caret at `caret`, or remove the
    /// selection that contains it. It starts no drag.
    Toggle,
}

/// The logical unit selected by a completed editor multi-click.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClickSelection {
    Word,
    Line,
}

/// What an action is about, which decides where a failure of it is told.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Subject {
    /// The tab that shows. The failure is its message.
    Tab,
    /// The session. The tab that shows would still tell of the failure after the
    /// action has worked.
    Session,
    /// The tab that is to be closed. It need not be the one that shows.
    Closing(TabId),
}

impl Action {
    fn subject(&self) -> Subject {
        match self {
            Self::RemoveTab(tab) => Subject::Closing(*tab),
            Self::Placement(_)
            | Self::CollapseGroup { .. }
            | Self::ListSessions(_)
            | Self::SelectSession(_)
            | Self::NewSession(_)
            | Self::OpenFolder(_)
            | Self::OpenFolderOnServer(..)
            | Self::RenameSession(..)
            | Self::SaveFolderPanel(..)
            | Self::RecoveryPage { .. }
            | Self::OpenRetained { .. }
            | Self::DiscardRetained { .. } => Subject::Session,
            _ => Subject::Tab,
        }
    }

    /// Input that can move the original caret or change which document owns it.
    pub(crate) fn invalidates_clipboard_target(&self) -> bool {
        match self {
            Self::ForTab(_, action) => action.invalidates_clipboard_target(),
            Self::Clipboard { .. } | Self::NativeCopy { .. } | Self::NativePaste { .. } => false,
            _ => {
                search::clears_anchor(self)
                    || matches!(
                        self,
                        Self::Search(_)
                            | Self::SearchPage(search::results::PageRequest { jump: Some(_), .. })
                            | Self::Guard(_)
                            | Self::GuardInSection(..)
                            | Self::RemoveTab(_)
                            | Self::CollapseGroup { .. }
                            | Self::New
                            | Self::Open(_)
                            | Self::OpenOnServer(..)
                            | Self::OpenUrl(_)
                            | Self::OpenSavedVersion(_)
                            | Self::MoveTabs(_)
                            | Self::CloseSession(_)
                            | Self::SelectSession(_)
                            | Self::NewSession(_)
                            | Self::OpenFolder(_)
                            | Self::OpenFolderOnServer(..)
                            | Self::FocusConflictTab(_)
                            | Self::Follow(_)
                            | Self::FollowOnServer(..)
                            | Self::CancelActiveOpen(_)
                            | Self::CancelOpen(_)
                            | Self::OpenRetained { .. }
                    )
            }
        }
    }

    /// Resident payload accounting; disk-backed paste bytes are excluded.
    fn bytes(&self) -> usize {
        (match self {
            Self::Search(request) => {
                request.query.literal.capacity() + request.replacement.capacity()
            }
            Self::Insert(text) => text.capacity(),
            Self::MoveTabs(request) => request.tabs.capacity() * size_of::<TabId>(),
            Self::Placement(request) => request.bytes(),
            Self::NewSession(name) => name.capacity(),
            Self::RenameSession(_, previous, name) => {
                previous.as_ref().map_or(0, String::capacity) + name.capacity()
            }
            Self::SaveFolderPanel(_, panel) => panel
                .expanded
                .iter()
                .map(|path| path.capacity() + size_of::<PathBuf>())
                .sum(),
            Self::Open(path)
            | Self::OpenFolder(path)
            | Self::OpenFolderOnServer(_, path)
            | Self::FollowOnServer(_, path)
            | Self::Save(Some(path))
            | Self::SaveConflictCopy(_, path)
            | Self::SaveCopy(_, path)
            | Self::SaveKeptCopy(_, path)
            | Self::SaveGuard(_, Some(path)) => path.capacity(),
            Self::OpenOnServer(_, path, leads_to) => path.capacity() + leads_to.capacity(),
            Self::ForTab(_, action) => action.bytes(),
            _ => 0,
        }) + 128
    }
}
/// Whether queued `next` can replace the adjacent, not yet run `current`.
///
/// Only disposable view requests merge: repeated resizes, wheel scrolls
/// that move the same way, and drag updates of one gesture over the same
/// view of the same document revision. When two scrolls merge, `next`
/// takes their summed delta. A vertical scroll does not merge while the
/// view is scrolled sideways (`left` != 0), because its clamping depends on
/// the horizontal offset. Text, mutations, navigation and lifecycle
/// requests never merge, so their exact order is kept.
fn coalesce(current: &Action, next: &mut Action, left: u64) -> bool {
    match (current, next) {
        (Action::Size { .. }, Action::Size { .. }) => true,
        (Action::Scroll(v, h), Action::Scroll(nv, nh))
            if scrolls_combine(*v, *h, *nv, *nh) && (*v == 0 || left == 0) =>
        {
            *nv = nv.saturating_add(*v);
            *nh = nh.saturating_add(*h);
            true
        }
        (
            Action::Hit {
                extend: true,
                generation: a,
                document: ad,
                revision: ar,
                top: at,
                left: al,
                gesture: PointerGesture::Drag(ag),
                ..
            },
            Action::Hit {
                extend: true,
                generation: b,
                document: bd,
                revision: br,
                top: bt,
                left: bl,
                gesture: PointerGesture::Drag(bg),
                ..
            },
        ) => a == b && ad == bd && ar == br && at == bt && al == bl && ag == bg,
        (
            Action::Hit {
                extend: true,
                generation: a,
                document: ad,
                revision: ar,
                top: at,
                left: al,
                gesture:
                    PointerGesture::Lines {
                        press: ag,
                        start: false,
                    },
                ..
            },
            Action::Hit {
                extend: true,
                generation: b,
                document: bd,
                revision: br,
                top: bt,
                left: bl,
                gesture:
                    PointerGesture::Lines {
                        press: bg,
                        start: false,
                    },
                ..
            },
        ) => a == b && ad == bd && ar == br && at == bt && al == bl && ag == bg,
        _ => false,
    }
}

/// Only combine collinear wheel deltas with the same direction: clamping is order-dependent.
fn scrolls_combine(v: i64, h: i64, next_v: i64, next_h: i64) -> bool {
    (h == 0 && next_h == 0 && v.signum() == next_v.signum())
        || (v == 0 && next_v == 0 && h.signum() == next_h.signum())
}
/// UI-facing asynchronous control event, kept separate from the replaceable screen slot.
#[derive(Clone, Debug)]
pub(crate) enum Event {
    MoveWaiting(Arc<shared::RequestGate>, String),
    Moved(Arc<shared::RequestGate>, Result<(), String>),
    /// The answer to a [`shared::PlacementRequest`] that a dialog waits for:
    /// done, with the outcome in the status row, or why the dialog stays open.
    Placed(Arc<shared::RequestGate>, Result<(), shared::NotPlaced>),
    CloseSurvey(Arc<shared::CloseSummary>),
    /// Open the guarded Save As picker for a scratch of the closing session.
    CloseSaveAs(u64, TabId, String),
    /// The close passed its final checks and is being published; it can no longer be canceled.
    CloseCommitting(u64),
    /// A published close is waiting for its sync to be confirmed.
    CloseWaiting(u64, String),
    /// A session was closed, with what the status row says about it, or not.
    Closed(u64, Result<String, shared::CloseFailure>),
    Exported(String),
    StreamGuard(u64, After, String),
    Guard(u64, After, bool),
    /// The question that comes next could settle more files than one.
    Unsaved(u64, After, Unsaved),
    /// The tab has kept edits, which closing it discards.
    KeptGuard(u64, After),
    /// Why the edits of the tab could not be kept.
    NotKept(u64, After, String),
    /// What came of [`Action::SaveKeptCopy`].
    KeptCopied(TabId, String),
    QuitTabs(u64, Vec<(TabId, Arc<str>)>),
    Proceed(u64, After),
    /// A close target left its original session before the decision completed.
    CloseSkipped(u64, TabId),
    NeedSaveAs(u64, TabId),
    NeedGuardSaveAs(u64, After, TabId),
    GuardSaveStopped(u64),
    Saved(TabId, SaveResult, String),
    /// A Save All is through. The number is that of the question that it was for,
    /// which does not go on because something is left.
    SavedAll(Option<u64>, Arc<SaveAllReport>),
    /// A submitted removal failed while closing this tab.
    RemoveFailed(TabId, String),
    /// This tab was to be closed, and another window keeps it.
    RemoveKept {
        tab: TabId,
        name: String,
        reason: String,
    },
    /// This tab was to be closed, and has kept edits by now that the user was not
    /// asked about.
    AskAgain(TabId),
    /// An approved removal was not made. `true`: the tab is still open.
    RemoveSkipped(TabId, bool),
    /// What became of the window rather than of a tab, for the status row. The
    /// message of a tab that comes to the front with it would be no news.
    Notice(String),
    Failure(String),
    OpenFailed(String),
    /// A tab that stays open, marked `!`, failed to load: the message and
    /// the tab, so the alert can offer to close it.
    TabOpenFailed(TabId, String),
    Uncertain(u64, After, JobId),
    FieldPaste(u64, Result<String, String>),
    QuitReady(u64),
    PersistenceFailed(TabId, After, String),
    RecoveryPage(u64, Arc<RecoveryPage>),
    Sessions(
        Arc<[shared::SessionRow]>,
        Option<crate::recovery::catalog::registry::Cursor>,
    ),
    ProfileUnavailable(String),
    ScratchConflict(NamedConflict, String),
    /// The answer to [`Action::FolderEntry`] with its request id: the new
    /// entry's absolute path, or why nothing changed.
    FolderEntry(u64, Result<PathBuf, String>),
    /// The same for an entry of a server.
    FolderEntryOnServer(shared::ServerAnswer),
    /// The connection to the server ended before that was known, with the text
    /// that says so. The answer comes once the server is back.
    FolderEntryLost(u64, String),
    /// What became of a change on a server that the user no longer waits for.
    Outcome(String),
    /// [`Action::SaveFolderPanel`] for this session failed in storage
    /// after the window dispatched it: the window keeps the panel state
    /// unsaved, so Quit or the next change saves it again.
    FolderPanelUnsaved(crate::recovery::Id),
    /// An answer to [`Action::FolderDelete`] with its request id.
    FolderDelete(u64, shared::DeleteReply),
}
/// Save outcomes that require different handling while a discard is pending.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SaveResult {
    Saved,
    Cancelled,
    Failed,
    Conflict(NamedConflict),
    /// The tab has kept edits to a file that has changed since, and the user has
    /// to say what becomes of that.
    ChangedMeanwhile(NamedConflict, Arc<document::Warning>),
    Uncertain,
}
/// Most recent document state plus prepared immutable viewport.
#[derive(Clone)]
pub(crate) struct Screen {
    pub(crate) session: Option<shared::SessionRow>,
    pub stream: Option<StreamStatus>,
    pub exporting: bool,
    pub syntax_language: syntax::Choice,
    pub syntax_config: Arc<syntax::Config>,
    pub syntax_status: syntax::Status,
    pub syntax_projection: Option<Arc<syntax::Projection>>,
    pub syntax_palette: syntax::Palette,
    pub syntax_theme: Arc<str>,
    pub syntax_notice: Option<Arc<str>>,
    pub syntax_epoch: u64,
    pub settings_generation: u64,
    pub can_replace: bool,
    pub search: Arc<search::Status>,
    pub tab: Option<TabId>,
    /// The session's tabs in display order.
    pub tabs: Arc<[TabSummary]>,
    /// The window's tabs in other sessions.
    pub hidden: Arc<[HiddenTab]>,
    /// Its groups in display order.
    pub groups: Arc<[GroupSummary]>,
    pub reserved_paths: Arc<[Arc<Path>]>,
    pub document: Option<DocumentId>,
    pub view: Option<Arc<View>>,
    pub preview: Option<String>,
    pub position: Position,
    /// The tab's other selections in document order; empty with one caret.
    /// Together with `position`, the primary, they form its
    /// [`Selections`].
    pub extra: Arc<[Position]>,
    /// Visible occurrences of the selected word that are not selected,
    /// underlined by the UI (see [`Coordinator::refresh_hints`]).
    pub hints: Arc<[std::ops::Range<u64>]>,
    /// The hinted occurrence the next Select Next Occurrence would take.
    pub hint_next: Option<std::ops::Range<u64>>,
    pub path: Option<PathBuf>,
    /// What the session shows in place of a text while its server is not
    /// connected. The document is `None` then, also when the tab has one.
    pub(crate) unconnected: Option<Unconnected>,
    /// How far a Save All is that takes longer than a moment.
    pub(crate) save_all: Option<SaveAllProgress>,
    pub modified: bool,
    pub loading: bool,
    /// What the status row says for this tab.
    pub message: String,
    /// The last message set by [`Self::report_routine`]. While it equals
    /// `message`, there is no news.
    routine: String,
    pub acknowledged: u64,
    /// The Copy/Cut responsible for a retained clipboard status, independent of layout ACKs.
    pub clipboard_sequence: Option<u64>,
    pub pointer_press: Option<u64>,
}
impl Screen {
    /// Say how things stand: a live tab's state, progress, an empty window.
    ///
    /// Such a message changes by itself and asks nothing of the user, so a
    /// notice of the window stays before it (see [`Self::is_routine`]).
    pub(crate) fn report_routine(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.routine.clone_from(&self.message);
    }

    /// Say something that may have been [routine](Self::report_routine) before
    /// and is not now.
    pub(crate) fn report_news(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.routine.clear();
    }

    /// Whether `message` tells the user nothing to act on or to know.
    pub(crate) fn is_routine(&self) -> bool {
        self.loading || self.is_ready() || self.message == self.routine
    }

    /// Whether the tab is usable and has nothing to report.
    pub(crate) fn is_ready(&self) -> bool {
        !self.loading && self.message == READY
    }

    /// Whether the source of a live tab, or its latest check, has failed since
    /// `last`, in a new way.
    pub(crate) fn has_failed_since(&self, last: &Self) -> bool {
        let failure = |screen: &Self| Some(screen.stream.as_ref()?.failure()?.to_owned());
        failure(self).is_some_and(|reason| failure(last) != Some(reason))
    }

    /// The name Auto language detection uses; see [`syntax::Choice::detection_path`].
    pub(crate) fn detection_path(&self, config: &syntax::Config) -> Option<&Path> {
        let remote = self
            .stream
            .as_ref()
            .and_then(|stream| stream.remote.as_deref());
        syntax::Choice::detection_path(self.path.as_deref(), remote, config)
    }

    /// Zero-based logical line and display column from the active viewport.
    pub(crate) fn cursor_coordinates(&self) -> Option<(u64, u64)> {
        self.view.as_ref().map(|view| (view.line, view.column))
    }
}
impl Default for Screen {
    /// Pending startup is visibly distinct from a ready empty buffer.
    fn default() -> Self {
        Self {
            session: None,
            stream: None,
            exporting: false,
            syntax_language: syntax::Choice::Auto,
            syntax_config: Arc::default(),
            syntax_status: syntax::Status::Plain,
            syntax_projection: None,
            syntax_palette: syntax::Palette::default(),
            syntax_theme: Arc::from("Dark"),
            syntax_notice: None,
            syntax_epoch: 0,
            settings_generation: 0,
            can_replace: true,
            search: Arc::default(),
            tab: None,
            tabs: Arc::default(),
            hidden: Arc::default(),
            groups: Arc::default(),
            reserved_paths: Arc::default(),
            document: None,
            view: None,
            preview: None,
            position: Position::default(),
            extra: Arc::default(),
            hints: Arc::default(),
            hint_next: None,
            path: None,
            unconnected: None,
            save_all: None,
            modified: false,
            loading: true,
            message: "Preparing document".into(),
            routine: String::new(),
            acknowledged: 0,
            clipboard_sequence: None,
            pointer_press: None,
        }
    }
}
/// Aggregate pending interaction admission, including the active envelope.
#[derive(Default)]
struct QueueBudget {
    bytes: AtomicUsize,
    entries: AtomicUsize,
    paste: AtomicBool,
    cancellation: AtomicU64,
    searches: AtomicUsize,
}
/// A committed transaction whose caret lookup must survive transient read failure/cancellation.
struct CommittedEdit {
    /// The tab's `info` is from after this edit.
    known: bool,
    /// The selection set the edit started from, for Undo.
    before: Selections,
    /// Where each selection's caret belongs in the new revision, in document
    /// order, before rounding up to a grapheme boundary.
    endpoints: Vec<u64>,
    /// Index into `endpoints` of the primary.
    primary: usize,
    history_pruned: u64,
}
/// Charged message; dropping after handling releases the aggregate queue byte reservation.
struct Envelope {
    action: Action,
    reject_read_only: bool,
    sequence: u64,
    charge: usize,
    paste: bool,
    search: bool,
    paste_cancel: Option<Cancellation>,
    cancellation: u64,
    layout_epoch: u64,
    navigation_epoch: u64,
    paste_slot: Arc<Mutex<Option<Cancellation>>>,
    used: Arc<QueueBudget>,
    epochs: Epochs,
}
impl Drop for Envelope {
    fn drop(&mut self) {
        for epoch in self.epochs.iter() {
            epoch.pending.fetch_sub(1, Ordering::AcqRel);
        }
        self.used.bytes.fetch_sub(self.charge, Ordering::AcqRel);
        self.used.entries.fetch_sub(1, Ordering::AcqRel);
        if self.search {
            self.used.searches.fetch_sub(1, Ordering::AcqRel);
        }
        if self.paste {
            if let Ok(mut slot) = self.paste_slot.lock() {
                *slot = None;
            }
            self.used.paste.store(false, Ordering::Release);
        }
    }
}
/// Terminal-facing nonblocking bridge. Drop cancels and detaches filesystem work.
pub(crate) struct Editor {
    sender: Option<SyncSender<Envelope>>,
    pub events: Receiver<Event>,
    screen: Arc<Mutex<Option<Screen>>>,
    stop: Arc<AtomicBool>,
    activity: Arc<Mutex<Cancellation>>,
    view_cancel: Arc<ViewControl>,
    used: Arc<QueueBudget>,
    paste_slot: Arc<Mutex<Option<Cancellation>>>,
    sequence: u64,
    worker: Option<JoinHandle<()>>,
}
impl Editor {
    /// Admit only the latest completed clipboard write after the UI sees its acknowledgement.
    pub(crate) fn take_clipboard(&self, acknowledged: u64) -> Option<ClipboardTransfer> {
        let mut slot = self.view_cancel.clipboard.try_lock().ok()?;
        if slot.as_ref()?.sequence > acknowledged {
            return None;
        }
        slot.take()
    }

    /// Isolate parser lifecycle from terminal job control and restoration.
    pub(crate) fn pause_highlighting(&self) -> u64 {
        self.view_cancel.syntax.pause()
    }

    /// Restart only after the terminal has restored its interactive modes.
    pub(crate) fn resume_highlighting(&self) {
        self.view_cancel.syntax.resume();
    }

    /// Keep a cleanup owner outside the coordinator and event loop.
    pub(crate) fn highlighting_process(&self) -> Arc<syntax::ProcessControl> {
        self.view_cancel.syntax.clone()
    }
    /// Start storage and coordinator workers with an optional initial path.
    ///
    /// The profile `recovery` names is opened on the editor's own thread.
    /// `folder` is told where working files go once it is open, or that there
    /// is no such place when it cannot be opened.
    pub fn new(
        launch_directory: PathBuf,
        startup: crate::stream::Startup,
        recovery: impl Into<crate::recovery::Startup>,
        syntax_program: Option<PathBuf>,
        syntax_config_directory: Option<PathBuf>,
        folder: WorkingFolder,
    ) -> std::io::Result<Self> {
        Self::with_options(
            launch_directory,
            startup,
            recovery,
            syntax_program,
            syntax_config_directory,
            OpenOptions::default(),
            folder,
        )
    }

    /// Supply storage policy and fault boundaries while retaining the normal worker loop.
    ///
    /// The working directory in `options` is not used: it is always the one
    /// of the profile (see [`Self::new`]).
    pub(crate) fn with_options(
        launch_directory: PathBuf,
        startup: crate::stream::Startup,
        recovery: impl Into<crate::recovery::Startup>,
        syntax_program: Option<PathBuf>,
        syntax_config_directory: Option<PathBuf>,
        mut options: OpenOptions,
        folder: WorkingFolder,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(256);
        let (event_sender, events) = mpsc::sync_channel(16);
        let screen = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(Mutex::new(Cancellation::default()));
        let view_cancel = Arc::new(ViewControl {
            syntax: Arc::new(syntax::ProcessControl::new(syntax_program)),
            ..ViewControl::default()
        });
        let view_cancellation = view_cancel.clone();
        let output = screen.clone();
        let stopping = stop.clone();
        let active = activity.clone();
        let recovery = recovery.into();
        let save_profile = Some(Arc::from(recovery.root()));
        let worker = thread::Builder::new()
            .name("ede-editor".into())
            .spawn(move || {
                // The profile comes first: it has the folder that everything
                // else puts its working files in.
                let (work, shared, legacy) = match recovery {
                    crate::recovery::Startup::Legacy(store) => {
                        (store.profile_root().to_owned(), None, Some(store))
                    }
                    crate::recovery::Startup::Profile(profile) => {
                        let root = profile.root.clone();
                        match shared::Shared::new(profile) {
                            Ok(shared) => (shared.work().to_owned(), Some(shared), None),
                            Err(error) => {
                                folder.fail();
                                view_cancellation.expect_end();
                                let message = shared::unusable(&root, error);
                                let _ = event_sender.send(Event::ProfileUnavailable(message));
                                stopping.store(true, Ordering::Release);
                                return;
                            }
                        }
                    }
                };
                options.working_directory = Some(work.clone());
                folder.set(work);
                match StorageService::with_stop_flag(options, stopping.clone(), save_profile) {
                    Ok(service) => {
                        let mut coordinator = Coordinator::new(
                            service,
                            receiver,
                            event_sender,
                            output,
                            stopping,
                            active,
                            view_cancellation,
                        );
                        if let Some(store) = legacy {
                            coordinator = coordinator.with_retention(store);
                        }
                        coordinator.shared = shared;
                        coordinator.servers = servers::Servers::new(startup.connections.clone());
                        if coordinator.shared.is_some()
                            && let Err(error) = coordinator.start_file_monitor()
                        {
                            coordinator.view_cancel.expect_end();
                            coordinator.event(Event::ProfileUnavailable(error.to_string()));
                            coordinator.stop.store(true, Ordering::Release);
                            coordinator.close();
                            return;
                        }
                        coordinator.syntax = syntax_state::State::new(syntax_config_directory);
                        coordinator.run(launch_directory, startup);
                    }
                    Err(error) => {
                        if let Ok(mut slot) = output.lock() {
                            *slot = Some(Screen {
                                loading: false,
                                message: error.to_string(),
                                ..Screen::default()
                            });
                        }
                        if let Some(shared) = shared {
                            shared.shutdown();
                        }
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            events,
            screen,
            stop,
            activity,
            view_cancel,
            used: Arc::new(QueueBudget::default()),
            paste_slot: Arc::new(Mutex::new(None)),
            sequence: 0,
            worker: Some(worker),
        })
    }
    /// Fill or empty the admission budget so tests can force a busy rejection.
    #[cfg(test)]
    pub(crate) fn set_queue_full(&self, full: bool) {
        self.used
            .entries
            .store(if full { 256 } else { 0 }, Ordering::Release);
    }
    /// Whether `count` more small actions fit the queue's entry budget now.
    pub(crate) fn has_room(&self, count: usize) -> bool {
        self.used.entries.load(Ordering::Acquire) + count <= 256
    }

    /// Admit an ordered operation or visibly reject it without changing the document.
    pub fn submit(&mut self, mut action: Action) -> bool {
        let epochs = self.view_cancel.epochs(&action);
        let charge = action.bytes();
        if self
            .used
            .entries
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 256).then_some(n + 1)
            })
            .is_err()
        {
            return false;
        }
        if self
            .used
            .bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(charge).filter(|n| *n <= 1 << 20)
            })
            .is_err()
        {
            self.used.entries.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let inner = match &action {
            Action::ForTab(_, inner) => inner,
            action => action,
        };
        if (matches!(inner, Action::CancelSearch | Action::InvalidateSearch)
            || matches!(inner, Action::InvalidateReplacement)
                && self.view_cancel.search_replacing.load(Ordering::Acquire))
            && let Ok(cancel) = self.view_cancel.search.lock()
        {
            cancel.cancel();
        }
        if search::revokes_navigation(inner) {
            self.view_cancel
                .search_navigation
                .fetch_add(1, Ordering::AcqRel);
        }
        let paste = matches!(
            inner,
            Action::Paste(_)
                | Action::FieldPaste(..)
                | Action::Command(Command::Paste)
                | Action::NativePaste { .. }
        );
        if paste
            && self
                .used
                .paste
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            self.used.entries.fetch_sub(1, Ordering::AcqRel);
            self.used.bytes.fetch_sub(charge, Ordering::AcqRel);
            return false;
        }
        let paste_cancel = paste.then(Cancellation::default);
        if paste && let Ok(mut slot) = self.paste_slot.lock() {
            *slot = paste_cancel.clone();
        }
        let sequence = self.sequence + 1;
        if matches!(
            inner,
            Action::Clipboard { .. }
                | Action::NativeCopy { .. }
                | Action::Command(Command::Copy | Command::Cut)
        ) {
            let mut generation = self
                .view_cancel
                .clipboard_generation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *generation = sequence;
        }
        let search = matches!(inner, Action::Search(_));
        if search
            && self
                .used
                .searches
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    (count < 16).then_some(count + 1)
                })
                .is_err()
        {
            self.used.entries.fetch_sub(1, Ordering::AcqRel);
            self.used.bytes.fetch_sub(charge, Ordering::AcqRel);
            return false;
        }
        // Entry admission guarantees channel capacity. Advance epochs before
        // enqueueing so even a job that has not created its read token sees it.
        let layout_epoch = if matches!(
            inner,
            Action::Size { .. }
                | Action::Scroll(..)
                | Action::Guard(_)
                | Action::GuardInSection(..)
                | Action::Switch(_)
                | Action::CycleTab(_)
                | Action::CollapseGroup { .. }
                | Action::RemoveTab(_)
        ) {
            self.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.view_cancel.layout.load(Ordering::Acquire)
        };
        let navigation_epoch = if matches!(inner, Action::Guard(_) | Action::GuardInSection(..)) {
            self.view_cancel.navigation.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.view_cancel.navigation.load(Ordering::Acquire)
        };
        let reject_read_only =
            matches!(inner, Action::Save(_) | Action::SaveGuard(..)) || search::mutates(inner);
        for epoch in epochs.iter() {
            epoch.admit();
        }
        let reject_read_only = reject_read_only
            && epochs
                .iter()
                .any(|epoch| epoch.read_only.load(Ordering::Acquire));
        let dispatched = match &mut action {
            Action::ForTab(_, inner) => &mut **inner,
            action => action,
        };
        if let Action::Search(request) = dispatched {
            request.navigation = Some(self.view_cancel.search_navigation.load(Ordering::Acquire));
            if matches!(
                request.operation,
                search::Operation::ReplaceNext | search::Operation::ReplaceAll
            ) {
                request.replacement_scope = Some(self.view_cancel.replacement_scope());
            }
        }
        if let Action::SearchPage(request) = dispatched
            && request.jump.is_some()
        {
            request.navigation = Some(self.view_cancel.search_navigation.load(Ordering::Acquire));
        }
        let envelope = Envelope {
            action,
            reject_read_only,
            sequence,
            charge,
            paste,
            search,
            paste_cancel,
            cancellation: self.used.cancellation.load(Ordering::Acquire),
            layout_epoch,
            navigation_epoch,
            paste_slot: self.paste_slot.clone(),
            used: self.used.clone(),
            epochs,
        };
        let Some(sender) = &self.sender else {
            return false;
        };
        match sender.try_send(envelope) {
            Ok(()) => {
                self.sequence = sequence;
                true
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
        }
    }
    /// Protect the receiving document until its completed paste is admitted or rejected.
    pub fn receiving(&self, tab: Option<TabId>) {
        self.view_cancel.set_receiving(tab);
    }
    /// Identity of the last admitted intention, used to reject obsolete dialog responses.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    /// Modal ownership can change without a document action or queue admission.
    pub fn revoke_search_navigation(&self) {
        self.view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel);
    }
    /// Cancel the current long operation without requiring admission to its queue.
    pub fn cancel(&self) {
        self.cancel_work(true);
    }

    /// Cancel general editor work while optionally preserving a minimized scan.
    pub(crate) fn cancel_work(&self, include_search: bool) {
        if include_search && let Ok(cancel) = self.view_cancel.search.lock() {
            cancel.cancel();
        }
        if let Ok(export) = self.view_cancel.export.lock()
            && let Some(cancel) = &*export
        {
            cancel.cancel();
        }
        self.used.cancellation.fetch_add(1, Ordering::AcqRel);
        self.cancel_paste();
        if let Ok(cancel) = self.activity.lock() {
            cancel.cancel();
        }
        if let Ok(cancel) = self.view_cancel.lock() {
            cancel.cancel();
        }
    }
    /// Sessions with independent source I/O may abandon blocked teardown after tty cleanup.
    pub(crate) fn streamed(&self) -> bool {
        self.view_cancel.streamed.load(Ordering::Acquire)
    }
    /// Cancel an admitted paste without affecting unrelated queued work.
    pub fn cancel_paste(&self) {
        if let Ok(slot) = self.paste_slot.lock()
            && let Some(cancel) = slot.as_ref()
        {
            cancel.cancel();
        }
    }
    /// Take the replaceable latest screen without waiting for storage.
    pub fn screen(&self) -> Option<Screen> {
        self.screen.lock().ok()?.take()
    }
    /// Unexpected worker termination must become a restored-terminal failure, not an eternal busy state.
    /// The mark to stop does not tell: the storage sets it, too, whenever it goes.
    pub fn failed(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
            && !self.view_cancel.is_expected_to_end.load(Ordering::Acquire)
    }
    /// Whether the displayed state predates an admitted interaction.
    pub fn pending(&self, acknowledged: u64) -> bool {
        acknowledged < self.sequence
    }
    /// Stop new work and hand orderly joining to the caller after terminal restoration.
    /// Unsaved edits are left as they are in their latest backup.
    pub fn shutdown(mut self) -> Option<JoinHandle<()>> {
        self.stop.store(true, Ordering::Release);
        self.cancel();
        self.sender.take();
        self.worker.take()
    }

    /// Accept no more actions and listen to nothing. What was accepted is done, all
    /// that is unsaved is backed up, and then the editor ends by itself.
    pub(crate) fn leave(mut self) -> Leaving {
        self.sender.take();
        self.events = mpsc::sync_channel(1).1;
        Leaving(self)
    }
}

/// An editor that is about to end.
pub(crate) struct Leaving(Editor);

impl Leaving {
    /// Wait for the last backup, and end the editor without it when that takes longer
    /// than `limit`. The second value says whether it was done, or had not to be.
    pub(crate) fn wait(self, limit: Duration) -> (Option<JoinHandle<()>>, bool) {
        let Self(editor) = self;
        let until = Instant::now() + limit;
        let has_left = || {
            editor.view_cancel.has_left.load(Ordering::Acquire)
                || editor.worker.as_ref().is_none_or(JoinHandle::is_finished)
        };
        while !has_left() && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
        }
        let is_done = has_left();
        (editor.shutdown(), is_done)
    }
}

impl Drop for Editor {
    /// Panic/error paths request cancellation without waiting in raw terminal mode.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.cancel();
    }
}
/// Coordinator owns view/history metadata and serializes operations against acknowledged epochs.
struct Coordinator {
    syntax: syntax_state::State,
    search: search::State,
    service: StorageService,
    inbox: Receiver<Envelope>,
    events: SyncSender<Event>,
    output: Arc<Mutex<Option<Screen>>>,
    stop: Arc<AtomicBool>,
    activity: Arc<Mutex<Cancellation>>,
    view_cancel: Arc<ViewControl>,
    cancel: Cancellation,
    tab: TabState,
    tabs: Tabs,
    /// The tabs that are awake, the one used last at the end.
    awake: Vec<TabId>,
    /// Those of them that only a search has woken or loaded.
    borrowed: session::Borrowed,
    /// How many tabs stay awake while the window is idle.
    awake_limit: usize,
    /// How long showing a tab waits for its file (see `session::LOAD_WAIT`).
    load_wait: Duration,
    /// Whether it waits for one now.
    awaits_load: bool,
    /// When to look again at tabs that could not be put to sleep.
    rest_due: Option<Instant>,
    /// When to try again to have the content of the tab on screen.
    show_due: Option<Instant>,
    next_tab: u64,
    next_untitled: u64,
    launch_directory: PathBuf,
    opening: Option<OpenJob>,
    saving: Saving,
    saves: VecDeque<SaveIntent>,
    /// The next save waits for the profile's file-save lock: when to try
    /// admitting it again (see [`Coordinator::poll_save_retry`]).
    save_retry: Option<Instant>,
    completed_open: Option<document::Completion>,
    completed_saves: VecDeque<document::Completion>,
    servers: servers::Servers,
    waiting_guard: Option<WaitingGuard>,
    /// Every Save All under way, at most one for each session.
    save_all: Vec<save_all::SaveAll>,
    /// Tabs whose edits the user has given up or kept since Quit began.
    quit_decided: HashSet<TabId>,
    /// Those of them whose edits were given up.
    quit_discarded: HashSet<TabId>,
    /// What the questions of this quit have in common, and those of the close of a
    /// session.
    quit_buttons: Buttons,
    close_buttons: Buttons,
    /// The session of which all edits are to be kept in this quit.
    keep_all: Option<Option<crate::recovery::Id>>,
    /// Edits that are being stored in the profile so that ede can be quit.
    keeping: Option<kept::Keeping>,
    /// Tabs whose kept edits are over and still on their rows, and when to take
    /// them off.
    ending_kept: Vec<(TabId, Instant)>,
    /// Tabs whose rows have other kept edits than their texts, to look at.
    following: HashSet<TabId>,
    /// Unsaved edits that came back, to be told once the tab on screen has its.
    untold: Option<recovered::Untold>,
    /// The unsaved edits that would survive a crash now.
    backups: backup::Backups,
    acknowledged: u64,
    active_open_admission: Option<(TabId, u64)>,
    summaries: Arc<[TabSummary]>,
    hidden: Arc<[HiddenTab]>,
    parked_action: bool,
    retention: Option<Retention>,
    shared: Option<shared::Shared>,
    monitor: Option<Monitor>,
    /// The same for the file of a server that is on screen.
    server_monitor: Option<Monitor>,
    /// Folder-panel deletions running on their own threads.
    deletions: Vec<shared::Deletion>,
    clipboard: Option<Arc<Spool>>,
    cut_clipboard: Option<Arc<Spool>>,
    last_native_write: Option<(u64, bool)>,
    cache: Checkpoints,
    /// This window's live-layout admission limit; see [`LayoutBudget`].
    layouts: Arc<crate::text::LayoutBudget>,
    width: u16,
    height: u16,
    search_cover: u16,
    /// Whether this window shows the line-number gutter when there is room.
    numbers: bool,
    generation: u64,
    counter: u64,
    active_sequence: u64,
    layout_epoch: u64,
    navigation_epoch: u64,
    reader_slots: Arc<AtomicUsize>,
    /// Capture threads still running; teardown waits for them, with a
    /// bound, so their working files are removed before the process ends.
    capture_threads: Arc<crate::stream::Threads>,
    stream_guard: Option<After>,
    /// The tab beside which the batch under way closes tabs. It is shown when
    /// the batch closes the active one. Each new guard sets or clears it.
    close_beside: Option<TabId>,
    quit_ready: bool,
    settings_generation: u64,
    default_line_ending: document::Newline,
    /// `[editor] occurrence_hints`: underline other occurrences of a
    /// selected word.
    occurrence_hints: bool,
    clipboard_settings: crate::settings::Values,
    /// Remote settings in force for checks of remote tabs.
    remote: polling::RemoteSettings,
    export: Option<streams::Export>,
    /// Tests only: runs inside a rename after the entry moved on disk and
    /// before the catalog follows, while the file-save lock is held.
    #[cfg(test)]
    after_disk_rename: Option<Box<dyn FnMut() + Send>>,
}
/// Text or staged bytes to insert in one replacement.
enum Replacement<'a> {
    Text(String),
    Newline,
    Paste(&'a Spool),
    /// One pasted line per selection: the byte length of each line of the
    /// spool once its line endings are normalized to LF, in order.
    Lines(&'a Spool, Vec<u64>),
}

impl Coordinator {
    fn start_file_monitor(&mut self) -> Result<(), Error> {
        let start = |on_server| {
            let permit = self.service.reserve_interaction(1 << 20)?;
            Ok::<_, Error>(Monitor::new(permit, on_server)?)
        };
        let started = start(false).and_then(|monitor| {
            let on_server = self.servers.are_there().then(|| start(true)).transpose()?;
            Ok((monitor, on_server))
        });
        let (monitor, on_server) = started.map_err(|error| {
            std::io::Error::other(format!("Cannot start the file monitor: {error}"))
        })?;
        self.monitor = Some(monitor);
        self.server_monitor = on_server;
        Ok(())
    }

    /// Initialize empty interaction metadata; storage owns document contents.
    fn new(
        service: StorageService,
        inbox: Receiver<Envelope>,
        events: SyncSender<Event>,
        output: Arc<Mutex<Option<Screen>>>,
        stop: Arc<AtomicBool>,
        activity: Arc<Mutex<Cancellation>>,
        view_cancel: Arc<ViewControl>,
    ) -> Self {
        let awake_limit = service.awake_tabs();
        Self {
            syntax: syntax_state::State::default(),
            search: search::State::default(),
            service,
            inbox,
            events,
            output,
            stop,
            activity,
            view_cancel,
            cancel: Cancellation::default(),
            tab: TabState::default(),
            tabs: Tabs::default(),
            awake: Vec::new(),
            borrowed: session::Borrowed::default(),
            awake_limit,
            load_wait: session::LOAD_WAIT,
            awaits_load: false,
            rest_due: None,
            show_due: None,
            next_tab: 0,
            next_untitled: 0,
            launch_directory: PathBuf::new(),
            opening: None,
            saving: Saving::default(),
            saves: VecDeque::new(),
            save_retry: None,
            completed_open: None,
            completed_saves: VecDeque::new(),
            servers: servers::Servers::default(),
            waiting_guard: None,
            save_all: Vec::new(),
            quit_decided: HashSet::new(),
            quit_discarded: HashSet::new(),
            quit_buttons: Buttons::default(),
            close_buttons: Buttons::default(),
            keep_all: None,
            keeping: None,
            ending_kept: Vec::new(),
            following: HashSet::new(),
            untold: None,
            backups: backup::Backups::default(),
            acknowledged: 0,
            active_open_admission: None,
            summaries: Arc::default(),
            hidden: Arc::default(),
            parked_action: false,
            retention: None,
            shared: None,
            monitor: None,
            server_monitor: None,
            deletions: Vec::new(),
            clipboard: None,
            cut_clipboard: None,
            last_native_write: None,
            cache: Checkpoints::default(),
            layouts: crate::text::LayoutBudget::shared(),
            width: 80,
            height: 22,
            search_cover: 0,
            numbers: false,
            generation: 0,
            counter: 0,
            active_sequence: 0,
            layout_epoch: 0,
            navigation_epoch: 0,
            reader_slots: Arc::default(),
            capture_threads: Arc::default(),
            stream_guard: None,
            close_beside: None,
            quit_ready: false,
            settings_generation: 0,
            default_line_ending: document::Newline::default(),
            occurrence_hints: true,
            clipboard_settings: crate::settings::Values::default(),
            remote: polling::RemoteSettings::default(),
            export: None,
            #[cfg(test)]
            after_disk_rename: None,
        }
    }
    /// Process lifecycle commands and asynchronous results in admission order.
    /// Show what ede was started with, in a session of the profile.
    fn start_with(
        &mut self,
        launch_directory: PathBuf,
        mut startup: crate::stream::Startup,
    ) -> Result<(), Error> {
        self.launch_directory = launch_directory.clone();
        let elsewhere = self.attach_for(&mut startup)?;
        // What is piped in or followed is in front, also beside named files.
        if let Some(source) = startup.source
            && let Err(error) = self.add_stream(source, true)
        {
            self.event(Event::OpenFailed(error.to_string()));
        }
        self.start(launch_directory, startup.paths);
        self.tell_at_start(elsewhere);
        Ok(())
    }
    fn run(mut self, launch_directory: PathBuf, startup: crate::stream::Startup) {
        if let Err(error) = self.start_with(launch_directory, startup) {
            self.view_cancel.expect_end();
            self.event(Event::ProfileUnavailable(error.to_string()));
            self.stop.store(true, Ordering::Release);
            self.close();
            return;
        }
        self.syntax.reload();
        self.publish();
        let mut pending = None;
        while !self.stop.load(Ordering::Acquire) {
            if !self.poll_background() {
                break;
            }
            // A search or Save All goes through the tabs in many short steps, and each poll
            // takes at most one.
            let is_busy = self.search.busy() || self.is_saving_all();
            let wait = Duration::from_millis(if is_busy { 1 } else { 5 });
            match pending
                .take()
                .map(Ok)
                .unwrap_or_else(|| self.inbox.recv_timeout(wait))
            {
                Ok(mut envelope) => {
                    // Coalesce only adjacent disposable view requests. Text, mutations,
                    // navigation, and lifecycle intentions retain their exact ordering.
                    while let Ok(mut next) = self.inbox.try_recv() {
                        if !coalesce(&envelope.action, &mut next.action, self.tab.left) {
                            pending = Some(next);
                            break;
                        }
                        envelope = next;
                    }
                    self.begin_envelope(&envelope);
                    self.active_sequence = envelope.sequence;
                    // Move the admitted payload; cloning would retain an extra
                    // uncharged String while the active envelope still owns it.
                    let action = std::mem::replace(&mut envelope.action, Action::ClearSelection);
                    let subject = action.subject();
                    let result = if envelope.reject_read_only {
                        Err(Error::ReadOnly)
                    } else {
                        self.action(action)
                    };
                    self.acknowledged = envelope.sequence;
                    if let Err(error) = result {
                        self.report_failure(subject, &error);
                    }
                    let storage_available = self.poll_background();
                    self.publish();
                    if !storage_available {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => {
                    self.view_cancel.expect_end();
                    break;
                }
            }
        }
        if self.stop.load(Ordering::Acquire) {
            self.view_cancel.expect_end();
        }
        self.back_up_and_leave();
        self.close();
    }
    /// ede ends. When the user has not decided about something, that is stored now, as
    /// in the backups before.
    fn back_up_and_leave(&mut self) {
        if !self.stop.load(Ordering::Acquire) {
            self.last_backup();
        }
        self.view_cancel.has_left.store(true, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        for cancel in [&self.activity, &self.view_cancel.active] {
            if let Ok(cancel) = cancel.lock() {
                cancel.cancel();
            }
        }
    }
    /// End every worker, in an order that lets each hand its working files
    /// to the next, and close the profile last. Closing it removes the
    /// Instance's folder with all that is left in it.
    fn close(mut self) {
        self.stop_streams();
        // Cancelled capture threads retire their working files to the
        // storage reclaimer as they end, so the storage shutdown below can
        // only remove what they have handed over by then. They see the
        // cancellation within a poll interval, unless blocked in I/O, which
        // the bound abandons.
        self.capture_threads
            .wait(std::time::Instant::now() + CAPTURE_EXIT_WAIT);
        std::mem::take(&mut self.servers).shutdown();
        let shutdown = self.service.shutdown();
        self.syntax.shutdown(&self.view_cancel.syntax);
        self.search.shutdown();
        let monitors = [self.monitor.take(), self.server_monitor.take()];
        for monitor in monitors.into_iter().flatten() {
            monitor.shutdown();
        }
        if let Some(retention) = self.retention.take()
            && let Some(worker) = retention.service.shutdown()
        {
            let _ = worker.join();
        }
        let _ = shutdown.wait();
        if let Some(shared) = self.shared.take() {
            shared.shutdown();
        }
    }
    /// Install a new cancellation token for exactly one foreground operation.
    fn begin(&mut self) {
        self.cancel = Cancellation::default();
        if let Ok(mut active) = self.activity.lock() {
            *active = self.cancel.clone();
        }
    }
    /// Cancellation also reaches a long operation admitted before its worker started it.
    fn begin_envelope(&mut self, envelope: &Envelope) {
        self.begin();
        self.layout_epoch = envelope.layout_epoch;
        self.navigation_epoch = envelope.navigation_epoch;
        if let Some(cancel) = &envelope.paste_cancel {
            self.cancel = cancel.clone();
            if let Ok(mut active) = self.activity.lock() {
                *active = cancel.clone();
            }
        }
        if (envelope.paste || matches!(envelope.action, Action::Open(_) | Action::New))
            && envelope.cancellation != envelope.used.cancellation.load(Ordering::Acquire)
        {
            self.cancel.cancel();
        }
    }
    /// Coalesce screen updates; two bounded layouts at most are retained across the bridge.
    fn publish(&mut self) {
        self.tab.screen.session = self.session_row();
        self.syntax.screen(&mut self.tab.screen);
        self.tab.screen.settings_generation = self.settings_generation;
        self.tab.screen.can_replace = self.tab.capability == crate::search::Capability::Editable;
        self.tab.screen.exporting = self.export.is_some();
        self.tab.screen.search = Arc::new(self.search.status.clone());
        self.summarize();
        let mut screen = self.tab.screen.clone();
        screen.unconnected = self.unconnected();
        screen.save_all = self.save_all_progress();
        if let Some(page) = &screen.unconnected {
            // Nothing works on a text that nobody sees.
            if screen.is_routine() {
                screen.report_routine(format!("Not connected to {}", page.server));
            }
            screen.stream = None;
            screen.document = None;
            screen.view = None;
            screen.preview = None;
            screen.loading = false;
        }
        if let Ok(mut slot) = self.output.lock() {
            *slot = Some(screen);
        }
    }
    /// Tell why an action failed, in the status row and in an alert.
    fn report_failure(&mut self, subject: Subject, error: &Error) {
        let mut message = error.to_string();
        if let Subject::Closing(tab) = subject
            && matches!(error, Error::Io(error) if KeptElsewhere::matches(error))
        {
            return self.event(Event::RemoveKept {
                tab,
                name: self.shared_name(tab),
                reason: message,
            });
        }
        if let Subject::Closing(tab) = subject
            && matches!(error, Error::Io(error) if OtherKept::row(error).is_some())
        {
            return self.event(Event::AskAgain(tab));
        }
        if subject == Subject::Tab {
            if self.tab.pending_edit.is_some() {
                message = format!("Edit committed; caret lookup pending: {message}");
            }
            self.tab.screen.message.clone_from(&message);
        } else {
            self.event(Event::Notice(message.clone()));
        }
        if matches!(error, Error::Cancelled | Error::ReadOnly) {
            return;
        }
        self.event(match subject {
            Subject::Closing(tab) => Event::RemoveFailed(tab, message),
            Subject::Tab | Subject::Session => Event::Failure(message),
        });
    }

    /// Send rare control events with bounded backpressure and shutdown cancellation.
    fn event(&self, mut event: Event) {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            match self.events.try_send(event) {
                Ok(()) => return,
                Err(TrySendError::Full(value)) => {
                    event = value;
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return,
            }
        }
    }
    /// Submit a storage request, waiting on this worker and observing cancellation/progress.
    fn call_background(&mut self, request: Request) -> Result<Response, Error> {
        let foreground = std::mem::take(&mut self.cancel);
        let result = self.call(request);
        self.cancel = foreground;
        result
    }
    /// Submit a storage request, waiting on this worker and observing cancellation/progress.
    fn call(&mut self, request: Request) -> Result<Response, Error> {
        self.call_authorized(request, None, false)
    }

    fn call_authorized(
        &mut self,
        request: Request,
        authority: Option<Cancellation>,
        detect_line_ending: bool,
    ) -> Result<Response, Error> {
        let opening = matches!(
            request,
            Request::Open(_) | Request::OpenFetched(_) | Request::Restore { .. } | Request::New
        );
        let cancellable = !matches!(request, Request::Info(_) | Request::Snapshot(_));
        self.counter += 1;
        let job = self
            .service
            .submit_authorized(self.counter, request, authority, detect_line_ending)
            .map_err(|error| error.error)?;
        loop {
            if self.stop.load(Ordering::Acquire) || (cancellable && self.cancel.is_cancelled()) {
                job.cancel();
            }
            while let Some(progress) = job.take_progress() {
                let message = match progress {
                    OpenProgress::Preview { text, raw_bytes } => {
                        self.tab.screen.preview = Some(text);
                        format!("Loading {raw_bytes} bytes (read-only preview)")
                    }
                    OpenProgress::Preparing { completed, total } => {
                        format!("Preparing {completed}/{total} bytes")
                    }
                };
                self.tab.screen.report_routine(message);
                self.publish();
            }
            if let Some(completion) = self.service.try_recv()? {
                if completion.job == job.id
                    && completion.document == job.document
                    && completion.request == self.counter
                {
                    if opening && self.cancel.is_cancelled() {
                        self.service.close(completion.document);
                        return Err(Error::Cancelled);
                    }
                    return completion.result;
                }
                self.route_completion(completion);
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
    /// Current ready identity or an explicit loading error.
    fn document(&self) -> Result<DocumentId, Error> {
        self.tab.screen.document.ok_or(Error::Busy)
    }
    /// Read authoritative dirty/path/history metadata after a mutation or save.
    fn read_info(&mut self, id: DocumentId) -> Result<DocumentInfo, Error> {
        match self.call(Request::Info(id))? {
            Response::Info(info) => Ok(info),
            _ => Err(Error::CorruptStorage),
        }
    }

    fn refresh(&mut self) -> Result<(), Error> {
        let info = self.read_info(self.document()?)?;
        self.tab.apply_info(info);
        Ok(())
    }

    /// Capture a bounded immutable lease for background navigation/layout/staging.
    ///
    /// Everything that reads the text of a tab gets it here or from
    /// [`Self::background_snapshot`], which wake a tab that is asleep.
    fn snapshot_of(&mut self, document: DocumentId) -> Result<Snapshot, Error> {
        self.need_document(document)?;
        match self.call(Request::Snapshot(document))? {
            Response::Snapshot(snapshot) => Ok(snapshot),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// Where files that the editor creates for its own use go. The documents'
    /// go in the same folder. There is no other place to fall back to.
    fn working_folder(&self) -> std::io::Result<&Path> {
        self.service
            .working_directory()
            .ok_or_else(|| std::io::Error::other("No folder for working files"))
    }

    /// Leave one caret at the character where it was, or at the end of a text
    /// that has become shorter, when nothing says where it belongs.
    fn keep_caret_in_text(&mut self) -> Result<(), Error> {
        let len = self.tab.info.as_ref().ok_or(Error::Busy)?.len;
        let caret = ByteOffset(self.tab.screen.position.caret.min(len));
        let snapshot = self.snapshot()?;
        let caret = snapshot.floor_scalar(caret)?.0;
        let caret = Text::new(&snapshot, &self.cancel).ceil(caret)?;
        self.tab.screen.position = Position {
            caret,
            anchor: caret,
        };
        Ok(())
    }

    /// Put the caret back into the text when it is outside of it, and say whether it
    /// was. With such a caret no view could be made, and nothing that the user does
    /// would work any more.
    fn bring_caret_back(&mut self) -> Result<bool, Error> {
        let before = self.tab.screen.position;
        self.keep_caret_in_text()?;
        let was_outside = self.tab.screen.position.caret != before.caret;
        if was_outside {
            self.tab.single();
        } else {
            self.tab.screen.position = before;
        }
        Ok(was_outside)
    }

    fn snapshot(&mut self) -> Result<Snapshot, Error> {
        if let Some(snapshot) = self
            .tab
            .live
            .as_ref()
            .and_then(|live| live.snapshot.as_ref())
        {
            return snapshot.duplicate_live();
        }
        self.snapshot_of(self.document()?)
    }

    /// Resolve a caret after a parked edit or when navigation superseded its layout.
    fn cursor_without_view(&mut self) -> Option<(u64, u64)> {
        if self.tab.rest != session::Rest::Awake {
            // It could not be woken, so nothing moved the caret either.
            return self.tab.parked_cursor;
        }
        if self.tab.pending_edit.is_some() || self.cancel.is_cancelled() {
            return None;
        }
        let snapshot = self.snapshot().ok()?;
        Text::new(&snapshot, &self.cancel)
            .coordinates(self.tab.screen.position.caret, &mut self.cache)
            .ok()
    }

    /// Render a fresh revision/geometry-tagged view; no snapshot is retained afterward.
    fn layout(&mut self, reveal: bool) -> Result<(), Error> {
        self.layout_with(if reveal { Reveal::Caret } else { Reveal::None })
    }

    /// Lay out with an explicit reveal placement.
    fn layout_with(&mut self, reveal: Reveal) -> Result<(), Error> {
        self.prepare_layout(reveal, None)
    }

    /// Leave the selected occurrence above the floating search window.
    fn layout_search(&mut self, last_byte: u64) -> Result<(), Error> {
        self.prepare_layout(Reveal::Caret, (self.search_cover != 0).then_some(last_byte))
    }

    /// The gutter width for the active tab's next layout of `snapshot`.
    pub(super) fn gutter_for(&self, snapshot: &Snapshot) -> u16 {
        text::gutter_width(snapshot.line_count(), self.width, self.numbers)
    }

    fn prepare_layout(&mut self, reveal: Reveal, match_end: Option<u64>) -> Result<(), Error> {
        self.tab.screen.view = None;
        // A tab that could not be woken is drawn once it is (`poll_shown`).
        if self.parked_action || self.tab.rest != session::Rest::Awake {
            return Ok(());
        }
        // Drop an unconsumed replacement before building another: the UI's current
        // Arc and this job then account for at most two prepared layout allocations.
        if let Ok(mut slot) = self.output.lock() {
            slot.take();
        }
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.layout.clone(), self.layout_epoch);
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = cancel.clone();
        }
        let snapshot = self.snapshot()?;
        self.tab
            .detect_line_ending(&snapshot, self.default_line_ending, &self.cancel);
        let following = self
            .tab
            .screen
            .stream
            .as_ref()
            .is_some_and(|status| status.following);
        // With no rows (a terminal too small to draw the document) nothing is
        // shown: following keeps the position from the last real height, or
        // the top would land on or past the last line and stay there once
        // following ends.
        let following = following && self.height > 0;
        if following {
            self.tab.top = snapshot.line_count().saturating_sub(u64::from(self.height));
            self.tab.left = 0;
        }
        // A reveal with no rows or columns would put the caret at the top-left
        // corner: defer it to the next layout that has room.
        let drawable = self.width > 0 && self.height > 0;
        let deferred = if drawable {
            std::mem::take(&mut self.tab.reveal_pending)
        } else {
            Reveal::None
        };
        if !drawable {
            self.tab.reveal_pending = self.tab.reveal_pending.max(reveal);
        }
        // What this layout must still deliver if it is superseded or fails.
        let owed = if drawable {
            reveal.max(deferred)
        } else {
            Reveal::None
        };
        let gutter = self.gutter_for(&snapshot);
        // A gutter that appears, hides or widens must not push a visible
        // caret out of the text columns.
        let resized = gutter != self.tab.gutter && self.tab.caret_visible;
        let reveal = if !drawable {
            Reveal::None
        } else if following {
            Reveal::Caret.max(owed)
        } else if resized {
            owed.max(Reveal::Columns)
        } else {
            owed
        };
        let view = |owner: &mut Self| {
            let request = ViewRequest {
                position: owner.tab.screen.position,
                top: owner.tab.top,
                left: owner.tab.left,
                width: owner.width,
                height: owner.height,
                reveal,
                generation: owner.generation,
                gutter,
            };
            let mut text = Text::new(&snapshot, &cancel);
            match match_end {
                Some(last) => text.view_revealing_match(
                    request,
                    &mut owner.cache,
                    Some((owner.search_cover, last)),
                    &owner.layouts,
                ),
                None => text.view(request, &mut owner.cache, &owner.layouts),
            }
        };
        let result = match view(self) {
            Err(Error::InvalidRange) if self.bring_caret_back()? => view(self),
            result => result,
        };
        let view = match result {
            Ok(view) => view,
            Err(Error::Cancelled) if !self.cancel.is_cancelled() => {
                // A superseded layout leaves its reveal, and any it was
                // carrying, to the next one.
                self.tab.reveal_pending = self.tab.reveal_pending.max(owed);
                return Ok(());
            }
            Err(error) => {
                self.tab.reveal_pending = self.tab.reveal_pending.max(owed);
                return Err(error);
            }
        };
        self.tab.top = view.top;
        self.tab.left = view.left;
        self.tab.gutter = view.gutter;
        self.tab.caret_visible = view.cursor.is_some();
        self.tab.screen.view = Some(Arc::new(view));
        self.tab.view_retry = None;
        self.refresh_hints();
        Ok(())
    }
    /// Move the active tab's caret to `column` cells into zero-based `line`.
    fn go_to(&mut self, line: u64, column: u64) -> Result<(), Error> {
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = cancel.clone();
        }
        let snapshot = self.snapshot()?;
        if line >= snapshot.line_count() {
            return Err(Error::InvalidRange);
        }
        let caret = Text::new(&snapshot, &cancel).at_column(line, column, &mut self.cache)?;
        if caret != self.tab.screen.position.caret {
            self.tab.pause_follow();
        }
        self.tab.single();
        self.tab.screen.position.move_to(caret, false);
        self.tab.preferred = None;
        self.layout(true)
    }

    /// Go To from the prompt. The line and cell are resolved against the
    /// caret and document now; a line that has gone out of range moves to
    /// the nearest line and says why in the status row. The target is
    /// revealed with context rows ([`Reveal::Context`]).
    fn go_to_target(&mut self, target: crate::go_to::Target) -> Result<(), Error> {
        use crate::go_to::{self, Cell};
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = cancel.clone();
        }
        let snapshot = self.snapshot()?;
        let mut text = Text::new(&snapshot, &cancel);
        let (caret_line, caret_cell) =
            text.coordinates(self.tab.screen.position.caret, &mut self.cache)?;
        let (line, message) = go_to::resolve_line(target.line, caret_line, snapshot.line_count());
        let cell = go_to::resolve_cell(target.cell, caret_cell, self.tab.preferred);
        let caret = text.at_column(line, cell, &mut self.cache)?;
        drop(text);
        drop(snapshot);
        if caret != self.tab.screen.position.caret {
            self.tab.pause_follow();
        }
        self.tab.single();
        self.tab.screen.position.move_to(caret, false);
        // A kept column stays remembered, as with Up and Down; a named cell
        // clears it.
        self.tab.preferred = (target.cell == Cell::Keep).then_some(cell);
        if let Some(message) = message {
            self.tab.screen.message = message;
        }
        self.layout_with(Reveal::Context {
            cover: self.search_cover,
        })
    }

    /// Select whole lines for a gutter gesture: from the anchor's line (or,
    /// for a fresh press, the line itself) to the line holding `offset`.
    /// Below the anchor line the selection runs from its start to the
    /// target's end; above it, from the target's start to its end. Line
    /// endings are excluded, as with a triple-click.
    fn select_lines(&mut self, offset: u64, extend: bool) -> Result<(), Error> {
        let snapshot = self.snapshot()?;
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
        let target = snapshot.line_of_offset(ByteOffset(offset))?;
        let anchor = if extend {
            snapshot.line_of_offset(ByteOffset(self.tab.screen.position.anchor))?
        } else {
            target
        };
        let text = Text::new(&snapshot, &cancel);
        let (anchor_start, anchor_end) = text.line_bounds(anchor)?;
        let (target_start, target_end) = text.line_bounds(target)?;
        self.tab.screen.position = if target >= anchor {
            Position {
                anchor: anchor_start,
                caret: target_end,
            }
        } else {
            Position {
                anchor: anchor_end,
                caret: target_start,
            }
        };
        Ok(())
    }

    /// Move the active tab to the start of zero-based `line`, or its last line.
    pub(super) fn go_to_line(&mut self, line: u64) -> Result<(), Error> {
        let last = self.snapshot()?.line_count().saturating_sub(1);
        self.go_to(line.min(last), 0)
    }

    /// Publish background changes and surface failures without blocking terminal input.
    /// Returns whether the storage still works. A document or a tab that is gone is no
    /// reason to end.
    fn poll_background(&mut self) -> bool {
        let result = (|| {
            let changed = self.settle_completions()?
                | self.poll_save_retry()?
                | self.receive()?
                | self.poll_shared()?
                | self.poll_streams()?
                | self.poll_remote()?
                | self.poll_export()?
                | self.poll_keeping()
                | self.poll_following()
                | self.poll_servers()?
                | self.poll_opens()?
                | self.poll_guard_of_copy()?
                | self.poll_retention()?
                | self.poll_refreshes()?
                | self.poll_deletions()
                | self.poll_search()?
                | self.poll_save_all()?
                | self.settle_shown()?
                | self.poll_shown()
                | self.poll_backups()?;
            self.rest_unused();
            #[cfg(test)]
            self.check_awake();
            let mut syntax = std::mem::take(&mut self.syntax);
            let syntax_changed = syntax.poll(self);
            self.syntax = syntax;
            Ok(changed | syntax_changed)
        })();
        match result {
            Ok(true) => self.publish(),
            Ok(false) => {}
            Err(Error::Closed) if self.service.has_ended() => return false,
            Err(error) => {
                self.event(Event::Failure(error.to_string()));
                self.publish();
            }
        }
        true
    }

    /// Find, Replace and opening a Find result work from one selection:
    /// drop the others before the search starts, whether or not it then
    /// finds anything, and redraw if that changed what is shown.
    fn keep_primary_for_search(&mut self) -> Result<(), Error> {
        if self.tab.screen.extra.is_empty() {
            return Ok(());
        }
        self.tab.single();
        if self.tab.screen.view.is_some() {
            self.layout(false)?;
        }
        Ok(())
    }

    /// The range of every selection in document order, and the primary's index.
    fn selection_ranges(&self) -> (Vec<std::ops::Range<u64>>, usize) {
        let (all, primary) = self.tab.selections().ordered();
        (
            all.iter().map(|position| position.selection()).collect(),
            primary,
        )
    }

    /// Replace every selection with the same content in one atomic edit.
    fn replace_selections(&mut self, replacement: Replacement<'_>) -> Result<(), Error> {
        let (ranges, primary) = self.selection_ranges();
        self.edit_authorized(replacement, ranges, primary, None)
    }

    /// Replace `ranges` in one atomic edit: one revision and one undo step.
    ///
    /// `ranges` holds one range per selection in document order; they must
    /// ascend and may touch but not overlap. `primary` indexes the primary
    /// selection's range. A range that is empty and receives no text is left
    /// alone, so a bare caret with nothing to delete only keeps its place.
    /// Afterwards every selection is a bare caret behind its own inserted
    /// text, and carets that meet are merged.
    ///
    /// Nothing changes unless the storage commit succeeds: a failure or
    /// cancellation while staging leaves the text and the selections as they
    /// were. With `authority`, the edit also requires the clipboard target it
    /// was authorized for to be unchanged.
    fn edit_authorized(
        &mut self,
        replacement: Replacement<'_>,
        ranges: Vec<std::ops::Range<u64>>,
        primary: usize,
        authority: Option<(clipboard::Target, Cancellation)>,
    ) -> Result<(), Error> {
        if self.tab.capability == crate::search::Capability::ReadOnly {
            return Err(Error::ReadOnly);
        }
        if let Some(tab) = self.tab.screen.tab {
            self.admit_shared_edit(tab)?;
            self.yield_refresh_for_edit(tab)?;
        }
        if self
            .tab
            .info
            .as_ref()
            .is_some_and(|info| info.compaction_pending)
            && let Some(tab) = self.tab.screen.tab
        {
            self.search.cancel(false);
            self.yield_checkpoint(tab)?;
        }
        let info = self.tab.info.as_ref().ok_or(Error::Busy)?;
        let expected = info.revision;
        let before = self.tab.selections();
        let document = self.document()?;
        let authority = if let Some((target, authority)) = authority {
            if self.clipboard_target() != Some(target) {
                return Err(Error::Cancelled);
            }
            authority.check()?;
            Some(authority)
        } else {
            None
        };
        let first = ranges.first().ok_or(Error::InvalidRange)?.start;
        let (request, inserted) = match replacement {
            Replacement::Text(text) if ranges.len() == 1 => {
                let inserted = text.len() as u64;
                (
                    Request::Replace {
                        document,
                        expected,
                        range: TextRange::new(ranges[0].start, ranges[0].end)?,
                        text,
                    },
                    vec![inserted],
                )
            }
            replacement => {
                let mut transaction = match self.call_authorized(
                    Request::BeginTransaction { document, expected },
                    authority.clone(),
                    true,
                )? {
                    Response::Transaction(transaction) => transaction,
                    _ => return Err(Error::CorruptStorage),
                };
                let cancel = authority.as_ref().unwrap_or(&self.cancel);
                let newline = transaction
                    .first_line_ending
                    .unwrap_or(self.default_line_ending);
                // One forward pass over the pasted lines serves every selection.
                let mut lines = match &replacement {
                    Replacement::Lines(spool, _) => Some(spool.paste_reader(document::Newline::Lf)),
                    _ => None,
                };
                let mut inserted = Vec::with_capacity(ranges.len());
                for (index, range) in ranges.iter().enumerate() {
                    let edit_range = TextRange::new(range.start, range.end)?;
                    let count = match &replacement {
                        Replacement::Text(text) if text.is_empty() && range.is_empty() => 0,
                        Replacement::Text(text) => {
                            transaction.replace_counted(edit_range, text.as_bytes(), cancel)?
                        }
                        Replacement::Newline => transaction.replace_counted(
                            edit_range,
                            newline.as_str().as_bytes(),
                            cancel,
                        )?,
                        Replacement::Paste(spool) => transaction.replace_counted(
                            edit_range,
                            spool.paste_reader(newline),
                            cancel,
                        )?,
                        Replacement::Lines(_, lengths) => {
                            use std::io::Read;
                            let reader = lines.as_mut().expect("line reader");
                            let length = *lengths.get(index).ok_or(Error::InvalidRange)?;
                            let count = transaction.replace_counted(
                                edit_range,
                                reader.by_ref().take(length),
                                cancel,
                            )?;
                            if count != length {
                                return Err(Error::Cancelled);
                            }
                            // Step over the line ending that separated this line.
                            let mut ending = [0];
                            let _ = reader.read(&mut ending)?;
                            count
                        }
                    };
                    inserted.push(count);
                }
                (
                    Request::Apply {
                        document,
                        transaction,
                    },
                    inserted,
                )
            }
        };
        let response = self.call_authorized(request, authority, false)?;
        if let Response::Changed {
            revision,
            history_pruned,
        } = response
        {
            // The deletion has committed even if a later layout/read fails.
            if let Some(clipboard) = self.cut_clipboard.take() {
                self.clipboard = Some(clipboard);
            }
            if revision != expected {
                self.cache.edited(expected, revision, first);
                // Each caret follows its own inserted text, shifted by the
                // net growth of the ranges before it.
                let mut shift: i128 = 0;
                let endpoints = ranges
                    .iter()
                    .zip(&inserted)
                    .map(|(range, &inserted)| {
                        let endpoint = i128::from(range.start) + shift + i128::from(inserted);
                        shift += i128::from(inserted) - i128::from(range.end - range.start);
                        u64::try_from(endpoint).map_err(|_| Error::CorruptStorage)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.tab.pending_edit = Some(CommittedEdit {
                    known: false,
                    before,
                    endpoints,
                    primary,
                    history_pruned,
                });
                // An old cell map/selection must not describe the committed revision.
                self.tab.screen.view = None;
                self.begin();
                self.reconcile_edit()?;
            } else {
                self.refresh()?;
                // Storage kept the same bytes and history. A selection that
                // received text still ends at its original, valid grapheme
                // boundary after replacement; the others keep their place.
                let (mut all, _) = before.ordered();
                if all.len() == ranges.len() {
                    for ((position, range), &inserted) in all.iter_mut().zip(&ranges).zip(&inserted)
                    {
                        if inserted != 0 {
                            position.move_to(range.end, false);
                        }
                    }
                    let (set, _) = Selections::normalized(&all, primary);
                    self.tab.set_selections(set);
                }
            }
            self.tab.screen.message = if history_pruned > 0 {
                format!("History pruned: {history_pruned} undo entries")
            } else {
                READY.into()
            };
            self.tab.preferred = None;
            self.tab.preferred_all.clear();
            self.layout(true)?;
        }
        Ok(())
    }
    /// Resolve committed carets/history exactly once before another position-dependent action.
    /// The pending record survives a read failure; retrying never repeats the transaction.
    fn reconcile_edit(&mut self) -> Result<(), Error> {
        if self.tab.pending_edit.is_none() {
            return Ok(());
        }
        self.refresh()?;
        let snapshot = self.snapshot()?;
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = self.cancel.clone();
        }
        let edit = self.tab.pending_edit.as_ref().expect("committed edit");
        let mut text = Text::new(&snapshot, &self.cancel);
        let mut carets = Vec::with_capacity(edit.endpoints.len());
        for &endpoint in &edit.endpoints {
            let caret = text.ceil(endpoint)?;
            carets.push(Position {
                caret,
                anchor: caret,
            });
        }
        let edit = self.tab.pending_edit.take().expect("committed edit");
        let (after, _) = Selections::normalized(&carets, edit.primary);
        self.tab.set_selections(after.clone());
        self.tab
            .undo_views
            .record(edit.before, after, edit.history_pruned);
        self.tab.preferred = None;
        self.tab.preferred_all.clear();
        Ok(())
    }
    /// Navigate using the same chunked cell mapping as rendering and pointer hits.
    ///
    /// Every selection moves by the single-caret rule, independently, and
    /// the results are merged. Each caret keeps its own preferred column
    /// over a run of vertical moves. The move is all or nothing: a failed or
    /// cancelled read leaves every caret where it was.
    fn movement(&mut self, movement: Movement, extend: bool) -> Result<(), Error> {
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = cancel.clone();
        }
        let snapshot = self.snapshot()?;
        let mut text = Text::new(&snapshot, &cancel);
        self.cache.reset(snapshot.revision());
        let before = self.tab.selections();
        let (all, primary) = before.ordered();
        let vertical = matches!(
            movement,
            Movement::Up | Movement::Down | Movement::PageUp | Movement::PageDown
        );
        let remembered = self.tab.preferred.is_some() && self.tab.preferred_all.len() == all.len();
        let page = self.height.saturating_sub(1).max(1) as u64;
        let mut moved = Vec::with_capacity(all.len());
        let mut columns = Vec::with_capacity(all.len());
        for (index, position) in all.iter().enumerate() {
            let range = position.selection();
            let line = snapshot.line_of_offset(ByteOffset(position.caret))?;
            let preferred = if !vertical {
                0
            } else if all.len() == 1 && self.tab.preferred.is_some() {
                self.tab.preferred.unwrap_or_default()
            } else if all.len() > 1 && remembered {
                self.tab.preferred_all[index]
            } else {
                text.coordinates(position.caret, &mut self.cache)?.1
            };
            let caret = match movement {
                Movement::Left if !extend && !range.is_empty() => range.start,
                Movement::Right if !extend && !range.is_empty() => range.end,
                Movement::Left => text.previous(position.caret)?,
                Movement::Right => text.next(position.caret)?,
                Movement::Home => text.line_bounds(line)?.0,
                Movement::End => text.line_bounds(line)?.1,
                Movement::Start => 0,
                Movement::Finish => snapshot.len(),
                Movement::Up | Movement::PageUp => text.at_column(
                    line.saturating_sub(if movement == Movement::Up { 1 } else { page }),
                    preferred,
                    &mut self.cache,
                )?,
                Movement::Down | Movement::PageDown => text.at_column(
                    line.saturating_add(if movement == Movement::Down { 1 } else { page })
                        .min(snapshot.line_count() - 1),
                    preferred,
                    &mut self.cache,
                )?,
            };
            let mut position = *position;
            position.move_to(caret, extend);
            moved.push(position);
            columns.push(preferred);
        }
        let (after, sources) = Selections::normalized(&moved, primary);
        let changed = after.primary != before.primary || after.extra != before.extra;
        if vertical {
            let (_, index) = after.ordered();
            self.tab.preferred = Some(columns[sources[index]]);
            self.tab.preferred_all = if sources.len() > 1 {
                sources.iter().map(|&source| columns[source]).collect()
            } else {
                Vec::new()
            };
        } else {
            self.tab.preferred = None;
            self.tab.preferred_all.clear();
        }
        self.tab.set_selections(after);
        if changed || movement == Movement::Finish {
            self.tab.pause_follow();
        }
        if movement == Movement::PageUp {
            self.tab.top = self.tab.top.saturating_sub(page);
        }
        if movement == Movement::PageDown {
            self.tab.top = self
                .tab
                .top
                .saturating_add(page)
                .min(snapshot.line_count() - 1);
        }
        drop(snapshot);
        self.layout(true)
    }
    /// Handle one ordered user intention, leaving state intact on a failed edit.
    ///
    /// Admitting `Guard`, `Switch`, `CycleTab`, `CollapseGroup` or `RemoveTab`
    /// advances the layout epoch (see [`Editor::submit`]), which cancels a
    /// layout still queued for the active tab, such as the resize after a pane
    /// closes.
    /// These actions lay the active tab out only when they change it, so
    /// afterwards a loaded active tab without a view is laid out again rather
    /// than left blank until the next input.
    fn action(&mut self, action: Action) -> Result<(), Error> {
        let inner = match &action {
            Action::ForTab(_, inner) => inner,
            action => action,
        };
        let restore_view = matches!(
            inner,
            Action::Guard(_)
                | Action::GuardInSection(..)
                | Action::Switch(_)
                | Action::CycleTab(_)
                | Action::CollapseGroup { .. }
                | Action::RemoveTab(_)
        );
        self.dispatch(action)?;
        if !self.parked_action {
            self.settle_shown()?;
        }
        if restore_view
            && self.tab.screen.view.is_none()
            && self.tab.screen.document.is_some()
            && !self.tab.screen.loading
        {
            self.layout(false)?;
        }
        Ok(())
    }

    fn dispatch(&mut self, action: Action) -> Result<(), Error> {
        if let Action::ApplySettings(values, policy, generation) = action {
            self.settings_generation = generation;
            self.apply_remote_settings(polling::RemoteSettings {
                policy,
                poll: values.flag(crate::settings::Flag::PollEnabled),
                delay: values.poll_delay(),
            });
            self.default_line_ending = values.default_line_ending();
            if self.occurrence_hints != values.occurrence_hints() {
                self.occurrence_hints = values.occurrence_hints();
                // Show or clear the underlines without waiting for input.
                if self.tab.screen.view.is_some() {
                    self.refresh_hints();
                }
            }
            self.clipboard_settings = values;
            if let Some(retention) = &mut self.retention {
                retention.set_interval(Instant::now(), values.checkpoint());
            }
            self.set_shared_interval(values.checkpoint());
            if self.syntax.set_limits(values.syntax()) {
                self.tab.screen.syntax_projection = None;
                self.tab.screen.syntax_status = syntax::Status::Preparing;
            }
            return Ok(());
        }
        if let Action::MoveTabs(request) = &action {
            let result = self.move_tabs(request);
            self.event(Event::Moved(
                request.gate.clone(),
                result.map_err(|e| e.to_string()),
            ));
            return Ok(());
        }
        // Where a tab sits does not depend on the caret or on a pending edit.
        if let Action::Placement(request) = action {
            return self.change_placement(request);
        }
        if let Action::CloseSession(command) = action {
            self.close_command(command);
            return Ok(());
        }
        if let Action::FolderEntry(request) = action {
            self.folder_entry(request);
            return Ok(());
        }
        if let Action::FolderDelete(request) = action {
            self.folder_delete(request);
            return Ok(());
        }
        if let Action::Reconnect(session) = action {
            return self.reconnect(session);
        }
        if let Action::Disconnect(server) = &action {
            self.servers.disconnect(server);
            return Ok(());
        }
        if let Some(export) = &mut self.export {
            match &action {
                Action::Guard(after) | Action::Discard(after, _)
                    if after.target().is_none_or(|tab| tab == export.tab) =>
                {
                    export.defer(action, self.active_sequence);
                    return Ok(());
                }
                Action::GuardInSection(tab, ..) if *tab == export.tab => {
                    export.defer(action, self.active_sequence);
                    return Ok(());
                }
                Action::CancelGuard => export.cancel_deferred(),
                _ => {}
            }
        }
        if self.tab.capability == crate::search::Capability::ReadOnly && search::mutates(&action) {
            return Err(Error::ReadOnly);
        }
        if search::mutates(&action) {
            // A tab that was moved there can have its text.
            if self.waiting_server().is_some() {
                return Ok(());
            }
            self.is_back(Cause::Typing);
        }
        let is_awaited = self.awaits_replacement();
        let sequence = self.active_sequence;
        if self.search.defer_lifecycle(&action, sequence, is_awaited) {
            return Ok(());
        }
        // An edit or a movement starts from the carets, which a sleeping tab
        // has not got. When it cannot be woken, nothing below may have changed.
        if matches!(
            action,
            Action::Insert(_)
                | Action::Paste(_)
                | Action::Clipboard { .. }
                | Action::Command(_)
                | Action::NativeCopy { .. }
                | Action::NativePaste { .. }
                | Action::GoTo(_)
                | Action::Scroll(..)
                | Action::ClearSelection
                | Action::Hit { .. }
        ) && !self.need_shown()?
        {
            return Ok(());
        }
        if search::clears_anchor(&action) {
            self.search.leave_match();
        }
        if matches!(
            action,
            Action::Insert(_)
                | Action::Paste(_)
                | Action::Clipboard { .. }
                | Action::Command(_)
                | Action::NativeCopy { cut: true, .. }
                | Action::NativePaste { .. }
        ) && self
            .tab
            .scratch
            .as_ref()
            .is_some_and(|scratch| scratch.retiring)
        {
            self.cancel_retained_close()?;
        }
        // Lifecycle guards and saving can still protect/serialize work when its
        // caret cannot currently be read. No new position-dependent edit can run.
        if !matches!(
            action,
            Action::Guard(_)
                | Action::GuardInSection(..)
                | Action::Discard(..)
                | Action::Save(_)
                | Action::SaveAll
                | Action::StopSaveAll
                | Action::SaveGuard(..)
                | Action::SaveAllGuard(_)
                | Action::KeepEdits(_)
                | Action::KeepAllEdits(_)
                | Action::DiscardKept(_)
                | Action::New
                | Action::Open(_)
                | Action::FieldPaste(..)
                | Action::ForTab(..)
                | Action::Switch(_)
                | Action::CycleTab(_)
                | Action::CollapseGroup { .. }
                | Action::RemoveTab(_)
                | Action::CancelOpen(_)
                | Action::CancelActiveOpen(_)
                | Action::CancelGuard
                | Action::FinishQuit
                | Action::RetryRefresh(_)
                | Action::InspectLineEnding(_)
                | Action::SetLanguage(..)
                | Action::RetryHighlighting(..)
                | Action::SyntaxTheme(..)
                | Action::ReloadHighlighting
                | Action::RecoveryPage { .. }
                | Action::OpenRetained { .. }
                | Action::DiscardRetained { .. }
                | Action::Size { .. }
                | Action::SearchPage(..)
        ) {
            self.reconcile_edit()?;
        }
        match action {
            Action::Search(request) => {
                if !matches!(
                    request.operation,
                    search::Operation::Decorate | search::Operation::List
                ) {
                    self.keep_primary_for_search()?;
                }
                self.start_search(request)?
            }
            Action::SearchPage(request) => {
                if request.jump.is_some() {
                    self.keep_primary_for_search()?;
                }
                self.search.page(request)
            }
            Action::CancelSearch | Action::InvalidateSearch => {
                self.search
                    .cancel(matches!(action, Action::InvalidateSearch));
                self.search.stop_folder();
            }
            Action::InvalidateReplacement => {
                if self.search.status.replacing {
                    self.search.cancel(false);
                }
            }
            Action::RevokeSearch => {}
            Action::RetryRefresh(tab) => self.retry_refresh(tab)?,
            Action::InspectLineEnding(tab) => self.inspect_line_ending(tab),
            Action::SetLanguage(tab, choice) => {
                let config = self.syntax.config();
                if let Some(state) = self.state_mut(tab) {
                    state.screen.syntax_language = choice;
                    state.resolve_syntax(&config);
                }
            }
            Action::RetryHighlighting(tab) => {
                if let Some(state) = self.state_mut(tab) {
                    state.syntax_attempt = state.syntax_attempt.wrapping_add(1);
                    state.syntax_failure = None;
                }
            }
            Action::SyntaxTheme(name) => self.syntax.theme(name),
            Action::ReloadHighlighting => self.syntax.reload(),
            Action::ApplySettings(..) => unreachable!("settings are handled before document work"),
            Action::RecoveryPage {
                generation,
                cursor,
                previous,
            } => {
                if let Some(retention) = &mut self.retention {
                    retention.request_page(generation, cursor, previous);
                } else if self.shared.is_some() {
                    self.list_shared_recovery(generation, cursor, previous)?;
                }
            }
            Action::MoveTabs(_) | Action::Placement(_) | Action::CloseSession(_) => {
                unreachable!("handled before edit reconciliation")
            }
            Action::ListSessions(after) => self.list_sessions(after)?,
            Action::DismissSessions => self.dismiss_sessions(),
            Action::SelectSession(id) => self.select_session(id)?,
            Action::NewSession(name) => self.create_session(name)?,
            Action::OpenFolder(path) => self.open_folder(&path)?,
            Action::OpenFolderOnServer(hold, path) => self.open_folder_there(hold, path)?,
            Action::RenameSession(id, expected, name) => self.rename_session(id, expected, name)?,
            Action::SaveFolderPanel(id, panel) => self.save_folder_panel(id, panel)?,
            Action::FolderEntry(_)
            | Action::FolderDelete(_)
            | Action::Reconnect(_)
            | Action::Disconnect(_) => {
                unreachable!("handled before tab dispatch")
            }
            Action::OpenRetained {
                generation,
                scratch,
            } => {
                if self.shared.is_some() {
                    self.open_shared_retained(generation, scratch)?;
                } else {
                    self.open_retained(generation, scratch)?;
                }
            }
            Action::DiscardRetained {
                generation,
                scratch,
            } => {
                if self.shared.is_some() {
                    self.discard_shared_retained(generation, scratch)?;
                } else {
                    self.discard_retained(generation, scratch)?;
                }
            }
            Action::FieldPaste(paste, generation) => {
                // Field length is independently bounded; document paste has no size cutoff.
                let result = (|| -> Result<String, Error> {
                    use std::io::Read;
                    if self.cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if paste.len > 4096 {
                        return Err(Error::ResourceLimit("path field length (4096 bytes)"));
                    }
                    let mut text = String::new();
                    paste.reader().read_to_string(&mut text)?;
                    if self.cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if text.contains('\0') {
                        return Err(Error::InvalidRange);
                    }
                    Ok(text)
                })();
                self.event(Event::FieldPaste(
                    generation,
                    result.map_err(|error| error.to_string()),
                ));
            }
            Action::New | Action::Open(_) if self.cancel.is_cancelled() => {
                return Err(Error::Cancelled);
            }
            Action::New => self.add_new()?,
            Action::Open(path) if self.session_server().is_some() => {
                self.open_in_local_session(&path)?;
            }
            Action::Open(path) => self.open_and_show(&path)?,
            Action::OpenOnServer(hold, path, leads_to) => {
                self.open_there(hold, path, leads_to)?;
            }
            Action::OpenSavedVersion(conflict) => self.open_saved_version(conflict)?,
            Action::SaveConflictCopy(conflict, path) => self.save_conflict_copy(conflict, path)?,
            Action::KeepSeparateScratch(conflict) => self.keep_separate_scratch(conflict)?,
            Action::DiscardScratchEdits(conflict) => {
                let authority = self.authorize_scratch_conflict(conflict)?;
                self.focus_conflict_tab(conflict.tab)?;
                self.resolve_scratch_copy(conflict.tab, authority)?;
            }
            Action::FocusConflictTab(tab) => self.focus_conflict_tab(tab)?,
            Action::Follow(path) => self.follow(&path)?,
            Action::FollowOnServer(hold, path) => self.follow_there(hold, &path)?,
            Action::OpenUrl(request) => {
                self.add_stream(crate::stream::Source::Remote(request), true)?
            }
            Action::RetryFinish(tab) => self.retry_stream_finish(tab)?,
            Action::TogglePoll(tab) => self.toggle_poll(tab),
            Action::RefreshRemote(tab) => self.refresh_remote(tab),
            Action::ExportRetained(tab, path) => self.export_retained(tab, path)?,
            Action::SaveRemoteCopy(tab, path) => self.save_remote_copy(tab, path)?,
            Action::SaveCopy(tab, path) => self.save_copy(tab, path)?,
            Action::ToggleFollow(tab) => {
                let active = self.tab.screen.tab == Some(tab);
                if let Some(state) = self.state_mut(tab)
                    && let Some(status) = &mut state.screen.stream
                {
                    status.following = !status.following;
                    if status.following {
                        status.unseen = false;
                        state
                            .screen
                            .position
                            .move_to(state.info.as_ref().map_or(0, |info| info.len), false);
                        if !active {
                            state.parked_cursor = state
                                .live
                                .as_mut()
                                .and_then(|live| live.parked_cursor(state.screen.position.caret));
                        }
                    }
                    state.describe_stream();
                    if active && self.tab.screen.document.is_some() {
                        self.layout(false)?;
                    }
                }
            }
            Action::Switch(tab) => self.switch_tab(tab)?,
            Action::CycleTab(backwards) => self.cycle_tab(backwards)?,
            Action::CollapseGroup {
                session,
                id,
                collapsed,
            } => self.collapse_group(session, id, collapsed)?,
            Action::RemoveTab(tab) if self.close_target_present(tab) => {
                self.settle_pending_save(tab, false)?;
                self.retire_shared_tab(tab)?;
                self.remove_guarded_tab(tab)?;
            }
            Action::RemoveTab(id) => {
                let open = self.tabs.with_id(id).is_some();
                self.event(Event::RemoveSkipped(id, open));
            }
            Action::CancelOpen(tab) => self.cancel_open(tab)?,
            Action::CancelActiveOpen(switch) => self.cancel_active_open(switch)?,
            Action::CancelGuard => {
                self.quit_ready = false;
                self.stream_guard = None;
                self.waiting_guard = None;
                self.drop_save_all_guards(|_| true);
                self.keep_all = None;
                self.stop_keeping();
                self.cancel_shared_quit();
                self.capture_shared_close(None)?;
                self.cancel_retained_close()?;
            }
            Action::FinishQuit => {
                self.end_save_all();
                if self.shared.is_some() {
                    self.begin_shared_quit(self.active_sequence);
                } else if self.retention.is_some() {
                    self.cancel_retained_close()?;
                    self.begin_retained_quit(self.active_sequence);
                } else {
                    self.quit_ready = true;
                    self.event(Event::QuitReady(self.active_sequence));
                }
            }
            Action::Save(path) => {
                if let Some(tab) = self.tab.screen.tab {
                    self.queue_save(tab, path)?;
                }
            }
            Action::Guard(after) => self.guard(after)?,
            Action::GuardInSection(tab, section, beside) => {
                self.guard_in_section(tab, section, beside)?;
            }
            Action::SaveGuard(after, path) => self.save_for_guard(after, path)?,
            Action::SaveAll => self.save_all(),
            Action::StopSaveAll => self.stop_save_all(),
            Action::SaveAllGuard(after) => self.save_all_for_guard(after)?,
            Action::KeepEdits(after) => self.keep_edits(after, self.active_sequence)?,
            Action::KeepAllEdits(after) => self.keep_all_edits(after)?,
            Action::DiscardKept(after) => self.discard_kept(after),
            Action::Overwrite(conflict) => self.overwrite(conflict)?,
            Action::SaveKeptCopy(tab, path) => self.save_kept_copy(tab, path)?,
            Action::Discard(after, acknowledged) => self.discard(after, acknowledged),
            Action::ForTab(tab, action) => self.tab_action(tab, *action)?,
            Action::Insert(text) => self.replace_selections(Replacement::Text(text))?,
            Action::Paste(spool) => self.paste(&spool, None)?,
            Action::Size {
                width,
                height,
                generation,
                search_cover,
                numbers,
            } => {
                let reveal_after_minimize =
                    self.search_cover != 0 && search_cover == 0 && height < self.height;
                let search_stayed_expanded = self.search_cover != 0 && search_cover != 0;
                self.width = width;
                self.height = height;
                self.generation = generation;
                self.search_cover = search_cover;
                self.numbers = numbers;
                if self.tab.screen.document.is_some() {
                    let found = self.search.status.current.as_ref().filter(|found| {
                        search_stayed_expanded
                            && self.tab.screen.tab == Some(found.tab)
                            && self
                                .tab
                                .info
                                .as_ref()
                                .is_some_and(|info| info.revision == found.revision)
                    });
                    if let Some(found) = found {
                        self.layout_search(found.range.end.saturating_sub(1))?;
                    } else {
                        self.layout(reveal_after_minimize)?;
                    }
                }
            }
            Action::Scroll(vertical, horizontal) => {
                let last_line = self
                    .tab
                    .info
                    .as_ref()
                    .ok_or(Error::Busy)?
                    .lines
                    .saturating_sub(1);
                // Ordered bounds are independent of cancelled/superseded paint jobs.
                // Clamp the old offset too: an edit may have shortened the document.
                let top = self
                    .tab
                    .top
                    .min(last_line)
                    .saturating_add_signed(vertical)
                    .min(last_line);
                let left = if self.tab.left != 0 || horizontal != 0 {
                    let snapshot = self.snapshot()?;
                    let cancel = self
                        .cancel
                        .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
                    let mut text = Text::new(&snapshot, &cancel);
                    let old = text.clamp_left(top, self.height, self.tab.left, &mut self.cache)?;
                    text.clamp_left(
                        top,
                        self.height,
                        old.saturating_add_signed(horizontal),
                        &mut self.cache,
                    )?
                } else {
                    0
                };
                if top < self.tab.top || left < self.tab.left {
                    self.tab.pause_follow();
                }
                // An explicit scroll positions the view itself: it drops a
                // reveal still owed by a superseded layout.
                self.tab.reveal_pending = Reveal::None;
                self.tab.top = top;
                self.tab.left = left;
                self.layout(false)?;
            }
            Action::GoTo(target) => self.go_to_target(target)?,
            Action::ClearSelection => {
                if self.tab.screen.document.is_some() {
                    // With several selections the first Escape keeps only
                    // the primary, selection included; the next clears it.
                    if self.tab.screen.extra.is_empty() {
                        self.tab.screen.position.anchor = self.tab.screen.position.caret;
                    }
                    self.tab.single();
                    self.layout(false)?;
                }
            }
            Action::Hit {
                caret,
                extend,
                generation,
                document,
                revision,
                top,
                left,
                gesture,
            } => {
                if matches!(
                    gesture,
                    PointerGesture::Drag(id)
                        | PointerGesture::Select(id, _)
                        | PointerGesture::Lines { press: id, start: false }
                        if self.tab.screen.pointer_press != Some(id)
                ) {
                    return Ok(());
                }
                if gesture == PointerGesture::Toggle {
                    // An add-caret click starts no gesture a drag could continue.
                    self.tab.screen.pointer_press = None;
                }
                if self.tab.screen.document == Some(document)
                    && generation == self.generation
                    && top == self.tab.top
                    && left == self.tab.left
                    && self
                        .tab
                        .info
                        .as_ref()
                        .is_some_and(|info| info.revision == revision)
                {
                    if let PointerGesture::Press(id)
                    | PointerGesture::Lines {
                        press: id,
                        start: true,
                    } = gesture
                    {
                        self.tab.screen.pointer_press = Some(id);
                    }
                    // Only an extending click or drag keeps the other
                    // selections; every other gesture places one.
                    if !extend && gesture != PointerGesture::Toggle {
                        self.tab.single();
                    }
                    let mut handed_over = false;
                    if gesture == PointerGesture::Toggle {
                        handed_over = self.toggle_caret(caret);
                    } else if let PointerGesture::Lines { .. } = gesture {
                        self.select_lines(caret, extend)?;
                    } else if let PointerGesture::Select(_, unit) = gesture {
                        let snapshot = self.snapshot()?;
                        // A queued wheel event may cancel paint, while this logical
                        // selection still has to take effect before the view moves.
                        let cancel = self
                            .cancel
                            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
                        let line = snapshot.line_of_offset(ByteOffset(caret))?;
                        let mut text = Text::new(&snapshot, &cancel);
                        let (start, end) = text.line_bounds(line)?;
                        let range = match unit {
                            ClickSelection::Word => text.word_at(caret, start..end)?,
                            ClickSelection::Line => start..end,
                        };
                        self.tab.screen.position = Position {
                            anchor: range.start,
                            caret: range.end,
                        };
                    } else {
                        self.tab.screen.position.move_to(caret, extend);
                    }
                    if gesture != PointerGesture::Toggle && !self.tab.screen.extra.is_empty() {
                        // The primary may have grown over other selections.
                        let (all, primary) = self.tab.selections().ordered();
                        let (set, _) = Selections::normalized(&all, primary);
                        self.tab.set_selections(set);
                    }
                    self.tab.whole_word = false;
                    self.tab.pause_follow();
                    self.tab.preferred = None;
                    self.tab.preferred_all.clear();
                    // Removing the primary hands over to a selection that
                    // may be off screen: reveal it. Every other click lands
                    // where the pointer is and never scrolls.
                    self.layout(handed_over)?;
                } else {
                    self.tab.screen.message = "Selection ignored: view changed; retry".into();
                }
            }
            Action::Clipboard { cut, system } => self.copy(cut, system)?,
            Action::NativeCopy { cut, access } => self.native_copy(cut, access),
            Action::NativePaste { access, observed } => self.native_paste(access, observed),
            Action::Command(command) => match command {
                Command::Move(movement, extend) => self.movement(movement, extend)?,
                Command::SelectAll => {
                    let snapshot = self.snapshot()?;
                    self.tab.pause_follow();
                    self.tab.single();
                    self.tab.screen.position = Position {
                        anchor: 0,
                        caret: snapshot.len(),
                    };
                    self.tab.preferred = None;
                    self.layout(true)?;
                }
                Command::SelectNextOccurrence => self.occurrence(carets::Occurrence::Next)?,
                Command::SkipOccurrence => self.occurrence(carets::Occurrence::Skip)?,
                Command::SelectAllOccurrences => self.occurrence(carets::Occurrence::All)?,
                Command::Copy => self.copy(false, None)?,
                Command::Cut => self.copy(true, None)?,
                Command::Paste => {
                    if let Some(paste) = self.clipboard.clone() {
                        self.paste(&paste, None)?;
                    } else {
                        self.tab.screen.message = "Nothing copied in ede".into();
                    }
                }
                Command::Newline | Command::Tab => {
                    let replacement = if command == Command::Tab {
                        Replacement::Text("\t".into())
                    } else {
                        Replacement::Newline
                    };
                    self.replace_selections(replacement)?;
                }
                Command::Backspace | Command::Delete => {
                    let (mut ranges, primary) = self.selection_ranges();
                    if ranges.iter().any(|range| range.is_empty()) {
                        let snapshot = self.snapshot()?;
                        let mut text = Text::new(&snapshot, &self.cancel);
                        for range in ranges.iter_mut().filter(|range| range.is_empty()) {
                            if command == Command::Backspace {
                                range.start = text.previous(range.start)?;
                            } else {
                                range.end = text.next(range.end)?;
                            }
                        }
                    }
                    // A grapheme deletion never reaches into a neighbor, but
                    // staged ranges must ascend without overlap regardless.
                    for index in 1..ranges.len() {
                        let floor = ranges[index - 1].end;
                        ranges[index].start = ranges[index].start.max(floor);
                        ranges[index].end = ranges[index].end.max(floor);
                    }
                    // With several carets and nothing to delete at any of
                    // them, no edit is made.
                    if ranges.len() == 1 || ranges.iter().any(|range| !range.is_empty()) {
                        self.edit_authorized(
                            Replacement::Text(String::new()),
                            ranges,
                            primary,
                            None,
                        )?;
                    }
                }
                Command::Undo | Command::Redo => {
                    if let Some(tab) = self.tab.screen.tab {
                        self.admit_shared_edit(tab)?;
                    }
                    let expected = self.tab.info.as_ref().ok_or(Error::Busy)?.revision;
                    let document = self.document()?;
                    let response = self.call(if command == Command::Undo {
                        Request::Undo { document, expected }
                    } else {
                        Request::Redo { document, expected }
                    })?;
                    let mut unrecorded = false;
                    if matches!(response, Response::Changed {revision, ..} if revision != expected)
                    {
                        self.tab.screen.view = None;
                        // Without a recorded view the carets cannot describe
                        // the restored text: keep the primary alone.
                        self.tab.single();
                        let views = &mut self.tab.undo_views;
                        let selections = if command == Command::Undo {
                            views.undo()
                        } else {
                            views.redo()
                        };
                        match selections {
                            Some(selections) => self.tab.set_selections(selections),
                            None => unrecorded = true,
                        }
                        self.tab.whole_word = false;
                    }
                    self.refresh()?;
                    if unrecorded {
                        self.keep_caret_in_text()?;
                    }
                    self.tab.preferred = None;
                    self.tab.preferred_all.clear();
                    self.layout(true)?;
                }
                _ => {}
            },
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    /// N-3: a file monitor that cannot start says so, rather than leaving
    /// the bare budget error to stand for the whole session.
    #[test]
    fn a_file_monitor_that_cannot_start_says_so() {
        let mut local = coordinator(OpenOptions {
            limits: crate::document::StorageLimits {
                text_page_bytes: 4,
                node_page_bytes: 256,
                buffer_bytes: 512 << 10,
                ..crate::document::StorageLimits::default()
            },
            ..OpenOptions::default()
        });
        let error = local.start_file_monitor().unwrap_err().to_string();
        assert!(
            error.starts_with("Cannot start the file monitor: "),
            "{error}"
        );
        assert!(local.monitor.is_none());
    }

    /// Worker-side fixture uses the real service without a terminal or shared user files.
    pub(super) fn coordinator(options: OpenOptions) -> Coordinator {
        coordinator_with_profile(options, None)
    }

    /// Start a standard-input stream in the active session and wait for its first bytes.
    pub(super) fn stream(local: &mut Coordinator) -> (TabId, std::fs::File) {
        use std::io::Write;
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = std::fs::File::from(write);
        local
            .add_stream(crate::stream::Source::Stdin(read.into()), true)
            .unwrap();
        let tab = local.tab.screen.tab.unwrap();
        writer.write_all(b"live").unwrap();
        let deadline = crate::test_support::deadline();
        while local
            .state(tab)
            .and_then(|state| state.info.as_ref())
            .is_none_or(|info| info.len != 4)
        {
            assert!(Instant::now() < deadline, "stream bytes did not arrive");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        (tab, writer)
    }

    /// A coordinator whose saves publish under `profile`'s file-save lock,
    /// as a window attached to that profile does in production.
    pub(super) fn coordinator_with_profile(
        options: OpenOptions,
        profile: Option<&std::path::Path>,
    ) -> Coordinator {
        let mut worker = empty_coordinator(options, profile);
        worker.add_new().unwrap();
        worker
    }
    /// One without a tab, as the program has it before it starts.
    pub(super) fn empty_coordinator(
        mut options: OpenOptions,
        profile: Option<&std::path::Path>,
    ) -> Coordinator {
        crate::provide_descriptor_headroom();
        let (_, inbox) = mpsc::sync_channel(256);
        let (events, _) = mpsc::sync_channel(16);
        options
            .working_directory
            .get_or_insert_with(std::env::temp_dir);
        let service = StorageService::with_stop_flag(
            options,
            Arc::new(AtomicBool::new(false)),
            profile.map(Arc::from),
        )
        .unwrap();
        let mut worker = Coordinator::new(
            service,
            inbox,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker
    }
    /// Read small test contents with the same bounded snapshot interface as production.
    pub(super) fn contents(worker: &mut Coordinator) -> String {
        let snapshot = worker.snapshot().unwrap();
        let mut result = String::new();
        let mut offset = 0;
        while offset < snapshot.len() {
            let window = snapshot.read_window(ByteOffset(offset), 64 << 10).unwrap();
            result.push_str(window.text());
            offset += window.text().len() as u64;
        }
        result
    }

    /// F14: a paste into a path field is read whole up to 4096 bytes; a
    /// longer one, one with a NUL, invalid UTF-8, or a cancelled one is
    /// refused with its reason, each answered under its own generation.
    #[test]
    fn field_paste_limits_length_nul_and_cancellation() {
        let mut worker = coordinator(OpenOptions::default());
        let (events, inbox) = mpsc::sync_channel(16);
        worker.events = events;
        let paste = |worker: &mut Coordinator, bytes: &[u8], generation| {
            let mut spool = crate::spool::Spool::temporary();
            spool.append(bytes).unwrap();
            worker
                .action(Action::FieldPaste(Arc::new(spool), generation))
                .unwrap();
            match inbox.try_recv().unwrap() {
                Event::FieldPaste(answered, result) => {
                    assert_eq!(answered, generation);
                    result
                }
                other => panic!("{other:?}"),
            }
        };
        let longest = "界".repeat(1365) + "a";
        assert_eq!(longest.len(), 4096);
        assert_eq!(
            paste(&mut worker, longest.as_bytes(), 1),
            Ok(longest.clone())
        );
        assert_eq!(
            paste(&mut worker, (longest + "b").as_bytes(), 2),
            Err(Error::ResourceLimit("path field length (4096 bytes)").to_string())
        );
        assert_eq!(
            paste(&mut worker, b"/tmp/a\0b", 3),
            Err(Error::InvalidRange.to_string())
        );
        assert!(paste(&mut worker, b"/tmp/\xff", 4).is_err(), "not UTF-8");
        worker.cancel.cancel();
        assert_eq!(
            paste(&mut worker, b"/tmp/a", 5),
            Err(Error::Cancelled.to_string())
        );
    }

    /// F11: only adjacent disposable view requests merge. A drag update
    /// merges only within one gesture over the same view of the same
    /// revision; scrolls merge only in one direction, and a vertical scroll
    /// not while the view is scrolled sideways.
    #[test]
    fn coalesce_merges_only_matching_view_requests() {
        let mut worker = coordinator(OpenOptions::default());
        let document = worker.document().unwrap();
        let revision = worker.tab.info.as_ref().unwrap().revision;
        worker.action(Action::Insert("x".into())).unwrap();
        let later = worker.tab.info.as_ref().unwrap().revision;
        assert_ne!(revision, later);
        worker.add_new().unwrap();
        let other = worker.document().unwrap();
        assert_ne!(document, other);

        let drag = |extend, generation, document, revision, top, left, gesture| Action::Hit {
            caret: 0,
            extend,
            generation,
            document,
            revision,
            top,
            left,
            gesture,
        };
        let base = drag(true, 1, document, revision, 2, 3, PointerGesture::Drag(4));
        let drags = [
            ("same gesture", base.clone(), true),
            (
                "generation",
                drag(true, 2, document, revision, 2, 3, PointerGesture::Drag(4)),
                false,
            ),
            (
                "document",
                drag(true, 1, other, revision, 2, 3, PointerGesture::Drag(4)),
                false,
            ),
            (
                "revision",
                drag(true, 1, document, later, 2, 3, PointerGesture::Drag(4)),
                false,
            ),
            (
                "top",
                drag(true, 1, document, revision, 9, 3, PointerGesture::Drag(4)),
                false,
            ),
            (
                "left",
                drag(true, 1, document, revision, 2, 9, PointerGesture::Drag(4)),
                false,
            ),
            (
                "gesture",
                drag(true, 1, document, revision, 2, 3, PointerGesture::Drag(5)),
                false,
            ),
            (
                "press",
                drag(true, 1, document, revision, 2, 3, PointerGesture::Press(4)),
                false,
            ),
            (
                "not extending",
                drag(false, 1, document, revision, 2, 3, PointerGesture::Drag(4)),
                false,
            ),
        ];
        for (name, mut next, merges) in drags {
            assert_eq!(coalesce(&base, &mut next, 0), merges, "drag: {name}");
        }
        let mut next = base.clone();
        assert!(!coalesce(
            &drag(false, 1, document, revision, 2, 3, PointerGesture::Drag(4)),
            &mut next,
            0
        ));

        // (current, next, left, merged next or None)
        let scrolls = [
            ((1, 0), (2, 0), 0, Some((3, 0))),
            ((-1, 0), (-2, 0), 0, Some((-3, 0))),
            ((0, 1), (0, 2), 0, Some((0, 3))),
            ((0, 1), (0, 2), 5, Some((0, 3))),
            ((1, 0), (-1, 0), 0, None),
            ((0, 1), (0, -1), 0, None),
            ((1, 0), (0, 1), 0, None),
            ((1, 1), (1, 1), 0, None),
            ((1, 0), (2, 0), 5, None),
            ((i64::MAX, 0), (1, 0), 0, Some((i64::MAX, 0))),
        ];
        for ((v, h), (nv, nh), left, merged) in scrolls {
            let mut next = Action::Scroll(nv, nh);
            assert_eq!(
                coalesce(&Action::Scroll(v, h), &mut next, left),
                merged.is_some(),
                "scroll ({v}, {h}) then ({nv}, {nh}) at left {left}"
            );
            let (ev, eh) = merged.unwrap_or((nv, nh));
            assert!(
                matches!(next, Action::Scroll(a, b) if a == ev && b == eh),
                "{next:?}"
            );
        }

        let size = |width| Action::Size {
            width,
            height: 10,
            generation: 0,
            search_cover: 0,
            numbers: false,
        };
        assert!(coalesce(&size(80), &mut size(100), 0));
        for (current, mut next) in [
            (Action::Insert("a".into()), Action::Insert("b".into())),
            (Action::Scroll(1, 0), size(80)),
            (size(80), Action::Scroll(1, 0)),
            (base.clone(), Action::Scroll(1, 0)),
            (Action::Scroll(1, 0), base.clone()),
        ] {
            assert!(
                !coalesce(&current, &mut next, 0),
                "{current:?} then {next:?}"
            );
        }
    }

    /// A new internal copy cannot commit between authorization and the first tty byte.
    #[test]
    fn clipboard_first_write_serializes_authority_until_callback_returns() {
        let authority = Arc::new(Mutex::new(1));
        let transfer = ClipboardTransfer {
            epoch: 0,
            cut: false,
            sequence: 1,
            spool: Arc::new(Spool::temporary()),
            settings: crate::settings::Values::default(),
            generation: 1,
            authority: authority.clone(),
        };
        let (entered, reached) = mpsc::sync_channel(1);
        let (release, held) = mpsc::sync_channel(1);
        let writer = thread::spawn(move || {
            transfer.admit(|| {
                entered.send(()).unwrap();
                held.recv_timeout(crate::test_support::timeout()).unwrap();
                Ok(11)
            })
        });
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let protected = matches!(
            authority.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        );
        release.send(()).unwrap();
        assert_eq!(writer.join().unwrap().unwrap(), b"first frame".len());
        assert!(
            protected,
            "a newer copy could commit before the first byte was written"
        );
        *authority.lock().unwrap() = 2;
    }
    /// Pump an independent save to its acknowledged completion, with a finite deadline.
    pub(super) fn saved(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.saving.is_some() || !worker.completed_saves.is_empty() {
            // Its end can have arrived already, while something else was waited for.
            worker.settle_completions().unwrap();
            worker.receive().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// An absent target must answer its guard when the queued save is reached.
    #[test]
    fn guarded_close_skips_tab_removed_while_save_was_queued() {
        let gate = Arc::new(SaveGate {
            fail: false,
            ..SaveGate::new(document::IoPoint::Publish, 1)
        });
        let mut worker = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        });
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("first");
        std::fs::write(&path, "first").unwrap();
        worker.open_and_switch(&path).unwrap();
        let first = worker.tab.screen.tab.unwrap();
        worker.action(Action::Insert("edit".into())).unwrap();
        worker.action(Action::New).unwrap();
        worker.action(Action::Insert("scratch".into())).unwrap();
        let second = worker.tab.screen.tab.unwrap();
        worker.action(Action::Switch(first)).unwrap();
        worker.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        let after = After::Close(second);
        worker.action(Action::Guard(after)).unwrap();
        worker
            .action(Action::SaveGuard(after, Some(root.path().join("copy"))))
            .unwrap();
        assert!(worker.queued_for(second));
        worker.remove_tab(second).unwrap();
        gate.release();
        saved(&mut worker);
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::CloseSkipped(_, tab) if tab == second)),
            "vanished target should answer the guard"
        );
    }
    /// A save that has ended makes room for the next one, also when its document is gone
    /// meanwhile. The editor says so and goes on.
    #[test]
    fn a_save_whose_document_is_gone_holds_up_nobody() {
        let gate = SaveGate::pause_publication();
        let mut worker = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        });
        let (sender, events) = mpsc::sync_channel(256);
        worker.events = sender;
        let root = tempfile::tempdir().unwrap();
        let [(first, _), (_, second)] = ["first", "second"].map(|name| {
            let path = root.path().join(name);
            std::fs::write(&path, name).unwrap();
            worker.open_and_switch(&path).unwrap();
            worker.action(Action::Insert("edit ".into())).unwrap();
            worker.action(Action::Save(None)).unwrap();
            (worker.tab.screen.document.unwrap(), path)
        });
        gate.wait_until_blocked();
        assert_eq!(worker.saves.len(), 1);
        worker.service.close(first);
        gate.release();
        let deadline = crate::test_support::deadline();
        while worker.saving.is_some() || !worker.saves.is_empty() {
            assert!(Instant::now() < deadline, "the next save does not begin");
            assert!(worker.poll_background());
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(std::fs::read(&second).unwrap(), b"edit second");
        let told = events.try_iter().filter_map(|event| match event {
            Event::Failure(text) => Some(text),
            _ => None,
        });
        assert_eq!(told.collect::<Vec<_>>(), [Error::Closed.to_string()]);
        worker.action(Action::Insert("still here ".into())).unwrap();
        assert!(contents(&mut worker).contains("still here "));
    }
    /// A close's Save decision must survive acknowledgement of an older revision.
    #[test]
    fn guarded_save_waits_for_newer_queued_revision() {
        use crate::{
            app::{AppState, Intent, Modal},
            input::Input,
            ui::LayoutSnapshot,
        };
        use ratatui::layout::Rect;
        let gate = Arc::new(SaveGate {
            fail: false,
            ..SaveGate::new(document::IoPoint::Publish, 1)
        });
        let mut worker = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        });
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("named");
        std::fs::write(&file, "initial").unwrap();
        worker.open_and_switch(&file).unwrap();
        let id = worker.tab.screen.tab.unwrap();
        let after = After::Close(id);
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.action(Action::Insert("one ".into())).unwrap();
        worker.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        worker.action(Action::Insert("two ".into())).unwrap();
        worker.active_sequence = 5;
        worker.action(Action::Guard(after)).unwrap();
        let mut app = AppState::new();
        app.update(worker.tab.screen.clone(), false);
        app.expect_guard(5);
        app.event(events.try_recv().unwrap());
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.input(Input::Command(Command::Tab), &layout);
        let Some(Intent::Editor(save)) = app.input(Input::Command(Command::Newline), &layout)
        else {
            panic!("expected guarded save");
        };
        worker.active_sequence = 6;
        app.expect_guard_for(6, after);
        worker.action(save).unwrap();
        gate.release();
        saved(&mut worker);
        let mut removed = None;
        for event in events.try_iter() {
            match app.event(event) {
                Some(Intent::Editor(Action::RemoveTab(id))) => removed = Some(id),
                Some(Intent::Editor(Action::Guard(_))) => {
                    panic!("older save consumed the close decision")
                }
                None => {}
                Some(intent) => panic!("unexpected {intent:?}"),
            }
        }
        assert_eq!(removed, Some(id));
        assert!(!matches!(app.modal, Some(Modal::Confirm(..))));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "one two initial");
    }
    /// Selection replacement, grapheme deletion and view history restore exact caret/anchor pairs.
    #[test]
    fn editing_selection_undo_and_redo() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Insert("a界e\u{301}\r\nlast".into()))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Right, false)))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Right, true)))
            .unwrap();
        let selection = worker.tab.screen.position;
        assert_eq!(selection.selection(), 1..4);
        worker.action(Action::Insert("X".into())).unwrap();
        assert_eq!(contents(&mut worker), "aXe\u{301}\r\nlast");
        let after = worker.tab.screen.position;
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(worker.tab.screen.position, selection);
        worker.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(worker.tab.screen.position, after);
        worker
            .action(Action::Command(Command::Move(Movement::End, false)))
            .unwrap();
        worker.action(Action::Command(Command::Delete)).unwrap();
        assert_eq!(contents(&mut worker), "aXe\u{301}last");
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut worker), "aXe\u{301}\r\nlast");
    }
    /// No-ops and failed text keep redo and clipboard; history view stacks follow storage pruning.
    #[test]
    fn clipboard_failure_noops_and_pruned_history() {
        let mut options = OpenOptions::default();
        options.limits.undo_transactions = 2;
        let mut worker = coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Command(Command::Copy)).unwrap();
        worker.action(Action::Insert("two".into())).unwrap();
        worker.action(Action::Insert("three".into())).unwrap();
        assert_eq!(worker.tab.undo_views.undoable(), 2);
        worker.action(Action::Command(Command::Undo)).unwrap();
        let before = contents(&mut worker);
        let position = worker.tab.screen.position;
        assert!(worker.action(Action::Insert("\0".into())).is_err());
        assert_eq!(worker.tab.screen.position, position);
        assert_eq!(contents(&mut worker), before);
        worker.action(Action::Insert(String::new())).unwrap();
        worker.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(contents(&mut worker), "twothree");
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Command(Command::Cut)).unwrap();
        assert_eq!(contents(&mut worker), "");
        worker.action(Action::Command(Command::Paste)).unwrap();
        assert_eq!(contents(&mut worker), "twothree");
    }

    /// A matching replacement updates only the view and keeps the existing redo transaction.
    #[test]
    fn identical_replacement_preserves_redo() {
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("a".into())).unwrap();
        worker.action(Action::Insert("b".into())).unwrap();
        worker.action(Action::Command(Command::Undo)).unwrap();
        let revision = worker.tab.info.as_ref().unwrap().revision;
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Insert("a".into())).unwrap();
        assert_eq!(
            worker.tab.screen.position,
            Position {
                caret: 1,
                anchor: 1
            }
        );
        assert_eq!(worker.tab.info.as_ref().unwrap().revision, revision);
        worker.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(contents(&mut worker), "ab");
    }

    /// A rejected press cannot lend its stale anchor to motion on a fresh viewport.
    #[test]
    fn drag_requires_an_accepted_press() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Insert("row0\nrow1\nrow2\nrow3\nrow4".into()))
            .unwrap();
        worker
            .action(Action::GoTo(crate::go_to::Target {
                line: crate::go_to::Line::At(1),
                cell: crate::go_to::Cell::At(0),
            }))
            .unwrap();
        let document = worker.document().unwrap();
        let revision = worker.tab.info.as_ref().unwrap().revision;
        let hit = |caret, top, gesture| Action::Hit {
            caret,
            extend: matches!(gesture, PointerGesture::Drag(_)),
            generation: 0,
            document,
            revision,
            top,
            left: 0,
            gesture,
        };
        worker.action(Action::Scroll(3, 0)).unwrap();
        worker.action(hit(0, 0, PointerGesture::Press(1))).unwrap();
        worker.action(hit(21, 3, PointerGesture::Drag(1))).unwrap();
        assert_eq!(
            worker.tab.screen.position,
            Position {
                caret: 5,
                anchor: 5
            }
        );
        worker
            .action(hit(21, 3, PointerGesture::Select(1, ClickSelection::Word)))
            .unwrap();
        assert_eq!(worker.tab.screen.position.selection(), 5..5);
        worker.action(hit(15, 3, PointerGesture::Press(2))).unwrap();
        worker.action(hit(21, 3, PointerGesture::Drag(2))).unwrap();
        assert_eq!(worker.tab.screen.position.selection(), 15..21);
    }

    /// A queued wheel event can supersede paint without cancelling the preceding selection.
    #[test]
    fn completed_click_selects_before_pending_scroll() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Insert("  joined-word \nrow two\nrow three".into()))
            .unwrap();
        let document = worker.document().unwrap();
        let revision = worker.tab.info.as_ref().unwrap().revision;
        let hit = |gesture| Action::Hit {
            caret: 5,
            extend: false,
            generation: 0,
            document,
            revision,
            top: 0,
            left: 0,
            gesture,
        };
        worker.action(hit(PointerGesture::Press(1))).unwrap();

        // Scroll admission advances this epoch before either queued action runs.
        let next_layout = worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1;
        worker
            .action(hit(PointerGesture::Select(1, ClickSelection::Word)))
            .unwrap();
        assert_eq!(worker.tab.screen.position.selection(), 2..13);
        worker.layout_epoch = next_layout;
        worker.action(Action::Scroll(3, 0)).unwrap();
        assert_eq!(worker.tab.screen.position.selection(), 2..13);
    }
    /// Internal paste uses the current fallback for a new document and keeps the copied bytes.
    #[test]
    fn internal_paste_normalizes_to_the_destination() {
        use std::io::Read;

        let mut worker = coordinator(OpenOptions::default());
        let copied = "one\r\ntwo\nthree\rfour";
        worker.action(Action::Insert(copied.into())).unwrap();
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Command(Command::Copy)).unwrap();
        worker.add_new().unwrap();
        let mut settings = crate::settings::Values::default();
        settings.default_line_ending = Some(document::Newline::CrLf);
        worker
            .action(Action::ApplySettings(settings, Default::default(), 1))
            .unwrap();
        worker.action(Action::Command(Command::Paste)).unwrap();
        assert_eq!(contents(&mut worker), "one\r\ntwo\r\nthree\r\nfour");
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut worker), "");
        worker
            .action(Action::ApplySettings(
                crate::settings::Values::default(),
                Default::default(),
                2,
            ))
            .unwrap();
        worker.action(Action::Command(Command::Paste)).unwrap();
        assert_eq!(contents(&mut worker), "one\ntwo\nthree\nfour");
        let mut retained = String::new();
        worker
            .clipboard
            .as_ref()
            .unwrap()
            .reader()
            .read_to_string(&mut retained)
            .unwrap();
        assert_eq!(retained, copied);
    }

    /// Internal and external disk-spooled pastes exceed 1 MiB, commit atomically, and undo once.
    #[test]
    fn large_paste_and_invalid_payload_are_atomic() {
        let mut worker = coordinator(OpenOptions::default());
        let mut paste = Spool::temporary();
        let block = "界\r\n".repeat(16_385);
        for _ in 0..16 {
            paste.append(block.as_bytes()).unwrap();
        }
        let length = block.replace("\r\n", "\n").len() as u64 * 16;
        assert!(length > 1 << 20);
        worker.action(Action::Paste(Arc::new(paste))).unwrap();
        assert_eq!(worker.snapshot().unwrap().len(), length);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(worker.snapshot().unwrap().len(), 0);
        worker.action(Action::Command(Command::Redo)).unwrap();
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Command(Command::Copy)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Finish, false)))
            .unwrap();
        worker.action(Action::Command(Command::Paste)).unwrap();
        assert_eq!(worker.snapshot().unwrap().len(), length * 2);
        let position = worker.tab.screen.position;
        let mut invalid = Spool::temporary();
        invalid.append(b"valid\xffinvalid").unwrap();
        assert!(worker.action(Action::Paste(Arc::new(invalid))).is_err());
        assert_eq!(worker.tab.screen.position, position);
        assert_eq!(worker.snapshot().unwrap().len(), length * 2);
    }
    /// Failed replacements retain the current document; save/undo tracks the acknowledged content.
    #[test]
    fn save_reopen_and_failed_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document");
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("hello".into())).unwrap();
        worker.action(Action::Save(Some(path.clone()))).unwrap();
        saved(&mut worker);
        assert!(!worker.tab.screen.modified);
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        worker.action(Action::Insert("!".into())).unwrap();
        assert!(worker.tab.screen.modified);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert!(!worker.tab.screen.modified);
        let old = worker.tab.screen.document;
        assert!(
            worker
                .open_and_switch(&directory.path().join("missing"))
                .is_err()
        );
        assert_eq!(worker.tab.screen.document, old);
        assert_eq!(contents(&mut worker), "hello");
        assert!(!worker.tab.screen.loading);
    }
    /// A pre-publication retry failure cannot acknowledge a prior uncertain destination.
    #[test]
    fn failed_retry_preserves_uncertain_discard_guard() {
        #[derive(Debug, Default)]
        struct Fault(AtomicBool);
        impl document::FaultInjector for Fault {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::DirectorySync && self.0.swap(false, Ordering::AcqRel)
                {
                    Err(std::io::Error::other("directory sync failed"))
                } else {
                    Ok(())
                }
            }
        }
        let fault = Arc::new(Fault::default());
        let mut worker = coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("destination");
        worker.action(Action::Insert("keep me".into())).unwrap();
        fault.0.store(true, Ordering::Release);
        worker.action(Action::Save(Some(path.clone()))).unwrap();
        saved(&mut worker);
        assert!(worker.tab.uncertain.is_some());
        worker.action(Action::Save(Some(path))).unwrap();
        saved(&mut worker);
        assert!(worker.tab.uncertain.is_some());
        assert!(worker.tab.screen.modified);
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.active_sequence = 77;
        worker.action(Action::Discard(After::Quit, None)).unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Uncertain(77, After::Quit, job)) if Some(job) == worker.tab.uncertain
        ));
        worker
            .action(Action::Discard(After::Quit, worker.tab.uncertain))
            .unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Proceed(77, After::Quit))
        ));
    }
    /// Without room on the profile's disk, opening a file and editing fail
    /// with the reason, and only those: open Tabs stay as they are and can be
    /// read, and everything works again once there is room.
    #[test]
    fn a_full_disk_refuses_only_what_needs_a_working_file() {
        /// While set, no disk space is left for working files.
        #[derive(Debug, Default)]
        struct Full(AtomicBool);
        impl document::FaultInjector for Full {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Reserve && self.0.load(Ordering::Acquire) {
                    return Err(std::io::ErrorKind::StorageFull.into());
                }
                Ok(())
            }
        }
        const REASON: &str = "insufficient working disk space";
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        std::fs::write(path("one.txt"), "first").unwrap();
        std::fs::write(path("two.txt"), "second").unwrap();
        let full = Arc::new(Full::default());
        let mut worker = coordinator(OpenOptions {
            faults: Some(full.clone()),
            ..OpenOptions::default()
        });
        worker.open_and_switch(&path("one.txt")).unwrap();
        let one = worker.tab.screen.tab.unwrap();

        full.0.store(true, Ordering::Release);
        let (events, seen) = mpsc::sync_channel(16);
        worker.events = events;
        assert!(worker.open_and_switch(&path("two.txt")).is_err());
        let failed: Vec<_> = seen
            .try_iter()
            .filter_map(|event| match event {
                Event::OpenFailed(message) => Some(message),
                _ => None,
            })
            .collect();
        assert!(
            matches!(failed.as_slice(), [message] if message.contains("two.txt") && message.contains(REASON)),
            "{failed:?}"
        );
        worker.switch_tab(one).unwrap();
        assert_eq!(contents(&mut worker), "first");
        let refused = worker.action(Action::Insert("!".into())).unwrap_err();
        assert!(refused.to_string().contains(REASON), "{refused}");
        assert_eq!(contents(&mut worker), "first");

        full.0.store(false, Ordering::Release);
        worker.action(Action::Insert("!".into())).unwrap();
        assert_eq!(contents(&mut worker), "!first");
        worker.action(Action::Save(None)).unwrap();
        saved(&mut worker);
        assert_eq!(std::fs::read(path("one.txt")).unwrap(), b"!first");
        worker.open_and_switch(&path("two.txt")).unwrap();
        assert_eq!(contents(&mut worker), "second");
    }

    /// Block publication or directory sync until the test has issued cancellation.
    #[derive(Debug)]
    pub(super) struct SaveGate {
        point: document::IoPoint,
        state: Mutex<(usize, bool)>,
        wake: std::sync::Condvar,
        block_on: usize,
        fail: bool,
    }

    impl SaveGate {
        /// Pause a successful save at publication until the test releases it.
        pub(super) fn pause_publication() -> Arc<Self> {
            Arc::new(Self {
                fail: false,
                ..Self::new(document::IoPoint::Publish, 1)
            })
        }

        /// Pause a save at publication until the test releases it, then fail
        /// it before anything is published.
        pub(super) fn fail_publication() -> Arc<Self> {
            Arc::new(Self::new(document::IoPoint::Publish, 1))
        }

        /// Pause a successful save after it has published, while it still
        /// holds the profile's file-save lock, until the test releases it.
        pub(super) fn pause_directory_sync() -> Arc<Self> {
            Arc::new(Self {
                fail: false,
                ..Self::new(document::IoPoint::DirectorySync, 1)
            })
        }

        fn new(point: document::IoPoint, block_on: usize) -> Self {
            Self {
                point,
                state: Mutex::new((0, false)),
                wake: std::sync::Condvar::new(),
                block_on,
                fail: true,
            }
        }

        pub(super) fn wait_until_blocked(&self) {
            let (state, _) = self
                .wake
                .wait_timeout_while(
                    self.state.lock().unwrap(),
                    Duration::from_secs(5),
                    |state| state.0 < self.block_on,
                )
                .unwrap();
            assert_eq!(state.0, self.block_on);
        }

        pub(super) fn release(&self) {
            self.state.lock().unwrap().1 = true;
            self.wake.notify_all();
        }

        fn release_after_cancellation(
            self: &Arc<Self>,
            cancellation: Cancellation,
        ) -> JoinHandle<()> {
            let gate = self.clone();
            thread::spawn(move || {
                let deadline = crate::test_support::deadline();
                while !cancellation.is_cancelled() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(1));
                }
                gate.release();
                assert!(
                    cancellation.is_cancelled(),
                    "save cancellation was never requested"
                );
            })
        }
    }

    impl document::FaultInjector for SaveGate {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point != self.point {
                return Ok(());
            }
            let mut state = self.state.lock().unwrap();
            state.0 += 1;
            self.wake.notify_all();
            let (_state, wait) = self
                .wake
                .wait_timeout_while(state, crate::test_support::timeout(), |state| {
                    state.0 == self.block_on && !state.1
                })
                .unwrap();
            assert!(!wait.timed_out(), "test never released the blocked save");
            if self.fail {
                Err(std::io::Error::other("injected save failure"))
            } else {
                Ok(())
            }
        }
    }

    /// Old displayed bytes cannot gain write authority for a newer peer revision.
    #[test]
    fn gated_peer_refresh_cannot_authorize_old_scratch_text() {
        use crate::recovery::{
            Id, Options,
            catalog::{
                TabKind,
                registry::{Change, NewTab, Registry, TabAuthority, TabChange},
            },
            profile::transact,
        };
        use std::io::Read;

        #[derive(Debug)]
        struct RestoreGate {
            armed: AtomicBool,
            gate: SaveGate,
        }
        impl document::FaultInjector for RestoreGate {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Read
                    && thread::current().name() == Some("ede-open")
                    && self.armed.swap(false, Ordering::AcqRel)
                {
                    return self.gate.check(point);
                }
                Ok(())
            }
        }
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut peer = Registry::open(options.clone()).unwrap();
        let session = peer.snapshot(None, None).unwrap().unwrap().session.id;
        let id = Id::fresh().unwrap();
        let scratch = |registry: &Registry, text: &str| {
            let mut doc = document::Document::new(OpenOptions::default()).unwrap();
            let cancel = Cancellation::default();
            doc.apply(
                doc.revision(),
                [document::Edit {
                    range: document::TextRange::new(0, 0).unwrap(),
                    text,
                }],
                &cancel,
            )
            .unwrap();
            registry
                .writer()
                .prepare(Some(&doc.snapshot().unwrap()), &cancel)
                .unwrap()
        };
        let base = scratch(&peer, "base");
        let revision = transact(
            &mut peer,
            Change::Tab(TabChange::Add {
                session,
                id,
                kind: NewTab::Scratch(base, Default::default()),
            }),
        )
        .unwrap();
        let at = TabAuthority::from(&peer.snapshot(Some(session), None).unwrap().unwrap().tabs[0]);
        let gate = Arc::new(RestoreGate {
            armed: AtomicBool::new(false),
            gate: SaveGate {
                fail: false,
                ..SaveGate::new(document::IoPoint::Read, 1)
            },
        });
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        local.shared = Some(shared::Shared::new(options).unwrap());
        local.attach_startup(false, None).unwrap();
        let wait = |local: &mut Coordinator, until: fn(&Coordinator) -> bool| {
            let deadline = crate::test_support::deadline();
            while !until(local) {
                local.poll_shared().unwrap();
                local.poll_opens().unwrap();
                local.receive().unwrap();
                assert!(Instant::now() < deadline, "condition did not arrive");
                thread::sleep(Duration::from_millis(2));
            }
        };
        wait(&mut local, |local| local.tab.screen.document.is_some());
        assert_eq!(contents(&mut local), "base");
        gate.armed.store(true, Ordering::Release);
        let new = scratch(&peer, "peer");
        transact(
            &mut peer,
            Change::Tab(TabChange::Checkpoint {
                at,
                base: revision,
                object: Some(new),
                view: Default::default(),
            }),
        )
        .unwrap();
        wait(&mut local, |local| local.opening.is_some());
        gate.gate.wait_until_blocked();
        let edit = local.action(Action::Insert("local ".into()));
        gate.gate.release();
        wait(&mut local, |local| local.opening.is_none());
        if edit.is_err() {
            wait(&mut local, |local| {
                local.tab.screen.message == "Refreshed from session"
            });
            assert!(local.tab.screen.is_routine());
            assert_eq!(contents(&mut local), "peer");
            local.action(Action::Command(Command::Undo)).unwrap();
            assert_eq!(contents(&mut local), "base");
            local.action(Action::Command(Command::Redo)).unwrap();
            assert_eq!(contents(&mut local), "peer");
        }
        local.begin_shared_quit(1);
        wait(&mut local, |local| local.quit_ready);
        let snapshot = peer.snapshot(Some(session), None).unwrap().unwrap();
        let row = &snapshot.tabs[0];
        let TabKind::Scratch { content, .. } = row.kind else {
            panic!("expected scratch")
        };
        let mut file = peer
            .pin_scratch(TabAuthority::from(row), content)
            .unwrap()
            .0;
        let mut saved = String::new();
        file.read_to_string(&mut saved).unwrap();
        assert_eq!(
            saved, "peer",
            "peer's committed contents were overwritten; edit {edit:?}"
        );
        assert!(matches!(edit, Err(Error::Busy)));
    }

    /// The Close decision remains bound to the scratch version shown before the prompt.
    #[test]
    fn scratch_close_prompt_cannot_discard_a_later_peer_checkpoint() {
        use crate::recovery::{
            Options,
            catalog::{
                TabKind,
                registry::{Change, Registry, TabAuthority, TabChange},
            },
            profile::transact,
        };
        use std::io::Read;

        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(shared::Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local.action(Action::New).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        local.action(Action::Guard(After::Close(tab))).unwrap();

        let mut peer = Registry::open(options).unwrap();
        let row = peer.snapshot(None, None).unwrap().unwrap().tabs.remove(0);
        let at = TabAuthority::from(&row);
        let TabKind::Scratch { content: base, .. } = row.kind else {
            panic!("expected a scratch")
        };
        let mut document = document::Document::new(OpenOptions::default()).unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [document::Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: "new peer data",
                }],
                &cancel,
            )
            .unwrap();
        let object = peer
            .writer()
            .prepare(Some(&document.snapshot().unwrap()), &cancel)
            .unwrap();
        let content = transact(
            &mut peer,
            Change::Tab(TabChange::Checkpoint {
                at,
                base,
                object: Some(object),
                view: Default::default(),
            }),
        )
        .unwrap();

        // Reconciliation may finish while the original confirmation is still on screen.
        let deadline = crate::test_support::deadline();
        while local.tab.screen.message != "Refreshed from session" {
            local.poll_shared().unwrap();
            local.poll_opens().unwrap();
            local.receive().unwrap();
            assert!(Instant::now() < deadline, "peer refresh did not complete");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(local.tab.screen.is_routine());
        local
            .action(Action::Discard(After::Close(tab), None))
            .unwrap();
        let result = local.action(Action::RemoveTab(tab));
        assert!(
            matches!(result, Err(Error::Io(ref error)) if error.kind() == std::io::ErrorKind::AlreadyExists),
            "unexpected close result: {result:?}"
        );
        let mut bytes = String::new();
        peer.pin_scratch(at, content)
            .unwrap()
            .0
            .read_to_string(&mut bytes)
            .unwrap();
        assert_eq!(bytes, "new peer data");
        assert_eq!(contents(&mut local), "new peer data");
    }

    /// A failed release keeps the exact Save As token available to its next retry.
    #[test]
    fn failed_save_as_release_does_not_strand_the_destination() {
        use crate::recovery::{
            Options,
            catalog::registry::{Change, NewTab, Registry, TabChange},
            profile::transact,
        };

        for close_clean_tab in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let profile = directory.path().join("state");
            let options = Options {
                root: profile.clone(),
                ..Default::default()
            };
            let destination = directory.path().join("first.txt");
            let gate = Arc::new(SaveGate::new(document::IoPoint::Publish, 1));
            let mut worker = coordinator(OpenOptions {
                faults: Some(gate.clone()),
                ..Default::default()
            });
            worker.shared = Some(shared::Shared::new(options.clone()).unwrap());
            worker.attach_startup(false, None).unwrap();
            let original = directory.path().join("original.txt");
            if close_clean_tab {
                std::fs::write(&original, b"kept").unwrap();
                worker.open_and_switch(&original).unwrap();
            } else {
                worker.action(Action::New).unwrap();
                worker.action(Action::Insert("kept".into())).unwrap();
            }
            worker
                .action(Action::Save(Some(destination.clone())))
                .unwrap();
            gate.wait_until_blocked();

            let instance = std::fs::read_dir(profile.join("instances"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let state = instance.join("state");
            let backup = instance.join("original-state");
            std::fs::rename(&state, &backup).unwrap();
            std::fs::create_dir(&state).unwrap();
            gate.release();
            saved(&mut worker);
            assert!(
                worker
                    .tab
                    .screen
                    .message
                    .contains("reservation release pending")
            );
            std::fs::remove_dir(&state).unwrap();
            std::fs::rename(&backup, &state).unwrap();

            if close_clean_tab {
                let tab = worker.tab.screen.tab.unwrap();
                worker.action(Action::Guard(After::Close(tab))).unwrap();
                worker.action(Action::RemoveTab(tab)).unwrap();
                assert_eq!(std::fs::read(&original).unwrap(), b"kept");
            } else {
                worker
                    .action(Action::Save(Some(directory.path().join("second.txt"))))
                    .unwrap();
                saved(&mut worker);
                assert_eq!(contents(&mut worker), "kept");
            }
            assert!(!destination.exists());
            let mut peer = Registry::open(options).unwrap();
            let session = peer.snapshot(None, None).unwrap().unwrap().session.id;
            transact(
                &mut peer,
                Change::Tab(TabChange::Add {
                    session,
                    id: crate::recovery::Id::fresh().unwrap(),
                    kind: NewTab::Named(destination),
                }),
            )
            .unwrap();
        }
    }

    /// The named save owns the profile lock through acknowledgement of its published bytes.
    #[test]
    fn shared_profile_lock_covers_named_save_acknowledgement() {
        use nix::fcntl::{Flock, FlockArg};
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("state");
        let path = directory.path().join("report.txt");
        std::fs::write(&path, b"base").unwrap();
        let gate = Arc::new(SaveGate {
            fail: false,
            ..SaveGate::new(document::IoPoint::DirectorySync, 1)
        });
        let competing = Arc::new(SaveGate {
            fail: false,
            ..SaveGate::new(document::IoPoint::Publish, 1)
        });
        let launch = |faults: Option<Arc<dyn document::FaultInjector>>| {
            Editor::with_options(
                directory.path().to_path_buf(),
                crate::stream::Startup {
                    paths: vec![path.clone()],
                    ..Default::default()
                },
                crate::recovery::Store::open(crate::recovery::Options {
                    root: profile.clone(),
                    ..Default::default()
                })
                .unwrap(),
                None,
                None,
                OpenOptions {
                    faults,
                    ..Default::default()
                },
                WorkingFolder::default(),
            )
            .unwrap()
        };
        let mut first = launch(Some(gate.clone()));
        let mut second = launch(Some(competing.clone()));
        let wait_for = |editor: &Editor, predicate: fn(&Screen) -> bool| {
            let deadline = crate::test_support::deadline();
            while !editor.screen().is_some_and(|screen| predicate(&screen)) {
                assert!(
                    Instant::now() < deadline,
                    "editor did not reach expected state"
                );
                thread::sleep(Duration::from_millis(1));
            }
        };
        for (editor, text) in [(&mut first, "first "), (&mut second, "second ")] {
            wait_for(editor, |screen| {
                !screen.loading && screen.document.is_some()
            });
            assert!(editor.submit(Action::Insert(text.into())));
            wait_for(editor, |screen| screen.modified);
        }

        // Both saves have read the old bytes before the winner's rename.
        assert!(second.submit(Action::Save(None)));
        competing.wait_until_blocked();
        assert!(first.submit(Action::Save(None)));
        gate.wait_until_blocked();
        let lock = std::fs::File::open(profile.join("file-save.lock"));
        let held = lock.map(|file| {
            matches!(
                Flock::lock(file, FlockArg::LockExclusiveNonblock),
                Err((_, nix::errno::Errno::EWOULDBLOCK))
            )
        });
        competing.release();
        gate.release();

        let outcome = |editor: &Editor| loop {
            let event = editor
                .events
                .recv_timeout(crate::test_support::timeout())
                .unwrap();
            if let Event::Saved(_, result, _) = event {
                break result;
            }
        };
        assert_eq!(outcome(&first), SaveResult::Saved);
        assert!(matches!(outcome(&second), SaveResult::Conflict(_)));
        assert_eq!(std::fs::read(&path).unwrap(), b"first base");
        assert!(held.expect("the save worker must open the profile's file-save.lock"));
        first.shutdown().unwrap().join().unwrap();
        second.shutdown().unwrap().join().unwrap();
    }

    /// The retry publishes after an older warning was shown and needs its own acknowledgement.
    #[test]
    fn retry_uncertainty_requires_a_fresh_discard_acknowledgement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("destination");
        std::fs::write(&path, b"first").unwrap();
        let gate = Arc::new(SaveGate::new(document::IoPoint::DirectorySync, 2));
        let mut worker = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        });
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.open_and_switch(&path).unwrap();
        worker.action(Action::Insert("edit-".into())).unwrap();
        let first = directory.path().join("first-destination");
        worker.action(Action::Save(Some(first))).unwrap();
        saved(&mut worker);
        let first_job = worker.tab.uncertain.unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Saved(_, SaveResult::Uncertain, _))
        ));

        worker.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        assert_eq!(std::fs::read(&path).unwrap(), b"edit-first");
        let retry = &worker.saving.as_ref().unwrap().job;
        let retry_job = retry.id;
        let release = gate.release_after_cancellation(retry.cancellation());
        worker
            .action(Action::Discard(After::Quit, Some(first_job)))
            .unwrap();
        release.join().unwrap();
        saved(&mut worker);
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Saved(_, SaveResult::Uncertain, _))
        ));
        assert!(
            matches!(events.try_recv(), Ok(Event::Uncertain(_, After::Quit, job)) if job == retry_job)
        );
        worker
            .action(Action::Discard(After::Quit, Some(retry_job)))
            .unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Proceed(_, After::Quit))
        ));
    }

    /// A real save error can arrive during Discard or just before the worker takes it.
    #[test]
    fn discard_preserves_a_new_precommit_failure() {
        use crate::{
            app::{AppState, Modal},
            ui::LayoutSnapshot,
        };
        use ratatui::layout::Rect;

        for failure_already_polled in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("destination");
            std::fs::write(&path, b"before").unwrap();
            let gate = Arc::new(SaveGate::new(document::IoPoint::Publish, 1));
            let mut worker = coordinator(OpenOptions {
                faults: Some(gate.clone()),
                ..OpenOptions::default()
            });
            let (sender, events) = mpsc::sync_channel(16);
            worker.events = sender;
            worker.open_and_switch(&path).unwrap();
            worker.action(Action::Insert("edit-".into())).unwrap();
            worker.action(Action::Save(None)).unwrap();
            gate.wait_until_blocked();

            let mut app = AppState::new();
            app.update(worker.tab.screen.clone(), false);
            worker.active_sequence = 5;
            app.expect_guard(5);
            worker
                .action(Action::Guard(After::Close(worker.tab.screen.tab.unwrap())))
                .unwrap();
            app.event(events.try_recv().unwrap());
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 0);
            let _ = app.input(crate::input::Input::Command(Command::Tab), &layout);
            let _ = app.input(crate::input::Input::Command(Command::Tab), &layout);
            let Some(crate::app::Intent::Editor(discard)) =
                app.input(crate::input::Input::Command(Command::Newline), &layout)
            else {
                panic!("expected Discard");
            };
            assert!(matches!(discard, Action::Discard(After::Close(_), None)));
            worker.active_sequence = 6;
            app.expect_guard(6);
            if failure_already_polled {
                gate.release();
                saved(&mut worker);
                worker.action(discard).unwrap();
            } else {
                let release = gate
                    .release_after_cancellation(worker.saving.as_ref().unwrap().job.cancellation());
                worker.action(discard).unwrap();
                release.join().unwrap();
                saved(&mut worker);
            }

            let failure = events.try_recv().unwrap();
            assert!(matches!(failure, Event::Saved(_, SaveResult::Failed, _)));
            assert!(matches!(
                app.event(failure),
                Some(crate::app::Intent::Editor(Action::CancelGuard))
            ));
            worker.action(Action::CancelGuard).unwrap();
            for event in events.try_iter() {
                assert!(
                    app.event(event).is_none(),
                    "failure must remain visible before quitting"
                );
            }
            assert!(
                matches!(app.modal, Some(Modal::SaveError(message)) if message.contains("injected save failure"))
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"before");
            assert_eq!(contents(&mut worker), "edit-before");
        }
    }

    /// An active save sees runtime stop immediately, even before the coordinator can shut down storage.
    #[test]
    fn stopping_editor_cancels_save_before_waiting_for_storage() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("destination");
        std::fs::write(&path, b"before").unwrap();
        let gate = Arc::new(SaveGate {
            fail: false,
            ..SaveGate::new(document::IoPoint::Publish, 1)
        });
        let stop = Arc::new(AtomicBool::new(false));
        let service = StorageService::with_stop_flag(
            OpenOptions {
                faults: Some(gate.clone()),
                ..OpenOptions::default()
            },
            stop.clone(),
            None,
        )
        .unwrap();
        let (_, inbox) = mpsc::sync_channel(1);
        let (sender, _events) = mpsc::sync_channel(1);
        let mut worker = Coordinator::new(
            service,
            inbox,
            sender,
            Arc::new(Mutex::new(None)),
            stop.clone(),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker.open_and_switch(&path).unwrap();
        worker.action(Action::Insert("edit-".into())).unwrap();
        worker.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();
        stop.store(true, Ordering::Release);
        let cancelled_before_release = worker
            .saving
            .as_ref()
            .unwrap()
            .job
            .cancellation()
            .is_cancelled();
        gate.release();
        assert!(cancelled_before_release);
        let deadline = crate::test_support::deadline();
        let completion = loop {
            if let Some(completion) = worker.service.try_recv().unwrap() {
                break completion;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        };
        assert!(matches!(
            completion.result,
            Ok(Response::Saved(document::SaveReport {
                outcome: SaveOutcome::NotCommitted,
                error: Some(Error::Cancelled),
                ..
            }))
        ));
        worker.service.shutdown().wait().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"before");
    }

    /// Even failure to create a fallback buffer leaves a safe keyboard quit route.
    #[test]
    fn guard_can_quit_without_a_ready_document() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .service
            .close(worker.tab.screen.document.take().unwrap());
        worker.tab.info = None;
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.active_sequence = 3;
        worker.action(Action::Guard(After::Quit)).unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Guard(3, After::Quit, false))
        ));
    }
    /// Saving a guarded target that has already gone (closed or moved by a
    /// peer) has nothing to save, so the close or quit proceeds instead of
    /// waiting for a save that never starts.
    #[test]
    fn save_guard_for_a_vanished_tab_proceeds() {
        let mut worker = coordinator(OpenOptions::default());
        let (sender, events) = mpsc::sync_channel(16);
        worker.events = sender;
        worker.active_sequence = 5;
        let gone = TabId(999);
        worker
            .action(Action::SaveGuard(After::Close(gone), None))
            .unwrap();
        assert!(matches!(events.try_recv(), Ok(Event::CloseSkipped(5, id)) if id == gone));
        for after in [After::QuitTab(gone), After::CloseSession(gone)] {
            worker.action(Action::SaveGuard(after, None)).unwrap();
            assert!(
                matches!(events.try_recv(), Ok(Event::Proceed(5, answered)) if answered == after),
                "{after:?} is answered"
            );
        }
    }
    /// Reversing at EOF must move up even when preceding layouts were skipped.
    #[test]
    fn vertical_scroll_clamps_before_superseded_layout() {
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("a\nb\nc".into())).unwrap();
        worker.action(Action::Scroll(100, 0)).unwrap();
        assert_eq!(worker.tab.top, 2);
        worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel);
        worker.action(Action::Scroll(3, 0)).unwrap();
        worker.action(Action::Scroll(-3, 0)).unwrap();
        assert_eq!(worker.tab.top, 0);
        assert!(!scrolls_combine(3, 0, -3, 0));
        assert!(!scrolls_combine(0, 4, 0, -4));
        assert!(scrolls_combine(3, 0, 3, 0));
        assert!(scrolls_combine(0, -4, 0, -4));
        // The same ordering must hold horizontally even when no paint job ran.
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Insert("abcde".into())).unwrap();
        worker.action(Action::Scroll(0, 4)).unwrap();
        worker.action(Action::Scroll(0, 4)).unwrap();
        worker.action(Action::Scroll(0, -4)).unwrap();
        assert_eq!(worker.tab.left, 1);
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker
            .action(Action::Insert("a\nb\nc\nd\ne".into()))
            .unwrap();
        worker.action(Action::Scroll(100, 0)).unwrap();
        assert_eq!(worker.tab.top, 4);
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Insert("a\nb\nc".into())).unwrap();
        worker.action(Action::Scroll(-3, 0)).unwrap();
        assert_eq!(worker.tab.top, 0);
    }
    /// Typing while the window is too small to draw the document (the editor
    /// is told of no rows or columns) keeps the view in place, and the caret
    /// is revealed with the normal margins once there is room again: the
    /// caret's line is not pinned to the top row, and text left of the caret
    /// on a line that fits stays visible.
    #[test]
    fn edits_without_rows_reveal_the_caret_once_the_window_is_drawable() {
        let mut worker = coordinator(OpenOptions::default());
        let size = |worker: &mut Coordinator, width: u16, height: u16, generation: u64| {
            worker
                .action(Action::Size {
                    width,
                    height,
                    generation,
                    search_cover: 0,
                    numbers: false,
                })
                .unwrap();
        };
        size(&mut worker, 80, 10, 1);
        worker
            .action(Action::Insert("1\n2\n3\n4\nfifth line".into()))
            .unwrap();
        assert_eq!((worker.tab.top, worker.tab.left), (0, 0));
        size(&mut worker, 0, 0, 2);
        worker.action(Action::Insert("!".into())).unwrap();
        assert_eq!(contents(&mut worker), "1\n2\n3\n4\nfifth line!");
        assert_eq!(
            (worker.tab.top, worker.tab.left),
            (0, 0),
            "an edit with no rows moved the view"
        );
        size(&mut worker, 80, 10, 3);
        assert_eq!((worker.tab.top, worker.tab.left), (0, 0));

        // A caret off screen while there are no rows is revealed on return.
        size(&mut worker, 80, 2, 4);
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        assert_eq!(worker.tab.top, 0);
        size(&mut worker, 0, 0, 5);
        worker
            .action(Action::Command(Command::Move(Movement::Finish, false)))
            .unwrap();
        size(&mut worker, 80, 2, 6);
        assert_eq!(
            (worker.tab.top, worker.tab.left),
            (3, 0),
            "the caret was not revealed once there were rows"
        );
    }
    /// A deferred reveal survives a drawable layout that is superseded or
    /// fails: the next layout that completes still reveals the caret. A
    /// quick series of resizes back from a too-small window cancels the
    /// first drawable layout, and the caret must not stay off screen.
    #[test]
    fn a_deferred_reveal_survives_a_cancelled_or_failed_layout() {
        #[derive(Debug, Default)]
        struct Fault(AtomicBool);
        impl document::FaultInjector for Fault {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Read && self.0.load(Ordering::Acquire) {
                    Err(std::io::Error::other("layout read failed"))
                } else {
                    Ok(())
                }
            }
        }
        let fault = Arc::new(Fault::default());
        let mut worker = coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        let size = |worker: &mut Coordinator, width: u16, height: u16, generation: u64| {
            worker.action(Action::Size {
                width,
                height,
                generation,
                search_cover: 0,
                numbers: false,
            })
        };
        size(&mut worker, 80, 2, 1).unwrap();
        worker
            .action(Action::Insert("1\n2\n3\n4\n5".into()))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        assert_eq!(worker.tab.top, 0);

        // The caret moves to the end while there are no rows.
        size(&mut worker, 0, 0, 2).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Finish, false)))
            .unwrap();
        assert_eq!(worker.tab.reveal_pending, Reveal::Caret);

        // The first drawable layout is superseded by a newer layout epoch.
        let next = worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1;
        size(&mut worker, 80, 2, 3).unwrap();
        assert!(
            worker.tab.screen.view.is_none(),
            "the layout was not cancelled"
        );
        assert!(
            worker.tab.reveal_pending == Reveal::Caret,
            "a cancelled layout dropped the deferred reveal"
        );
        assert_eq!(worker.tab.top, 0);
        worker.layout_epoch = next;

        // The next one fails to read the document.
        fault.0.store(true, Ordering::Release);
        assert!(
            size(&mut worker, 80, 2, 4).is_err(),
            "the layout did not fail"
        );
        fault.0.store(false, Ordering::Release);
        assert!(
            worker.tab.reveal_pending == Reveal::Caret,
            "a failed layout dropped the deferred reveal"
        );

        size(&mut worker, 80, 2, 5).unwrap();
        assert_eq!(worker.tab.reveal_pending, Reveal::None);
        assert_eq!(
            (worker.tab.top, worker.tab.left),
            (3, 0),
            "the caret was not revealed by the first completed layout"
        );
    }
    /// A10: closing the Go To prompt resizes the editor, which supersedes the
    /// Go To layout before it finishes. The reveal it asked for must carry
    /// to the next layout instead of leaving the caret off screen.
    #[test]
    fn a_superseded_go_to_still_reveals_its_line() {
        let mut worker = coordinator(OpenOptions::default());
        let size = |worker: &mut Coordinator, generation: u64| {
            worker.action(Action::Size {
                width: 80,
                height: 12,
                generation,
                search_cover: 0,
                numbers: false,
            })
        };
        size(&mut worker, 1).unwrap();
        let text = (1..=201).map(|n| format!("line {n}\n")).collect::<String>();
        worker.action(Action::Insert(text)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        assert_eq!(worker.tab.top, 0);

        // The Go To layout is superseded by a newer layout epoch.
        let next = worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1;
        worker
            .action(Action::GoTo(crate::go_to::Target {
                line: crate::go_to::Line::At(149),
                cell: crate::go_to::Cell::At(0),
            }))
            .unwrap();
        assert!(
            worker.tab.screen.view.is_none(),
            "the layout was not cancelled"
        );
        worker.layout_epoch = next;
        // The resize that closing the prompt causes lays out again.
        size(&mut worker, 2).unwrap();
        let top = worker.tab.top;
        assert!(
            (top..top + 12).contains(&149),
            "line 150 is off screen: top is line {}",
            top + 1
        );
    }
    /// A10, second path: opening a Find result in an unopened file moves
    /// the caret with `go_to_line`; a layout superseded before it finishes
    /// still reveals the match line on the next layout, with the minimal
    /// reveal caret moves use.
    #[test]
    fn a_superseded_find_result_reveal_carries_to_the_next_layout() {
        let mut worker = coordinator(OpenOptions::default());
        let size = |worker: &mut Coordinator, generation: u64| {
            worker.action(Action::Size {
                width: 80,
                height: 12,
                generation,
                search_cover: 0,
                numbers: false,
            })
        };
        size(&mut worker, 1).unwrap();
        let text = (1..=201)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        worker.action(Action::Insert(text)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let next = worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1;
        worker.go_to_line(149).unwrap();
        assert!(
            worker.tab.screen.view.is_none(),
            "the layout was not cancelled"
        );
        worker.layout_epoch = next;
        size(&mut worker, 2).unwrap();
        assert_eq!(worker.tab.top, 149 - 11, "minimal reveal: the bottom row");
    }

    /// Submit a Go To field as the prompt would.
    fn go_to(worker: &mut Coordinator, field: &str) {
        let target = crate::go_to::parse(field).unwrap();
        worker.action(Action::GoTo(target)).unwrap();
    }

    /// The caret's zero-based line and cell, and the view's top line.
    fn caret(worker: &Coordinator) -> (u64, u64, u64) {
        let view = worker.tab.screen.view.as_ref().expect("a view");
        (view.line, view.column, view.top)
    }

    /// B3: Go To leaves context rows. A target below lands about 80% down,
    /// one above about 20% down, a visible one does not scroll, the end
    /// clamps to the last screenful, and an expanded Find window's rows do
    /// not count.
    #[test]
    fn go_to_places_targets_with_context() {
        let mut worker = coordinator(OpenOptions::default());
        let size = |worker: &mut Coordinator, cover: u16| {
            worker.action(Action::Size {
                width: 80,
                height: 12,
                generation: 1,
                search_cover: cover,
                numbers: false,
            })
        };
        size(&mut worker, 0).unwrap();
        let text = (1..=201)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        worker.action(Action::Insert(text)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        // H = 12, m = (11 + 2) / 5 = 2.
        go_to(&mut worker, "150");
        assert_eq!(caret(&worker), (149, 0, 140), "below: row 9");
        go_to(&mut worker, "11");
        assert_eq!(caret(&worker), (10, 0, 8), "above: row 2");
        go_to(&mut worker, "15");
        assert_eq!(caret(&worker), (14, 0, 8), "visible: no scroll");
        go_to(&mut worker, "201");
        assert_eq!(caret(&worker), (200, 0, 189), "the end shows no empty rows");
        go_to(&mut worker, "1");
        assert_eq!(caret(&worker), (0, 0, 0), "the start stops at line 1");
        // With Find covering 5 rows, H = 7 and m = 1: row 5.
        size(&mut worker, 5).unwrap();
        go_to(&mut worker, "100");
        assert_eq!(caret(&worker), (99, 0, 94));
    }

    /// B1: a signed line without a cell keeps the column across a shorter
    /// line and returns to it; named cells clamp to the line and clear the
    /// kept column; a wide character's trailing cell lands before it.
    #[test]
    fn go_to_keeps_columns_and_clamps_cells() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Insert(
                "abcdefghijklmnop\nab\nabcdefghijklmnop\na界b".into(),
            ))
            .unwrap();
        go_to(&mut worker, "1:13");
        assert_eq!((caret(&worker).0, caret(&worker).1), (0, 12));
        go_to(&mut worker, "+1");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (1, 2),
            "short line: its end"
        );
        go_to(&mut worker, "+1");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (2, 12),
            "the kept column returns"
        );
        worker
            .action(Action::Command(Command::Move(Movement::Up, false)))
            .unwrap();
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (1, 2),
            "Up keeps it too"
        );
        go_to(&mut worker, ":+100");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (1, 2),
            "past the end: the end"
        );
        go_to(&mut worker, ":-100");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (1, 0),
            "before cell 1: cell 1"
        );
        go_to(&mut worker, "+2:3");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (3, 1),
            "inside 界: its start"
        );
        go_to(&mut worker, "-1");
        assert_eq!(
            (caret(&worker).0, caret(&worker).1),
            (2, 1),
            "named cells clear the kept column"
        );
    }

    /// A8/B1: a line that went out of range by the time the editor sees it
    /// moves to the nearest line and says why, instead of failing with
    /// `Invalid text range` (which 0.3.0 showed in a Details dialog).
    #[test]
    fn go_to_out_of_range_clamps_with_a_message() {
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("a\nb\nc".into())).unwrap();
        go_to(&mut worker, "500");
        assert_eq!(caret(&worker).0, 2);
        assert_eq!(worker.tab.screen.message, "Last line is 3");
        go_to(&mut worker, "-9");
        assert_eq!(caret(&worker).0, 0);
        assert_eq!(worker.tab.screen.message, "First line is 1");
        go_to(&mut worker, "+9");
        assert_eq!(caret(&worker).0, 2);
        assert_eq!(worker.tab.screen.message, "Last line is 3");
    }

    /// A caret that is not in the text would fail every view, and with it all that the
    /// user does. It comes back into the text, whatever has put it there.
    #[test]
    fn a_caret_outside_of_the_text_comes_back() {
        let mut worker = coordinator(OpenOptions::default());
        worker.action(Action::Insert("a\nä".into())).unwrap();
        for (wrong, right) in [(99, 4), (3, 2)] {
            let at = |caret| Position {
                caret,
                anchor: caret,
            };
            worker.tab.screen.position = at(wrong);
            worker.tab.screen.extra = [at(0)].into();
            worker.layout(true).unwrap();
            assert_eq!(worker.tab.screen.position, at(right), "from {wrong}");
            assert!(worker.tab.screen.extra.is_empty());
            assert!(worker.tab.screen.view.is_some());
        }
        // One that is in the text stays, with its selection.
        let selected = Position {
            caret: 2,
            anchor: 0,
        };
        worker.tab.screen.position = selected;
        worker.layout(true).unwrap();
        assert_eq!(worker.tab.screen.position, selected);
    }

    /// B3: a wheel scroll between a superseded Go To layout and the next
    /// layout wins: it drops the reveal the Go To still owed.
    #[test]
    fn a_scroll_drops_a_superseded_reveal() {
        let mut worker = coordinator(OpenOptions::default());
        worker
            .action(Action::Size {
                width: 80,
                height: 12,
                generation: 1,
                search_cover: 0,
                numbers: false,
            })
            .unwrap();
        let text = (1..=201)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        worker.action(Action::Insert(text)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let next = worker.view_cancel.layout.fetch_add(1, Ordering::AcqRel) + 1;
        go_to(&mut worker, "150");
        assert!(
            worker.tab.screen.view.is_none(),
            "the layout was not cancelled"
        );
        worker.layout_epoch = next;
        worker.action(Action::Scroll(3, 0)).unwrap();
        assert_eq!(worker.tab.top, 3);
        assert_eq!(worker.tab.reveal_pending, Reveal::None);
    }

    /// A read failure after commit blocks later edits until caret/history reconciliation succeeds.
    #[test]
    fn committed_edit_recovers_history_after_read_failure() {
        #[derive(Debug, Default)]
        struct Fault(AtomicBool);
        impl document::FaultInjector for Fault {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Read && self.0.load(Ordering::Acquire) {
                    Err(std::io::Error::other("caret read failed"))
                } else {
                    Ok(())
                }
            }
        }
        let fault = Arc::new(Fault::default());
        let mut worker = coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        worker.action(Action::Insert("ab".into())).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let before = worker.tab.screen.position;
        // Inject at the acknowledged-commit boundary, independently of storage's
        // own pre-commit read checks. The following caret lookup must be retriable.
        let response = worker
            .call(Request::Replace {
                document: worker.document().unwrap(),
                expected: worker.tab.info.as_ref().unwrap().revision,
                range: TextRange::new(0, 0).unwrap(),
                text: "X".into(),
            })
            .unwrap();
        assert!(matches!(response, Response::Changed { .. }));
        worker.tab.screen.view = None;
        worker.tab.pending_edit = Some(CommittedEdit {
            known: false,
            before: before.into(),
            endpoints: vec![1],
            primary: 0,
            history_pruned: 0,
        });
        fault.0.store(true, Ordering::Release);
        assert!(
            worker
                .action(Action::Insert("must not commit".into()))
                .is_err()
        );
        assert!(worker.tab.pending_edit.is_some());
        assert_eq!(worker.tab.undo_views.undoable(), 1);
        let mut settings = crate::settings::Values::default();
        settings.set(crate::settings::Scalar::Timeout, Some(20));
        worker
            .action(Action::ApplySettings(settings, Default::default(), 42))
            .unwrap();
        assert_eq!(worker.settings_generation, 42);
        assert!(
            worker.tab.pending_edit.is_some(),
            "settings must not reconcile the caret"
        );
        fault.0.store(false, Ordering::Release);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut worker), "ab");
        assert_eq!(worker.tab.screen.position, before);
        assert!(worker.tab.pending_edit.is_none());
        worker.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(contents(&mut worker), "Xab");
        assert_eq!(worker.tab.screen.position.caret, 1);
        assert_eq!(worker.tab.undo_views.undoable(), 2);
    }
    /// Document-start movement does not scan a long offscreen prefix just to compute its old column.
    #[test]
    fn document_start_does_not_scan_the_old_long_line() {
        #[derive(Debug, Default)]
        struct Reads {
            count: AtomicUsize,
            limited: AtomicBool,
        }
        impl document::FaultInjector for Reads {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Read
                    && self.limited.load(Ordering::Acquire)
                    && self.count.fetch_add(1, Ordering::AcqRel) >= 4
                {
                    return Err(std::io::Error::other("unexpected long prefix scan"));
                }
                Ok(())
            }
        }
        let fault = Arc::new(Reads::default());
        let mut worker = coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        worker.action(Action::Insert("x".repeat(2 << 20))).unwrap();
        worker.cache = Checkpoints::default();
        fault.limited.store(true, Ordering::Release);
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        assert_eq!(worker.tab.screen.position.caret, 0);
        assert!(fault.count.load(Ordering::Acquire) <= 4);
    }

    /// Compare mixed Unicode editing/navigation/history against an independent contiguous model.
    #[test]
    fn mixed_edit_sequences_match_contiguous_model() {
        use unicode_segmentation::UnicodeSegmentation;
        let mut worker = coordinator(OpenOptions::default());
        let mut text = String::new();
        let mut position = Position::default();
        let mut undo = Vec::new();
        let mut redo = Vec::new();
        let pieces = [
            "a", "界", "\r", "\n", "e", "\u{301}", "🇺", "🇸", "\u{200d}", "👩", "\t",
        ];
        let mut seed = 0x537a_93b8_u64;
        for step in 0..300 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let boundaries: Vec<_> = text
                .grapheme_indices(true)
                .map(|(byte, _)| byte as u64)
                .chain(std::iter::once(text.len() as u64))
                .collect();
            let kind = (seed >> 32) % 16;
            let action = match kind {
                0..=7 => Action::Insert(pieces[(seed as usize) % pieces.len()].into()),
                8 => Action::Command(Command::Backspace),
                9 => Action::Command(Command::Delete),
                10..=12 => Action::Command(Command::Move(
                    if kind == 10 {
                        Movement::Left
                    } else {
                        Movement::Right
                    },
                    seed & 1 != 0,
                )),
                13 => Action::Command(Command::SelectAll),
                14 => Action::Command(Command::Undo),
                _ => Action::Command(Command::Redo),
            };
            match &action {
                Action::Insert(_) | Action::Command(Command::Backspace | Command::Delete) => {
                    let before = (text.clone(), position);
                    let mut range = position.selection();
                    let inserted = if let Action::Insert(value) = &action {
                        value.as_str()
                    } else {
                        if range.is_empty() {
                            if matches!(action, Action::Command(Command::Backspace)) {
                                range.start = boundaries
                                    .iter()
                                    .copied()
                                    .rfind(|b| *b < range.start)
                                    .unwrap_or(0);
                            } else {
                                range.end = boundaries
                                    .iter()
                                    .copied()
                                    .find(|b| *b > range.end)
                                    .unwrap_or(text.len() as u64);
                            }
                        }
                        ""
                    };
                    text.replace_range(range.start as usize..range.end as usize, inserted);
                    if text != before.0 {
                        let endpoint = range.start + inserted.len() as u64;
                        let caret = text
                            .grapheme_indices(true)
                            .map(|(b, _)| b as u64)
                            .chain(std::iter::once(text.len() as u64))
                            .find(|b| *b >= endpoint)
                            .unwrap();
                        position.move_to(caret, false);
                        undo.push((before, (text.clone(), position)));
                        redo.clear();
                    }
                }
                Action::Command(Command::Move(direction, extend)) => {
                    let range = position.selection();
                    let caret = if !extend && !range.is_empty() {
                        if *direction == Movement::Left {
                            range.start
                        } else {
                            range.end
                        }
                    } else if *direction == Movement::Left {
                        boundaries
                            .iter()
                            .copied()
                            .rfind(|b| *b < position.caret)
                            .unwrap_or(0)
                    } else {
                        boundaries
                            .iter()
                            .copied()
                            .find(|b| *b > position.caret)
                            .unwrap_or(text.len() as u64)
                    };
                    position.move_to(caret, *extend);
                }
                Action::Command(Command::SelectAll) => {
                    position = Position {
                        anchor: 0,
                        caret: text.len() as u64,
                    }
                }
                Action::Command(Command::Undo) => {
                    if let Some(entry) = undo.pop() {
                        (text, position) = entry.0.clone();
                        redo.push(entry);
                    }
                }
                Action::Command(Command::Redo) => {
                    if let Some(entry) = redo.pop() {
                        (text, position) = entry.1.clone();
                        undo.push(entry);
                    }
                }
                _ => unreachable!(),
            }
            worker.action(action).unwrap();
            assert_eq!(contents(&mut worker), text, "step {step}");
            assert_eq!(worker.tab.screen.position, position, "step {step}");
        }
    }
    /// Measure managed resources and UI incorporation separately from terminal transport.
    #[test]
    #[ignore = "resource benchmark: run explicitly with EDE_RESOURCE_MIB"]
    fn interactive_resource_and_incorporation_measurements() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        use std::{fs::File, io::Write, os::unix::fs::MetadataExt};
        /// Sum filesystem-reported allocated blocks, including indexes/history and bitmap files.
        fn blocks(path: &std::path::Path) -> u64 {
            std::fs::read_dir(path)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let metadata = entry.metadata().unwrap();
                    if metadata.is_dir() {
                        blocks(&entry.path())
                    } else {
                        metadata.blocks() * 512
                    }
                })
                .sum()
        }
        let mib: u64 = std::env::var("EDE_RESOURCE_MIB")
            .unwrap_or_else(|_| "64".into())
            .parse()
            .unwrap();
        let selected = std::env::var("EDE_BENCH_CORPUS").ok();
        for corpus in ["ordinary", "dense", "long", "unicode"] {
            if selected.as_deref().is_some_and(|name| name != corpus) {
                continue;
            }
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("input");
            let working = directory.path().join("working");
            std::fs::create_dir(&working).unwrap();
            let pattern = match corpus {
                "ordinary" => {
                    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef012\n"
                        .to_owned()
                }
                "dense" => "x\n".into(),
                "long" => "x".into(),
                _ => "aé".repeat(120) + "\n",
            };
            let block = pattern.repeat((64 << 10) / pattern.len());
            let mut file = File::create(&path).unwrap();
            let mut remaining = mib * (1 << 20);
            while remaining > 0 {
                let count = block.floor_char_boundary(remaining.min(block.len() as u64) as usize);
                if count == 0 {
                    break;
                }
                file.write_all(&block.as_bytes()[..count]).unwrap();
                remaining -= count as u64;
            }
            file.sync_all().unwrap();
            let mut worker = coordinator(OpenOptions {
                working_directory: Some(working.clone()),
                ..OpenOptions::default()
            });
            worker.add_new().unwrap();
            worker.open_and_switch(&path).unwrap();
            worker.summarize();
            let (width, height) = if corpus == "unicode" {
                (240, 82)
            } else {
                (80, 24)
            };
            worker
                .action(Action::Size {
                    width,
                    height: height - 2,
                    generation: 7,
                    search_cover: 0,
                    numbers: false,
                })
                .unwrap();
            let mut app = crate::app::AppState::new();
            let layout =
                crate::ui::LayoutSnapshot::for_app(Rect::new(0, 0, width, height), &app, 7);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut incorporation = Vec::new();
            let mut routing = Vec::new();
            let mut frames = Vec::new();
            app.update(worker.tab.screen.clone(), false);
            for _ in 0..40 {
                let input = crate::input::Input::Text("Z".into());
                let now = Instant::now();
                let Some(crate::app::Intent::Editor(action)) = app.input(input, &layout) else {
                    panic!("expected ordered edit");
                };
                routing.push(now.elapsed().as_secs_f64() * 1000.0);
                worker.begin();
                worker.action(action).unwrap();
                let screen = worker.tab.screen.clone();
                let now = Instant::now();
                app.update(screen, false);
                app.sync_layout(&layout);
                incorporation.push(now.elapsed().as_secs_f64() * 1000.0);
                let now = Instant::now();
                terminal
                    .draw(|frame| crate::ui::render(frame, &app, &layout))
                    .unwrap();
                frames.push(now.elapsed().as_secs_f64() * 1000.0);
            }
            let Response::Stats { revision, usage } = worker
                .call(Request::Stats(worker.document().unwrap()))
                .unwrap()
            else {
                panic!("expected usage");
            };
            assert_eq!(revision, worker.tab.info.as_ref().unwrap().revision);
            assert!(usage.cache_bytes <= (96 << 20));
            assert!(usage.cache_high_water_bytes <= (96 << 20));
            assert!(usage.buffer_high_water_bytes <= (32 << 20));
            assert!(worker.layouts.high_water() <= (6 << 20));
            incorporation.sort_by(f64::total_cmp);
            routing.sort_by(f64::total_cmp);
            frames.sort_by(f64::total_cmp);
            eprintln!(
                "managed corpus={corpus} MiB={mib} cache_bytes={} cache_high_water={} buffer_high_water={} layout_charge_high_water={} working_text_bytes={} working_metadata_bytes={} working_allocated_blocks_bytes={} samples=40 reducer_max_ms={:.3} incorporation_p95_ms={:.3} incorporation_max_ms={:.3} frame_cpu_p95_ms={:.3} frame_cpu_max_ms={:.3}",
                usage.cache_bytes,
                usage.cache_high_water_bytes,
                usage.buffer_high_water_bytes,
                worker.layouts.high_water(),
                usage.text_bytes,
                usage.metadata_bytes,
                blocks(&working),
                routing[39],
                incorporation[38],
                incorporation[39],
                frames[38],
                frames[39]
            );
            assert!(incorporation[39] < 2.0, "UI incorporation exceeded 2 ms");
        }
    }
}

#[cfg(test)]
mod ordering_tests {
    use super::*;
    use std::io::Read;
    /// A detached bridge lets tests hold its input queue full without timing races.
    pub(super) fn bridge() -> (Editor, Receiver<Envelope>) {
        let (sender, inbox) = mpsc::sync_channel(256);
        let (_, events) = mpsc::sync_channel(16);
        (
            Editor {
                sender: Some(sender),
                events,
                screen: Arc::new(Mutex::new(None)),
                stop: Arc::new(AtomicBool::new(false)),
                activity: Arc::new(Mutex::new(Cancellation::default())),
                view_cancel: Arc::new(ViewControl::default()),
                used: Arc::new(QueueBudget::default()),
                paste_slot: Arc::new(Mutex::new(None)),
                sequence: 0,
                worker: None,
            },
            inbox,
        )
    }
    /// The queue holds as many tab switches with thousands of tabs as with one,
    /// and each is input for every tab.
    #[test]
    fn the_queue_has_room_for_as_many_switches_with_thousands_of_tabs() {
        let (mut editor, inbox) = bridge();
        let targets = (0..10_000).map(|n| (TabId(n), Arc::default()));
        *editor.view_cancel.targets.lock().unwrap() = Arc::new(targets.collect());
        for _ in 0..256 {
            assert!(editor.submit(Action::CycleTab(false)));
        }
        let pending = |n: usize| {
            let targets = editor.view_cancel.targets.lock().unwrap();
            targets[n].1.pending.load(Ordering::Acquire)
        };
        assert_eq!((pending(0), pending(9_999)), (256, 256));
        while inbox.try_recv().is_ok() {}
        assert_eq!((pending(0), pending(9_999)), (0, 0));
    }

    /// All admitted interactions remain owned on overload; cancellation reaches a queued paste.
    #[test]
    fn queue_overload_and_queued_paste_cancellation() {
        let (mut editor, inbox) = bridge();
        for _ in 0..256 {
            assert!(editor.submit(Action::Insert("x".into())));
        }
        assert!(!editor.submit(Action::Insert("lost".into())));
        assert_eq!(editor.sequence, 256);
        for _ in 0..256 {
            drop(inbox.recv().unwrap());
        }
        assert_eq!(editor.used.entries.load(Ordering::Acquire), 0);
        assert_eq!(editor.used.bytes.load(Ordering::Acquire), 0);
        let mut full = String::with_capacity((1 << 20) - Action::Insert(String::new()).bytes());
        full.push('x');
        assert!(editor.submit(Action::Insert(full)));
        assert_eq!(editor.used.bytes.load(Ordering::Acquire), 1 << 20);
        assert!(!editor.submit(Action::ClearSelection));
        drop(inbox.recv().unwrap());
        let mut spool = Spool::temporary();
        spool.append(b"cancel this").unwrap();
        assert!(editor.submit(Action::Paste(Arc::new(spool))));
        editor.cancel();
        let envelope = inbox.recv().unwrap();
        assert!(envelope.paste_cancel.as_ref().unwrap().is_cancelled());
        let (_, receiver) = mpsc::sync_channel(256);
        let (events, _) = mpsc::sync_channel(16);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker.add_new().unwrap();
        worker.cancel = envelope.paste_cancel.clone().unwrap();
        assert!(matches!(
            worker.action(envelope.action.clone()),
            Err(Error::Cancelled)
        ));
        assert_eq!(worker.snapshot().unwrap().len(), 0);
        assert_eq!(worker.tab.undo_views.undoable(), 0);
    }
    /// Cancel reaches Open before execution; a later admitted replacement remains usable.
    #[test]
    fn cancellation_reaches_a_queued_open() {
        let (mut editor, inbox) = bridge();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("new");
        std::fs::write(&path, "replacement").unwrap();
        assert!(editor.submit(Action::Open(path)));
        editor.cancel();
        assert!(editor.submit(Action::New));
        let (events, _) = mpsc::sync_channel(16);
        let (_, receiver) = mpsc::sync_channel(256);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker.add_new().unwrap();
        let original = worker.tab.screen.document;
        let open = inbox.recv().unwrap();
        worker.begin_envelope(&open);
        assert!(matches!(
            worker.action(open.action.clone()),
            Err(Error::Cancelled)
        ));
        assert_eq!(worker.tab.screen.document, original);
        let new = inbox.recv().unwrap();
        worker.begin_envelope(&new);
        worker.action(new.action.clone()).unwrap();
        assert_ne!(worker.tab.screen.document, original);
    }
    /// A coordinator sharing `editor`'s cancellation state, as the worker does.
    fn view_worker(editor: &Editor) -> Coordinator {
        let (events, _) = mpsc::sync_channel(64);
        let (_, receiver) = mpsc::sync_channel(256);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            editor.stop.clone(),
            editor.activity.clone(),
            editor.view_cancel.clone(),
        );
        worker.begin();
        worker
    }

    /// Run every admitted action in order, as the worker loop does.
    fn run_admitted(worker: &mut Coordinator, inbox: &Receiver<Envelope>) {
        while let Ok(envelope) = inbox.try_recv() {
            worker.begin_envelope(&envelope);
            worker.action(envelope.action.clone()).unwrap();
        }
    }

    /// An action admitted after a resize cancels the resize's layout. When the
    /// action leaves the active tab unchanged, the tab is laid out again rather
    /// than left without a view (blank until the next input).
    #[test]
    fn actions_after_a_resize_keep_the_active_view() {
        type Case = fn(&[TabId]) -> Vec<Action>;
        let cases: [(&str, usize, Case); 6] = [
            ("remove an inactive tab", 2, |ids| {
                vec![Action::RemoveTab(ids[1])]
            }),
            ("remove, then guard the next batch target", 3, |ids| {
                vec![
                    Action::RemoveTab(ids[1]),
                    Action::Guard(After::Close(ids[2])),
                ]
            }),
            ("switch to the active tab", 2, |ids| {
                vec![Action::Switch(ids[0])]
            }),
            ("cycle a single tab", 1, |_| vec![Action::CycleTab(false)]),
            ("guard, then cancel", 2, |ids| {
                vec![Action::Guard(After::Close(ids[1])), Action::CancelGuard]
            }),
            ("remove a missing tab", 1, |_| {
                vec![Action::RemoveTab(TabId(999))]
            }),
        ];
        for (name, tabs, actions) in cases {
            let (mut editor, inbox) = bridge();
            let mut worker = view_worker(&editor);
            for _ in 0..tabs {
                worker.add_new().unwrap();
            }
            let ids: Vec<_> = worker.tabs.iter().map(|tab| tab.id).collect();
            worker.action(Action::Switch(ids[0])).unwrap();
            assert!(editor.submit(Action::Size {
                width: 40,
                height: 6,
                generation: 5,
                search_cover: 0,
                numbers: false,
            }));
            for action in actions(&ids) {
                assert!(editor.submit(action), "{name}: admitted");
            }
            run_admitted(&mut worker, &inbox);
            assert_eq!(worker.tab.screen.tab, Some(ids[0]), "{name}: active tab");
            let view = worker.tab.screen.view.as_ref();
            assert_eq!(view.map(|view| view.generation), Some(5), "{name}: view");
        }
    }

    /// A later resize preserves ordered navigation, while a guard cancels a not-yet-started seek.
    #[test]
    fn view_generations_cancel_future_reads_without_losing_navigation() {
        let (mut editor, inbox) = bridge();
        let (events, _) = mpsc::sync_channel(16);
        let (_, receiver) = mpsc::sync_channel(256);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            editor.stop.clone(),
            editor.activity.clone(),
            editor.view_cancel.clone(),
        );
        worker.begin();
        worker.add_new().unwrap();
        worker.action(Action::Insert("abc".into())).unwrap();
        assert!(editor.submit(Action::GoTo(crate::go_to::Target {
            line: crate::go_to::Line::At(0),
            cell: crate::go_to::Cell::At(1)
        })));
        let seek = inbox.recv().unwrap();
        assert!(editor.submit(Action::Size {
            width: 40,
            height: 6,
            generation: 2,
            search_cover: 0,
            numbers: false,
        }));
        worker.begin_envelope(&seek);
        worker.action(seek.action.clone()).unwrap();
        assert_eq!(worker.tab.screen.position.caret, 1);
        assert!(worker.tab.screen.view.is_none());
        let size = inbox.recv().unwrap();
        worker.begin_envelope(&size);
        worker.action(size.action.clone()).unwrap();
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().generation, 2);
        assert!(editor.submit(Action::GoTo(crate::go_to::Target {
            line: crate::go_to::Line::At(0),
            cell: crate::go_to::Cell::At(3)
        })));
        let seek = inbox.recv().unwrap();
        assert!(editor.submit(Action::Guard(After::Quit)));
        worker.begin_envelope(&seek);
        assert!(matches!(
            worker.action(seek.action.clone()),
            Err(Error::Cancelled)
        ));
        assert_eq!(worker.tab.screen.position.caret, 1);
        // Explicit cancellation delivered before a read token is constructed also persists.
        worker.begin();
        editor.cancel();
        assert!(matches!(
            worker.movement(Movement::Right, false),
            Err(Error::Cancelled)
        ));
    }
    /// A13: Down, Down and a relative Go To queued before the editor runs
    /// any of them resolve in order: the Go To counts from the caret the
    /// Down keys produced, not from where the window last saw it.
    #[test]
    fn queued_input_before_a_relative_go_to_resolves_in_order() {
        let (mut editor, inbox) = bridge();
        let (events, _) = mpsc::sync_channel(16);
        let (_, receiver) = mpsc::sync_channel(256);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            editor.stop.clone(),
            editor.activity.clone(),
            editor.view_cancel.clone(),
        );
        worker.begin();
        worker.add_new().unwrap();
        let text = (1..=30)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        worker.action(Action::Insert(text)).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        // The window submits all three before the editor takes the first.
        for action in [
            Action::Command(Command::Move(Movement::Down, false)),
            Action::Command(Command::Move(Movement::Down, false)),
            Action::GoTo(crate::go_to::parse("+5").unwrap()),
        ] {
            assert!(editor.submit(action));
        }
        for _ in 0..3 {
            let envelope = inbox.recv().unwrap();
            worker.begin_envelope(&envelope);
            worker.action(envelope.action.clone()).unwrap();
        }
        let view = worker.tab.screen.view.as_ref().unwrap();
        assert_eq!(view.line, 7, "two lines down, then five more");
    }

    /// A7: gutter gestures select whole lines: a press selects its line,
    /// a drag below or above selects from the pressed line through the
    /// hovered one, and an extension keeps the anchor's line whole.
    #[test]
    fn gutter_gestures_select_whole_lines() {
        let mut worker = crate::editor::tests::coordinator(OpenOptions::default());
        worker
            .action(Action::Size {
                width: 80,
                height: 10,
                generation: 0,
                search_cover: 0,
                numbers: true,
            })
            .unwrap();
        worker
            .action(Action::Insert("aa\nbbb\ncccc\ndd".into()))
            .unwrap();
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().gutter, 4);
        let document = worker.document().unwrap();
        let hit = |worker: &mut Coordinator, caret: u64, start: bool| {
            let revision = worker.tab.info.as_ref().unwrap().revision;
            worker
                .action(Action::Hit {
                    caret,
                    extend: !start,
                    generation: 0,
                    document,
                    revision,
                    top: worker.tab.top,
                    left: worker.tab.left,
                    gesture: PointerGesture::Lines { press: 9, start },
                })
                .unwrap();
            worker.tab.screen.position
        };
        // Line 2 ("bbb") spans 3..6.
        assert_eq!(
            hit(&mut worker, 6, true),
            Position {
                anchor: 3,
                caret: 6
            }
        );
        // Drag down onto line 3 (7..11): from line 2's start to line 3's end.
        assert_eq!(
            hit(&mut worker, 11, false),
            Position {
                anchor: 3,
                caret: 11
            }
        );
        // Drag up onto line 1 (0..2): from line 1's start to line 2's end.
        assert_eq!(
            hit(&mut worker, 2, false),
            Position {
                anchor: 6,
                caret: 0
            }
        );
        // Back down onto line 4 (12..14): the anchor's line stays whole.
        assert_eq!(
            hit(&mut worker, 14, false),
            Position {
                anchor: 3,
                caret: 14
            }
        );
        // A continuation from another press is ignored.
        let revision = worker.tab.info.as_ref().unwrap().revision;
        worker
            .action(Action::Hit {
                caret: 0,
                extend: true,
                generation: 0,
                document,
                revision,
                top: worker.tab.top,
                left: worker.tab.left,
                gesture: PointerGesture::Lines {
                    press: 8,
                    start: false,
                },
            })
            .unwrap();
        assert_eq!(
            worker.tab.screen.position,
            Position {
                anchor: 3,
                caret: 14
            }
        );
    }

    /// A2: when the gutter appears or widens, a caret that was visible near
    /// the right edge stays visible without vertical scrolling.
    #[test]
    fn a_widening_gutter_keeps_a_visible_caret_in_view() {
        let mut worker = crate::editor::tests::coordinator(OpenOptions::default());
        let size = |worker: &mut Coordinator, numbers: bool| {
            worker
                .action(Action::Size {
                    width: 30,
                    height: 5,
                    generation: 0,
                    search_cover: 0,
                    numbers,
                })
                .unwrap();
        };
        size(&mut worker, false);
        worker.action(Action::Insert("x".repeat(29))).unwrap();
        let view = worker.tab.screen.view.as_ref().unwrap();
        assert_eq!((view.left, view.cursor), (0, Some((29, 0))));
        size(&mut worker, true);
        let view = worker.tab.screen.view.as_ref().unwrap();
        assert_eq!(view.gutter, 4);
        assert_eq!(view.top, 0);
        assert_eq!(
            view.cursor,
            Some((25, 0)),
            "the caret stays in the 26 text columns"
        );
        assert_eq!(view.left, 4);
    }

    /// Stale cell maps cannot move a caret after edits, and vertical movement retains a preferred cell.
    #[test]
    fn stale_hits_and_preferred_columns() {
        let (_, receiver) = mpsc::sync_channel(256);
        let (events, _) = mpsc::sync_channel(16);
        let mut worker = Coordinator::new(
            StorageService::new(OpenOptions::default()).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker.add_new().unwrap();
        worker
            .action(Action::Insert("ab\t界xx\nx\nab\t界xx".into()))
            .unwrap();
        let old = worker.tab.info.as_ref().unwrap().revision;
        let document = worker.document().unwrap();
        worker.action(Action::Insert("!".into())).unwrap();
        let position = worker.tab.screen.position;
        worker
            .action(Action::Hit {
                caret: 0,
                extend: false,
                generation: 0,
                document,
                revision: old,
                top: worker.tab.top,
                left: worker.tab.left,
                gesture: PointerGesture::Press(1),
            })
            .unwrap();
        assert_eq!(worker.tab.screen.position, position);
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        for _ in 0..4 {
            worker
                .action(Action::Command(Command::Move(Movement::Right, false)))
                .unwrap();
        }
        worker
            .action(Action::Command(Command::Move(Movement::Down, false)))
            .unwrap();
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().column, 1);
        worker
            .action(Action::Command(Command::Move(Movement::Down, false)))
            .unwrap();
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().column, 6);
        worker
            .action(Action::Command(Command::Move(Movement::Home, false)))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Up, false)))
            .unwrap();
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().column, 0);
    }
    /// A failed cut must retain both document text and the previous clipboard, including selection.
    #[test]
    fn failed_cut_preserves_previous_clipboard() {
        #[derive(Debug, Default)]
        struct Fault(AtomicBool);
        impl document::FaultInjector for Fault {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point == document::IoPoint::Write && self.0.swap(false, Ordering::AcqRel) {
                    Err(std::io::Error::other("cut write failure"))
                } else {
                    Ok(())
                }
            }
        }
        let fault = Arc::new(Fault::default());
        let options = OpenOptions {
            faults: Some(fault.clone()),
            working_directory: Some(std::env::temp_dir()),
            ..OpenOptions::default()
        };
        let (_, receiver) = mpsc::sync_channel(256);
        let (events, _) = mpsc::sync_channel(16);
        let mut worker = Coordinator::new(
            StorageService::new(options).unwrap(),
            receiver,
            events,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Cancellation::default())),
            Arc::new(ViewControl::default()),
        );
        worker.begin();
        worker.add_new().unwrap();
        worker
            .action(Action::Insert("old clipboard".into()))
            .unwrap();
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        worker.action(Action::Command(Command::Copy)).unwrap();
        worker
            .action(Action::Insert("new selection".into()))
            .unwrap();
        worker.action(Action::Command(Command::SelectAll)).unwrap();
        let position = worker.tab.screen.position;
        fault.0.store(true, Ordering::Release);
        assert!(worker.action(Action::Command(Command::Cut)).is_err());
        assert_eq!(worker.tab.screen.position, position);
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 64)
                .unwrap()
                .text(),
            "new selection"
        );
        let mut clipboard = String::new();
        worker
            .clipboard
            .as_ref()
            .unwrap()
            .reader()
            .read_to_string(&mut clipboard)
            .unwrap();
        assert_eq!(clipboard, "old clipboard");
    }
}

/// Hold a full queue until the test explicitly releases one entry.
#[cfg(test)]
pub(crate) fn saturated_input_queue() -> (Editor, impl FnMut()) {
    let (mut editor, inbox) = ordering_tests::bridge();
    for _ in 0..256 {
        assert!(editor.submit(Action::ClearSelection));
    }
    (editor, move || drop(inbox.try_recv().unwrap()))
}

#[cfg(test)]
mod search_tests {
    //! Coordinator acceptance tests run through the same actions as the terminal.
    use super::*;
    use crate::search::Query;
    use std::time::{Duration, Instant};

    /// Pump only live background handles until the bounded search finishes.
    fn settle(worker: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while worker.search.busy() {
            assert!(Instant::now() < deadline, "search did not settle");
            assert!(worker.poll_background());
            thread::yield_now();
        }
    }

    /// Gate only the named search thread; foreground reads never wait on this hook.
    #[derive(Debug)]
    struct SearchGate {
        armed: AtomicBool,
        fail: AtomicBool,
        name: &'static str,
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }

    #[derive(Debug)]
    struct CleanupGate {
        armed: AtomicBool,
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }
    impl document::FaultInjector for CleanupGate {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::Cleanup && self.armed.swap(false, Ordering::AcqRel) {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            Ok(())
        }
    }

    /// Use the real bridge and event loop so a blocked coordinator cannot falsely pass.
    #[test]
    fn retired_generation_cleanup_never_blocks_foreground_editing() {
        let (entered, reached) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let options = OpenOptions {
            faults: Some(Arc::new(CleanupGate {
                armed: AtomicBool::new(true),
                entered,
                release: Mutex::new(gate),
            })),
            ..OpenOptions::default()
        };
        let mut worker = super::tests::coordinator(options);
        let (sender, inbox) = mpsc::sync_channel(256);
        let (events, receiver) = mpsc::sync_channel(16);
        worker.inbox = inbox;
        worker.events = events;
        let mut editor = Editor {
            sender: Some(sender),
            events: receiver,
            screen: worker.output.clone(),
            stop: worker.stop.clone(),
            activity: worker.activity.clone(),
            view_cancel: worker.view_cancel.clone(),
            used: Arc::new(QueueBudget::default()),
            paste_slot: Arc::new(Mutex::new(None)),
            sequence: 0,
            worker: None,
        };
        editor.worker = Some(thread::spawn(move || {
            worker.run(PathBuf::new(), crate::stream::Startup::default())
        }));
        let deadline = crate::test_support::deadline();
        while editor.screen().is_none_or(|screen| screen.loading) {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(editor.submit(Action::Insert("one".into())));
        assert!(editor.submit(Action::Search(request(search::Operation::ReplaceAll))));
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        assert!(editor.submit(Action::Insert("!".into())));
        let sequence = editor.sequence();
        let deadline = crate::test_support::deadline();
        let responsive = loop {
            if let Some(screen) = editor.screen()
                && screen.acknowledged >= sequence
                && screen.view.is_some()
            {
                break screen.view.as_ref().is_some_and(|view| {
                    view.rows
                        .iter()
                        .flat_map(|row| &row.spans)
                        .any(|span| span.text.contains('!'))
                });
            }
            if Instant::now() >= deadline {
                break false;
            }
            thread::yield_now();
        };
        release.send(()).unwrap();
        editor.shutdown().unwrap().join().unwrap();
        assert!(
            responsive,
            "cleanup held the foreground coordinator until filesystem release"
        );
    }
    impl document::FaultInjector for SearchGate {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::Read
                && thread::current().name() == Some(self.name)
                && self.armed.swap(false, Ordering::AcqRel)
            {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                if self.fail.load(Ordering::Acquire) {
                    return Err(std::io::Error::other("test read failed"));
                }
            }
            Ok(())
        }
    }

    fn gated(name: &'static str) -> (Coordinator, Receiver<()>, SyncSender<()>) {
        let (worker, entered, release, _) = search_gate(name, true);
        (worker, entered, release)
    }

    fn search_gate(
        name: &'static str,
        armed: bool,
    ) -> (Coordinator, Receiver<()>, SyncSender<()>, Arc<SearchGate>) {
        let (entered, entered_rx) = mpsc::sync_channel(1);
        let (release, release_rx) = mpsc::sync_channel(1);
        let gate = Arc::new(SearchGate {
            armed: AtomicBool::new(armed),
            fail: AtomicBool::new(false),
            name,
            entered,
            release: Mutex::new(release_rx),
        });
        let options = OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        };
        (
            super::tests::coordinator(options),
            entered_rx,
            release,
            gate,
        )
    }

    fn request(operation: search::Operation) -> search::SearchRequest {
        search::SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "one".into(),
                ..Query::default()
            },
            replacement: "123456789".into(),
            all: false,
            operation,
            browse: false,
            expected: None,
            folder: None,
            count: None,
        }
    }

    /// A highlight pass cannot overwrite invalidation published after it first started.
    #[test]
    fn search_decoration_keeps_stale_notice_after_edit() {
        for (cancelled, read_failure) in [(false, false), (true, false), (false, true)] {
            let (mut worker, reached, release, gate) = search_gate("ede-search-scan", false);
            let (events, notices) = mpsc::sync_channel(16);
            worker.events = events;
            worker.action(Action::Insert("one one".into())).unwrap();
            let mut find = request(search::Operation::First);
            find.browse = true;
            worker.action(Action::Search(find)).unwrap();
            settle(&mut worker);
            assert_eq!(worker.search.status.rows.live, 2);
            gate.armed.store(true, Ordering::Release);
            worker
                .action(Action::Size {
                    width: 71,
                    height: 20,
                    generation: 1,
                    search_cover: 0,
                    numbers: false,
                })
                .unwrap();
            worker.poll_background();
            worker.poll_background();
            reached
                .recv_timeout(crate::test_support::timeout())
                .unwrap();
            worker.action(Action::Insert("x".into())).unwrap();
            worker.poll_background();
            assert_eq!(worker.search.status.rows.live, 0);
            assert!(worker.search.status.message.contains("stale"));
            if cancelled {
                worker.action(Action::CancelSearch).unwrap();
            }
            gate.fail.store(read_failure, Ordering::Release);
            release.send(()).unwrap();
            settle(&mut worker);
            assert_eq!(worker.search.status.rows.live, 0);
            assert!(
                worker.search.status.message.contains("stale"),
                "{}",
                worker.search.status.message
            );
            assert_eq!(notices.try_iter().any(|event| matches!(event, Event::Failure(text) if text.contains("test read failed"))), read_failure);
        }
    }

    /// A completed scan must respect a newer focus choice or an outstanding submission.
    #[test]
    fn find_completion_respects_newer_focus_and_submissions() {
        use crate::{
            app::{AppState, search::OPTIONS},
            input::Input,
            ui::{Control, LayoutSnapshot},
        };
        use ratatui::layout::Rect;

        let (mut worker, reached, release) = gated("ede-search-scan");
        worker.action(Action::Insert("one one one".into())).unwrap();
        worker.publish();
        let mut app = AppState::new();
        app.update(worker.tab.screen.clone(), false);
        let layout = |app: &AppState| LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), app, 1);
        app.input(Input::Command(Command::Find), &layout(&app));
        let mut find = request(search::Operation::First);
        find.browse = true;
        app.expect_find_focus(1);
        worker.active_sequence = 1;
        worker.action(Action::Search(find.clone())).unwrap();
        worker.poll_background();
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        app.input(
            Input::Command(Command::Move(Movement::Down, false)),
            &layout(&app),
        );
        release.send(()).unwrap();
        settle(&mut worker);
        worker.publish();
        let first = worker.tab.screen.clone();
        assert_eq!(first.search.find_submission, Some(1));
        app.update(first.clone(), false);
        assert_eq!(app.focus, Some(Control::Search(OPTIONS)));

        let mut replace = request(search::Operation::ReplaceNext);
        replace.replacement.clear();
        replace.browse = true;
        worker.action(Action::Search(replace)).unwrap();
        settle(&mut worker);
        app.input(Input::Command(Command::Find), &layout(&app));
        app.expect_find_focus(2);
        app.update(first, false);
        assert_eq!(app.focus, Some(Control::Search(0)));
        worker.active_sequence = 2;
        worker.action(Action::Search(find)).unwrap();
        settle(&mut worker);
        worker.publish();
        app.update(worker.tab.screen.clone(), false);
        assert_eq!(app.focus, Some(Control::Search(0)));
        let compact = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 2);
        let Some(crate::app::Intent::Editor(page)) = app.tick(Duration::ZERO, &compact) else {
            panic!("compact form did not request the first live selection");
        };
        worker.action(page).unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.current.is_none() {
            worker.poll_background();
            assert!(Instant::now() < deadline, "result page did not settle");
            thread::yield_now();
        }
        worker.publish();
        app.update(worker.tab.screen.clone(), false);
        assert_eq!(app.focus, Some(Control::SearchList));
        assert_eq!(
            app.screen.search.rows.current,
            Some(0),
            "a new Find lists live matches only (F10), so the first row is live"
        );
    }

    /// A later replacement may not edit the previous match while a chosen row is unresolved.
    #[test]
    fn pending_result_selection_cannot_replace_previous_match() {
        let (mut worker, reached, release) = gated("ede-search-page");
        worker.add_new().unwrap();
        worker.action(Action::Insert("one one".into())).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let mut find = request(search::Operation::Next);
        find.browse = true;
        worker.action(Action::Search(find)).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.current.as_ref().unwrap().range, 0..3);
        let generation = worker.search.status.rows.generation;
        let navigation = worker
            .view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        worker
            .action(Action::SearchPage(search::results::PageRequest {
                generation,
                start: 0,
                jump: Some(1),
                navigation: Some(navigation),
            }))
            .unwrap();
        worker.poll_background();
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker
            .view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel);
        let mut replace = request(search::Operation::ReplaceNext);
        replace.browse = true;
        replace.expected = Some((generation, 1));
        let result = worker.action(Action::Search(replace));
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "one one");
        assert!(matches!(result, Err(Error::StaleRevision)));
    }

    /// A folded no-op stays live while a changed occurrence also gets a receipt.
    #[test]
    fn replacement_feedback_records_only_actual_changes_and_clears_on_undo() {
        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker.action(Action::Insert("one ONE one".into())).unwrap();
        let mut replace = request(search::Operation::ReplaceAll);
        replace.browse = true;
        replace.query.match_case = false;
        replace.replacement = "one".into();
        worker.action(Action::Search(replace)).unwrap();
        settle(&mut worker);
        let rows = &worker.search.status.rows;
        assert_eq!((rows.count, rows.live), (4, 3));
        worker
            .action(Action::SearchPage(search::results::PageRequest {
                generation: rows.generation,
                start: 0,
                jump: None,
                navigation: None,
            }))
            .unwrap();
        let deadline = crate::test_support::deadline();
        while worker.search.status.rows.page.is_empty() {
            assert!(Instant::now() < deadline, "replacement page did not arrive");
            worker.poll_background();
            thread::yield_now();
        }
        let mut changed = worker
            .search
            .status
            .rows
            .page
            .iter()
            .filter(|row| row.change.is_some());
        let receipt = changed.next().unwrap();
        assert_eq!(
            (receipt.column, receipt.matched.as_str(), receipt.change),
            (5, "ONE", Some("Replaced"))
        );
        assert!(changed.next().is_none());
        worker.action(Action::Command(Command::Undo)).unwrap();
        worker.poll_background();
        assert_eq!(super::tests::contents(&mut worker), "one ONE one");
        assert_eq!(worker.search.status.rows.count, 0);
    }

    /// Cancelling automatic navigation retains the replacement already acknowledged.
    #[test]
    fn replace_next_followup_cancellation_retains_committed_counts() {
        let (entered, reached) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let fault = Arc::new(SearchGate {
            fail: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            name: "ede-search-scan",
            entered,
            release: Mutex::new(gate),
        });
        let mut worker = super::tests::coordinator(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        });
        worker.action(Action::Insert("one".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        settle(&mut worker);
        fault.armed.store(true, Ordering::Release);
        worker
            .action(Action::Search(request(search::Operation::ReplaceNext)))
            .unwrap();
        let deadline = crate::test_support::deadline();
        loop {
            worker.poll_background();
            if reached.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        worker.action(Action::CancelSearch).unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "123456789");
        assert_eq!(worker.search.status.processed, 1);
        assert_eq!(worker.search.status.changed, 1);
        assert!(
            worker
                .search
                .status
                .message
                .contains("1 processed; 1 changed")
        );
        assert_eq!(
            worker.search.status.replacement_ack.as_ref().unwrap().count,
            1
        );
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.processed, 0);
        assert!(worker.search.status.replacement_ack.is_none());
    }

    /// Run the actual coordinator loop with its nonblocking terminal-side bridge.
    fn live_editor(options: OpenOptions) -> Editor {
        let mut worker = super::tests::coordinator(options);
        let (sender, inbox) = mpsc::sync_channel(256);
        let (events, receiver) = mpsc::sync_channel(16);
        worker.inbox = inbox;
        worker.events = events;
        let mut editor = Editor {
            sender: Some(sender),
            events: receiver,
            screen: worker.output.clone(),
            stop: worker.stop.clone(),
            activity: worker.activity.clone(),
            view_cancel: worker.view_cancel.clone(),
            used: Arc::new(QueueBudget::default()),
            paste_slot: Arc::new(Mutex::new(None)),
            sequence: 0,
            worker: None,
        };
        editor.worker = Some(thread::spawn(move || {
            worker.run(PathBuf::new(), crate::stream::Startup::default())
        }));
        let deadline = crate::test_support::deadline();
        while editor.screen().is_none_or(|s| s.loading) {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        editor
    }

    #[derive(Debug)]
    struct CommitGate {
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }
    impl document::FaultInjector for CommitGate {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::EditCommitted {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            Ok(())
        }
    }

    /// Cancel and Close admitted after commit must reconcile its count and dirty text.
    #[test]
    fn cancellation_and_close_after_commit_count_once_and_preserve_newer_input() {
        let (entered, reached) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let mut editor = live_editor(OpenOptions {
            faults: Some(Arc::new(CommitGate {
                entered,
                release: Mutex::new(gate),
            })),
            ..OpenOptions::default()
        });
        assert!(editor.submit(Action::Insert("one".into())));
        assert!(editor.submit(Action::Search(request(search::Operation::ReplaceAll))));
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        assert!(editor.submit(Action::CancelSearch));
        assert!(editor.submit(Action::Command(Command::Move(Movement::End, false))));
        assert!(editor.submit(Action::Insert("!".into())));
        let tab = editor.screen().unwrap().tab.unwrap();
        assert!(editor.submit(Action::Guard(After::Close(tab))));
        let sequence = editor.sequence();
        release.send(()).unwrap();
        let deadline = crate::test_support::deadline();
        let screen = loop {
            if let Some(screen) = editor.screen()
                && screen.acknowledged >= sequence
            {
                break screen;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert_eq!(screen.search.processed, 1);
        assert_eq!(screen.search.changed, 1);
        assert!(
            matches!(editor.events.recv_timeout(crate::test_support::timeout()), Ok(Event::Guard(_, After::Close(id), true)) if id == tab)
        );
        assert!(editor.submit(Action::CancelGuard));
        assert!(editor.submit(Action::Command(Command::Move(Movement::End, false))));
        let sequence = editor.sequence();
        let deadline = crate::test_support::deadline();
        loop {
            if let Some(screen) = editor.screen()
                && screen.acknowledged >= sequence
                && let Some(view) = &screen.view
            {
                let text: String = view.rows[0].spans.iter().map(|s| s.text.as_str()).collect();
                assert_eq!(text, "123456789!");
                break;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        editor.shutdown().unwrap().join().unwrap();
    }

    /// Repeated private batches reclaim obsolete storage without another ordinary edit.
    #[test]
    fn repeated_replacements_reclaim_storage_and_preserve_undo() {
        let mut options = OpenOptions::default();
        options.limits.undo_transactions = 1;
        options.limits.undo_bytes = 128 << 10;
        let mut worker = super::tests::coordinator(options);
        worker.add_new().unwrap();
        worker.action(Action::Insert("A".repeat(64 << 10))).unwrap();
        for index in 0..40 {
            let (before, after) = if index % 2 == 0 {
                ("A", "B")
            } else {
                ("B", "A")
            };
            let mut request = request(search::Operation::ReplaceAll);
            request.query.literal = before.repeat(4096);
            request.replacement = after.repeat(4096);
            worker.action(Action::Search(request)).unwrap();
            settle(&mut worker);
            assert_eq!(worker.search.status.processed, 16);
        }
        let document = worker.document().unwrap();
        let Response::Stats { usage, .. } = worker.call(Request::Stats(document)).unwrap() else {
            panic!("expected storage usage");
        };
        assert!(
            usage.text_bytes < 2 << 20,
            "obsolete batches retained: {usage:?}"
        );
        assert!(usage.buffer_high_water_bytes <= 32 << 20);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(
            worker
                .snapshot()
                .unwrap()
                .read_window(ByteOffset(0), 4)
                .unwrap()
                .text(),
            "BBBB"
        );
    }

    /// A blocked private cleanup leaves foreground edits and newer search dispatch usable.
    #[test]
    fn editing_and_new_search_cancel_gated_maintenance() {
        let (mut worker, entered, release) = gated("ede-search-maintain");
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".repeat(1024))).unwrap();
        // Force reclamation admission; production queues it only when storage reports garbage.
        let tab = worker.tab.screen.tab.unwrap();
        worker.tab.info.as_mut().unwrap().compaction_pending = true;
        worker.search.queue_maintenance(tab);
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker.action(Action::Insert("!".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 1024);
        assert_eq!(worker.snapshot().unwrap().len(), 3073);
        assert!(worker.search.status.current.is_some());
    }

    /// A newly installed disk revision revokes both navigation and staged old replacements.
    #[test]
    fn external_refresh_revokes_gated_search_and_replacement() {
        for (operation, name) in [
            (search::Operation::Next, "ede-search-scan"),
            (search::Operation::ReplaceAll, "ede-search-plan"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("named");
            std::fs::write(&path, "one").unwrap();
            let (mut worker, entered, release) = gated(name);
            worker.open_and_switch(&path).unwrap();
            let tab = worker.tab.screen.tab.unwrap();
            let document = worker.document().unwrap();
            worker.action(Action::Search(request(operation))).unwrap();
            worker.poll_background();
            entered
                .recv_timeout(crate::test_support::timeout())
                .unwrap();
            std::fs::write(&path, "external").unwrap();
            let Response::RefreshTask(task) =
                worker.call(Request::PrepareRefresh(document)).unwrap()
            else {
                panic!("expected refresh task");
            };
            let prepared = task.run(&Cancellation::default()).unwrap();
            worker.install_refresh(tab, document, prepared).unwrap();
            release.send(()).unwrap();
            settle(&mut worker);
            assert_eq!(super::tests::contents(&mut worker), "external");
            assert_eq!(worker.search.status.processed, 0);
            assert!(worker.search.status.current.is_none());
            worker.action(Action::Command(Command::Undo)).unwrap();
            assert_eq!(super::tests::contents(&mut worker), "one");
        }
    }

    /// A search over many tabs has bounded reports and survives repeated cancellation.
    #[test]
    fn many_tabs_and_repeated_cancellation_stay_within_shared_budget() {
        const TABS: usize = 150;
        let mut worker = super::tests::coordinator(OpenOptions::default());
        for index in 0..TABS {
            if index != 0 {
                worker.add_new().unwrap();
            }
            worker.action(Action::Insert("one".into())).unwrap();
        }
        let mut request = request(search::Operation::ReplaceAll);
        request.all = true;
        request.browse = true;
        worker.action(Action::Search(request.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.processed, TABS as u64);
        assert_eq!(worker.search.status.changed, TABS);
        assert_eq!(worker.search.status.outcomes.len(), TABS);
        assert_eq!(worker.search.status.rows.count, TABS as u64);
        assert!(!worker.search.status.rows.feedback_incomplete);
        worker.summarize();
        let active = worker.tab.screen.tab.unwrap();
        assert!(
            worker
                .summaries
                .iter()
                .all(|tab| { tab.id == active || tab.parked_cursor == Some((0, 9)) })
        );
        request.operation = search::Operation::Next;
        request.query.literal = request.replacement.clone();
        for _ in 0..20 {
            worker.action(Action::Search(request.clone())).unwrap();
            worker.poll_background();
            worker.action(Action::CancelSearch).unwrap();
            settle(&mut worker);
            assert!(!worker.search.status.busy);
            assert!(worker.search.status.outcomes.len() <= TABS);
        }
        worker.action(Action::Search(request)).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), TABS as u64);
        assert_eq!(worker.search.status.rows.live, TABS as u64);
        let document = worker.document().unwrap();
        let Response::Stats { usage, .. } = worker.call(Request::Stats(document)).unwrap() else {
            panic!("expected storage usage");
        };
        assert!(usage.buffer_high_water_bytes <= 32 << 20, "{usage:?}");
        assert!(usage.cache_high_water_bytes <= 96 << 20, "{usage:?}");
    }

    #[test]
    fn edit_during_gated_planning_survives_stale_publication() {
        let (mut worker, entered, release) = gated("ede-search-plan");
        worker.add_new().unwrap();
        worker.action(Action::Insert("one one".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        worker.action(Action::Insert("new ".into())).unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "new one one");
        assert_eq!(worker.search.status.processed, 0);
        assert!(worker.search.status.message.contains("revision changed"));
    }

    #[test]
    fn replacement_maps_latest_view_after_gated_planning() {
        let (mut worker, entered, release) = gated("ede-search-plan");
        worker.add_new().unwrap();
        worker
            .action(Action::Insert("one\nabc\none".into()))
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Finish, false)))
            .unwrap();
        worker.action(Action::Scroll(1, 0)).unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(
            super::tests::contents(&mut worker),
            "123456789\nabc\n123456789"
        );
        assert_eq!(worker.tab.screen.position.caret, 23);
        assert_eq!(worker.tab.top, 1);
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(worker.tab.screen.position.caret, 11);
    }

    #[test]
    fn cancellation_after_scan_cannot_install_navigation() {
        let (mut worker, entered, release) = gated("ede-search-scan");
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let first = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        let second = worker.tab.screen.tab.unwrap();
        let mut search = request(search::Operation::Next);
        search.all = true;
        worker.action(Action::Search(search)).unwrap();
        let deadline = crate::test_support::deadline();
        loop {
            if entered.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "scan never reached the gate");
            worker.poll_background();
            thread::yield_now();
        }
        worker.action(Action::CancelSearch).unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(worker.tab.screen.tab, Some(second));
        assert_ne!(first, second);
        assert!(worker.search.status.current.is_none());
    }

    #[test]
    fn no_op_continuation_releases_previous_search_reservation() {
        let mut options = OpenOptions::default();
        options.limits.buffer_bytes = 12 << 20;
        let mut worker = super::tests::coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let mut search = request(search::Operation::Next);
        search.replacement = "one".into();
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        search.operation = search::Operation::ReplaceNext;
        worker.action(Action::Search(search)).unwrap();
        settle(&mut worker);
        assert!(worker.search.status.current.is_none());
        assert!(worker.search.status.message.ends_with("No further matches"));
        assert_eq!(worker.search.status.processed, 1);
        assert_eq!(worker.search.status.changed, 0);
        assert_eq!(super::tests::contents(&mut worker), "one");
    }

    #[test]
    fn read_only_retained_history_is_searchable_and_skipped_by_replacement() {
        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker.action(Action::Insert("one".into())).unwrap();
        worker.tab.capability = crate::search::Capability::ReadOnly;
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 1);
        assert!(matches!(
            worker.action(Action::Search(request(search::Operation::ReplaceAll))),
            Err(Error::ReadOnly)
        ));
        let mut replace = request(search::Operation::ReplaceAll);
        replace.all = true;
        worker.action(Action::Search(replace)).unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "one");
        assert!(
            worker
                .search
                .status
                .outcomes
                .iter()
                .any(|o| o.message.contains("read-only"))
        );
        worker.tab.capability = crate::search::Capability::Editable;
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "123456789");
    }

    #[test]
    fn all_open_navigation_wraps_and_automatic_replacement_continuation_does_not() {
        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker.action(Action::Insert("one A".into())).unwrap();
        let a = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("one B".into())).unwrap();
        let b = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("one C".into())).unwrap();
        let c = worker.tab.screen.tab.unwrap();
        worker.switch_tab(b).unwrap();
        let mut search = request(search::Operation::Next);
        search.all = true;
        search.replacement = "one".into();
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.current.as_ref().unwrap().tab, c);
        worker.summarize();
        let parked = worker.summaries.iter().find(|tab| tab.id == b).unwrap();
        assert_eq!(parked.parked_cursor, Some((0, 5)));
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.current.as_ref().unwrap().tab, a);
        assert!(worker.search.status.message.contains("Wrapped"));
        search.operation = search::Operation::Previous;
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.current.as_ref().unwrap().tab, c);
        search.operation = search::Operation::ReplaceNext;
        worker.action(Action::Search(search)).unwrap();
        settle(&mut worker);
        assert!(worker.search.status.current.is_none());
        assert!(worker.search.status.message.ends_with("No further matches"));
        assert_eq!(worker.tab.screen.tab, Some(c));
        assert_eq!(
            worker.search.status.replacement_ack.as_ref().unwrap().tab,
            c
        );
    }

    /// A10: a Find result opened in another tab, and Replace All over
    /// several tabs, leave one selection in a tab that held several. For a
    /// background tab this is the only thing that keeps carets off text
    /// that has just changed.
    #[test]
    fn search_into_another_tab_drops_its_other_carets() {
        use crate::text::Selections;
        let at = |anchor, caret| Position { anchor, caret };
        let setup = || {
            let mut worker = super::tests::coordinator(OpenOptions::default());
            worker.action(Action::Insert("first A".into())).unwrap();
            let a = worker.tab.screen.tab.unwrap();
            worker.add_new().unwrap();
            worker
                .action(Action::Insert("x one B one y".into()))
                .unwrap();
            let b = worker.tab.screen.tab.unwrap();
            let (set, _) = Selections::normalized(&[at(0, 1), at(6, 7), at(12, 13)], 1);
            worker.tab.set_selections(set);
            worker.switch_tab(a).unwrap();
            assert_eq!(worker.state(b).unwrap().selections().len(), 3);
            (worker, a, b)
        };
        // Find Next from the first tab lands on the match in the second.
        let (mut worker, _, b) = setup();
        let mut search = request(search::Operation::Next);
        search.all = true;
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.tab.screen.tab, Some(b));
        // Find marks its match and leaves a bare caret at its start, as
        // it always has.
        assert_eq!(worker.search.status.current.as_ref().unwrap().range, 2..5);
        assert_eq!(worker.tab.selections(), Selections::from(at(2, 2)));
        // Replace All rewrites the background tab.
        let (mut worker, a, b) = setup();
        search.operation = search::Operation::ReplaceAll;
        worker.action(Action::Search(search)).unwrap();
        settle(&mut worker);
        assert_eq!(worker.tab.screen.tab, Some(a), "the active tab stays");
        let state = worker.state(b).unwrap();
        assert_eq!(state.selections().len(), 1);
        worker.switch_tab(b).unwrap();
        assert_eq!(
            super::tests::contents(&mut worker),
            "x 123456789 B 123456789 y"
        );
    }

    #[test]
    fn coalesced_current_search_keeps_dispatch_target_after_switch() {
        let (mut worker, entered, release) = gated("ede-search-scan");
        worker.action(Action::Insert("one two".into())).unwrap();
        let a = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("two two".into())).unwrap();
        let b = worker.tab.screen.tab.unwrap();
        worker.switch_tab(a).unwrap();
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let mut newer = request(search::Operation::Next);
        newer.query.literal = "two".into();
        worker.action(Action::Search(newer)).unwrap();
        worker
            .view_cancel
            .search_navigation
            .fetch_add(1, Ordering::AcqRel);
        worker.action(Action::Switch(b)).unwrap();
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 1);
        assert_eq!(worker.search.status.outcomes[0].tab, a);
        assert_eq!(worker.search.status.rows.count, 0);
        assert_eq!(
            worker.search.status.message,
            "Current tab changed; press Find"
        );
        assert_eq!(worker.tab.screen.tab, Some(b));
    }

    /// Fail only the second per-document preparation, independently of I/O call count.
    #[derive(Debug, Default)]
    struct FailSecondPlan(Mutex<Vec<thread::ThreadId>>);
    impl document::FaultInjector for FailSecondPlan {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::Write
                && thread::current().name() == Some("ede-search-plan")
            {
                let id = thread::current().id();
                let mut threads = self.0.lock().unwrap();
                if !threads.contains(&id) {
                    threads.push(id);
                }
                if threads.iter().position(|thread| *thread == id) == Some(1) {
                    return Err(std::io::Error::other("injected second-plan failure"));
                }
            }
            Ok(())
        }
    }

    #[test]
    fn all_open_failure_counts_only_completed_documents_and_retains_per_document_undo() {
        let options = OpenOptions {
            faults: Some(Arc::new(FailSecondPlan::default())),
            ..OpenOptions::default()
        };
        let mut worker = super::tests::coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        let a = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("one one".into())).unwrap();
        let b = worker.tab.screen.tab.unwrap();
        worker.add_new().unwrap();
        worker.action(Action::Insert("one".into())).unwrap();
        let c = worker.tab.screen.tab.unwrap();
        let mut search = request(search::Operation::ReplaceAll);
        search.all = true;
        worker.action(Action::Search(search)).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.processed, 1);
        assert_eq!(worker.search.status.changed, 1);
        assert!(
            worker
                .search
                .status
                .outcomes
                .iter()
                .any(|o| o.tab == b && o.count == 0 && o.message.contains("failure"))
        );
        assert!(
            worker
                .search
                .status
                .outcomes
                .iter()
                .any(|o| o.tab == c && o.message == "Unprocessed")
        );
        assert_eq!(super::tests::contents(&mut worker), "one");
        worker.switch_tab(b).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "one one");
        worker.switch_tab(a).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "123456789");
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "one");
    }

    #[test]
    fn quit_waits_for_cancelled_plan_before_deciding_to_exit() {
        let (mut worker, entered, release) = gated("ede-search-plan");
        let (events, inbox) = mpsc::sync_channel(16);
        worker.events = events;
        worker.action(Action::Insert("one".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        worker.active_sequence = 42;
        worker.action(Action::FinishQuit).unwrap();
        assert!(
            inbox.try_recv().is_err(),
            "quit was acknowledged before planning released its authority"
        );
        release.send(()).unwrap();
        settle(&mut worker);
        assert!(matches!(
            inbox.recv_timeout(crate::test_support::timeout()).unwrap(),
            Event::QuitReady(42)
        ));
        assert_eq!(super::tests::contents(&mut worker), "one");
    }

    #[test]
    fn search_current_and_replace_all_use_unsaved_content_and_one_undo() {
        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker.add_new().unwrap();
        worker.action(Action::Insert("one two one".into())).unwrap();
        worker
            .action(Action::Command(Command::Move(Movement::Start, false)))
            .unwrap();
        let request = search::SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "one".into(),
                ..Query::default()
            },
            replacement: "1".into(),
            all: false,
            operation: search::Operation::Next,
            browse: false,
            expected: None,
            folder: None,
            count: None,
        };
        worker.action(Action::Search(request.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.current.as_ref().unwrap().range, 0..3);
        assert_eq!(worker.search.status.total(), 2);
        worker
            .action(Action::Search(search::SearchRequest {
                operation: search::Operation::ReplaceAll,
                ..request
            }))
            .unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "1 two 1");
        worker.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "one two one");
    }

    #[test]
    fn review_snapshot_admission_failure_settles_search() {
        let mut options = OpenOptions::default();
        options.limits.leases = 1;
        let mut worker = super::tests::coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        let _held = worker.snapshot().unwrap();
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        assert!(matches!(worker.poll_search(), Err(Error::Busy)));
        assert!(!worker.search.busy());
        assert!(
            !worker.search.status.busy,
            "snapshot admission failure left the visible search busy"
        );
    }

    #[test]
    fn search_budget_rejection_does_not_leave_a_busy_session() {
        let mut options = OpenOptions::default();
        options.limits.buffer_bytes = 8 << 20;
        let mut worker = super::tests::coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        assert!(matches!(
            worker.action(Action::Search(request(search::Operation::ReplaceAll))),
            Err(Error::ResourceLimit(_))
        ));
        assert!(!worker.search.status.busy);
        assert!(!worker.search.busy());
        worker.action(Action::Insert("!".into())).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "one!");
    }

    #[test]
    fn exact_combining_match_never_reuses_an_unrelated_ordinary_selection() {
        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker
            .action(Action::Insert("e\u{301} foo".into()))
            .unwrap();
        worker.tab.screen.position = Position {
            anchor: 4,
            caret: 7,
        };
        worker.action(Action::Command(Command::Copy)).unwrap();
        let mut search = request(search::Operation::Next);
        search.query.literal = "\u{301}".into();
        search.replacement.clear();
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.tab.screen.position,
            Position {
                anchor: 0,
                caret: 0
            }
        );
        assert_eq!(worker.search.status.current.as_ref().unwrap().range, 1..3);
        worker.action(Action::Command(Command::Cut)).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "e\u{301} foo");
        worker.action(Action::Insert("X".into())).unwrap();
        assert_eq!(super::tests::contents(&mut worker), "Xe\u{301} foo");
        worker.action(Action::Command(Command::Undo)).unwrap();
        worker.action(Action::Search(search.clone())).unwrap();
        settle(&mut worker);
        search.operation = search::Operation::ReplaceNext;
        worker.action(Action::Search(search)).unwrap();
        settle(&mut worker);
        assert_eq!(super::tests::contents(&mut worker), "e foo");
    }

    #[test]
    fn review_newly_submitted_navigation_revokes_completed_older_navigation() {
        let (mut worker, entered, release) = gated("ede-search-scan");
        worker.action(Action::Insert("one".into())).unwrap();
        worker.add_new().unwrap();
        let second = worker.tab.screen.tab;
        let mut search = request(search::Operation::Next);
        search.all = true;
        worker.action(Action::Search(search.clone())).unwrap();
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let (sender, _inbox) = mpsc::sync_channel(256);
        let (_, events) = mpsc::sync_channel(16);
        let mut editor = Editor {
            sender: Some(sender),
            events,
            screen: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            activity: Arc::new(Mutex::new(Cancellation::default())),
            view_cancel: worker.view_cancel.clone(),
            used: Arc::new(QueueBudget::default()),
            paste_slot: Arc::new(Mutex::new(None)),
            sequence: 0,
            worker: None,
        };
        assert!(editor.submit(Action::Search(search)));
        release.send(()).unwrap();
        settle(&mut worker);
        assert_eq!(
            worker.tab.screen.tab, second,
            "older navigation activated its result after newer navigation was submitted"
        );
    }

    #[derive(Debug)]
    struct ReviewFailScanReads;
    impl document::FaultInjector for ReviewFailScanReads {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::Read
                && thread::current().name() == Some("ede-search-scan")
            {
                return Err(std::io::Error::other("review persistent scan read failure"));
            }
            Ok(())
        }
    }
    #[test]
    fn review_scan_failure_waits_for_explicit_retry_without_unbounded_outcomes() {
        let options = OpenOptions {
            faults: Some(Arc::new(ReviewFailScanReads)),
            ..OpenOptions::default()
        };
        let mut worker = super::tests::coordinator(options);
        worker.action(Action::Insert("one".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.outcomes.len(), 1);
        for _ in 0..4 {
            worker.poll_background();
            settle(&mut worker);
        }
        assert_eq!(
            worker.search.status.outcomes.len(),
            1,
            "failed scan retried automatically and appended outcomes"
        );
    }

    /// Quit remains available while post-replacement reclamation is paused.
    #[test]
    fn review_quit_during_postreplacement_maintenance_is_not_lost() {
        let (mut worker, entered, release) = gated("ede-search-maintain");
        worker.action(Action::Insert("one".into())).unwrap();
        worker
            .action(Action::Search(request(search::Operation::ReplaceAll)))
            .unwrap();
        settle(&mut worker);
        let tab = worker.tab.screen.tab.unwrap();
        worker.tab.info.as_mut().unwrap().compaction_pending = true;
        worker.search.queue_maintenance(tab);
        worker.poll_background();
        entered
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let (events, inbox) = mpsc::sync_channel(16);
        worker.events = events;
        worker.active_sequence = 42;
        worker.action(Action::FinishQuit).unwrap();
        let acknowledged = matches!(inbox.try_recv(), Ok(Event::QuitReady(42)));
        release.send(()).unwrap();
        settle(&mut worker);
        assert!(
            acknowledged,
            "Quit was deferred behind maintenance without a completion replay"
        );
    }

    /// H07: retained read-only text and editable EOF use one tab choice and fresh logical offsets.
    #[test]
    fn retained_revision_highlighting_rebases_and_override_survives_eof() {
        use crate::syntax::{Category, Choice, ViewKey, project_snapshot_for_test};

        let mut worker = super::tests::coordinator(OpenOptions::default());
        worker
            .action(Action::Insert("one\nfn item() {}\n".into()))
            .unwrap();
        worker.tab.capability = crate::search::Capability::ReadOnly;
        let tab = worker.tab.screen.tab.unwrap();
        let document = worker.tab.screen.document.unwrap();
        let language = Choice::options()
            .find_map(|choice| match choice {
                Choice::Syntax(language) if language.id == "rust" => Some(language),
                _ => None,
            })
            .unwrap();
        worker
            .action(Action::SetLanguage(tab, Choice::Syntax(language)))
            .unwrap();
        worker
            .action(Action::Search(request(search::Operation::Next)))
            .unwrap();
        settle(&mut worker);
        assert_eq!(worker.search.status.total(), 1);
        let old = worker.snapshot().unwrap();
        let view = worker.tab.screen.view.as_ref().unwrap();
        let old_key = ViewKey::new(tab, document, view);
        let spans = project_snapshot_for_test(&old, view, language);
        assert!(
            spans
                .iter()
                .any(|span| span.start == 4 && span.category == Category::Keyword)
        );

        // Simulate retained-base eviction by changing the authoritative storage
        // revision without using the read-only tab's user edit path.
        let response = worker
            .call(Request::Replace {
                document,
                expected: old.revision(),
                range: TextRange::new(0, 4).unwrap(),
                text: String::new(),
            })
            .unwrap();
        assert!(matches!(response, Response::Changed { .. }));
        worker.refresh().unwrap();
        worker.tab.screen.position = Position::default();
        worker.layout(false).unwrap();
        let next = worker.snapshot().unwrap();
        let view = worker.tab.screen.view.as_ref().unwrap();
        assert_ne!(ViewKey::new(tab, document, view), old_key);
        let spans = project_snapshot_for_test(&next, view, language);
        assert!(
            spans
                .iter()
                .any(|span| span.start == 0 && span.category == Category::Keyword)
        );

        worker.tab.capability = crate::search::Capability::Editable;
        assert_eq!(worker.tab.screen.tab, Some(tab));
        assert_eq!(worker.tab.screen.syntax_language, Choice::Syntax(language));
        worker.action(Action::Insert("// EOF\n".into())).unwrap();
        assert_eq!(worker.tab.screen.syntax_language, Choice::Syntax(language));
    }
}
