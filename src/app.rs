//! Terminal-independent interaction state, modal routing, and named runtime intents.
use crate::{
    clipboard::{Access, Backend},
    command::{Command, Movement},
    document::{Cancellation, JobId},
    editor::{
        Action, After, COPIED_INTERNALLY, CUT_INTERNALLY, ClickSelection, Event, HiddenTab,
        LineEndingStatus, NamedConflict, PointerGesture, SaveResult, Screen, ShortWarning, TabId,
        TabSummary,
        shared::{NEEDS_SESSION, PlacementRequest},
    },
    input::{CLICK_INTERVAL, Input, QUICK_CLICK},
    picker,
    recovery::catalog::Placement,
    settings::{self, ClipboardMode, Context},
    status::{Severity, StatusMessage},
    syntax::Choice,
    ui::{self, Control, LayoutSnapshot, StripStart},
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
pub(crate) mod clicks;
pub(crate) mod closing;
mod dialogs;
pub(crate) mod folder;
pub(crate) mod groups;
pub(crate) mod kept;
mod line_numbers;
pub(crate) mod menu;
mod notice;
pub(crate) mod open_remote;
pub(crate) mod question;
pub(crate) mod recovery;
pub(crate) mod save_all;
pub(crate) mod search;
mod servers;
pub(crate) use servers::Absence;
pub(crate) mod sessions;
pub(crate) mod settings_ui;
pub(crate) mod tab_menu;
pub(crate) mod tabs;

/// Status prefix shown when a document press or typed text arrives while the
/// active tab is still opening (or a tab switch is in flight).
///
/// The editor does not admit input until the document is validated, even
/// though a read-only preview of its text may already be drawn. Rather than
/// drop that input without a trace, the status row keeps this prefix ahead
/// of the load's progress until the tab is ready, so the person knows to
/// retry. Deferring the input instead would replay it against a view that
/// replaced the one it was aimed at.
pub(crate) const INPUT_WHILE_LOADING: &str = "Input ignored until Ready";

/// How many failures to open a Tab wait to be shown, one at a time. Those of a
/// launch with thousands of missing files are not all worth a key press.
const OPEN_ERROR_LIMIT: usize = 150;

/// Scroll a text view one line, or to its top for Home and document start.
fn scroll_text(scroll: u16, movement: Movement) -> u16 {
    match movement {
        Movement::Home | Movement::Start => 0,
        Movement::Up | Movement::PageUp => scroll.saturating_sub(1),
        _ => scroll.saturating_add(1),
    }
}

/// Share the one-based display and unavailable state between footer and details.
fn format_cursor_position(coordinates: Option<(u64, u64)>) -> String {
    coordinates.map_or_else(
        || "Ln …, Col …".into(),
        |(line, column)| format!("Ln {}, Col {}", line + 1, column + 1),
    )
}

/// Format the logical buffer size using binary thresholds and one decimal place.
fn format_buffer_size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    if bytes < 1024 {
        return format!("{},{:03} B", bytes / 1000, bytes % 1000);
    }
    let (divisor, unit) = [
        (10, "KiB"),
        (20, "MiB"),
        (30, "GiB"),
        (40, "TiB"),
        (50, "PiB"),
        (60, "EiB"),
    ]
    .into_iter()
    .rev()
    .map(|(shift, unit)| (1_u64 << shift, unit))
    .find(|&(divisor, _)| bytes >= divisor)
    .expect("size is at least one KiB");
    let tenths = (u128::from(bytes) * 10 + u128::from(divisor / 2)) / u128::from(divisor);
    format!("{}.{} {unit}", tenths / 10, tenths % 10)
}

/// Shared display values for the current or inspected tab.
pub(crate) struct DocumentFields {
    pub cursor: String,
    /// `N carets` while the active tab holds more than one selection. The
    /// status row appends it to `cursor` when both fit.
    pub carets: Option<String>,
    pub lines: Option<String>,
    pub size: Option<String>,
    pub line_ending: LineEndingStatus,
    pub file_type: Option<&'static str>,
}

/// Effects performed by the runtime, never by drawing or hit-testing.
#[derive(Clone, Debug)]
pub(crate) enum Intent {
    Quit,
    QuitConfirmed,
    Suspend,
    MouseCapture(bool),
    Editor(Action),
    CancelWork {
        keep_search: bool,
    },
    Picker(picker::Request),
    CancelPicker,
    CancelGuardedPicker,
    DismissSearch,
    MinimizeSearch,
    /// Apply several intents in order, stopping at the first that ends the run.
    Sequence(Vec<Intent>),
}
/// Tabs closed together, one at a time through the ordinary single-tab guard.
/// Stopping a guard abandons the rest.
#[derive(Clone, Debug)]
pub(crate) struct TabCloseBatch {
    /// Later targets in tab order. Ones that disappear are skipped.
    remaining: std::collections::VecDeque<TabId>,
    /// One-based position of the tab being closed now.
    pub(crate) position: usize,
    /// Number of tabs the batch started with.
    pub(crate) total: usize,
    /// The last target, once its removal was requested. The batch lingers
    /// until a screen shows the tab gone, so an error from the removal
    /// still returns to the Tabs pane.
    pub(crate) removing: Option<TabId>,
    /// The section whose tabs are closed. A tab that another window has put
    /// elsewhere is skipped. `None` for tabs that the user chose one by one,
    /// which are closed wherever they are.
    section: Option<Placement>,
    /// The Tabs pane to return to when the batch stops. `None` for a batch
    /// from the editor.
    pane: Option<tabs::Pane>,
    /// The batch was chosen in a context menu of the pane, whose list has the
    /// focus after an error, and not the button for the same close.
    from_menu: bool,
    /// The tab that **Close Tabs to the Left** or **Right** was chosen for. It
    /// is shown when the window's own tab is closed.
    beside: Option<TabId>,
    /// The tabs whose removal was asked for and not refused.
    closed: Vec<TabId>,
    /// The tabs that another window keeps open, with their names. The batch
    /// goes on without them and tells of them when it is over.
    kept: Vec<(TabId, String)>,
}

impl TabCloseBatch {
    /// A batch over `tabs`, and the first of them.
    fn new(
        mut tabs: VecDeque<TabId>,
        section: Option<Placement>,
        pane: Option<tabs::Pane>,
    ) -> Option<(Self, TabId)> {
        let total = tabs.len();
        let first = tabs.pop_front()?;
        let batch = Self {
            remaining: tabs,
            position: 1,
            total,
            removing: None,
            section,
            pane,
            from_menu: false,
            beside: None,
            closed: Vec::new(),
            kept: Vec::new(),
        };
        Some((batch, first))
    }

    /// Ask the editor whether `tab` can be closed now.
    fn guard(&self, tab: TabId) -> Action {
        match self.section {
            Some(section) => Action::GuardInSection(tab, section, self.beside),
            None => Action::Guard(After::Close(tab)),
        }
    }

    /// Where the batch returns when it stops at `tab`.
    fn surface(&self, tab: TabId) -> Option<Modal> {
        let pane = self.pane.as_ref()?;
        Some(Modal::Tabs(match self.beside {
            // The tab that the menu was for is still the highlighted one.
            Some(_) => pane.clone(),
            None => pane.stopped_at(tab, self.section),
        }))
    }
}

/// Why these tabs are still open, if there are any: another window keeps them.
fn kept_text(kept: &[(TabId, String)]) -> Option<String> {
    const NAMED: usize = 3;
    let names: Vec<_> = kept.iter().map(|(_, name)| name.as_str()).collect();
    let (named, more) = names.split_at(names.len().min(NAMED));
    let named = named.join(", ");
    Some(match (names.len(), more.len()) {
        (0, _) => return None,
        (1, _) => format!("Another window keeps {named} open. Save or close it in that window."),
        (count, 0) => format!(
            "Another window keeps {} tabs open: {named}. Save or close them in that window.",
            crate::text::grouped(count as u64)
        ),
        (count, more) => format!(
            "Another window keeps {} tabs open: {named} and {} more. Save or close them in that window.",
            crate::text::grouped(count as u64),
            crate::text::grouped(more as u64)
        ),
    })
}

/// Where the user scrolled the tab strip to, or used a chip in it.
///
/// The position applies while `active` is the active tab, and while a switch
/// requested from the strip is still pending (`from` is active). It is
/// forgotten when another tab becomes active, when any other switch is
/// requested, and when the strip's own switch is refused or handled without
/// landing. So a switch made elsewhere returns the strip to show the new
/// active tab, and switching back does not restore it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TabStrip {
    /// The active tab the position belongs to. While `toggled` it is whatever
    /// tab the editor shows once it has handled `switch`.
    active: Option<TabId>,
    /// The active tab when a heading or chip was used, until the switch lands.
    from: Option<TabId>,
    /// The editor sequence of the strip's own switch, once submitted.
    switch: Option<u64>,
    /// The strip's own switch was requested and not yet submitted, so it is the
    /// next one that is.
    requested: bool,
    /// The switch is the chip's of this group: collapsing or expanding it.
    toggled: Option<crate::recovery::Id>,
    /// Where the strip starts.
    start: StripStart,
}
/// What Save Copy to This Computer says in a session of this computer.
const NOT_ON_SERVER: &str =
    "Save Copy to This Computer is for Sessions on a server. Use Save As here.";

/// Only one overlay owns keyboard and pointer interaction at a time.
#[derive(Clone, Debug)]
pub(crate) enum Modal {
    ReplaceAll(crate::editor::search::SearchRequest),
    Menu(menu::Menu),
    Language {
        tab: TabId,
        selected: Choice,
        row: usize,
    },
    SyntaxTheme {
        config: Arc<crate::syntax::Config>,
        row: usize,
    },
    GoTo(String),
    /// Step 1 of Open Remote. Step 2 is [`Self::Open`].
    OpenRemote(Box<open_remote::Dialog>),
    Open(Box<picker::Dialog>),
    Tabs(tabs::Pane),
    GroupChooser(Box<groups::Chooser>),
    RenameGroup(Box<groups::Rename>),
    Sessions(Box<sessions::Dialog>),
    CloseSession(Box<closing::Dialog>),
    SessionName {
        session: Option<crate::editor::shared::SessionRow>,
        text: String,
    },
    Confirm(After, Option<JobId>),
    TabDetails {
        tab: Option<TabId>,
        /// The Tabs pane to return to, when the dialog was opened there.
        pane: Option<Box<tabs::Pane>>,
        /// The active file's path with links resolved, read when the dialog
        /// opened, when it differs from the path the tab uses.
        resolved: Option<String>,
    },
    About {
        settings_focus: Option<Control>,
    },
    SettingsDiagnostic {
        text: String,
        settings_focus: Control,
    },
    /// An alert: its text, and the tab it is about when it names one (an
    /// open failure that left a `!` tab), which **Close Tab** closes.
    Details(String, Option<TabId>),
    SearchDetails(crate::editor::search::Summary),
    SaveError(String),
    /// A save that would have replaced a file which is not the one that the tab
    /// was read from, and what to say about it. When **Overwrite** is offered,
    /// also what to say where the whole of that has no room.
    SaveConflict(NamedConflict, String, Option<ShortWarning>),
    /// The tabs that Save All could not save.
    NotSaved(Box<save_all::Dialog>),
    /// Whether to discard the kept edits of a tab that is to close.
    DiscardKept(Box<kept::Dialog>),
    ScratchConflict(NamedConflict, String),
    PersistenceError(String),
    Recovery(Box<recovery::Dialog>),
    DiscardRecovery(Box<recovery::Dialog>, crate::recovery::Id),
    Settings,
    /// The folder side panel's options.
    FolderOptions,
    /// The folder side panel's context menu.
    FolderMenu(folder::Menu),
    /// The context menu of a tab, a group or the checked tabs.
    TabMenu(Box<tab_menu::Menu>),
    /// The folder side panel's Delete confirmation.
    FolderDelete(Box<folder::delete::Dialog>),
}
/// Captured pointer target and its geometry; text capture never activates crossed controls.
#[derive(Clone, Copy)]
struct Capture {
    control: Control,
    generation: u64,
    press: u64,
    x: u16,
    y: u16,
    click: bool,
}

/// The Save As submission a press on Save saw. A redraw before the release keeps
/// the press only while the dialog would still submit exactly this field.
struct SavePress {
    /// The pointer press this belongs to, matching [`Capture::press`].
    press: u64,
    /// The picker request generation; any new field input or browse bumps it.
    request: u64,
    /// The path field text that Save would submit.
    field: String,
}

/// Completed unmodified editor clicks at one terminal cell.
#[derive(Default)]
struct EditorClicks(Option<(u16, u16, Instant, u8)>);

impl EditorClicks {
    /// A different cell interrupts a sequence, even if the pointer moves back.
    fn moved(&mut self, x: u16, y: u16) {
        if self
            .0
            .is_some_and(|(old_x, old_y, ..)| (old_x, old_y) != (x, y))
        {
            self.0 = None;
        }
    }

    /// A third click ends the sequence so a fourth starts with normal caret placement.
    fn complete(&mut self, x: u16, y: u16, now: Instant) -> Option<ClickSelection> {
        self.moved(x, y);
        let count = self
            .0
            .filter(|(_, _, at, _)| now.duration_since(*at) <= CLICK_INTERVAL)
            .map_or(1, |(_, _, _, count)| count + 1);
        self.0 = (count < 3).then_some((x, y, now, count));
        match count {
            2 => Some(ClickSelection::Word),
            3 => Some(ClickSelection::Line),
            _ => None,
        }
    }
}

#[cfg(test)]
mod click_tests {
    use super::*;

    /// Each click is compared with the preceding completed click using an explicit clock.
    #[test]
    fn editor_click_sequence_restarts_after_movement_or_timeout() {
        let mut clicks = EditorClicks::default();
        let start = Instant::now();
        assert_eq!(clicks.complete(8, 3, start), None);
        assert_eq!(clicks.complete(9, 3, start), None);
        assert_eq!(
            clicks.complete(9, 3, start + CLICK_INTERVAL),
            Some(ClickSelection::Word)
        );
        assert_eq!(
            clicks.complete(9, 3, start + CLICK_INTERVAL * 2),
            Some(ClickSelection::Line)
        );
        let next = start + CLICK_INTERVAL * 2;
        assert_eq!(clicks.complete(9, 3, next), None);
        let late = next + CLICK_INTERVAL + Duration::from_millis(1);
        assert_eq!(clicks.complete(9, 3, late), None);
        assert_eq!(clicks.complete(9, 3, late), Some(ClickSelection::Word));
        clicks.moved(8, 3);
        assert_eq!(clicks.complete(9, 3, late), None);
    }
}
/// Bounded field keystrokes that arrived after a paste awaiting its worker read.
enum FieldEdit {
    Text(String),
    Backspace,
    Picker(picker::FieldEdit),
}

impl FieldEdit {
    /// The same edit for a field that has a caret and a selection.
    fn with_caret(self) -> picker::FieldEdit {
        match self {
            Self::Text(text) => picker::FieldEdit::Text(text),
            Self::Backspace => picker::FieldEdit::Backspace,
            Self::Picker(edit) => edit,
        }
    }
}
/// Preserve ordering without doing clipboard file I/O on the terminal thread.
struct FieldPaste {
    search_field: Option<u8>,
    generation: u64,
    edits: Vec<FieldEdit>,
    bytes: usize,
    submit: bool,
}
/// The receiving surface owns the complete bracketed paste, even if focus changes.
enum PasteTarget {
    Field(u64),
    SearchField(u64, u8),
    Tab(Option<TabId>),
    Ignore,
    ReadOnly,
}
/// A terminal-side result belongs to one unchanged worker status.
struct ClipboardFeedback {
    sequence: u64,
    tab: Option<TabId>,
    source: String,
    message: String,
}

impl ClipboardFeedback {
    /// The outcome still belongs to `screen`: the same copy, on the same tab,
    /// whose message the outcome extends.
    fn applies_to(&self, screen: &Screen) -> bool {
        Some(self.sequence) == screen.clipboard_sequence
            && self.tab == screen.tab
            && self.source == screen.message
    }
}
/// Shell state contains only bounded prepared data; document bytes remain with storage.
pub(crate) struct AppState {
    pub search: search::Panel,
    pub help: bool,
    pub help_scroll: u16,
    /// Help or dialog kind that `help_scroll` belongs to; a new one starts at the top.
    scroll_view: (bool, u8),
    pub modal: Option<Modal>,
    pub focus: Option<Control>,
    pub status: StatusMessage,
    export_feedback: Option<StatusMessage>,
    /// Command-line URLs waiting for the first applied settings.
    pub(crate) startup_urls: Vec<String>,
    pub dirty: bool,
    pub screen: Screen,
    /// The widths of `screen`'s tab labels.
    pub(crate) strip_keys: crate::ui::StripKeys,
    pub(crate) syntax_epoch: u64,
    pub(crate) config_location: crate::settings::Location,
    pub(crate) settings: settings::Service,
    pub(crate) settings_ui: Option<Box<settings_ui::Draft>>,
    /// Runs the system's `ssh`. `None` in tests that have none: nothing about
    /// SSH is asked or checked then.
    pub(crate) ssh: Option<crate::ssh::Ssh>,
    /// The connections to servers, shared with the editor. `None` in tests that
    /// use no servers.
    pub(crate) connections: Option<crate::ssh::connections::Connections>,
    /// Where a long list of what a server has goes, once the profile is open.
    pub(crate) working_folder: Option<crate::working_folder::WorkingFolder>,
    /// The settings that the connections have, by their generation.
    configured: Option<u64>,
    /// The last change of the connections that was drawn.
    connections_seen: u64,
    /// What the open Sessions pane says of servers that are away.
    rows_away: Vec<String>,
    pub(crate) settings_generation: u64,
    clipboard_epoch: u64,
    pub(crate) desktop_clipboard: Option<Arc<Backend>>,
    native_copy: Cancellation,
    native_target: Cancellation,
    native_active: Arc<Mutex<usize>>,
    suspend_pending: bool,
    clipboard_feedback: Option<ClipboardFeedback>,
    pub(crate) settings_save_state: Option<settings::SaveState>,
    pub(crate) settings_saved: bool,
    /// Enter was pressed in Go To while the editor still had earlier input
    /// to process; [`AppState::tick`] submits once it has caught up.
    pub(crate) go_to_waiting: bool,
    /// The pointer press that started a whole-line gutter gesture.
    line_drag: Option<u64>,
    /// The cell of an add-caret click that is down. Some terminals report
    /// one press twice before its release; the repeat, at the same cell,
    /// must not toggle the caret back off. A press at another cell is a new
    /// click even if the release was never reported.
    caret_press: Option<(u16, u16)>,
    /// This window's line-number state and the toggle's pending save.
    pub(crate) line_numbers: line_numbers::LineNumbers,
    /// Columns of the document area in the latest layout, gutter included.
    pub(crate) document_columns: u16,
    pub mouse_capture: bool,
    pub enhanced_keyboard: bool,
    pub pending: bool,
    opener: Option<Control>,
    capture: Option<Capture>,
    /// The tab or group that the right button went down on.
    menu_press: Option<tabs::Row>,
    save_press: Option<SavePress>,
    editor_clicks: EditorClicks,
    pointer_press: u64,
    paste: Option<(Cancellation, PasteTarget)>,
    launch_directory: PathBuf,
    picker_generation: u64,
    open_errors: VecDeque<(String, Option<TabId>)>,
    pub save_error_tab: Option<TabId>,
    persistence_retry: After,
    path_tab: Option<TabId>,
    conflict_copy: Option<NamedConflict>,
    guard_focus: Option<Control>,
    guard_return: Option<Modal>,
    /// The Tabs pane to reopen, and its control that gets the focus, when the
    /// error that stopped a close started from it is dismissed. Set by each
    /// error that aborts a guard; cleared when the error's own follow-up
    /// (Save As, Retry, …) is chosen.
    error_return: Option<(tabs::Pane, Control)>,
    /// Remaining work of a request to close several tabs.
    pub(crate) tab_close: Option<TabCloseBatch>,
    /// The tabs that the status row last named as kept by another window.
    kept: Vec<(TabId, String)>,
    /// What the window itself wrote to the status row (see [`notice`]).
    notices: notice::Notices,
    /// A placement change sent from the Tabs pane is not on the screen yet.
    placing: bool,
    last_press: Option<clicks::LastPress>,
    /// How long before the press at hand the last click may be for the two to
    /// be a double-click.
    click_interval: Duration,
    /// The cell of the latest mouse report.
    pointer_cell: (u16, u16),
    /// When something else came up in that cell.
    target_changed: Option<Instant>,
    /// The scrolled tab strip position, if any.
    tab_strip: Option<TabStrip>,
    /// Counts editor actions refused as busy, so a sequence can stop at one.
    pub(crate) editor_rejections: u64,
    quit_remaining: Option<VecDeque<(TabId, Arc<str>)>>,
    /// The coordinator's close plan that guarded steps continue.
    close_plan: Option<u64>,
    /// Save Individually position, such as `2 of 4`, shown in the Save As picker.
    pub(crate) close_progress: Option<String>,
    quit_target: Option<(TabId, Arc<str>)>,
    guard_busy: bool,
    pub switching: Option<u64>,
    /// The chip that the last input expanded from the keyboard. It keeps the
    /// focus when its group's first tab is shown.
    chip_used: Option<crate::recovery::Id>,
    guarded_path: Option<After>,
    /// Why the edits that the question at Quit is about could not be kept.
    pub(crate) keep_failed: Option<String>,
    /// The files that the open question about unsaved changes could settle at once.
    unsaved: Option<(After, crate::editor::Unsaved)>,
    /// The same for the next question.
    unsaved_next: Option<(After, crate::editor::Unsaved)>,
    /// The question that the choice of a file on screen goes back to.
    kept_question: Option<Box<kept::Dialog>>,
    discarding: bool,
    guard_after: Option<After>,
    save_dialog: Option<u64>,
    guard_request: Option<u64>,
    /// The tab (if any) that a document press or typed text was aimed at while
    /// it was still opening; the status row reports it until that tab is ready.
    ignored_input: Option<Option<TabId>>,
    last_drag: Duration,
    field_generation: u64,
    field_paste: Option<FieldPaste>,
    field_submit: Option<u64>,
    search_submit_field: Option<u8>,
    pub field_error: Option<String>,
    pub stream_confirmation: Option<String>,
    /// The side panel of the attached folder session, if any.
    pub(crate) folder: Option<folder::Panel>,
    /// The session `folder` was last built for, folder session or not.
    pub(crate) folder_attached: Option<crate::recovery::Id>,
    /// Saves of panels this window has left that the editor has not
    /// accepted yet.
    pub(crate) folder_saves: folder::PartingSaves,
    /// The last panel request id used by a panel this window has left.
    pub(crate) folder_requests: u64,
    /// What `ssh` asks, above everything else on the screen.
    questions: question::Questions,
}
impl AppState {
    /// Begin with text focus and a visible asynchronous preparation state.
    pub fn new() -> Self {
        Self {
            search: search::Panel::default(),
            help: false,
            help_scroll: 0,
            scroll_view: (false, 0),
            modal: None,
            focus: Some(Control::Content),
            status: StatusMessage::new(Severity::Info, "Preparing document"),
            export_feedback: None,
            startup_urls: Vec::new(),
            dirty: true,
            screen: Screen::default(),
            strip_keys: crate::ui::StripKeys::default(),
            syntax_epoch: 0,
            config_location: crate::settings::Location::default(),
            settings: settings::Service::default(),
            settings_ui: None,
            ssh: None,
            connections: None,
            working_folder: None,
            configured: None,
            connections_seen: 0,
            rows_away: Vec::new(),
            settings_generation: 0,
            clipboard_epoch: 0,
            desktop_clipboard: None,
            native_copy: Cancellation::default(),
            native_target: Cancellation::default(),
            native_active: Arc::default(),
            suspend_pending: false,
            clipboard_feedback: None,
            settings_save_state: None,
            settings_saved: false,
            go_to_waiting: false,
            line_drag: None,
            caret_press: None,
            line_numbers: line_numbers::LineNumbers::default(),
            document_columns: 0,
            mouse_capture: true,
            enhanced_keyboard: false,
            pending: false,
            opener: None,
            capture: None,
            menu_press: None,
            save_press: None,
            editor_clicks: EditorClicks::default(),
            pointer_press: 0,
            paste: None,
            launch_directory: PathBuf::new(),
            picker_generation: 0,
            open_errors: VecDeque::new(),
            save_error_tab: None,
            persistence_retry: After::Quit,
            path_tab: None,
            conflict_copy: None,
            guard_focus: None,
            guard_return: None,
            error_return: None,
            tab_close: None,
            kept: Vec::new(),
            notices: Default::default(),
            placing: false,
            last_press: None,
            click_interval: CLICK_INTERVAL,
            pointer_cell: (0, 0),
            target_changed: None,
            tab_strip: None,
            editor_rejections: 0,
            quit_remaining: None,
            close_plan: None,
            close_progress: None,
            quit_target: None,
            guard_busy: false,
            switching: None,
            chip_used: None,
            guarded_path: None,
            keep_failed: None,
            unsaved: None,
            unsaved_next: None,
            kept_question: None,
            discarding: false,
            guard_after: None,
            save_dialog: None,
            guard_request: None,
            ignored_input: None,
            last_drag: Duration::ZERO,
            field_generation: 0,
            field_paste: None,
            field_submit: None,
            search_submit_field: None,
            field_error: None,
            stream_confirmation: None,
            folder: None,
            folder_attached: None,
            folder_saves: folder::PartingSaves::default(),
            folder_requests: 0,
            questions: question::Questions::new(),
        }
    }
    /// Keep relative picker paths independent of the process's later environment.
    pub fn set_launch_directory(&mut self, path: PathBuf) {
        self.launch_directory = path;
    }
    /// True only while a save result owns the dialog and document input.
    pub fn guard_waiting(&self) -> bool {
        self.guard_request.is_some() && self.modal.is_none()
    }

    fn editor_focused(&self) -> bool {
        !self.help && self.modal.is_none() && self.focus == Some(Control::Content)
    }

    /// Whether the active tab shows a remote file.
    fn remote_tab(&self) -> bool {
        self.screen
            .stream
            .as_ref()
            .is_some_and(|stream| stream.remote.is_some())
    }

    /// Whether the active remote tab's download failed part-way, so saving
    /// it keeps only the text that arrived.
    pub(crate) fn partial_download(&self) -> bool {
        self.screen.stream.as_ref().is_some_and(|stream| {
            stream.remote.is_some() && stream.phase == crate::editor::INCOMPLETE_DOWNLOAD
        })
    }

    /// Save or Save As on a remote tab: ask for a new file to keep a local
    /// copy in, once the download and any check have ended.
    fn save_remote_copy(&mut self) -> Option<Intent> {
        use crate::editor::polling::Activity;
        let stream = self.screen.stream.as_ref()?;
        let checking = stream
            .poll
            .as_ref()
            .is_some_and(|poll| poll.activity == Activity::Checking);
        if !stream.stopped || checking {
            self.message(crate::editor::remote_copy::WAIT_FOR_DOWNLOAD);
            return None;
        }
        if self.screen.document.is_none() {
            // A restored tab whose cached copy could not be read.
            self.message(crate::editor::remote_copy::NOTHING_TO_SAVE);
            return None;
        }
        self.open_picker(picker::Mode::SaveRemote, self.screen.tab, None)
    }

    fn ready(&self) -> bool {
        !self.screen.loading && self.switching.is_none() && self.screen.document.is_some()
    }

    /// Format the active tab's metadata for the bottom status row.
    pub(crate) fn active_document_fields(&self) -> DocumentFields {
        let summary = self
            .screen
            .tabs
            .iter()
            .find(|tab| Some(tab.id) == self.screen.tab);
        self.document_fields(true, summary, self.details_language(true, summary).0)
    }

    /// Derive document fields solely from the published screen and tab summary.
    fn document_fields(
        &self,
        active: bool,
        summary: Option<&TabSummary>,
        language: Option<&crate::syntax::Language>,
    ) -> DocumentFields {
        let coordinates = if active {
            self.screen.cursor_coordinates()
        } else {
            summary.and_then(|tab| tab.parked_cursor)
        };
        // A page is in the place of the text.
        let summary = summary.filter(|_| !active || self.screen.unconnected.is_none());
        let counts = summary.and_then(|tab| tab.counts);
        let document_ready = if active {
            self.screen.document.is_some()
        } else {
            counts.is_some()
        };
        let carets = self.screen.extra.len() + 1;
        DocumentFields {
            cursor: format_cursor_position(coordinates),
            carets: (active && carets > 1).then(|| format!("{carets} carets")),
            lines: counts.map(|counts| {
                let unit = if counts.lines == 1 { "line" } else { "lines" };
                format!("{} {unit}", counts.lines)
            }),
            size: counts.map(|counts| format_buffer_size(counts.bytes)),
            line_ending: summary.map_or(LineEndingStatus::Hidden, |tab| tab.line_ending),
            file_type: document_ready
                .then(|| language.map_or("Plain Text", |language| language.label)),
        }
    }

    /// Resolve the language and Auto/Manual choice in the same way as highlighting.
    fn details_language(
        &self,
        active: bool,
        summary: Option<&TabSummary>,
    ) -> (Option<&'static crate::syntax::Language>, bool) {
        if let Some(tab) = summary {
            return (tab.language, tab.language_auto);
        }
        debug_assert!(active, "parked tabs have summaries");
        let choice = self.screen.syntax_language;
        (
            choice.effective(
                self.screen.detection_path(&self.screen.syntax_config),
                &self.screen.syntax_config,
            ),
            choice == Choice::Auto,
        )
    }

    /// Read metadata for the dialog's stable tab ID, including a parked tab.
    pub(crate) fn tab_details(&self) -> String {
        let id = match self.modal {
            Some(Modal::TabDetails { tab, .. }) => tab,
            _ => self.screen.tab,
        };
        let active = id == self.screen.tab;
        let summary = self.screen.tabs.iter().find(|tab| Some(tab.id) == id);
        if !active && summary.is_none() {
            return "Tab is no longer available".into();
        }
        let mut label = if active {
            self.screen.path.as_ref().map_or_else(
                || self.tab_label(id).to_owned(),
                |path| crate::text::safe(&path.to_string_lossy()),
            )
        } else {
            self.tab_path_hint(id)
                .unwrap_or_else(|| self.tab_label(id))
                .to_owned()
        };
        // A tab without a file, or with one from an address, is not on the server.
        let has_file = if active {
            self.screen.path.is_some()
        } else {
            self.tab_path_hint(id)
                .is_some_and(|hint| hint.starts_with('/'))
        };
        if let Some(server) = self.tab_server(id).filter(|_| has_file) {
            label.push_str(&format!(" on {}", crate::text::safe(&server.name)));
        }
        if let Some(Modal::TabDetails {
            resolved: Some(resolved),
            ..
        }) = &self.modal
        {
            label.push_str(&format!("\nResolved path: {resolved}"));
        }
        let (language, auto) = self.details_language(active, summary);
        let fields = self.document_fields(active, summary, language);
        label.push('\n');
        label.push_str(&fields.cursor);
        if let (Some(lines), Some(size)) = (fields.lines, fields.size) {
            label.push_str(&format!("\n{lines} · {size}"));
        } else {
            label.push_str("\nLine count and size: Unavailable");
        }
        if let Some(tab) = summary {
            if tab.scratch {
                label.push_str(&format!("\nScratch — {}", tab.retention));
            }
            if let Some(warning) = &tab.warning {
                label.push('\n');
                label.push_str(&crate::text::safe(warning));
            }
            if tab.waiting || tab.loading {
                label.push_str(if tab.waiting {
                    "\nWaiting to load"
                } else {
                    "\nLoading"
                });
            }
        }
        let stream = if active {
            self.screen.stream.as_ref()
        } else {
            summary.and_then(|tab| tab.stream.as_ref())
        };
        if let Some(remote) = stream.and_then(|stream| stream.remote.as_deref()) {
            let stream = stream.expect("remote status belongs to a stream");
            label.push_str(&format!(
                "\nRemote file (read-only) — {} bytes; {}\n{}",
                stream.retained,
                stream.phase,
                remote.details()
            ));
            if let Some(poll) = &stream.poll {
                label.push_str(&format!("\n{}", poll.details()));
            }
            if let Some(detail) = &stream.detail {
                label.push_str(&format!("\n{}", crate::text::safe(detail)));
            }
        } else if let Some(stream) = stream {
            let following = if stream.following {
                "following"
            } else {
                "paused"
            };
            label.push_str(&format!(
                "\nRead-only retained history — {} bytes; {following}\n{}; generation {}",
                stream.retained,
                stream.state(),
                stream.generations
            ));
            if let Some(boundary) = stream.boundary {
                label.push_str(&format!("\nLatest boundary: {boundary}"));
            }
            if let Some(detail) = &stream.detail {
                label.push_str(&format!("\n{}", crate::text::safe(detail)));
            }
        }
        let mode = if auto { "Auto" } else { "Manual" };
        if let Some(name) = fields.file_type {
            label.push_str(&format!("\nLanguage: {name} ({mode})"));
        } else {
            label.push_str("\nLanguage: Unavailable");
        }
        if fields.line_ending != LineEndingStatus::Hidden || stream.is_none() {
            let ending = match fields.line_ending {
                LineEndingStatus::Known(ending) => ending.label(),
                LineEndingStatus::Detecting => "Detecting…",
                LineEndingStatus::Hidden | LineEndingStatus::Unavailable => "Unavailable",
            };
            label.push_str(&format!("\nLine ending: {ending}"));
        }
        let syntax = if active {
            self.active_highlighting_status()
        } else if language.is_some() {
            "analysis runs when the tab is active".into()
        } else {
            "Plain Text".into()
        };
        label.push_str(&format!("\nHighlighting: {syntax}"));
        if let Some(error) = &self.screen.syntax_notice {
            label.push_str(&format!(
                "\nHighlighting configuration: {}",
                crate::text::safe(error)
            ));
        }
        label
    }

    fn active_highlighting_status(&self) -> String {
        let limits = self.settings.applied.values.syntax();
        let defaults = settings::SyntaxLimits::default();
        use crate::syntax::{Fallback, Status};
        match self.screen.syntax_status {
            Status::Fallback(Fallback::Size) if limits.document != defaults.document => {
                format!("document exceeds {} bytes", limits.document)
            }
            Status::Fallback(Fallback::Line) if limits.line != defaults.line => {
                format!("a line exceeds {} bytes", limits.line)
            }
            Status::Fallback(Fallback::Timeout) if limits.timeout != defaults.timeout => {
                format!("analysis exceeded {} ms", limits.timeout.as_millis())
            }
            status => status.message().to_owned(),
        }
    }

    fn field_open(&self) -> bool {
        matches!(
            self.modal,
            Some(
                Modal::GoTo(_)
                    | Modal::OpenRemote(_)
                    | Modal::Open(_)
                    | Modal::SessionName { .. }
                    | Modal::GroupChooser(_)
                    | Modal::RenameGroup(_)
                    | Modal::Tabs(_)
            )
        ) || self.search_field_focused()
            || self.folder_naming()
            || matches!(self.modal, Some(Modal::Settings))
                && self
                    .settings_ui
                    .as_ref()
                    .is_some_and(|draft| draft.editing())
    }
    /// Preserve valid focus and invalidate capture after geometry or overlay changes.
    pub fn sync_layout(&mut self, layout: &LayoutSnapshot) {
        self.document_columns = layout.document_size().0;
        let view = layout.signature.scroll_view();
        if view != self.scroll_view {
            self.scroll_view = view;
            self.help_scroll = 0;
        }
        self.settle_tab_strip(None);
        if let Some(panel) = &mut self.folder
            && let Some(geometry) = layout.folder
            && !geometry.collapsed
        {
            panel.set_rows_shown(usize::from(geometry.tree.height));
        }
        self.folder_deferred_menu(layout);
        // Once every tab fits, a scroll position means nothing; keeping it
        // would hide the active tab again after the window narrows. A group
        // that is being expanded can still need the position.
        if layout
            .tab_scroll
            .is_some_and(|scroll| scroll.last_start == 0)
            && self
                .tab_strip
                .is_some_and(|strip| !strip.requested && strip.toggled.is_none())
        {
            self.tab_strip = None;
        }
        self.search_resize_results(layout.search_result_rows());
        if matches!(self.modal, Some(Modal::SearchDetails(_))) {
            self.help_scroll = self.help_scroll.min(layout.search_details_scroll_limit);
        }
        if matches!(self.modal, Some(Modal::ReplaceAll(_))) {
            // A resize or a newly counted scope can shorten the text.
            self.help_scroll = self.help_scroll.min(layout.dialog_scroll_limit);
        }
        if let Some(Modal::Open(picker)) = &mut self.modal {
            picker.top = picker.list_start(layout.list_rows());
        }
        if let Some(Modal::OpenRemote(dialog)) = &mut self.modal {
            dialog.top = dialog.list_start(layout.list_rows());
        }
        if let Some(Modal::Tabs(pane)) = &mut self.modal
            && layout.overlay.is_some()
        {
            pane.shown(&self.screen, layout.list_rows());
        }
        if let Some(Control::Search(index @ (0 | 1))) = self.focus {
            self.search.field = index;
        }
        if self.question().is_some() {
            self.sync_question(layout);
            return;
        }
        if layout.next(None, false).is_none() {
            self.capture = None;
            return;
        }
        if let Some(Modal::Menu(menu)) = self.modal {
            self.focus = Some(if menu.commands_focused {
                Control::MenuItem(menu.row)
            } else {
                Control::MenuCategory(menu.category)
            });
        }
        // A layout built before a resize scrolled the name field back into
        // view lacks its target for one pass; the field keeps the focus.
        let naming = self.focus == Some(Control::FolderName)
            && self.modal.is_none()
            && !self.help
            && self.folder.as_ref().is_some_and(|panel| {
                layout.folder.is_some_and(|geometry| {
                    !geometry.collapsed && panel.edit_in_view(usize::from(geometry.tree.height))
                })
            });
        if self.focus != Some(Control::FolderTree)
            && let Some(panel) = &mut self.folder
        {
            panel.name_is_gone = false;
        }
        if !naming && !self.focus.is_some_and(|focus| layout.contains(focus)) {
            if layout.search_bounds().is_some()
                && matches!(
                    self.focus,
                    Some(Control::Search(_) | Control::SearchList | Control::SearchResult(_))
                )
            {
                self.search_focus(0);
            } else if self.focus == Some(Control::FolderName)
                && layout.contains(Control::FolderTree)
                && let Some(panel) = &mut self.folder
            {
                // The name field is gone: what it was for is, or a dialog closed
                // it. The rest of the name may not go into the document.
                panel.name_is_gone = true;
                self.focus = Some(Control::FolderTree);
            } else {
                self.focus = if layout.contains(Control::Content) {
                    Some(Control::Content)
                } else if matches!(self.modal, Some(Modal::Tabs(_))) {
                    // The button that had it does not apply to the target.
                    Some(Control::TabList)
                } else if matches!(self.modal, Some(Modal::Confirm(..))) {
                    // Save goes away with the connection to its server. What
                    // the user presses next must not be Discard.
                    Some(Control::ConfirmCancel)
                } else {
                    layout.next(None, false)
                };
            }
        }
        if self
            .capture
            .is_some_and(|capture| capture.generation != layout.generation)
        {
            self.capture = None;
        }
    }
    /// Keep a press when only background state redraws the layout, such as
    /// startup finishing or another tab loading between press and release.
    ///
    /// The press on a control survives only while it keeps its exact cells and
    /// the press point still hits it. The text never moves for such a change. A
    /// menu can, but its release shows whether that is still outside.
    ///
    /// In the files of a server also when a listing comes, which can take a
    /// while there. Cancel and Change have nothing to do with it.
    pub(crate) fn preserve_unchanged_press(
        &mut self,
        previous: &LayoutSnapshot,
        next: &LayoutSnapshot,
    ) {
        if let Some(capture) = &mut self.capture
            && capture.generation == previous.generation
            && (previous.only_background_changed(next)
                || matches!(capture.control, Control::PathCancel | Control::PickerChange)
                    && previous.contains(Control::PickerChange)
                    && next.contains(Control::PickerChange))
            && match capture.control {
                Control::Content | Control::PaneOutside => true,
                control => {
                    previous.target_area(control) == next.target_area(control)
                        && next.hit(capture.x, capture.y) == Some(control)
                }
            }
        {
            capture.generation = next.generation;
        }
    }

    /// Note when something else comes up under the pointer.
    pub(crate) fn follow_target(&mut self, previous: &LayoutSnapshot, next: &LayoutSnapshot) {
        let (x, y) = self.pointer_cell;
        if previous.hit(x, y) != next.hit(x, y) {
            self.target_changed = Some(Instant::now());
        }
    }

    /// Keep a press on Save As's Save when only the listing or its highlight
    /// redrew, such as a background lookup reply or checkpoint arriving between
    /// press and release. The press survives only while Save still submits the
    /// same field text from the same request, the terminal keeps its size, and
    /// Save keeps its exact cells.
    pub(crate) fn preserve_save_press(&mut self, previous: &LayoutSnapshot, next: &LayoutSnapshot) {
        let (Some(capture), Some(Modal::Open(dialog)), Some(seen)) =
            (&mut self.capture, &self.modal, &self.save_press)
        else {
            return;
        };
        if capture.control == Control::PickerOpen
            && capture.generation == previous.generation
            && seen.press == capture.press
            && seen.request == dialog.generation
            && seen.field == dialog.field.text
            && dialog.field_target
            && !dialog.field.native_only
            && previous.area == next.area
            && previous.target_area(Control::PickerOpen) == next.target_area(Control::PickerOpen)
            && next.hit(capture.x, capture.y) == Some(Control::PickerOpen)
        {
            capture.generation = next.generation;
        }
    }

    /// Install the latest prepared viewport; an Arc shares drawing and pointer geometry.
    pub fn update(&mut self, mut screen: Screen, pending: bool) {
        let viewport = |screen: &Screen| {
            screen
                .view
                .as_ref()
                .map(|view| (view.revision, view.generation, view.top, view.left))
        };
        if self.screen.document != screen.document
            || self.screen.tab != screen.tab
            || viewport(&self.screen) != viewport(&screen)
        {
            self.reset_editor_clicks();
        }
        if screen.settings_generation != self.settings_generation {
            screen.syntax_projection = None;
            screen.syntax_status = crate::syntax::Status::Preparing;
        }
        if self.syntax_epoch != screen.syntax_epoch {
            screen.syntax_projection = None;
            if screen.syntax_status == crate::syntax::Status::Ready {
                screen.syntax_status = crate::syntax::Status::Preparing;
            }
        }
        if self
            .switching
            .is_some_and(|sequence| screen.acknowledged >= sequence)
        {
            self.switching = None;
        }
        if self.screen.tab != screen.tab
            || self.capture.is_some_and(|capture| {
                capture.control == Control::Content
                    && (self.screen.document != screen.document
                        || (!pending && screen.pointer_press != Some(capture.press)))
            })
        {
            self.capture = None;
        }
        // The first tab of an empty session takes the focus, unless the
        // search window holds it: choosing an unopened file's result opens
        // that tab, and the keys must keep moving through the results. A chip
        // that was just expanded from the keyboard keeps it too.
        let searching = self.search.open
            && matches!(
                self.focus,
                Some(Control::Search(_) | Control::SearchList | Control::SearchResult(_))
            );
        let chip_used =
            matches!(self.focus, Some(Control::TabGroup(id)) if self.chip_used == Some(id));
        // So does the page of a session that is not connected and has no tab:
        // Enter is its button.
        let session = |screen: &Screen| screen.session.as_ref().map(|session| session.id);
        let has_page = screen.unconnected.is_some() && session(&self.screen) != session(&screen);
        let has_first_tab = self.screen.tab.is_none() && screen.tab.is_some();
        if (has_first_tab || (has_page && screen.tab.is_none()))
            && self.modal.is_none()
            && !self.help
            && !searching
            && !chip_used
        {
            self.focus = Some(Control::Content);
        }
        if self
            .screen
            .view
            .as_ref()
            .zip(screen.view.as_ref())
            .is_some_and(|(old, new)| !Arc::ptr_eq(old, new))
        {
            self.dirty = true;
        }
        self.clipboard_feedback = self
            .clipboard_feedback
            .take()
            .filter(|feedback| feedback.applies_to(&screen));
        if self
            .ignored_input
            .is_some_and(|tab| tab != screen.tab || (!screen.loading && self.switching.is_none()))
        {
            self.ignored_input = None;
        }
        self.update_status(&screen);
        self.sync_search_selection(&screen.search.rows);
        let tabs = |screen: &Screen| {
            let tabs = screen.tabs.iter().map(|tab| (tab.id, tab.placement));
            tabs.collect::<Vec<_>>()
        };
        if let Some(Modal::Sessions(dialog)) = &mut self.modal
            && dialog.moving.is_some()
            && tabs(&self.screen) != tabs(&screen)
        {
            dialog.click = None;
            self.capture = None;
        }
        let acknowledged = screen.acknowledged;
        self.screen = screen;
        if self.tab_close.as_ref().is_some_and(|batch| {
            batch
                .removing
                .is_some_and(|tab| !self.screen.tabs.iter().any(|t| t.id == tab))
        }) {
            self.finish_tab_close();
        }
        self.placing &= pending;
        self.follow_tabs();
        self.follow_tab_menu();
        self.follow_groups();
        self.follow_rename();
        self.follow_move();
        self.follow_shown_session();
        self.settle_tab_strip(Some(acknowledged));
        self.sync_find_focus();
        self.pending = pending;
        self.dirty = true;
    }
    /// Consume asynchronous guard/save events without allowing a stale save to close work.
    pub fn event(&mut self, event: Event) -> Option<Intent> {
        if matches!(&event, Event::StreamGuard(sequence,..)|Event::Guard(sequence,..)|Event::KeptGuard(sequence,..)|Event::NotKept(sequence,..)|Event::Unsaved(sequence,..)|Event::QuitTabs(sequence,..)|Event::Proceed(sequence,..)|Event::CloseSkipped(sequence,..)|Event::Uncertain(sequence,..)|Event::QuitReady(sequence) if self.guard_request!=Some(*sequence))
        {
            return None;
        }
        match event {
            Event::ProfileUnavailable(message) | Event::Notice(message) => self.message(&message),
            Event::Outcome(message) => {
                self.show_outcome(StatusMessage::new(Severity::Info, &message));
            }
            Event::MoveWaiting(gate, error) => {
                if let Some(Modal::Sessions(dialog)) = &mut self.modal
                    && dialog
                        .pending
                        .as_ref()
                        .is_some_and(|p| Arc::ptr_eq(p, &gate))
                {
                    dialog.error = Some(error);
                    self.dirty = true;
                }
            }
            Event::Moved(gate, result) => self.move_reply(&gate, result),
            Event::Placed(gate, result) => self.placement_reply(&gate, result),
            Event::CloseSurvey(summary) => self.close_survey(summary),
            Event::CloseSaveAs(plan, tab, progress) => {
                return self.close_save_as(plan, tab, progress);
            }
            Event::CloseCommitting(plan) => self.close_committing(plan),
            Event::CloseWaiting(plan, note) => self.close_waiting(plan, note),
            Event::Closed(plan, result) => self.close_reply(plan, result),
            Event::Sessions(rows, next) => return self.sessions_reply(rows, next),
            Event::FolderEntry(id, result) => return self.folder_entry_done(id, result),
            Event::FolderEntryOnServer(answer) => return self.folder_server_answer(answer),
            Event::FolderEntryLost(id, message) => self.folder_entry_lost(id, &message),
            Event::FolderDelete(id, reply) => self.folder_delete_reply(id, reply),
            Event::FolderPanelUnsaved(id) => self.folder_unsaved(id),
            Event::ScratchConflict(conflict, message) => {
                self.message(&message);
                if self.modal.is_none() || self.guard_request.is_some() {
                    let had_guard = self.guard_request.is_some();
                    self.stop_guard(&message);
                    self.help = false;
                    self.capture = None;
                    self.modal = Some(Modal::ScratchConflict(conflict, message));
                    self.focus = Some(Control::KeepEditing);
                    self.dirty = true;
                    if had_guard {
                        return Some(Intent::Editor(Action::CancelGuard));
                    }
                }
            }
            Event::Exported(message) => {
                self.export_feedback = Some(StatusMessage::new(Severity::Info, &message));
                self.dirty = true;
            }
            Event::PersistenceFailed(tab, after, message) => {
                let guarded = self.guard_request.is_some();
                self.stop_guard(&message);
                self.save_error_tab = Some(tab);
                self.persistence_retry = after;
                self.help = false;
                self.modal = Some(Modal::PersistenceError(message));
                self.focus = Some(Control::RecoveryErrorCancel);
                self.capture = None;
                self.help_scroll = 0;
                self.dirty = true;
                if guarded {
                    return Some(Intent::Editor(Action::CancelGuard));
                }
            }
            Event::RecoveryPage(generation, page) => {
                if let Some(Modal::Recovery(dialog)) = &mut self.modal
                    && dialog.generation == generation
                {
                    dialog.page = page;
                    dialog.highlight = dialog
                        .highlight
                        .min(dialog.page.rows.len().saturating_sub(1));
                    dialog.loading = false;
                    dialog.revision = dialog.revision.wrapping_add(1);
                    self.capture = None;
                    self.dirty = true;
                }
            }
            Event::QuitReady(_) => return Some(Intent::QuitConfirmed),
            Event::RemoveFailed(tab, message) => {
                if let Some(batch) = &self.tab_close {
                    self.guard_return = batch.surface(tab);
                }
                let next = self.event(Event::Failure(message));
                // A dialog that shows the failure itself leaves the batch open.
                self.forget_tab_close();
                return next;
            }
            Event::RemoveKept { tab, name, reason } => {
                let batch = self.tab_close.as_mut().filter(|batch| batch.total > 1);
                let Some(batch) = batch.filter(|batch| batch.closed.contains(&tab)) else {
                    if self.has_moved_on() || self.names_kept() {
                        let last = |batch: &TabCloseBatch| batch.removing == Some(tab);
                        if self.tab_close.as_ref().is_some_and(last) {
                            self.forget_tab_close();
                        }
                        // A batch that is over can have left other tabs before.
                        self.tell_kept(vec![(tab, name)]);
                        return None;
                    }
                    self.message(&reason);
                    return self.event(Event::RemoveFailed(tab, reason));
                };
                batch.closed.retain(|closed| *closed != tab);
                batch.kept.push((tab, name));
                if batch.removing == Some(tab) {
                    self.finish_tab_close();
                }
            }
            Event::AskAgain(tab) => {
                let batch = self.tab_close.take_if(|batch| batch.closed.contains(&tab));
                let Some(mut batch) = batch else {
                    // What the user does by now goes first. The tab stays.
                    if self.has_moved_on() {
                        let entry = self.screen.tabs.iter().find(|entry| entry.id == tab);
                        if let Some(label) = entry.map(|entry| entry.label.clone()) {
                            self.message(&format!(
                                "{label} is still open: other unsaved edits to it have come back"
                            ));
                        }
                        return None;
                    }
                    return self.close_tab(tab);
                };
                batch.closed.retain(|closed| *closed != tab);
                let is_last = batch.removing == Some(tab);
                if !is_last {
                    batch.remaining.push_front(tab);
                    self.tab_close = Some(batch);
                    return None;
                }
                batch.removing = None;
                self.guard_return = batch.surface(tab);
                let guard = Intent::Editor(batch.guard(tab));
                self.tab_close = Some(batch);
                return Some(guard);
            }
            Event::RemoveSkipped(tab, open) => {
                if let Some(batch) = &mut self.tab_close {
                    // A stream tab is gone as soon as its prompt is answered.
                    if open {
                        batch.closed.retain(|closed| *closed != tab);
                    }
                    if batch.removing == Some(tab) {
                        self.finish_tab_close();
                    }
                }
            }
            Event::Failure(message) if matches!(&self.modal,Some(Modal::Sessions(d)) if d.moving.is_some() || d.closing.is_some()) => {
                if let Some(Modal::Sessions(d)) = &mut self.modal {
                    d.loading = false;
                    d.close_busy = false;
                    d.error = Some(message);
                    self.dirty = true;
                }
            }
            Event::Failure(message) => {
                let guarded = self.guard_request.is_some();
                self.stop_guard(&message);
                self.field_paste = None;
                self.field_submit = None;
                self.search_submit_field = None;
                self.guarded_path = None;
                self.guard_request = None;
                self.save_dialog = None;
                self.help = false;
                self.modal = Some(Modal::Details(message, None));
                self.help_scroll = 0;
                self.capture = None;
                self.dirty = true;
                if guarded {
                    return Some(Intent::Editor(Action::CancelGuard));
                }
            }
            Event::OpenFailed(message) => {
                if self.open_errors.len() < OPEN_ERROR_LIMIT {
                    self.open_errors.push_back((message, None));
                }
                self.show_open_error();
            }
            Event::TabOpenFailed(tab, message) => {
                if self.open_errors.len() < OPEN_ERROR_LIMIT {
                    self.open_errors.push_back((message, Some(tab)));
                }
                self.show_open_error();
            }
            Event::QuitTabs(_, tabs) => {
                self.stream_confirmation = None;
                self.quit_remaining = Some(tabs.into());
                return self.next_quit_tab();
            }
            Event::Guard(_, after, true) if self.is_kept_untitled(after) => {
                self.unsaved = self.unsaved_next.take();
                self.ask_about_kept(after);
            }
            Event::Guard(_, after, true) | Event::StreamGuard(_, after, _) => {
                self.stream_confirmation = match event {
                    Event::StreamGuard(_, _, message) => Some(message),
                    _ => None,
                };
                self.guard_busy = false;
                self.discarding = false;
                self.guard_after = Some(after);
                self.unsaved = self.unsaved_next.take();
                self.keep_failed = None;
                self.help = false;
                self.modal = Some(Modal::Confirm(after, None));
                self.focus = Some(self.first_answer(after));
                self.capture = None;
                self.dirty = true;
            }
            Event::Unsaved(_, after, unsaved) => self.unsaved_next = Some((after, unsaved)),
            Event::SavedAll(sequence, report) => return self.saved_all(sequence, &report),
            Event::NotKept(_, after, reason) => self.show_not_kept(after, reason),
            Event::KeptGuard(_, after) => self.ask_about_kept(after),
            Event::KeptCopied(tab, text) => self.kept_copied(tab, text),
            Event::Guard(_, after, false) | Event::Proceed(_, after) => return self.proceed(after),
            Event::CloseSkipped(_, tab) => return self.advance_tab_close(tab, false),
            Event::Uncertain(_, after, job) => {
                self.guard_busy = false;
                self.discarding = false;
                self.guard_after = Some(after);
                self.capture = None;
                self.modal = Some(Modal::Confirm(after, Some(job)));
                self.focus = Some(Control::ConfirmCancel);
                self.dirty = true;
            }
            Event::NeedSaveAs(sequence, tab) => {
                if self.save_dialog == Some(sequence) {
                    return self.open_picker(picker::Mode::Save, Some(tab), None);
                }
            }
            Event::NeedGuardSaveAs(sequence, after, tab) => {
                if self.guard_request == Some(sequence) {
                    return self.open_picker(picker::Mode::Save, Some(tab), Some(after));
                }
            }
            Event::GuardSaveStopped(sequence) => {
                if self.guard_request == Some(sequence) {
                    let plan = self.close_plan;
                    self.restore_guard_surface();
                    self.dirty = true;
                    return plan.map(|plan| {
                        Intent::Editor(Action::CloseSession(
                            crate::editor::shared::CloseCommand::Cancel(plan),
                        ))
                    });
                }
            }
            Event::Saved(tab, result, message) => {
                let guarded = self
                    .guard_after
                    .is_some_and(|after| after.target().or(self.screen.tab) == Some(tab));
                // The shown tab's own message tells it too, and that may have
                // gone on to something newer before this event was read. A tab
                // that is about to close takes its message along.
                if self.screen.tab != Some(tab) || self.switching.is_some() || guarded {
                    self.message(&message);
                }
                if matches!(
                    result,
                    SaveResult::Failed
                        | SaveResult::Conflict(_)
                        | SaveResult::ChangedMeanwhile(..)
                        | SaveResult::Uncertain
                ) && !(self.discarding && guarded && result == SaveResult::Uncertain)
                    && (guarded || (self.guard_request.is_none() && self.modal.is_none()))
                {
                    let had_guard = self.guard_request.is_some();
                    self.stop_guard(&message);
                    self.save_error_tab = Some(tab);
                    self.capture = None;
                    self.help = false;
                    (self.modal, self.focus) = match result {
                        SaveResult::Conflict(conflict) => (
                            Some(Modal::SaveConflict(conflict, message, None)),
                            Some(Control::KeepEditing),
                        ),
                        // Never on Overwrite: the user has not read it yet.
                        SaveResult::ChangedMeanwhile(conflict, warning) => (
                            Some(self.changed_meanwhile(conflict, &warning)),
                            Some(Control::KeepEditing),
                        ),
                        _ => (Some(Modal::SaveError(message)), Some(Control::PathCancel)),
                    };
                    self.help_scroll = 0;
                    self.dirty = true;
                    if had_guard {
                        return Some(Intent::Editor(Action::CancelGuard));
                    }
                }
            }
            Event::FieldPaste(generation, result) => {
                let pending = self.field_paste.take()?;
                if pending.generation != generation {
                    self.field_paste = Some(pending);
                    return None;
                }
                if !self.field_open()
                    && !(pending.search_field.is_some() && self.search.open && self.modal.is_none())
                {
                    return None;
                }
                let mut accepted = match result {
                    Ok(text) => {
                        self.apply_target_field_edit(pending.search_field, FieldEdit::Text(text))
                    }
                    Err(error) => {
                        self.field_message(&error);
                        false
                    }
                };
                let mut error = self.field_error.clone();
                for edit in pending.edits {
                    if !self.apply_target_field_edit(pending.search_field, edit) {
                        accepted = false;
                        error = self.field_error.clone();
                    }
                }
                if error.is_some() {
                    self.field_error = error;
                }
                if accepted && pending.submit {
                    self.field_submit = Some(generation);
                }
                self.dirty = true;
                if pending.search_field.is_none()
                    && matches!(self.modal, Some(Modal::Open(_)))
                    && !pending.submit
                    && accepted
                {
                    return self.inspect_picker(picker::Inspect::Preview);
                }
                if let Some(field) = pending.search_field {
                    return Some(if field == 1 {
                        Intent::Editor(Action::InvalidateReplacement)
                    } else {
                        self.invalidate_search_rows()
                    });
                }
            }
        }
        None
    }
    /// Register the exact accepted save intention before asynchronous dialog delivery.
    pub fn expect_save_dialog(&mut self, sequence: u64) {
        self.save_dialog = Some(sequence);
    }
    /// Only the latest admitted close/replacement decision may act on the UI.
    pub fn expect_guard(&mut self, sequence: u64) {
        if self.guard_focus.is_none() {
            self.guard_focus = self.focus;
        }
        self.guard_request = Some(sequence);
    }
    /// Remember which tab's asynchronous outcome can resolve a guard.
    pub fn expect_guard_for(&mut self, sequence: u64, after: After) {
        // A batch still waiting on its final removal is over once another
        // guard starts, so that guard cannot inherit its return to Tabs.
        if self
            .tab_close
            .as_ref()
            .is_some_and(|batch| batch.removing.is_some())
        {
            self.forget_tab_close();
        }
        self.expect_guard(sequence);
        self.guard_after = Some(after);
    }
    /// Begin a guarded next action once the document owner has acknowledged safety.
    fn proceed(&mut self, after: After) -> Option<Intent> {
        self.modal = None;
        self.help = false;
        self.dirty = true;
        match after {
            After::Quit => Some(Intent::Quit),
            After::QuitTab(_) => self.next_quit_tab(),
            After::CloseSession(_) => self.close_step(),
            After::Close(tab) => self.advance_tab_close(tab, true),
        }
    }

    /// Advance an ordered close after removal is authorized or the tab is gone.
    fn advance_tab_close(&mut self, tab: TabId, authorized: bool) -> Option<Intent> {
        self.modal = None;
        self.help = false;
        self.dirty = true;
        let batch = self
            .tab_close
            .take()
            .filter(|batch| batch.removing.is_none());
        self.abort_guard();
        let remove = authorized.then_some(Intent::Editor(Action::RemoveTab(tab)));
        let Some(mut batch) = batch else {
            return remove;
        };
        batch.closed.extend(authorized.then_some(tab));
        let tabs = &self.screen.tabs;
        let next = std::iter::from_fn(|| batch.remaining.pop_front())
            .find(|&id| id != tab && tabs.iter().any(|t| t.id == id));
        let Some(next) = next else {
            if authorized {
                batch.removing = Some(tab);
                self.guard_return = batch.surface(tab);
                self.tab_close = Some(batch);
            } else {
                self.tab_close = Some(batch);
                self.finish_tab_close();
            }
            return remove;
        };
        batch.position = batch.total - batch.remaining.len();
        self.guard_return = batch.surface(next);
        let guard = Intent::Editor(batch.guard(next));
        self.tab_close = Some(batch);
        Some(match remove {
            Some(remove) => Intent::Sequence(vec![remove, guard]),
            None => guard,
        })
    }

    /// Begin closing `tabs`, one at a time in the given order. They are the
    /// tabs of `section`, if given, and `pane` is where the request came from.
    fn start_tab_close(
        &mut self,
        tabs: VecDeque<TabId>,
        section: Option<Placement>,
        pane: Option<tabs::Pane>,
    ) -> Option<Intent> {
        let (batch, first) = TabCloseBatch::new(tabs, section, pane)?;
        Some(self.begin_tab_close(batch, first))
    }

    /// Begin a batch with its `first` tab.
    fn begin_tab_close(&mut self, batch: TabCloseBatch, first: TabId) -> Intent {
        self.forget_tab_close();
        self.modal = None;
        self.guard_return = batch.surface(first);
        let guard = Intent::Editor(batch.guard(first));
        self.tab_close = Some(batch);
        self.capture = None;
        self.dirty = true;
        guard
    }

    /// The last tab of a batch was closed or skipped. Close Tabs to the Left
    /// and Right say how many they closed. A section's batch says when that is
    /// none, because another window put them all elsewhere. A batch without the
    /// tabs that another window keeps ends as one that stopped at the first.
    fn finish_tab_close(&mut self) {
        self.guard_return = None;
        let Some(mut batch) = self.tab_close.take() else {
            return;
        };
        match batch.closed.len() {
            _ if batch.section.is_none() => {}
            0 if batch.kept.is_empty() => self.message(groups::TABS_CHANGED),
            0 => {}
            _ if batch.beside.is_none() => {}
            1 => self.message("Closed 1 tab"),
            closed => self.message(&format!(
                "Closed {} tabs",
                crate::text::grouped(closed as u64)
            )),
        }
        let kept = std::mem::take(&mut batch.kept);
        if self.has_moved_on() {
            self.tell_kept(kept);
            return;
        }
        if let Some((&(first, _), text)) = kept.first().zip(kept_text(&kept)) {
            self.guard_return = batch.surface(first);
            self.tab_close = Some(batch);
            self.event(Event::Failure(text));
        }
    }

    /// Whether the user is doing something else by now, which an answer to an
    /// earlier close must leave as it is.
    fn has_moved_on(&self) -> bool {
        self.guard_request.is_some() || self.modal.is_some() || self.help
    }

    /// Name the tabs that another window keeps open, in the status row. Those
    /// that it names already stay in it.
    fn tell_kept(&mut self, kept: Vec<(TabId, String)>) {
        if !self.names_kept() {
            self.kept.clear();
        }
        for (tab, name) in kept {
            // A second Close Tab before the answer has an answer of its own.
            if self.kept.iter().all(|(named, _)| *named != tab) {
                self.kept.push((tab, name));
            }
        }
        if let Some(text) = kept_text(&self.kept) {
            self.message(&text);
        }
    }

    /// Whether the status row names tabs that another window keeps open.
    pub(crate) fn names_kept(&self) -> bool {
        kept_text(&self.kept).is_some_and(|text| self.is_notice(&text))
    }

    /// Give up the rest of a batch of closes, if there is one, and the way back
    /// to where it began.
    fn forget_tab_close(&mut self) {
        self.guard_return = None;
        if let Some(batch) = self.tab_close.take() {
            self.tell_kept(batch.kept);
        }
    }

    fn next_quit_tab(&mut self) -> Option<Intent> {
        self.quit_target = self.quit_remaining.as_mut()?.pop_front();
        let next = self.quit_target.as_ref().map(|(tab, _)| *tab);
        self.modal = None;
        self.dirty = true;
        Some(next.map_or(Intent::Quit, |tab| {
            Intent::Editor(Action::Guard(After::QuitTab(tab)))
        }))
    }
    fn abort_guard(&mut self) {
        self.stream_confirmation = None;
        self.keep_failed = None;
        self.unsaved = None;
        self.unsaved_next = None;
        self.kept_question = None;
        self.guard_request = None;
        self.guarded_path = None;
        self.save_dialog = None;
        self.quit_remaining = None;
        self.quit_target = None;
        self.close_plan = None;
        self.close_progress = None;
        self.guard_busy = false;
        self.discarding = false;
        self.guard_after = None;
        self.forget_tab_close();
        self.focus = self.guard_focus.take().or(self.focus);
    }

    /// Where a scrolled strip starts, while that scroll still applies: the
    /// active tab is unchanged and the strip still has the unit it starts at.
    pub(crate) fn strip_first(&self) -> Option<StripStart> {
        self.tab_strip
            .filter(|strip| self.screen.tab == strip.active || self.screen.tab == strip.from)
            .map(|strip| strip.start)
            .filter(|start| ui::has_anchor(&self.screen, start.first))
    }

    /// Forget a strip position whose tab is no longer active, and finish a
    /// pending heading switch once it lands.
    ///
    /// `acknowledged` is the editor's latest handled sequence, given with a
    /// new screen. A pending switch that the editor never accepted, or has
    /// handled without landing, is forgotten then.
    fn settle_tab_strip(&mut self, acknowledged: Option<u64>) {
        let active = self.screen.tab;
        match &mut self.tab_strip {
            // A requested switch reaches the editor before the next screen;
            // one still requested then was refused.
            Some(strip) if strip.requested && acknowledged.is_none() => {}
            Some(strip) if strip.requested => self.tab_strip = None,
            Some(strip)
                if let Some(group) = strip.toggled
                    && strip.switch.is_some_and(|switch| {
                        acknowledged.is_some_and(|acknowledged| acknowledged >= switch)
                    }) =>
            {
                strip.toggled = None;
                // A tab that was not shown before comes into view, where a pinned
                // one always is. Otherwise the chip stays there, an expanded one
                // with its first heading.
                let mut tabs = self.screen.tabs.iter();
                let scrolls =
                    tabs.any(|tab| Some(tab.id) == active && tab.placement != Placement::Pinned);
                strip.start.reveal = Some(match active {
                    Some(tab) if strip.from != active && scrolls => ui::StripAnchor::Tab(tab),
                    _ => ui::StripAnchor::Group(group),
                });
                strip.active = active;
                strip.from = active;
                strip.switch = None;
            }
            Some(strip) if strip.active == active && strip.toggled.is_none() => {
                strip.from = active;
                strip.switch = None;
            }
            Some(strip)
                if strip.from == active
                    && acknowledged.is_none_or(|acknowledged| {
                        strip.switch.is_some_and(|switch| acknowledged < switch)
                    }) => {}
            _ => self.tab_strip = None,
        }
    }

    /// Set up a heading click's pending switch from `from` to `to`, for
    /// tests outside this module.
    #[cfg(test)]
    pub(crate) fn pin_strip_switch(&mut self, from: TabId, to: TabId) {
        self.screen.tab = Some(from);
        self.tab_strip = Some(TabStrip {
            active: Some(to),
            from: Some(from),
            switch: None,
            requested: true,
            toggled: None,
            start: StripStart {
                first: ui::StripAnchor::Tab(to),
                reveal: None,
            },
        });
    }

    /// Record that the editor accepted a tab switch as `sequence`.
    ///
    /// The strip's own pending heading switch keeps its position until the
    /// editor handles it; any other switch forgets the position at once.
    pub(crate) fn tab_switch_submitted(&mut self, sequence: u64) {
        match &mut self.tab_strip {
            Some(strip) if strip.requested => {
                strip.requested = false;
                strip.switch = Some(sequence);
            }
            _ => self.tab_strip = None,
        }
    }

    /// Shift the tab strip by `step` units, within the window the layout allows.
    ///
    /// A focused arrow that disappears at either end hands focus to the
    /// heading or chip beside it, so keyboard users stay in the strip.
    fn scroll_tab_strip(&mut self, step: isize, layout: &LayoutSnapshot) {
        let Some(scroll) = layout.tab_scroll else {
            return;
        };
        if scroll.last_start == 0 {
            return;
        }
        let start = scroll
            .start
            .saturating_add_signed(step)
            .min(scroll.last_start);
        self.pin_tab_strip(&scroll, start, self.screen.tab);
        let edge = match self.focus {
            Some(Control::TabStripPrev) if start == 0 => ui::edge(&self.screen, false),
            Some(Control::TabStripNext) if start == scroll.last_start => {
                ui::edge(&self.screen, true)
            }
            _ => None,
        };
        if edge.is_some() {
            self.focus = edge;
        }
    }

    /// Keep the strip starting at the unit `start` while `active` is active.
    fn pin_tab_strip(&mut self, scroll: &ui::TabScroll, start: usize, active: Option<TabId>) {
        if let Some(first) = ui::anchor_at(&self.screen, scroll, start) {
            self.tab_strip = Some(TabStrip {
                active,
                from: self.screen.tab,
                switch: None,
                requested: false,
                toggled: None,
                start: StripStart {
                    first,
                    reveal: None,
                },
            });
            self.dirty = true;
        }
    }

    /// Switch to a heading chosen in the strip without moving the strip.
    ///
    /// The switch is always sent, even to the tab shown as active, because an
    /// earlier switch may still be pending.
    fn strip_switch(&mut self, tab: TabId, layout: &LayoutSnapshot) -> Option<Intent> {
        // Nothing is held when every tab fits, so a later, narrower window
        // still follows the active tab.
        if layout
            .tab_scroll
            .is_some_and(|scroll| scroll.last_start > 0)
        {
            self.hold_strip(layout, Some(tab), None);
        }
        self.tab_change(Action::Switch(tab))
    }

    /// Hold the strip where it is through the switch requested next: to `tab`
    /// or, for the chip of a group that is `toggled`, to the tab that the editor
    /// shows then. The switch is marked as the strip's own so it keeps the
    /// position.
    fn hold_strip(
        &mut self,
        layout: &LayoutSnapshot,
        tab: Option<TabId>,
        toggled: Option<crate::recovery::Id>,
    ) {
        if let Some(scroll) = layout.tab_scroll {
            self.pin_tab_strip(&scroll, scroll.start, tab.or(self.screen.tab));
            if let Some(strip) = &mut self.tab_strip {
                strip.requested = true;
                strip.toggled = toggled;
            }
        }
    }

    /// Remember the Tabs pane a close started from, before an error that
    /// stops the close replaces it. Any other error forgets an older return.
    fn keep_error_return(&mut self) {
        let stopped = self.tab_close.as_ref().zip(self.guard_return.as_ref());
        self.error_return = stopped.and_then(|(batch, surface)| {
            let Modal::Tabs(pane) = surface else {
                return None;
            };
            let focus = if batch.from_menu {
                Control::TabList
            } else {
                Control::TabsButton(pane.close_button())
            };
            Some((pane.clone(), focus))
        });
    }

    /// Reopen the Tabs pane after its close stopped at a dismissed error,
    /// with the focus on the button that began the close or, when that was a
    /// context menu, on the list.
    fn reopen_after_error(&mut self) {
        if let Some((pane, focus)) = self.error_return.take() {
            self.show_tabs(pane, focus);
        }
    }

    fn restore_guard_surface(&mut self) {
        let back = self.guard_return.take();
        self.abort_guard();
        self.modal = back;
        self.follow_tabs();
    }

    /// Stop what is under way at a failure, which an alert is about to tell. The
    /// message of its tab tells it too, and must not end the names of the tabs
    /// that another window keeps.
    fn stop_guard(&mut self, message: &str) {
        self.keep_error_return();
        self.abort_guard();
        if self.names_kept() {
            self.heard(message);
        }
    }

    /// Clear pending field input before creating a new modal.
    fn reset_path_field(&mut self) {
        self.field_generation = self.field_generation.wrapping_add(1);
        self.field_paste = None;
        self.field_submit = None;
        self.search_submit_field = None;
        self.field_error = None;
        self.save_dialog = None;
        self.help = false;
        self.capture = None;
        self.dirty = true;
    }

    /// Open command-line URLs once settings are applied, in argument order.
    ///
    /// A URL the editor queue cannot take yet stays pending for the next poll.
    /// A URL refused by the settings is reported like a path that failed to open.
    fn open_startup_urls(&mut self, mut editor: Option<&mut crate::editor::Editor>) {
        while let Some(text) = self.startup_urls.first() {
            match self.remote_request(text) {
                Ok(request) => {
                    if editor
                        .as_deref_mut()
                        .is_some_and(|bridge| !bridge.submit(Action::OpenUrl(Box::new(request))))
                    {
                        break;
                    }
                }
                Err(error) => {
                    let message = format!("{}: {error}", crate::text::safe(text));
                    if self.open_errors.len() < OPEN_ERROR_LIMIT {
                        self.open_errors.push_back((message, None));
                    }
                }
            }
            self.startup_urls.remove(0);
        }
        self.show_open_error();
    }

    /// The stream status of `tab`, whether or not it is the active tab.
    pub(crate) fn stream_status(&self, tab: TabId) -> Option<&crate::editor::StreamStatus> {
        if self.screen.tab == Some(tab) {
            self.screen.stream.as_ref()
        } else {
            self.screen
                .tabs
                .iter()
                .find(|entry| entry.id == tab)?
                .stream
                .as_ref()
        }
    }

    /// Flip Follow of a Stdin or Follow tab, or say why not.
    pub(crate) fn follow_intent(&mut self, tab: TabId) -> Option<Intent> {
        if self
            .stream_status(tab)
            .is_some_and(|status| status.remote.is_none())
        {
            return Some(Intent::Editor(Action::ToggleFollow(tab)));
        }
        self.message("Follow applies to Stdin and Follow tabs");
        None
    }

    /// Flip Poll of a remote tab, or say why not.
    ///
    /// Turning Poll on is refused while Settings > Remote > Poll remote tabs
    /// is off; turning it off is always allowed.
    pub(crate) fn poll_intent(&mut self, tab: TabId) -> Option<Intent> {
        let Some(poll) = self
            .stream_status(tab)
            .and_then(|status| status.poll.as_ref())
        else {
            self.message("Poll applies to remote tabs");
            return None;
        };
        if !poll.enabled
            && !self
                .settings
                .applied
                .values
                .flag(crate::settings::Flag::PollEnabled)
        {
            self.message(crate::editor::polling::POLL_OFF);
            return None;
        }
        Some(Intent::Editor(Action::TogglePoll(tab)))
    }

    /// Check a remote tab now, or say why not.
    pub(crate) fn refresh_intent(&mut self, tab: TabId) -> Option<Intent> {
        use crate::editor::polling::Activity;
        let Some(status) = self
            .stream_status(tab)
            .filter(|status| status.remote.is_some())
        else {
            self.message("Refresh applies to remote tabs");
            return None;
        };
        if !status.stopped
            || status
                .poll
                .as_ref()
                .is_some_and(|poll| poll.activity != Activity::Idle)
        {
            self.message(crate::editor::polling::CHECK_RUNNING);
            return None;
        }
        Some(Intent::Editor(Action::RefreshRemote(tab)))
    }

    /// Check a typed or command-line URL against the applied Remote settings.
    pub(crate) fn remote_request(&self, text: &str) -> Result<crate::remote::Request, String> {
        let url = crate::remote::Url::parse(text)?;
        let policy = self.settings.applied.remote_policy();
        policy.check_start(&url)?;
        Ok(crate::remote::Request::new(url, Arc::new(policy)))
    }

    fn open_go_to(&mut self) {
        if self.modal.is_none() {
            self.opener = self.focus;
        }
        self.reset_path_field();
        self.go_to_waiting = false;
        self.modal = Some(Modal::GoTo(String::new()));
        self.focus = Some(Control::PathField);
    }

    fn show_open_error(&mut self) {
        if self.modal.is_none()
            && self.guard_request.is_none()
            && !self.help
            && let Some((error, tab)) = self.open_errors.pop_front()
        {
            self.opener = self.focus;
            self.modal = Some(Modal::Details(error, tab));
            self.focus = Some(Control::DetailsClose);
            self.help_scroll = 0;
            self.capture = None;
            self.dirty = true;
        }
    }

    /// Look up the guarded tab's label even when it is inactive.
    pub fn tab_label(&self, tab: Option<TabId>) -> &str {
        let mut tabs = self.screen.tabs.iter();
        let shown = tabs.find(|t| Some(t.id) == tab).map(|t| &t.label);
        let hidden = || self.hidden_tab(tab).map(|t| &t.label);
        shown.or_else(hidden).map_or("Untitled", |label| label)
    }

    /// A tab of the window in another session than the one on screen.
    fn hidden_tab(&self, tab: Option<TabId>) -> Option<&HiddenTab> {
        let mut hidden = self.screen.hidden.iter();
        hidden.find(|hidden| Some(hidden.id) == tab)
    }

    /// The server that the session of `tab` is on, or the session on screen
    /// when there is no tab.
    pub(crate) fn tab_server(&self, tab: Option<TabId>) -> Option<&crate::ssh::address::Server> {
        match self.hidden_tab(tab) {
            Some(hidden) => hidden.server.as_deref(),
            None => self.session_server(),
        }
    }

    /// Keep a guarded Save As dialog tied to its original tab even when parked.
    pub(crate) fn guarded_save_label(&self) -> Option<&str> {
        self.guarded_path
            .and_then(After::target)
            .or(self.path_tab.filter(|tab| Some(*tab) != self.screen.tab))
            .map(|tab| self.tab_label(Some(tab)))
    }

    /// Whether `tab` is known to have no file yet.
    pub(crate) fn is_untitled(&self, tab: Option<TabId>) -> bool {
        let shown = self.screen.tabs.iter().find(|shown| Some(shown.id) == tab);
        let shown = shown.map(|shown| &shown.path_hint);
        shown
            .or_else(|| Some(&self.hidden_tab(tab)?.path_hint))
            .is_some_and(Option::is_none)
    }

    /// Provide enough native path context to distinguish matching basenames.
    pub fn tab_path_hint(&self, tab: Option<TabId>) -> Option<&str> {
        self.screen
            .tabs
            .iter()
            .find(|summary| Some(summary.id) == tab)
            .and_then(|summary| summary.path_hint.as_deref())
            .or_else(|| self.hidden_tab(tab)?.path_hint.as_deref())
            .or_else(|| {
                self.quit_target
                    .as_ref()
                    .filter(|(id, _)| Some(*id) == tab)
                    .map(|(_, label)| label.as_ref())
            })
    }
    /// Route one input to the owning modal, control, or text surface.
    pub fn receiving_paste_tab(&self) -> Option<TabId> {
        match &self.paste {
            Some((cancel, PasteTarget::Tab(tab))) if !cancel.is_cancelled() => *tab,
            _ => None,
        }
    }
    /// Route one input to the owning modal, control, or text surface.
    pub fn input(&mut self, input: Input, layout: &LayoutSnapshot) -> Option<Intent> {
        self.click_interval = CLICK_INTERVAL;
        let input = match self.for_open_question(input)? {
            Input::MissedPress(press, at) => {
                // It was not meant for what came up under the pointer since.
                if self.target_changed.is_some_and(|changed| changed > at) {
                    return None;
                }
                self.click_interval = QUICK_CLICK;
                Input::Pointer(press)
            }
            input => input,
        };
        if let Input::Pointer(mouse) = &input {
            self.pointer_cell = (mouse.column, mouse.row);
        }
        let focused = self.editor_focused();
        if self.is_typed_before(&input) || self.is_typed_below(&input) {
            return None;
        }
        if notice::is_deliberate(&input) {
            self.end_notice();
        }
        if matches!(input, Input::FocusLost) {
            self.revoke_clipboard_target();
            self.folder_end_drag();
        }
        let input = if self.question().is_some() {
            self.question_input(input, layout)
        } else {
            Err(input)
        };
        let intent = match input {
            Ok(()) => None,
            Err(input) => self.input_inner(input, layout),
        };
        if focused && !self.editor_focused() {
            self.revoke_clipboard_target();
        }
        intent
    }

    fn input_inner(&mut self, input: Input, layout: &LayoutSnapshot) -> Option<Intent> {
        if match &input {
            Input::Key(key) => key.kind != KeyEventKind::Release,
            Input::Pointer(mouse) => matches!(mouse.kind, MouseEventKind::Down(_)),
            Input::Paste(_) => true,
            _ => false,
        } {
            self.folder_drop_deferred_menu();
            self.chip_used = None;
        }
        if !matches!(input, Input::Pointer(_)) {
            self.end_double_click(&input);
            self.forget_tabs_click();
            if let Some(Modal::Sessions(dialog)) = &mut self.modal {
                dialog.click = None;
            }
            if let Some(Modal::GroupChooser(dialog)) = &mut self.modal {
                dialog.click = None;
            }
            self.reset_editor_clicks();
            if let Some(Modal::Open(picker)) = &mut self.modal {
                picker.reset_click();
            }
        }
        if self.settings.starting {
            match input {
                Input::Key(KeyEvent {
                    code: KeyCode::Esc,
                    kind: KeyEventKind::Press,
                    ..
                }) => {
                    self.settings.bypass();
                    self.capture = None;
                    self.dirty = true;
                }
                Input::Pointer(mouse) => return self.pointer(mouse, layout),
                Input::PasteStarted(cancel) => {
                    cancel.cancel();
                    self.paste = Some((cancel, PasteTarget::Ignore));
                }
                Input::Paste(_) | Input::Notice(_) | Input::PasteRejected(_) => {
                    self.paste = None;
                }
                Input::Resize(..) | Input::FocusLost | Input::FocusGained => {
                    self.capture = None;
                    self.dirty = true;
                }
                _ => {}
            }
            return None;
        }
        match input {
            Input::Key(key) => self.key(key, layout),
            Input::Command(command) => self.command(command, layout),
            Input::Text(text) => {
                if self.folder_naming() {
                    self.edit_field(FieldEdit::Picker(picker::FieldEdit::Text(text)));
                    return None;
                }
                if layout.overlay.is_some() && matches!(self.modal, Some(Modal::Tabs(_))) {
                    if text == " " && !self.tabs_filter_focused() {
                        self.tabs_space();
                    } else if self.focus_tabs_filter() {
                        self.edit_field(FieldEdit::Text(text));
                    }
                    return None;
                }
                if text == " "
                    && self.focus == Some(Control::FolderTree)
                    && self.folder.as_ref().is_some_and(|panel| panel.name_is_gone)
                {
                    return None;
                }
                // Space activates a focused workspace control, like Enter.
                if text == " "
                    && self.modal.is_none()
                    && !self.help
                    && matches!(
                        self.focus,
                        Some(
                            Control::Sessions
                                | Control::Tabs
                                | Control::Menu
                                | Control::Quit
                                | Control::TabStripPrev
                                | Control::TabStripNext
                                | Control::TabPins
                                | Control::TabGroup(_)
                                | Control::Tab(_)
                                | Control::TabClose(_)
                                | Control::WelcomeOpen
                                | Control::WelcomeNew
                                | Control::FolderOptions
                                | Control::FolderCollapse
                                | Control::FolderAction(_)
                                | Control::FolderRetry
                                | Control::FolderTree
                        )
                    )
                {
                    return self.command(Command::Activate, layout);
                }
                let presses = matches!(self.modal, Some(Modal::FolderOptions))
                    || self.focus == Some(Control::Overwrite) && layout.overlay.is_some();
                if text == " " && presses {
                    return self.command(Command::Activate, layout);
                }
                if self.search_field_focused() {
                    self.edit_field(FieldEdit::Text(text));
                    return Some(self.search_field_changed());
                }
                if layout.overlay.is_some() && self.focus_address() {
                    self.edit_field(FieldEdit::Text(text));
                    return None;
                }
                if layout.overlay.is_some()
                    && matches!(self.modal, Some(Modal::Open(_)))
                    && matches!(
                        self.focus,
                        Some(Control::PathField | Control::PickerList | Control::PickerRow(_))
                    )
                {
                    self.focus = Some(Control::PathField);
                    return self.picker_edit(picker::FieldEdit::Text(text));
                }
                if self.group_name_focused()
                    || self.field_open()
                        && self.focus == Some(Control::PathField)
                        && !matches!(self.modal, Some(Modal::Open(_)))
                {
                    self.edit_field(FieldEdit::Text(text));
                } else if self.editor_focused() && self.ready() && self.guard_request.is_none() {
                    return Some(Intent::Editor(Action::Insert(text)));
                } else if self.editor_focused() {
                    self.report_ignored_input();
                }
                None
            }
            Input::Pointer(mouse) | Input::MissedPress(mouse, _) => self.pointer(mouse, layout),
            Input::Paste(paste) => {
                self.dirty = true;
                if self.paste.is_none() {
                    self.focus_picker_paste(layout);
                    self.focus_tabs_filter();
                    self.focus_address();
                }
                let target = match self.paste.take() {
                    Some((cancel, _)) if cancel.is_cancelled() => {
                        self.message("Paste cancelled");
                        return None;
                    }
                    Some((_, target)) => target,
                    None => self.paste_target(),
                };
                match target {
                    PasteTarget::Field(generation)
                        if generation == self.field_generation && self.field_open() =>
                    {
                        if self.field_paste.is_some() {
                            self.field_message("Busy: field paste rejected; retry when ready");
                            return None;
                        }
                        self.revoke_picker();
                        self.field_paste = Some(FieldPaste {
                            search_field: None,
                            generation,
                            edits: Vec::new(),
                            bytes: 0,
                            submit: false,
                        });
                        Some(Intent::Editor(Action::FieldPaste(paste, generation)))
                    }
                    PasteTarget::SearchField(generation, field)
                        if generation == self.field_generation
                            && self.search.open
                            && self.modal.is_none() =>
                    {
                        if self.field_paste.is_some() {
                            self.field_message("Busy: field paste rejected");
                            return None;
                        }
                        self.field_paste = Some(FieldPaste {
                            search_field: Some(field),
                            generation,
                            edits: Vec::new(),
                            bytes: 0,
                            submit: false,
                        });
                        Some(Intent::Editor(Action::FieldPaste(paste, generation)))
                    }
                    PasteTarget::Tab(Some(tab)) => Some(Intent::Editor(Action::ForTab(
                        tab,
                        Box::new(Action::Paste(paste)),
                    ))),
                    PasteTarget::ReadOnly => {
                        self.message("Document is read-only");
                        None
                    }
                    _ => {
                        self.message("Paste requires editor or path field focus");
                        None
                    }
                }
            }
            Input::PasteStarted(cancel) => {
                let picker = self.focus_picker_paste(layout);
                self.focus_tabs_filter();
                self.focus_address();
                self.paste = Some((cancel, self.paste_target()));
                self.dirty = true;
                picker.then_some(Intent::CancelPicker)
            }
            Input::Notice(message) => {
                self.paste = None;
                self.message(&message);
                self.dirty = true;
                None
            }
            // Nothing that is for a question comes here, see `for_open_question`.
            Input::Secret(_) | Input::ForQuestion(..) => None,
            Input::PasteRejected(message) => {
                self.paste = None;
                // A quick worker update must not erase rejection before it is drawn.
                self.event(Event::Failure(message))
            }
            Input::KeyboardSupported => None,
            Input::FocusLost => {
                self.capture = None;
                self.menu_press = None;
                None
            }
            Input::FocusGained => {
                self.dirty = true;
                None
            }
            Input::Resize(..) => {
                self.capture = None;
                self.dirty = true;
                None
            }
        }
    }

    /// Determine the owning surface after decoding, just before command dispatch.
    pub(crate) fn key_context(&self) -> Context {
        if self.question().is_some() {
            return Context::Dialog;
        }
        match self.modal {
            Some(Modal::Open(_)) => Context::Picker,
            Some(Modal::Settings) => Context::Settings,
            Some(_) => Context::Dialog,
            None if self.help || self.guard_request.is_some() => Context::Dialog,
            None if self.search.open
                && matches!(
                    self.focus,
                    Some(Control::Search(_) | Control::SearchList | Control::SearchResult(_))
                ) =>
            {
                Context::Search
            }
            None if self.focus == Some(Control::Content) => Context::Editor,
            None if self.folder_focused() => Context::Folder,
            None => Context::Controls,
        }
    }

    fn key(&mut self, key: KeyEvent, layout: &LayoutSnapshot) -> Option<Intent> {
        if self.folder_naming()
            && let Some(intent) = self.folder_name_key(key)
        {
            return intent;
        }
        let context = self.key_context();
        let map = &self.settings.applied.map;
        let command = if context == Context::Picker && self.focus == Some(Control::PathField) {
            map.picker_field_command(key)
        } else {
            map.command(context, key).or_else(|| {
                // Dialogs have no keys for these two edits of a field.
                let edits = self.rename_field_focused()
                    || self.tabs_filter_focused()
                    || self.address_focused();
                let edit = map.command(Context::Picker, key).filter(|command| {
                    edits && matches!(command, Command::Delete | Command::SelectAll)
                });
                // The key that finds text in the editor goes to the filter.
                let filters = matches!(self.modal, Some(Modal::Tabs(_)));
                let find = map.command(Context::Editor, key);
                edit.or(find.filter(|command| filters && *command == Command::Find))
            })
        };
        if context == Context::Settings {
            return self.settings_key(key, command, layout);
        }
        if !context.has_global() && layout.overlay.is_none() && command != Some(Command::Cancel) {
            return None;
        }
        if let Some(command) = command {
            // Existing handlers retain the per-surface focus and capability checks.
            let routed = match (context, command) {
                (Context::Search, Command::FocusNext) => Command::Tab,
                (Context::Search, Command::FocusPrevious) => Command::PreviousControl,
                (_, Command::FieldBackspace) => Command::Backspace,
                _ => command,
            };
            self.input(Input::Command(routed), layout)
        } else {
            self.input(Input::Text(crate::input::text(key)?.to_string()), layout)
        }
    }

    /// Reconcile the completed file operation, then enqueue its editor values before later input.
    pub(crate) fn poll_settings(&mut self, mut editor: Option<&mut crate::editor::Editor>) {
        let clipboard_mode = self.clipboard_mode();
        let old_clipboard = self.settings.applied.values;
        let toggle_write = self.line_numbers_saving();
        if let Some(update) = self.settings.poll(&self.config_location) {
            if toggle_write && update == crate::settings::Update::WriteApplied {
                self.settings_written_by_toggle();
            } else {
                self.settings_updated(update);
            }
            self.line_numbers_settled(update, old_clipboard);
            self.dirty = true;
        }
        let generation = self.settings_generation.wrapping_add(1);
        if let Some((values, policy)) = self.settings.ready_values()
            && editor.as_deref_mut().is_none_or(|bridge| {
                bridge.submit(Action::ApplySettings(values, Arc::new(policy), generation))
            })
            && let Some(update) = self.settings.apply_ready()
        {
            self.settings_generation = generation;
            self.capture = None;
            self.screen.syntax_projection = None;
            if toggle_write && update == crate::settings::Update::WriteApplied {
                self.settings_written_by_toggle();
            } else {
                self.settings_updated(update);
            }
            self.line_numbers_settled(update, old_clipboard);
            self.dirty = true;
        }
        self.poll_ssh();
        self.poll_servers();
        self.poll_questions();
        self.save_line_numbers();
        let save_state = self.settings.save_state();
        if self.settings_save_state != save_state {
            self.settings_save_state = save_state;
            self.dirty = true;
        }
        // Once the initial read has applied, failed, been bypassed, or was never
        // started (safe mode), `applied` holds the settings startup URLs obey.
        if !self.settings.starting && !self.startup_urls.is_empty() {
            self.open_startup_urls(editor);
        }
        let new_clipboard = self.settings.applied.values;
        if clipboard_mode != self.clipboard_mode()
            || old_clipboard.tmux_copy_all != new_clipboard.tmux_copy_all
            || old_clipboard.copy_limit() != new_clipboard.copy_limit()
            || old_clipboard.tmux_timeout() != new_clipboard.tmux_timeout()
        {
            self.revoke_clipboard();
        }
    }

    /// Safe configuration always keeps clipboard copies within ede.
    fn clipboard_mode(&self) -> ClipboardMode {
        if self.config_location.safe() {
            ClipboardMode::Internal
        } else {
            self.settings.applied.values.clipboard_mode()
        }
    }

    /// Capture or validate the current destination at the terminal's dispatch boundary.
    pub(crate) fn system_clipboard_epoch(&self) -> Option<u64> {
        (!self.suspend_pending && self.clipboard_mode() != ClipboardMode::Internal)
            .then_some(self.clipboard_epoch)
    }

    /// A disabled or suspended session cannot publish any previously queued write.
    pub(crate) fn revoke_clipboard(&mut self) {
        self.clipboard_epoch = self.clipboard_epoch.wrapping_add(1);
        self.revoke_native_clipboard();
    }

    fn revoke_native_clipboard(&mut self) {
        self.native_copy.cancel();
        self.native_copy = Cancellation::default();
        self.revoke_clipboard_target();
    }

    /// Navigation or focus changes revoke any delayed native document change.
    pub(crate) fn revoke_clipboard_target(&mut self) {
        self.native_target.cancel();
        self.native_target = Cancellation::default();
    }

    /// Stop admitting external work before leaving the process's running state.
    pub(crate) fn request_suspend(&mut self) {
        self.suspend_pending = true;
        self.revoke_clipboard();
    }

    /// Continue pumping the event loop until a revoked native helper has settled.
    pub(crate) fn suspend_ready(&mut self) -> bool {
        if self.suspend_pending
            && *self
                .native_active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                == 0
        {
            self.suspend_pending = false;
            true
        } else {
            false
        }
    }

    fn desktop_access(&self, edits: bool) -> Option<Access> {
        self.system_clipboard_epoch()?;
        Some(Access {
            backend: self.desktop_clipboard.clone()?,
            active: self.native_active.clone(),
            cancel: if edits {
                self.native_target.clone()
            } else {
                self.native_copy.clone()
            },
        })
    }

    /// Retain the delivery outcome when the coordinator republishes the same action.
    pub(crate) fn report_clipboard(&mut self, sequence: u64, message: impl Into<String>) {
        let source = &self.screen.message;
        let noticed = self.notices.has_notice();
        if Some(sequence) != self.screen.clipboard_sequence
            || !matches!(source.as_str(), COPIED_INTERNALLY | CUT_INTERNALLY)
            || (!noticed && self.status.text() != source)
        {
            return;
        }
        // Behind a notice, the outcome waits until that ends.
        self.clipboard_feedback = Some(ClipboardFeedback {
            sequence,
            tab: self.screen.tab,
            source: source.clone(),
            message: message.into(),
        });
        self.refresh_status();
    }

    /// Clipboard delivery has room for the complete outcome even at 40 columns.
    pub(crate) fn reports_clipboard(&self) -> bool {
        let status = self.status.text();
        status.starts_with(COPIED_INTERNALLY)
            || status.starts_with(CUT_INTERNALLY)
            || status.starts_with("Desktop ")
            || status.starts_with("No plain text on desktop clipboard")
            || status.starts_with("Nothing copied in ede")
            || self
                .clipboard_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message == status)
    }

    /// Handle named commands once for keyboard/menu/buttons, preserving modal ownership.
    fn command(&mut self, mut command: Command, layout: &LayoutSnapshot) -> Option<Intent> {
        if self.settings.starting && command == Command::Cancel {
            self.settings.bypass();
            self.capture = None;
            self.dirty = true;
            return None;
        }
        if self.help
            && self.modal.is_none()
            && !matches!(
                command,
                Command::Cancel
                    | Command::Move(..)
                    | Command::Activate
                    | Command::Newline
                    | Command::Tab
                    | Command::FocusNext
                    | Command::FocusPrevious
                    | Command::Quit
                    | Command::Suspend
            )
        {
            return None;
        }
        if matches!(self.modal, Some(Modal::TabMenu(_))) {
            return self.tab_menu_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::Settings)) {
            return self.settings_command(command, layout);
        }
        if let Some(result) = self.folder_command(command, layout) {
            return result;
        }
        if matches!(
            command,
            Command::DialogSave
                | Command::DialogDiscard
                | Command::DialogRetry
                | Command::ConfirmReplaceAll
        ) || command == Command::RetryRefresh
            && matches!(
                self.modal,
                Some(Modal::Details(..) | Modal::TabDetails { .. })
            )
        {
            let target = match (&self.modal, command) {
                (Some(Modal::Confirm(..)), Command::DialogSave) => Control::ConfirmSave,
                (
                    Some(Modal::Confirm(..) | Modal::DiscardRecovery(..) | Modal::DiscardKept(_)),
                    Command::DialogDiscard,
                ) => Control::ConfirmDiscard,
                (Some(Modal::PersistenceError(_)), Command::DialogRetry) => {
                    Control::RecoveryErrorRetry
                }
                (
                    Some(Modal::Details(..) | Modal::TabDetails { .. }),
                    Command::DialogRetry | Command::RetryRefresh,
                ) => Control::RetryRefresh,
                (Some(Modal::ReplaceAll(_)), Command::ConfirmReplaceAll) => Control::Search(15),
                _ => return None,
            };
            return if self.focus == Some(target) && layout.contains(target) {
                self.command(Command::Activate, layout)
            } else {
                None
            };
        }
        if let Some(result) = self.search_command(command, layout) {
            return result;
        }
        if command == Command::PreviousControl {
            command = Command::FocusPrevious;
        }
        if command == Command::Cancel {
            self.revoke_native_clipboard();
            if self.guard_request.is_some()
                && !matches!(self.modal, Some(Modal::Open(_)))
                && (layout.area.width < 40 || layout.area.height < 8)
            {
                return None;
            }
            if self.cancel_receiving_paste() {
                return None;
            }
            self.field_paste = None;
            self.field_submit = None;
            self.search_submit_field = None;
            self.save_dialog = None;
            if matches!(&self.modal,Some(Modal::Sessions(d)) if d.moving.is_some()) {
                return self.cancel_move();
            }
            if matches!(&self.modal,Some(Modal::Sessions(d)) if d.closing.is_some()) {
                return self.close_chooser_back();
            }
            if self.clear_tabs_filter() {
                return None;
            }
            if self.cancel_login() {
                return Some(Intent::CancelPicker);
            }
            if matches!(self.modal, Some(Modal::GroupChooser(_))) {
                self.cancel_group_chooser();
                return None;
            }
            if matches!(self.modal, Some(Modal::RenameGroup(_))) {
                self.cancel_rename();
                return None;
            }
            // A close being published cannot be canceled; its reply is final.
            if let Some(Modal::CloseSession(d)) = &self.modal
                && d.stage == closing::Stage::Working
            {
                if d.committing {
                    return None;
                }
                return self.cancel_working_close();
            }
            if self.back_to_kept_question() {
                return Some(Intent::CancelPicker);
            }
            if self.return_to_parent() || self.close_not_saved() {
                return None;
            }
            if let Some(Modal::SaveConflict(conflict, ..) | Modal::ScratchConflict(conflict, _)) =
                self.modal
            {
                self.modal = None;
                let intent = self.tab_change(Action::FocusConflictTab(conflict.tab));
                self.reopen_after_error();
                return intent;
            }
            let guarded = self.guard_request.is_some();
            let picker = matches!(self.modal, Some(Modal::Open(_)));
            let sessions = matches!(
                self.modal,
                Some(Modal::Sessions(_) | Modal::SessionName { .. })
            );
            let error = matches!(
                self.modal,
                Some(Modal::SaveError(_) | Modal::PersistenceError(_) | Modal::Details(..))
            );
            if self.modal.take().is_some() || self.help || guarded {
                self.help = false;
                let opener = if guarded && self.guard_return.is_some() {
                    self.opener
                } else {
                    self.opener.take()
                };
                self.focus = opener.or(Some(Control::Content));
                if guarded {
                    self.restore_guard_surface();
                } else {
                    self.abort_guard();
                    if error {
                        self.reopen_after_error();
                    } else {
                        self.error_return = None;
                    }
                }
                self.capture = None;
                self.dirty = true;
                self.show_open_error();
                if sessions {
                    return Some(Intent::Editor(Action::DismissSessions));
                }
                return match (picker, guarded) {
                    (true, true) => Some(Intent::CancelGuardedPicker),
                    (true, false) => Some(Intent::CancelPicker),
                    (false, true) => Some(Intent::Editor(Action::CancelGuard)),
                    (false, false) => None,
                };
            }
            if self.switching.is_some() || (self.screen.loading && self.screen.tab.is_none()) {
                return Some(Intent::Editor(Action::CancelActiveOpen(self.switching)));
            }
            if self.screen.loading
                && self.screen.stream.is_none()
                && let Some(tab) = self.screen.tab
            {
                return Some(Intent::Editor(Action::CancelOpen(tab)));
            }
            if self.pending || self.screen.exporting {
                return Some(Intent::CancelWork {
                    keep_search: self.search.minimized,
                });
            }
            self.capture = None;
            if let Some(stop) = self.stop_save_all() {
                return Some(stop);
            }
            return self
                .ready()
                .then_some(Intent::Editor(Action::ClearSelection));
        }
        if matches!(self.modal, Some(Modal::Open(_))) {
            return self.picker_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::Tabs(_))) {
            return self.tabs_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::GroupChooser(_))) {
            return self.group_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::RenameGroup(_))) {
            return self.rename_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::CloseSession(_))) {
            return self.close_command(command, layout);
        }
        if matches!(
            self.modal,
            Some(Modal::Sessions(_) | Modal::SessionName { .. })
        ) {
            return self.sessions_command(command, layout);
        }
        if matches!(
            self.modal,
            Some(Modal::Language { .. } | Modal::SyntaxTheme { .. })
        ) {
            return self.syntax_picker_command(command, layout);
        }
        if matches!(
            self.modal,
            Some(Modal::Recovery(_) | Modal::DiscardRecovery(..))
        ) {
            return self.recovery_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::NotSaved(_))) {
            return self.not_saved_command(command, layout);
        }
        if self.help && matches!(command, Command::Move(..)) {
            if let Command::Move(movement, _) = command {
                self.help_scroll = scroll_text(self.help_scroll, movement).min(2048);
            }
            self.dirty = true;
            return None;
        }
        if matches!(self.modal, Some(Modal::OpenRemote(_))) {
            return self.open_remote_command(command, layout);
        }
        if matches!(self.modal, Some(Modal::GoTo(_))) && command == Command::Backspace {
            self.edit_field(FieldEdit::Backspace);
            return None;
        }
        if let Some(Modal::GoTo(field)) = &self.modal {
            match command {
                Command::Newline | Command::Activate if layout.overlay.is_some() => {
                    if self.focus == Some(Control::PathCancel) {
                        return self.command(Command::Cancel, layout);
                    }
                    if let Some(pending) = &mut self.field_paste {
                        pending.submit = true;
                        return None;
                    }
                    let target = match crate::go_to::parse(field) {
                        Ok(target) => target,
                        Err(message) => {
                            self.go_to_waiting = false;
                            self.field_message(message);
                            return None;
                        }
                    };
                    // Keys typed before Enter may still be on their way to
                    // the editor: check against the position they produce.
                    if self.pending {
                        self.go_to_waiting = true;
                        self.field_error = None;
                        self.dirty = true;
                        return None;
                    }
                    self.go_to_waiting = false;
                    let caret = self.screen.cursor_coordinates().map(|(line, _)| line);
                    if let Err(message) =
                        crate::go_to::check(target, caret, self.active_line_count())
                    {
                        self.field_message(&message);
                        return None;
                    }
                    self.modal = None;
                    self.focus = Some(Control::Content);
                    self.dirty = true;
                    return Some(Intent::Editor(Action::GoTo(target)));
                }
                Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                    self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                    self.dirty = true;
                }
                _ => {}
            }
            return None;
        }
        if let Some(Modal::Confirm(after, uncertain)) = self.modal {
            if layout.area.width < 40 || layout.area.height < 8 {
                return None;
            }
            if matches!(
                command,
                Command::Tab | Command::FocusNext | Command::FocusPrevious | Command::Move(..)
            ) {
                self.focus = layout.next(
                    self.focus,
                    matches!(
                        command,
                        Command::FocusPrevious | Command::Move(Movement::Left | Movement::Up, _)
                    ),
                );
                self.dirty = true;
                return None;
            }
            if matches!(command, Command::Activate | Command::Newline)
                && layout.area.width >= 40
                && layout.area.height >= 8
            {
                match self.focus {
                    Some(Control::KeepEdits) if self.may_keep(after) => {
                        if self.guard_busy {
                            return None;
                        }
                        self.guard_busy = true;
                        self.keep_failed = None;
                        self.dirty = true;
                        return Some(Intent::Editor(Action::KeepEdits(after)));
                    }
                    Some(Control::ConfirmSave) if self.stream_confirmation.is_none() => {
                        if self.guard_busy {
                            return None;
                        }
                        self.guard_busy = true;
                        self.dirty = true;
                        return Some(Intent::Editor(Action::SaveGuard(after, None)));
                    }
                    Some(Control::KeepAllEdits) if self.may_keep(after) => {
                        return self.settle_all(after, true);
                    }
                    Some(Control::ConfirmSaveAll) if !self.may_keep(after) => {
                        return self.settle_all(after, false);
                    }
                    Some(Control::ConfirmDiscard) => {
                        if self.guard_busy {
                            return None;
                        }
                        self.guard_busy = true;
                        self.discarding = true;
                        self.dirty = true;
                        return Some(Intent::Editor(Action::Discard(after, uncertain)));
                    }
                    _ => {
                        self.modal = None;
                        self.focus = Some(Control::Content);
                        self.restore_guard_surface();
                        self.dirty = true;
                        return Some(Intent::Editor(Action::CancelGuard));
                    }
                }
            }
            return None;
        }
        if let Some(Modal::PersistenceError(_)) = self.modal {
            if matches!(
                command,
                Command::Tab | Command::FocusNext | Command::FocusPrevious
            ) {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            if command == Command::SaveAs
                || (matches!(command, Command::Activate | Command::Newline)
                    && self.focus == Some(Control::SaveErrorAs))
            {
                self.error_return = None;
                let tab = self.save_error_tab.take().or(self.screen.tab);
                return self.open_picker(picker::Mode::Save, tab, None);
            } else if matches!(command, Command::Activate | Command::Newline) {
                let retry = self.focus == Some(Control::RecoveryErrorRetry);
                self.modal = None;
                self.focus = Some(Control::Content);
                self.dirty = true;
                if retry {
                    self.error_return = None;
                    return Some(Intent::Editor(Action::Guard(self.persistence_retry)));
                }
                self.reopen_after_error();
            }
            return None;
        }
        if matches!(self.modal, Some(Modal::DiscardKept(_))) {
            return self.kept_command(command, layout);
        }
        if let Some(Modal::SaveConflict(conflict, ..) | Modal::ScratchConflict(conflict, _)) =
            self.modal
        {
            match command {
                Command::FocusNext | Command::FocusPrevious | Command::Tab => {
                    self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                    self.dirty = true;
                }
                Command::SaveAs | Command::Activate | Command::Newline => {
                    if command == Command::SaveAs || self.focus == Some(Control::SaveErrorAs) {
                        self.error_return = None;
                        let intent = self.open_picker(picker::Mode::Save, Some(conflict.tab), None);
                        self.conflict_copy = Some(conflict);
                        return intent;
                    }
                    let action = match self.focus {
                        Some(Control::OpenSavedVersion) => Action::OpenSavedVersion(conflict),
                        Some(Control::Overwrite) => Action::Overwrite(conflict),
                        Some(Control::KeepSeparateScratch) => Action::KeepSeparateScratch(conflict),
                        Some(Control::DiscardScratchEdits) => Action::DiscardScratchEdits(conflict),
                        _ => Action::FocusConflictTab(conflict.tab),
                    };
                    self.modal = None;
                    let keep_editing = matches!(action, Action::FocusConflictTab(_));
                    let intent = self.tab_change(action);
                    if keep_editing {
                        self.reopen_after_error();
                    } else {
                        self.error_return = None;
                    }
                    return intent;
                }
                _ => {}
            }
            return None;
        }
        if let Some(Modal::SaveError(_)) = self.modal {
            if matches!(command, Command::Move(..)) {
                if let Command::Move(movement, _) = command {
                    self.help_scroll = scroll_text(self.help_scroll, movement);
                }
                self.dirty = true;
                return None;
            }
            if command == Command::SaveAs
                || (matches!(command, Command::Activate | Command::Newline)
                    && self.focus == Some(Control::SaveErrorAs))
            {
                self.error_return = None;
                let tab = self.save_error_tab.take().or(self.screen.tab);
                return self.open_picker(picker::Mode::Save, tab, None);
            }
            if matches!(command, Command::Activate | Command::Newline) {
                self.modal = None;
                self.guarded_path = None;
                self.guard_request = None;
                self.save_dialog = None;
                self.focus = Some(Control::Content);
                self.dirty = true;
                self.reopen_after_error();
                return None;
            }
            if matches!(
                command,
                Command::FocusNext | Command::FocusPrevious | Command::Tab
            ) {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            return None;
        }
        if matches!(
            self.modal,
            Some(
                Modal::Details(..)
                    | Modal::SearchDetails(_)
                    | Modal::TabDetails { .. }
                    | Modal::About { .. }
                    | Modal::SettingsDiagnostic { .. }
            )
        ) {
            if matches!(
                command,
                Command::Tab | Command::FocusNext | Command::FocusPrevious
            ) {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
                return None;
            }
            let details_tab = match self.modal {
                Some(Modal::TabDetails { tab, .. }) => tab,
                Some(Modal::Details(..)) => self.screen.tab,
                _ => None,
            };
            let activate = matches!(command, Command::Activate | Command::Newline);
            let stream_command = match (command, self.focus) {
                (Command::TogglePoll, _) => Some(Control::DetailsPoll),
                (Command::RefreshRemote, _) => Some(Control::DetailsRefresh),
                (Command::ToggleFollow, _) => Some(Control::DetailsFollow),
                (
                    _,
                    Some(
                        focus @ (Control::DetailsPoll
                        | Control::DetailsRefresh
                        | Control::DetailsFollow),
                    ),
                ) if activate => Some(focus),
                _ => None,
            };
            if let (Some(control), Some(tab)) = (stream_command, details_tab) {
                return match control {
                    Control::DetailsPoll => self.poll_intent(tab),
                    Control::DetailsRefresh => self.refresh_intent(tab),
                    _ => self.follow_intent(tab),
                };
            }
            if command == Command::RetryRefresh
                || (matches!(command, Command::Activate | Command::Newline)
                    && self.focus == Some(Control::RetryRefresh))
            {
                if !layout.contains(Control::RetryRefresh) {
                    return None;
                }
                let tab = self.details_refresh_target()?;
                return self
                    .command(Command::Cancel, layout)
                    .or(Some(Intent::Editor(Action::RetryRefresh(tab))));
            }
            if let Command::Move(movement, _) = command
                && matches!(self.modal, Some(Modal::SearchDetails(_)))
            {
                self.move_search_details(movement, layout);
                return None;
            }
            if matches!(command, Command::Move(..)) {
                if let Command::Move(movement, _) = command {
                    self.help_scroll = scroll_text(self.help_scroll, movement);
                }
                self.dirty = true;
            }
            if matches!(command, Command::Activate | Command::Newline)
                && self.focus == Some(Control::DetailsClose)
                && layout.contains(Control::DetailsClose)
            {
                return self.command(Command::Cancel, layout);
            }
            if matches!(command, Command::Activate | Command::Newline)
                && self.focus == Some(Control::DetailsCloseTab)
                && layout.contains(Control::DetailsCloseTab)
            {
                let tab = self.details_close_tab_target()?;
                if let Some(intent) = self.command(Command::Cancel, layout) {
                    return Some(intent);
                }
                if matches!(self.modal, Some(Modal::Tabs(_))) {
                    // Opened from Tabs: close as Tabs' own Close does, so a
                    // cancelled prompt or the finished close returns there.
                    return self.close_tab_from_tabs(tab);
                }
                return self.close_tab(tab);
            }
            return None;
        }
        if let Some(Modal::Menu(menu)) = &mut self.modal {
            layout.overlay?;
            let selected = match command {
                Command::Move(Movement::Left, _) => {
                    menu.commands_focused = false;
                    None
                }
                Command::Move(Movement::Right, _) => {
                    menu.commands_focused = true;
                    None
                }
                Command::Move(movement, _) => {
                    menu.move_in(menu.commands_focused, movement, layout.list_rows());
                    None
                }
                Command::FocusNext | Command::FocusPrevious | Command::Tab => {
                    menu.commands_focused = !menu.commands_focused;
                    None
                }
                Command::Newline | Command::Activate | Command::SelectRow
                    if menu.commands_focused =>
                {
                    Some(menu.commands()[menu.row])
                }
                Command::Newline | Command::Activate | Command::SelectRow => {
                    menu.commands_focused = true;
                    None
                }
                _ => return None,
            };
            self.dirty = true;
            command = selected?;
            if matches!(
                command,
                Command::ReloadHighlighting | Command::ReloadSettings
            ) && self.config_location.user_directory().is_none()
            {
                return None;
            }
            let from_menu = self.modal.take();
            let closes = match command {
                Command::CloseTab => self.screen.tab.is_some(),
                _ => command == Command::Quit,
            };
            if closes && self.switching.is_none() {
                self.guard_return = from_menu;
                self.guard_focus = self.focus;
            }
            self.focus = if matches!(
                command,
                Command::Language
                    | Command::SyntaxTheme
                    | Command::Settings
                    | Command::About
                    | Command::TabDetails
                    | Command::AddTabToGroup
                    | Command::TabContextMenu
                    | Command::Tabs
                    | Command::Sessions
                    | Command::Open
                    | Command::OpenUrl
                    | Command::FollowFile
                    | Command::FollowRemoteFile
                    | Command::Recovery
                    | Command::GoTo
                    | Command::SaveAs
                    | Command::SaveCopy
                    | Command::ExportRetained
                    | Command::Help
            ) {
                self.opener.take().or(Some(Control::Content))
            } else {
                Some(Control::Content)
            };
            self.dirty = true;
            // A folder command chosen in Actions runs like its shortcut.
            if let Some(result) = self.folder_command(command, layout) {
                return result;
            }
        }
        if self.guard_request.is_some() {
            return None;
        }
        match command {
            Command::Newline
                if self.switching.is_none()
                    && self.focus == Some(Control::Content)
                    && let Some(page) = &self.screen.unconnected =>
            {
                Some(Intent::Editor(Action::Reconnect(page.session)))
            }
            _ if self.is_held_up(command) => {
                self.say_held_up();
                None
            }
            Command::Settings => {
                self.open_settings();
                None
            }
            Command::ReloadSettings => {
                if self.config_location.user_directory().is_some() {
                    self.settings.reload();
                }
                None
            }
            Command::Find
            | Command::Replace
            | Command::FindNext
            | Command::FindPrevious
            | Command::ReplaceNext
            | Command::ReplaceAll
            | Command::CancelSearch => self.search_command(command, layout).flatten(),
            Command::Quit => {
                if self.switching.is_some() {
                    return None;
                }
                self.guarded_path = None;
                self.guard_request = None;
                self.save_dialog = None;
                Some(Intent::Editor(Action::Guard(After::Quit)))
            }
            Command::New => self.tab_change(Action::New),
            Command::Open | Command::FollowFile => {
                if self.switching.is_some() {
                    return None;
                }
                let mode = if command == Command::FollowFile {
                    picker::Mode::Follow
                } else {
                    picker::Mode::Open
                };
                self.open_picker(mode, None, None)
            }
            Command::Sessions => self.open_sessions(),
            Command::DisconnectServer | Command::ReconnectServer => {
                self.server_command(command).map(Intent::Editor)
            }
            Command::Tabs => {
                self.open_tabs();
                None
            }
            Command::PreviousTab | Command::NextTab => {
                self.tab_change(Action::CycleTab(command == Command::PreviousTab))
            }
            Command::CloseTab => self.close_tab(self.screen.tab?),
            Command::TabDetails => {
                self.opener = self.focus;
                self.open_tab_details(self.screen.tab, None);
                None
            }
            Command::TogglePinTab => {
                if self.switching.is_some() {
                    return None;
                }
                if self.screen.session.is_none() {
                    self.message(NEEDS_SESSION);
                    return None;
                }
                let request = PlacementRequest::TogglePin(self.screen.tab?);
                Some(Intent::Editor(Action::Placement(request)))
            }
            Command::AddTabToGroup => {
                self.add_tab_to_group();
                None
            }
            Command::RemoveTabFromGroup => self.remove_tab_from_group(),
            Command::CollapseTabGroup => self.collapse_tab_group(),
            Command::CloseTabsToLeft => self.close_tabs_beside(true),
            Command::CloseTabsToRight => self.close_tabs_beside(false),
            Command::TabContextMenu => {
                self.active_tab_menu(layout);
                None
            }
            Command::About => {
                self.opener = self.focus;
                self.open_about(None);
                None
            }
            Command::Language if self.ready() => {
                let selected = self.screen.syntax_language;
                let row = Choice::options()
                    .position(|choice| choice == selected)
                    .unwrap_or(0);
                self.opener = self.focus;
                self.help = false;
                self.modal = Some(Modal::Language {
                    tab: self.screen.tab?,
                    selected,
                    row,
                });
                self.focus = Some(Control::LanguageRow(row));
                self.capture = None;
                self.dirty = true;
                None
            }
            Command::Language => None,
            Command::SyntaxTheme => {
                let config = self.screen.syntax_config.clone();
                let row = config
                    .themes()
                    .position(|name| name == self.screen.syntax_theme.as_ref())
                    .unwrap_or(0);
                self.opener = self.focus;
                self.help = false;
                self.modal = Some(Modal::SyntaxTheme { config, row });
                self.focus = Some(Control::LanguageRow(row));
                self.capture = None;
                self.dirty = true;
                None
            }
            Command::ReloadHighlighting => self
                .config_location
                .user_directory()
                .is_some()
                .then_some(Intent::Editor(Action::ReloadHighlighting)),
            Command::RetryHighlighting => {
                Some(Intent::Editor(Action::RetryHighlighting(self.screen.tab?)))
            }
            Command::ToggleFollow => self.follow_intent(self.screen.tab?),
            Command::TogglePoll => self.poll_intent(self.screen.tab?),
            Command::RefreshRemote => self.refresh_intent(self.screen.tab?),
            Command::RetryFinish => self
                .screen
                .stream
                .as_ref()
                .filter(|status| status.retry)
                .and(self.screen.tab)
                .map(|tab| Intent::Editor(Action::RetryFinish(tab))),
            Command::ExportRetained => {
                if self
                    .screen
                    .stream
                    .as_ref()
                    .is_some_and(|status| status.stopped)
                {
                    return self.open_picker(picker::Mode::Export, self.screen.tab, None);
                }
                None
            }
            Command::Recovery => self.open_recovery(),
            Command::RetryRefresh => {
                self.modal = None;
                self.focus = Some(Control::Content);
                Some(Intent::Editor(Action::RetryRefresh(self.screen.tab?)))
            }
            // Before the first bytes arrive there is no document yet; the
            // wait message still answers the key.
            Command::Save | Command::SaveAs
                if self.switching.is_none() && self.screen.tab.is_some() && self.remote_tab() =>
            {
                self.save_remote_copy()
            }
            Command::Save if self.ready() && self.screen.tab.is_some() => {
                if !self.screen.can_replace {
                    self.message("Document is read-only");
                    return None;
                }
                Some(Intent::Editor(Action::Save(None)))
            }
            Command::SaveAll if self.switching.is_none() => Some(Intent::Editor(Action::SaveAll)),
            Command::GoTo if self.ready() => {
                self.open_go_to();
                None
            }
            Command::OpenUrl if self.switching.is_none() => self.open_remote(picker::Mode::Open),
            Command::FollowRemoteFile if self.switching.is_none() => {
                self.open_remote(picker::Mode::Follow)
            }
            Command::SaveCopy if self.session_server().is_none() => {
                self.message(NOT_ON_SERVER);
                None
            }
            Command::SaveCopy
                if (self.ready() || self.waits() && self.switching.is_none())
                    && self.screen.tab.is_some() =>
            {
                self.open_picker(picker::Mode::Copy, self.screen.tab, None)
            }
            Command::SaveAs if self.ready() && self.screen.tab.is_some() => {
                if !self.screen.can_replace {
                    self.message("Document is read-only");
                    return None;
                }
                self.open_picker(picker::Mode::Save, self.screen.tab, None)
            }
            Command::Save
            | Command::GoTo
            | Command::SaveAs
            | Command::SaveCopy
            | Command::OpenUrl
            | Command::FollowRemoteFile => None,
            Command::Suspend => Some(Intent::Suspend),
            Command::ToggleLineNumbers => {
                self.toggle_line_numbers();
                None
            }
            Command::MouseCapture => {
                self.mouse_capture = !self.mouse_capture;
                self.capture = None;
                let message = if self.mouse_capture {
                    "Mouse capture enabled".to_owned()
                } else {
                    let key = self
                        .settings
                        .applied
                        .map
                        .portable_hint(Context::Global, Command::Menu);
                    format!("Mouse capture paused. {key} opens Actions.")
                };
                self.message(&message);
                Some(Intent::MouseCapture(self.mouse_capture))
            }
            Command::Menu => {
                self.guard_request = None;
                self.guarded_path = None;
                self.save_dialog = None;
                self.help = false;
                self.opener = self.focus;
                self.modal = Some(Modal::Menu(menu::Menu::default()));
                self.capture = None;
                self.dirty = true;
                None
            }
            Command::Help if !self.help => {
                self.guard_request = None;
                self.guarded_path = None;
                self.save_dialog = None;
                self.opener = self.focus;
                self.help = true;
                self.modal = None;
                self.focus = Some(Control::HelpQuit);
                self.capture = None;
                self.dirty = true;
                None
            }
            Command::FocusNext | Command::FocusPrevious | Command::FocusSearch => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
                None
            }
            Command::Tab if self.help || self.focus != Some(Control::Content) => {
                self.focus = layout.next(self.focus, false);
                self.dirty = true;
                None
            }
            Command::Activate | Command::Newline
                if self.help || self.focus != Some(Control::Content) =>
            {
                // A window too small to draw keeps the focus where it was, maybe on
                // a button of a dialog that has gone since. Nothing hidden is pressed.
                match self.focus.filter(|focus| layout.contains(*focus)) {
                    Some(Control::Tab(tab)) => self.strip_switch(tab, layout),
                    Some(Control::TabGroup(id)) => {
                        let intent = self.toggle_group(id, layout);
                        // Like an arrow, the chip keeps the focus.
                        self.focus = Some(Control::TabGroup(id));
                        let mut groups = self.screen.groups.iter();
                        let expands = groups.any(|group| group.id == id && group.collapsed);
                        self.chip_used = expands.then_some(id);
                        intent
                    }
                    Some(Control::TabStripPrev) => {
                        self.scroll_tab_strip(-1, layout);
                        None
                    }
                    Some(Control::TabStripNext) => {
                        self.scroll_tab_strip(1, layout);
                        None
                    }
                    Some(Control::TabClose(tab)) => self.close_tab(tab),
                    focus => focus
                        .and_then(Control::command)
                        .and_then(|command| self.command(command, layout)),
                }
            }
            Command::Help | Command::Cancel => None,
            _ if self.help
                || self.focus != Some(Control::Content)
                || !self.ready()
                || self.guard_request.is_some() =>
            {
                None
            }
            Command::Paste if self.drops_paste() => None,
            Command::Paste => Some(Intent::Editor(self.desktop_access(true).map_or(
                Action::Command(Command::Paste),
                |access| Action::NativePaste {
                    access,
                    observed: self.screen.acknowledged,
                },
            ))),
            Command::Copy | Command::Cut => {
                self.revoke_native_clipboard();
                let cut = command == Command::Cut;
                Some(Intent::Editor(self.desktop_access(cut).map_or_else(
                    || Action::Clipboard {
                        cut,
                        system: self.system_clipboard_epoch(),
                    },
                    |access| Action::NativeCopy { cut, access },
                )))
            }
            _ => Some(Intent::Editor(Action::Command(command))),
        }
    }

    /// Guard the original target without switching away from the active document.
    fn close_tab(&mut self, tab: TabId) -> Option<Intent> {
        if self.switching.is_some() || !self.screen.tabs.iter().any(|entry| entry.id == tab) {
            return None;
        }
        if self.focus == Some(Control::TabClose(tab)) {
            self.focus = Some(Control::Content);
        }
        Some(Intent::Editor(Action::Guard(After::Close(tab))))
    }

    /// Whether a left click with exactly `modifiers` is the configured
    /// add-caret click (Settings → Editor → Add-caret click).
    fn adds_caret(&self, modifiers: KeyModifiers) -> bool {
        use crate::settings::AddCaretClick;
        let wanted = match self.settings.applied.values.add_caret_click() {
            AddCaretClick::Ctrl => KeyModifiers::CONTROL,
            AddCaretClick::CtrlAlt => KeyModifiers::CONTROL.union(KeyModifiers::ALT),
            AddCaretClick::Alt => KeyModifiers::ALT,
            AddCaretClick::Off => return false,
        };
        modifiers == wanted
    }

    /// Invalidate completed clicks and any held click without interrupting a drag.
    fn reset_editor_clicks(&mut self) {
        self.editor_clicks.0 = None;
        if let Some(capture) = &mut self.capture {
            capture.click = false;
        }
    }

    /// Press captures the text/control surface; dragging cannot activate other controls.
    fn pointer(&mut self, mouse: MouseEvent, layout: &LayoutSnapshot) -> Option<Intent> {
        if !self.mouse_capture {
            return None;
        }
        // Any release ends an add-caret click, wherever it lands, so a
        // release that takes an early return below cannot leave it held.
        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
            self.caret_press = None;
        }
        let menu_press = match mouse.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => None,
            _ => self.menu_press.take(),
        };
        if self.repeats_click(&mouse, layout) {
            return None;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            self.end_notice();
        }
        if matches!(self.modal, Some(Modal::TabMenu(_))) {
            return self.tab_menu_pointer(&mouse, layout);
        }
        let hit = if matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        ) && self.dismissible_bounds(layout).is_some_and(|area| {
            !area.contains((mouse.column, mouse.row).into())
                && layout.area.contains((mouse.column, mouse.row).into())
        }) {
            Some(Control::PaneOutside)
        } else {
            let second = self.tabs_second_click(&mouse);
            let second = second.or_else(|| self.folder_second_click(&mouse, layout));
            second.or_else(|| {
                layout
                    .hit(mouse.column, mouse.row)
                    .filter(|control| !matches!(control, Control::TabDivider | Control::PinDivider))
            })
        };
        if !matches!(mouse.kind, MouseEventKind::Moved) {
            let left = matches!(
                mouse.kind,
                MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
            );
            let valid = left
                && match mouse.kind {
                    MouseEventKind::Up(_) => self.capture.is_some_and(|c| {
                        hit == Some(c.control) && c.generation == layout.generation
                    }),
                    _ => self.capture.is_none(),
                };
            self.keep_tabs_click(hit.filter(|_| valid), &mouse);
            if let Some(Modal::Sessions(dialog)) = &mut self.modal
                && (!valid
                    || dialog.click.is_some_and(|(id, line, _)| {
                        hit != Some(Control::SessionRow(id)) || mouse.row != line
                    }))
            {
                dialog.click = None;
            }
            if let Some(Modal::NotSaved(dialog)) = &mut self.modal
                && (!valid
                    || dialog.click.is_some_and(|(row, line, _)| {
                        hit != Some(Control::NotSavedRow(row)) || mouse.row != line
                    }))
            {
                dialog.click = None;
            }
            if let Some(Modal::GroupChooser(dialog)) = &mut self.modal
                && (!valid
                    || dialog.click.is_some_and(|(id, line, _)| {
                        hit != Some(Control::GroupRow(id)) || mouse.row != line
                    }))
            {
                dialog.click = None;
            }
        }
        let editor_click = hit == Some(Control::Content)
            && mouse.modifiers.is_empty()
            && self.ready()
            && self.guard_request.is_none();
        match mouse.kind {
            MouseEventKind::Moved => self.editor_clicks.moved(mouse.column, mouse.row),
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
                if editor_click =>
            {
                self.editor_clicks.moved(mouse.column, mouse.row);
            }
            _ => self.reset_editor_clicks(),
        }
        if let Some(Modal::Open(picker)) = &mut self.modal {
            match (mouse.kind, hit) {
                (MouseEventKind::Down(MouseButton::Left), Some(Control::PickerRow(row))) => {
                    picker.press(row, mouse.row);
                }
                (MouseEventKind::Up(MouseButton::Left), Some(Control::PickerRow(_)))
                | (MouseEventKind::Moved, _) => {}
                _ => picker.reset_click(),
            }
        }
        if self.modal.is_none()
            && !self.help
            && let Some(result) = self.folder_pointer(mouse, hit, layout)
        {
            // The panel acts on the press.
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.click_completed();
            }
            return result;
        }
        if matches!(self.modal, Some(Modal::Settings))
            && layout.overlay.is_some()
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
        {
            let step = if mouse.kind == MouseEventKind::ScrollUp {
                -1
            } else {
                1
            };
            if matches!(
                hit,
                Some(Control::SettingsGroup(_) | Control::SettingsGroupStep(_))
            ) {
                self.settings_group_adjacent(step);
            } else {
                self.settings_adjacent(step * 3);
            }
            return None;
        }
        if self.modal.is_none()
            && layout
                .search_bounds()
                .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
        {
            self.search_wheel(
                mouse.kind == MouseEventKind::ScrollUp,
                layout,
                layout.search_result_hit(mouse.column, mouse.row),
            );
            return None;
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && (self.help || self.modal.is_some())
        {
            let up = mouse.kind == MouseEventKind::ScrollUp;
            if layout.overlay.is_some()
                && let Some(Modal::Open(dialog)) = &mut self.modal
            {
                let prior = dialog.highlight;
                dialog.scroll(if up { -3 } else { 3 });
                if dialog.highlight != prior {
                    return self.picker_select_row();
                }
                return None;
            }
            if self.dialog_wheel(up, layout) {
                return None;
            }
            if matches!(
                self.modal,
                Some(Modal::Language { .. } | Modal::SyntaxTheme { .. })
            ) {
                return self.syntax_picker_command(
                    Command::Move(if up { Movement::Up } else { Movement::Down }, false),
                    layout,
                );
            }
            if let Some(Modal::Menu(menu)) = &mut self.modal {
                if let Some(commands) = layout.menu_column(mouse.column, mouse.row) {
                    let movement = if up { Movement::Up } else { Movement::Down };
                    menu.move_in(commands, movement, layout.list_rows());
                }
            } else if matches!(self.modal, Some(Modal::SearchDetails(_))) {
                if layout
                    .overlay
                    .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
                {
                    self.scroll_search_details(if up { -3 } else { 3 }, layout);
                }
            } else if self.help
                || matches!(
                    self.modal,
                    Some(
                        Modal::Details(..)
                            | Modal::TabDetails { .. }
                            | Modal::About { .. }
                            | Modal::SettingsDiagnostic { .. }
                            | Modal::SaveError(_)
                            | Modal::ReplaceAll(_)
                    )
                )
            {
                self.help_scroll = if up {
                    self.help_scroll.saturating_sub(3)
                } else {
                    self.help_scroll.saturating_add(3)
                };
                if matches!(self.modal, Some(Modal::ReplaceAll(_))) {
                    self.help_scroll = self.help_scroll.min(layout.dialog_scroll_limit);
                }
            }
            self.dirty = true;
            return None;
        }
        if hit == Some(Control::Content) && (!self.ready() || self.guard_request.is_some()) {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.report_ignored_input();
            }
            return None;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.search.focus_after_find = None;
                self.pointer_press = self.pointer_press.wrapping_add(1);
                self.capture = hit.map(|control| Capture {
                    control,
                    generation: layout.generation,
                    press: self.pointer_press,
                    x: mouse.column,
                    y: mouse.row,
                    click: editor_click,
                });
                self.save_press = match &self.modal {
                    Some(Modal::Open(dialog))
                        if hit == Some(Control::PickerOpen)
                            && dialog.field_target
                            && !dialog.field.native_only =>
                    {
                        Some(SavePress {
                            press: self.pointer_press,
                            request: dialog.generation,
                            field: dialog.field.text.clone(),
                        })
                    }
                    _ => None,
                };
                if let Some(control) = hit.filter(|control| {
                    !matches!(
                        control,
                        Control::PaneOutside
                            | Control::TabClose(_)
                            | Control::SearchSurface
                            | Control::SearchList
                            | Control::Search(search::MINIMIZE | search::CLOSE | search::RESTORE)
                            | Control::SettingsFindRowsStep(_)
                            | Control::SettingsUnitButton(_)
                            | Control::SettingsUnit(_)
                            | Control::SettingsSshCell
                    )
                }) {
                    if let Control::Search(index @ (0 | 1)) = control {
                        self.search_focus(index);
                    } else if matches!(
                        control,
                        Control::GroupRow(_) | Control::GroupNew | Control::GroupName
                    ) {
                        self.focus = Some(Control::GroupList);
                    } else if let Control::TabsRow(_) = control {
                        self.focus = Some(Control::TabList);
                    } else {
                        self.focus = Some(control);
                    }
                    self.dirty = true;
                }
                if hit == Some(Control::Content) {
                    if self.adds_caret(mouse.modifiers) {
                        // The click acts once and starts no drag.
                        self.capture = None;
                        let cell = Some((mouse.column, mouse.row));
                        if std::mem::replace(&mut self.caret_press, cell) == cell {
                            return None;
                        }
                        return self.hit(
                            mouse.column,
                            mouse.row,
                            false,
                            layout,
                            PointerGesture::Toggle,
                        );
                    }
                    self.caret_press = None;
                    // Ptyxis and Windows Terminal reserve Shift-click for terminal selection.
                    let extend = mouse.modifiers.contains(KeyModifiers::SHIFT)
                        || mouse.modifiers == KeyModifiers::ALT;
                    let intent = self.hit(
                        mouse.column,
                        mouse.row,
                        extend,
                        layout,
                        PointerGesture::Press(self.pointer_press),
                    );
                    if intent.is_none() {
                        self.capture = None;
                        self.reset_editor_clicks();
                    }
                    return intent;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.capture.is_some_and(|capture| {
                    matches!(
                        capture.control,
                        Control::PickerRow(_)
                            | Control::ServerRow(_)
                            | Control::TabsRow(_)
                            | Control::SessionRow(_)
                            | Control::NotSavedRow(_)
                            | Control::GroupRow(_)
                            | Control::GroupNew
                            | Control::MenuItem(_)
                            | Control::MenuCategory(_)
                            | Control::PaneOutside
                            | Control::TabClose(_)
                    )
                }) {
                    self.capture = None;
                }
                if let Some(capture) = &mut self.capture
                    && capture.control == Control::Content
                    && capture.generation == layout.generation
                {
                    capture.x = mouse.column;
                    capture.y = mouse.row;
                    let press = capture.press;
                    return self.hit(
                        mouse.column,
                        mouse.row,
                        true,
                        layout,
                        PointerGesture::Drag(press),
                    );
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self
                    .capture
                    .is_some_and(|capture| hit != Some(capture.control))
                    && let Some(Modal::Open(picker)) = &mut self.modal
                {
                    picker.reset_click();
                }
                if let Some(capture) = self.capture.take()
                    && capture.generation == layout.generation
                {
                    if capture.control == Control::Content {
                        if capture.x != mouse.column || capture.y != mouse.row {
                            return self.hit(
                                mouse.column,
                                mouse.row,
                                true,
                                layout,
                                PointerGesture::Drag(capture.press),
                            );
                        }
                        if capture.click
                            && editor_click
                            && let Some(selection) =
                                self.editor_clicks
                                    .complete(mouse.column, mouse.row, Instant::now())
                        {
                            return self.hit(
                                mouse.column,
                                mouse.row,
                                false,
                                layout,
                                PointerGesture::Select(capture.press, selection),
                            );
                        }
                    } else if hit == Some(capture.control) {
                        self.click_completed();
                        if capture.control == Control::PaneOutside {
                            return self.dismiss_outside(layout);
                        }
                        match capture.control {
                            Control::SearchSurface => return None,
                            Control::Search(search::MINIMIZE) => {
                                return Some(Intent::MinimizeSearch);
                            }
                            Control::Search(search::CLOSE) => return Some(Intent::DismissSearch),
                            Control::Search(search::RESTORE) => {
                                self.restore_search();
                                return None;
                            }
                            _ => {}
                        }
                        if let (Control::PickerRow(row), Some(Modal::Open(picker))) =
                            (capture.control, &mut self.modal)
                        {
                            let activate = picker.click(row, mouse.row, Instant::now());
                            let intent = self.picker_select_row();
                            return if activate {
                                self.picker_command(Command::Activate, layout)
                            } else {
                                intent
                            };
                        }
                        if capture.control == Control::PathField
                            && let Some(Modal::Open(dialog)) = &self.modal
                            && let Some(area) = layout.target_area(Control::PathField)
                        {
                            let offset = dialog.field.hit(
                                usize::from(mouse.column.saturating_sub(area.x)),
                                usize::from(area.width),
                            );
                            // A directory segment browses there; anywhere else
                            // places the caret. A pending paste still owns the
                            // text, so it only moves the caret.
                            if self.field_paste.is_none()
                                && let Some(directory) = dialog.segment_target(offset)
                            {
                                return self.picker_browse_segment(directory);
                            }
                            return self.picker_edit(picker::FieldEdit::Click(offset));
                        }
                        if let Control::TabsRow(row) = capture.control {
                            return self.tabs_click(row, &mouse);
                        }
                        if capture.control == Control::TabsFilter
                            && let Some(area) = layout.target_area(Control::TabsFilter)
                        {
                            self.tabs_filter_click(mouse.column.saturating_sub(area.x), area);
                            return None;
                        }
                        if capture.control == Control::TabListBack {
                            return self.close_tabs(layout);
                        }
                        if capture.control == Control::PathField
                            && let Some(area) = layout.target_area(Control::PathField)
                            && matches!(self.modal, Some(Modal::RenameGroup(_)))
                        {
                            self.rename_field_click(mouse.column.saturating_sub(area.x), area);
                            return None;
                        }
                        if capture.control == Control::PathField
                            && let Some(area) = layout.target_area(Control::PathField)
                            && matches!(self.modal, Some(Modal::OpenRemote(_)))
                        {
                            self.address_click(mouse.column.saturating_sub(area.x), area.width);
                            return None;
                        }
                        if let Control::ServerRow(row) = capture.control {
                            return self.server_click(row, mouse.row);
                        }
                        if self.dialog_click(capture.control) {
                            return None;
                        }
                        if let Control::SessionRow(id) = capture.control {
                            return self.session_click(id, mouse.row);
                        }
                        if let Control::NotSavedRow(row) = capture.control {
                            return self.not_saved_click(row, mouse.row, layout);
                        }
                        if capture.control == Control::NotSavedList {
                            return None;
                        }
                        if capture.control == Control::SessionList {
                            // Below the last row there is no session to choose.
                            self.focus = Some(Control::SessionList);
                            self.dirty = true;
                            return None;
                        }
                        if let control @ (Control::GroupRow(_)
                        | Control::GroupNew
                        | Control::GroupName) = capture.control
                        {
                            return self.group_click(control, mouse.row);
                        }
                        // Keyboard focus may have changed while the button was held.
                        // Activate the clicked control, not another focused button.
                        if !matches!(
                            capture.control,
                            Control::TabClose(_)
                                | Control::SettingsFindRowsStep(_)
                                | Control::SettingsSectionStep(_)
                        ) {
                            self.focus = Some(capture.control);
                        }
                        if let Control::SettingsButton(button) = capture.control {
                            self.settings_button(button, layout);
                        } else if let Control::SettingsSection(section) = capture.control {
                            self.settings_section(section, layout);
                        } else if let Control::SettingsGroup(group) = capture.control {
                            self.settings_group(group);
                        } else if let Control::SettingsGroupStep(next) = capture.control {
                            self.settings_group_adjacent(if next { 1 } else { -1 });
                        } else if let Control::SettingsFindRowsStep(increase) = capture.control {
                            self.settings_step_find_rows(increase, layout);
                        } else if let Control::SettingsSectionStep(next) = capture.control {
                            self.settings_section_step(next, layout);
                        } else if let control @ (Control::SettingsDomainAdd
                        | Control::SettingsDomainRemove(_)
                        | Control::SettingsDomainRow(_)) = capture.control
                        {
                            self.settings_domain(control, layout);
                        } else if let control @ (Control::SettingsSsh(_)
                        | Control::SettingsSshRemove(_)) = capture.control
                        {
                            self.settings_ssh(control, layout);
                        } else if capture.control == Control::SettingsSshCell {
                            self.settings_ssh_cell();
                        } else if let Control::SettingsRow(row) = capture.control {
                            self.settings_row(row, layout);
                        } else if let Control::SettingsUnitButton(row) = capture.control {
                            self.open_settings_unit_picker(row, layout);
                        } else if let Control::SettingsUnit(unit) = capture.control {
                            self.choose_settings_unit(unit, layout);
                        } else if let Some(Modal::Menu(menu)) = &mut self.modal {
                            match capture.control {
                                Control::MenuCategory(category) => {
                                    menu.select(category);
                                    menu.commands_focused = false;
                                    self.dirty = true;
                                }
                                Control::MenuItem(row) => {
                                    menu.row = row;
                                    menu.commands_focused = true;
                                    return self.command(Command::Activate, layout);
                                }
                                _ => {}
                            }
                        } else if let Control::Tab(tab) = capture.control {
                            if self.guard_request.is_none() {
                                return self.strip_switch(tab, layout);
                            }
                        } else if let Control::TabGroup(id) = capture.control {
                            if self.guard_request.is_none() {
                                return self.toggle_group(id, layout);
                            }
                        } else if matches!(
                            capture.control,
                            Control::TabStripPrev | Control::TabStripNext
                        ) {
                            let step = if capture.control == Control::TabStripPrev {
                                -1
                            } else {
                                1
                            };
                            self.scroll_tab_strip(step, layout);
                        } else if let Control::TabClose(tab) = capture.control {
                            if self.guard_request.is_none() {
                                return self.close_tab(tab);
                            }
                        } else if matches!(
                            capture.control,
                            Control::FolderMenuItem(_) | Control::FolderAction(_)
                        ) {
                            return self.command(Command::Activate, layout);
                        } else if let Some(command) = capture.control.command() {
                            return self.command(command, layout);
                        }
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => self.menu_press = self.tab_menu_row(hit),
            MouseEventKind::Up(MouseButton::Right) => {
                if let Some(row) = menu_press
                    && self.tab_menu_row(hit) == Some(row)
                {
                    self.tab_menu_click(row, &mouse);
                }
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
                if layout.tab_scroll.is_some_and(|scroll| {
                    scroll.area.contains((mouse.column, mouse.row).into())
                }) =>
            {
                let earlier = matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft
                );
                self.scroll_tab_strip(if earlier { -1 } else { 1 }, layout);
                return None;
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
                if hit == Some(Control::Content) =>
            {
                let (v, h) = match mouse.kind {
                    MouseEventKind::ScrollUp => (-3, 0),
                    MouseEventKind::ScrollDown => (3, 0),
                    MouseEventKind::ScrollLeft => (0, -4),
                    _ => (0, 4),
                };
                return Some(Intent::Editor(Action::Scroll(v, h)));
            }
            _ => {}
        }
        None
    }

    /// Confirmation and publication surfaces retain their explicit action targets.
    fn dismissible_bounds(&self, layout: &LayoutSnapshot) -> Option<ratatui::layout::Rect> {
        if self.guard_request.is_some() || self.settings.starting {
            return None;
        }
        match &self.modal {
            Some(
                Modal::Menu(_)
                | Modal::Language { .. }
                | Modal::SyntaxTheme { .. }
                | Modal::Tabs(_)
                | Modal::GroupChooser(_)
                | Modal::RenameGroup(_)
                | Modal::Sessions(_)
                | Modal::Open(_)
                | Modal::Recovery(_)
                | Modal::GoTo(_)
                | Modal::OpenRemote(_)
                | Modal::Details(..)
                | Modal::SearchDetails(_)
                | Modal::TabDetails { .. }
                | Modal::About { .. }
                | Modal::SettingsDiagnostic { .. }
                | Modal::FolderOptions
                | Modal::FolderMenu(_),
            ) => layout.overlay,
            Some(Modal::FolderDelete(dialog)) if dialog.can_cancel() => layout.overlay,
            Some(Modal::Settings)
                if layout.contains(Control::SettingsButton(settings_ui::Button::Exit)) =>
            {
                layout.overlay
            }
            None if self.help => layout.overlay,
            None if self.search.open => layout.search_bounds(),
            _ => None,
        }
    }

    /// Close only the pane that owned the gesture, following its ordinary exit path.
    fn dismiss_outside(&mut self, layout: &LayoutSnapshot) -> Option<Intent> {
        if matches!(self.modal, Some(Modal::Settings)) {
            if !self.dismiss_settings_unit_picker() {
                self.settings_button(settings_ui::Button::Exit, layout);
            }
            None
        } else if self.modal.is_none() && !self.help && self.search.open {
            Some(Intent::DismissSearch)
        } else if self.folder_delete_give_up() {
            None
        } else {
            self.close_tabs(layout)
        }
    }
    /// Hit only the exact displayed revision/geometry; stale input is visibly rejected.
    fn hit(
        &mut self,
        x: u16,
        y: u16,
        extend: bool,
        layout: &LayoutSnapshot,
        gesture: PointerGesture,
    ) -> Option<Intent> {
        if !self.ready() {
            return None;
        }
        let view = self.screen.view.as_ref()?;
        let content = layout.content();
        if view.generation != layout.document_generation
            || view.width != content.width
            || view.height != content.height
        {
            self.message("View pending; retry selection when ready");
            return None;
        }
        let x = x
            .saturating_sub(content.x)
            .min(content.width.saturating_sub(1));
        let y = y
            .saturating_sub(content.y)
            .min(content.height.saturating_sub(1));
        let row = view.rows.get(usize::from(y));
        if gesture == PointerGesture::Toggle && x < view.gutter {
            // An add-caret click on a line number does nothing.
            return None;
        }
        // A press on a numbered gutter row starts a whole-line gesture, and
        // its drags continue it wherever the pointer goes.
        let lines = match gesture {
            PointerGesture::Press(press) if x < view.gutter && row.is_some() => Some((press, true)),
            PointerGesture::Drag(press) if self.line_drag == Some(press) => Some((press, false)),
            _ => None,
        };
        // Text columns start after the gutter; the gutter itself hits the
        // first visible column.
        let column = view.left + u64::from(x.saturating_sub(view.gutter));
        let (caret, gesture) = if let Some((press, start)) = lines {
            let row = row.or(view.rows.last());
            (
                row.map_or(0, |row| row.end),
                PointerGesture::Lines { press, start },
            )
        } else {
            let caret = match row {
                Some(row) if matches!(gesture, PointerGesture::Select(..)) => {
                    row.grapheme_at(column)
                }
                Some(row) => row.hit(column),
                None if matches!(gesture, PointerGesture::Select(..)) => return None,
                None => view.rows.last().map_or(0, |row| row.end),
            };
            (caret, gesture)
        };
        let action = Action::Hit {
            caret,
            extend,
            generation: layout.document_generation,
            revision: view.revision,
            document: self.screen.document?,
            top: view.top,
            left: view.left,
            gesture,
        };
        match gesture {
            PointerGesture::Lines { press, start: true } => {
                // Gutter clicks never count toward double or triple clicks.
                self.line_drag = Some(press);
                if let Some(capture) = &mut self.capture {
                    capture.click = false;
                }
                self.reset_editor_clicks();
            }
            PointerGesture::Press(_) => self.line_drag = None,
            _ => {}
        }
        Some(Intent::Editor(action))
    }
    /// Timer-driven drag autoscroll does not depend on another motion event.
    pub fn tick(&mut self, now: Duration, layout: &LayoutSnapshot) -> Option<Intent> {
        if self.question().is_some() {
            // What waits for its turn needs the controls under the dialog.
            return None;
        }
        self.show_open_error();
        if self.go_to_waiting && !self.pending {
            if matches!(self.modal, Some(Modal::GoTo(_))) {
                // Submit the field, whichever control has focus now.
                self.focus = Some(Control::PathField);
                return self.command(Command::Activate, layout);
            }
            self.go_to_waiting = false;
        }
        if self.field_submit == Some(self.field_generation)
            && self.field_open()
            && layout.area.width >= 40
            && layout.area.height >= 8
        {
            self.field_submit = None;
            if matches!(self.modal, Some(Modal::Settings)) {
                self.finish_settings_field(layout);
                return None;
            }
            if self.folder_naming() {
                return self.folder_commit();
            }
            self.focus = self
                .search_submit_field
                .take()
                .map(Control::Search)
                .or(Some(
                    if matches!(self.modal, Some(Modal::GroupChooser(_))) {
                        Control::GroupList
                    } else {
                        Control::PathField
                    },
                ));
            return self.command(Command::Newline, layout);
        }
        if let Some(intent) = self.finish_picker(layout) {
            return Some(intent);
        }
        if let Some(intent) = self.search_fetch(layout) {
            return Some(intent);
        }
        if now.saturating_sub(self.last_drag) < Duration::from_millis(50) {
            return None;
        }
        self.last_drag = now;
        let capture = self.capture?;
        if capture.control != Control::Content
            || capture.generation != layout.generation
            || self.pending
        {
            return None;
        }
        let content = layout.content();
        let vertical = if capture.y < content.y {
            -1
        } else if capture.y >= content.bottom() {
            1
        } else {
            0
        };
        let (gutter, left) = self
            .screen
            .view
            .as_ref()
            .map_or((0, 0), |view| (view.gutter, view.left));
        // A whole-line drag never scrolls sideways. A text drag into the
        // gutter scrolls left while there is text to the left.
        let horizontal = if self.line_drag == Some(capture.press) {
            0
        } else if capture.x < content.x || (capture.x < content.x + gutter && left > 0) {
            -4
        } else if capture.x >= content.right() {
            4
        } else {
            0
        };
        if vertical != 0 || horizontal != 0 {
            return Some(Intent::Editor(Action::Scroll(vertical, horizontal)));
        }
        None
    }
    /// Reapply the held selection pointer after an autoscrolled view has reached the screen.
    pub fn drag_hit(&mut self, layout: &LayoutSnapshot) -> Option<Intent> {
        let capture = self.capture?;
        if capture.control == Control::Content {
            self.hit(
                capture.x,
                capture.y,
                true,
                layout,
                PointerGesture::Drag(capture.press),
            )
        } else {
            None
        }
    }
    /// Cancel a live paste without interpreting bytes inside its terminal frame.
    pub fn cancel_receiving_paste(&mut self) -> bool {
        if let Some((paste, _)) = &self.paste {
            paste.cancel();
            self.dirty = true;
            true
        } else {
            false
        }
    }
    /// Live ingress feedback takes precedence over unrelated worker status updates.
    pub fn receiving_paste_status(&self) -> Option<String> {
        self.paste.as_ref().map(|(paste, _)| {
            if paste.is_cancelled() {
                "Cancelling paste".into()
            } else {
                format!("Receiving paste | kill -USR1 {}", std::process::id())
            }
        })
    }
    /// The status row for `screen`. A folder name edit outside the opened
    /// folder keeps its warning until the edit ends. Otherwise the row shows
    /// the window's own [`notice`], then the clipboard outcome reported for the
    /// tab's message, or the message itself, through [`Self::input_status`].
    /// Every path that redraws the row from the published screen uses this, so
    /// they show the same text.
    pub(crate) fn screen_status(&self, screen: &Screen) -> StatusMessage {
        let first = self.notices.first(&screen.message);
        if let Some(status) = self.folder_warning().or(first) {
            return status.clone();
        }
        let message = self
            .clipboard_feedback
            .as_ref()
            .filter(|feedback| feedback.applies_to(screen))
            .map_or(screen.message.as_str(), |feedback| {
                feedback.message.as_str()
            });
        // What a tab says by itself is no news beside that, nor is what it said
        // before the user asked for it.
        let is_read = screen.is_routine() || self.notices.is_read();
        match screen.save_all_status().filter(|_| is_read) {
            Some(progress) => self.input_status(&progress),
            None => self.input_status(message),
        }
    }
    /// Short feedback escapes through StatusMessage's safe bounded representation.
    /// The status row for the published `message`, prefixed with
    /// [`INPUT_WHILE_LOADING`] while input aimed at an opening tab is reported.
    fn input_status(&self, message: &str) -> StatusMessage {
        if self.ignored_input.is_some() {
            StatusMessage::new(
                Severity::Info,
                &format!("{INPUT_WHILE_LOADING} · {message}"),
            )
        } else {
            StatusMessage::new(Severity::Info, message)
        }
    }
    /// Report document input that the editor cannot take yet because the
    /// active tab is still opening or a tab switch is in flight. Other reasons
    /// input is not admitted (a pending guard, an unreadable restored tab)
    /// already show their own dialog or message.
    fn report_ignored_input(&mut self) {
        if self.screen.loading || self.switching.is_some() {
            self.ignored_input = Some(self.screen.tab);
            self.refresh_status();
        }
    }
    /// Keep field failures visible even when a background screen updates the status row.
    fn field_message(&mut self, text: &str) {
        self.field_error = Some(text.into());
        self.message(text);
    }
    /// Admit bounded edits behind the asynchronous paste, preserving their arrival order.
    fn edit_field(&mut self, edit: FieldEdit) {
        let target = self.search_field_focused().then_some(self.search.field);
        if self
            .field_paste
            .as_ref()
            .is_some_and(|pending| pending.search_field != target)
        {
            self.apply_field_edit(edit);
            return;
        }
        if let Some(pending) = &mut self.field_paste {
            let bytes = match &edit {
                FieldEdit::Text(text) => text.len(),
                FieldEdit::Picker(picker::FieldEdit::Text(text)) => text.len(),
                _ => 0,
            };
            if pending.submit || pending.edits.len() >= 256 || pending.bytes + bytes > 4096 {
                self.field_message("Busy: field input rejected; retry when ready");
            } else {
                pending.bytes += bytes;
                pending.edits.push(edit);
            }
        } else {
            self.apply_field_edit(edit);
        }
    }
    /// Apply field data without interpreting any pasted control bytes as commands.
    fn apply_field_edit(&mut self, edit: FieldEdit) -> bool {
        let target = self.search_field_focused().then_some(self.search.field);
        self.apply_target_field_edit(target, edit)
    }
    /// Paste completion targets its original field even after the user changes focus.
    fn apply_target_field_edit(&mut self, target: Option<u8>, edit: FieldEdit) -> bool {
        use unicode_segmentation::UnicodeSegmentation;

        if target.is_none() && self.folder_naming() {
            return self.folder_name_edit(edit.with_caret());
        }
        if target.is_none() && matches!(self.modal, Some(Modal::RenameGroup(_))) {
            return self.rename_edit(edit.with_caret());
        }
        if target.is_none() && matches!(self.modal, Some(Modal::Tabs(_))) {
            return self.tabs_filter_edit(edit.with_caret());
        }
        if target.is_none() && matches!(self.modal, Some(Modal::OpenRemote(_))) {
            return self.address_edit(edit.with_caret());
        }
        if target.is_none()
            && let Some(Modal::Open(dialog)) = &mut self.modal
        {
            match dialog.edit(edit.with_caret()) {
                Ok(_) => {
                    dialog.field_target = true;
                    self.field_error = None;
                    self.dirty = true;
                    return true;
                }
                Err(error) => {
                    self.field_message(error);
                    return false;
                }
            }
        }
        let offset = target.map(|field| {
            let text = if field == 1 {
                &self.search.replacement
            } else {
                &self.search.query.literal
            };
            self.search.field_cursor(field, text)
        });
        let field = if let Some(field) = target {
            if field == 1 {
                &mut self.search.replacement
            } else {
                &mut self.search.query.literal
            }
        } else {
            match &mut self.modal {
                Some(Modal::GoTo(field) | Modal::SessionName { text: field, .. }) => field,
                Some(Modal::GroupChooser(dialog)) => &mut dialog.name,
                Some(Modal::Settings) => match &mut self.settings_ui {
                    Some(draft) if draft.editing() => &mut draft.field,
                    _ => return false,
                },
                _ => return false,
            }
        };
        let caret = match edit {
            FieldEdit::Text(text) => {
                if field.len() + text.len() > 4096 || text.contains('\0') {
                    self.field_message("Invalid or oversized field paste/input");
                    return false;
                }
                let offset = offset.unwrap_or(field.len());
                field.insert_str(offset, &text);
                offset + text.len()
            }
            FieldEdit::Backspace => {
                // Fields without a caret edit at their end; either way a
                // whole grapheme goes, so `e` + combining accent is one key.
                let offset = offset.unwrap_or(field.len());
                let start = field[..offset]
                    .grapheme_indices(true)
                    .next_back()
                    .map_or(0, |(start, _)| start);
                field.replace_range(start..offset, "");
                start
            }
            FieldEdit::Picker(_) => return false,
        };
        if let Some(target) = target {
            self.search.set_field_cursor(target, caret);
        }
        self.field_error = None;
        self.go_to_waiting = false;
        self.dirty = true;
        true
    }

    /// The active tab's line count, once its document information arrived.
    pub(crate) fn active_line_count(&self) -> Option<u64> {
        self.screen
            .tabs
            .iter()
            .find(|tab| Some(tab.id) == self.screen.tab)
            .and_then(|tab| tab.counts)
            .map(|counts| counts.lines)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 80×24 window over `text` with a four-cell line-number gutter, and
    /// its layout. Text starts at column 4 of row 2.
    pub(crate) fn window_over(text: &str) -> (AppState, LayoutSnapshot) {
        use crate::{
            document::{Cancellation, Document, Edit, OpenOptions, TextRange},
            text::{Checkpoints, LayoutBudget, Position, Reveal, Text, ViewRequest},
        };
        let mut document = Document::new(OpenOptions::default()).unwrap();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text,
                }],
                &Cancellation::default(),
            )
            .unwrap();
        let snapshot = document.snapshot().unwrap();
        let area = Rect::new(0, 0, 80, 24);
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.document = Some(crate::document::DocumentId(1));
        app.screen.tab = Some(crate::editor::TabId(1));
        app.screen.tabs = vec![crate::editor::TabSummary::sample(
            crate::editor::TabId(1),
            "a.txt",
        )]
        .into();
        app.focus = Some(Control::Content);
        let content = LayoutSnapshot::for_app(area, &app, 1).content();
        let view = Text::new(&snapshot, &Cancellation::default())
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: content.width,
                    height: content.height,
                    reveal: Reveal::None,
                    generation: 1,
                    gutter: 4,
                },
                &mut Checkpoints::default(),
                &LayoutBudget::shared(),
            )
            .unwrap();
        app.screen.view = Some(Arc::new(view));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        (app, layout)
    }

    /// When something else came up under the pointer, to make it older or
    /// newer.
    pub(crate) fn target_changed(app: &mut AppState) -> &mut Option<Instant> {
        &mut app.target_changed
    }

    /// A1/A2: the configured modified click is the add-caret click; every
    /// other modified click keeps its 0.3.1 meaning, except that Alt-click
    /// stops extending while Alt is chosen. The click acts once: a repeated
    /// press before the release, a drag and the release do nothing, and it
    /// never counts toward a double-click. On a line number it does nothing.
    #[test]
    fn the_configured_click_adds_a_caret() {
        use crate::settings::AddCaretClick;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
        let both = CTRL.union(ALT);
        let (mut app, layout) = window_over("aa bb\ncc");
        let send = |app: &mut AppState, kind, column, modifiers| {
            app.input(
                Input::Pointer(MouseEvent {
                    kind,
                    column,
                    row: 2,
                    modifiers,
                }),
                &layout,
            )
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        // What one click at text column 2 (the space after "aa") becomes.
        #[derive(Debug, PartialEq)]
        enum Click {
            Adds,
            Extends,
            Plain,
            Nothing,
        }
        let click = |app: &mut AppState, column, modifiers| {
            let intent = send(app, down, column, modifiers);
            assert!(send(app, up, column, modifiers).is_none());
            match intent {
                Some(Intent::Editor(Action::Hit {
                    caret,
                    extend,
                    gesture,
                    ..
                })) => {
                    if column >= 4 {
                        assert_eq!(caret, u64::from(column - 4));
                    }
                    match (gesture, extend) {
                        (PointerGesture::Toggle, false) => Click::Adds,
                        (PointerGesture::Press(_) | PointerGesture::Lines { .. }, true) => {
                            Click::Extends
                        }
                        (PointerGesture::Press(_) | PointerGesture::Lines { .. }, false) => {
                            Click::Plain
                        }
                        other => panic!("{other:?}"),
                    }
                }
                None => Click::Nothing,
                other => panic!("{other:?}"),
            }
        };
        use Click::{Adds, Extends, Nothing, Plain};
        // (setting, Ctrl+Alt, Alt, Ctrl) on text, then the chosen click on a
        // line number.
        for (setting, expected) in [
            (None, [Plain, Extends, Adds]),
            (Some(AddCaretClick::Ctrl), [Plain, Extends, Adds]),
            (Some(AddCaretClick::CtrlAlt), [Adds, Extends, Plain]),
            (Some(AddCaretClick::Alt), [Plain, Adds, Plain]),
            (Some(AddCaretClick::Off), [Plain, Extends, Plain]),
        ] {
            app.settings.applied.values.add_caret_click = setting;
            let got = [both, ALT, CTRL].map(|modifiers| click(&mut app, 6, modifiers));
            assert_eq!(got, expected, "{setting:?}");
            assert_eq!(click(&mut app, 6, SHIFT), Extends, "{setting:?}");
            assert_eq!(click(&mut app, 6, KeyModifiers::NONE), Plain, "{setting:?}");
            for (modifiers, on_text) in [both, ALT, CTRL].into_iter().zip(&expected) {
                let on_number = click(&mut app, 1, modifiers);
                match on_text {
                    Adds => assert_eq!(on_number, Nothing, "{setting:?} {modifiers:?}"),
                    other => assert_eq!(&on_number, other, "{setting:?} {modifiers:?}"),
                }
            }
        }
        app.settings.applied.values.add_caret_click = None;
        // macOS Terminal reports the press twice before the release: one caret.
        assert!(send(&mut app, down, 6, CTRL).is_some());
        assert!(
            send(&mut app, down, 6, CTRL).is_none(),
            "the repeated press"
        );
        assert!(send(&mut app, up, 6, CTRL).is_none());
        // The next click acts again, and a drag after it does nothing.
        assert!(send(&mut app, down, 6, CTRL).is_some());
        assert!(
            send(&mut app, MouseEventKind::Drag(MouseButton::Left), 8, CTRL).is_none(),
            "no drag follows an add-caret press"
        );
        assert!(send(&mut app, up, 8, CTRL).is_none());
        // Two add-caret clicks on one cell are not a double-click, and one
        // between two plain clicks breaks their sequence.
        assert_eq!(click(&mut app, 6, CTRL), Adds);
        assert_eq!(click(&mut app, 6, CTRL), Adds);
        assert_eq!(click(&mut app, 6, KeyModifiers::NONE), Plain);
        assert_eq!(click(&mut app, 6, CTRL), Adds);
        assert!(send(&mut app, down, 6, KeyModifiers::NONE).is_some());
        let release = send(&mut app, up, 6, KeyModifiers::NONE);
        assert!(release.is_none(), "not a double-click: {release:?}");
        // A release that never reaches the text still ends the press.
        assert!(send(&mut app, down, 6, CTRL).is_some());
        app.input(
            Input::Pointer(MouseEvent {
                kind: up,
                column: 6,
                row: 0,
                modifiers: CTRL,
            }),
            &layout,
        );
        assert!(send(&mut app, down, 6, CTRL).is_some());
        assert!(send(&mut app, up, 6, CTRL).is_none());
        // A press whose release is never reported holds back only a repeat
        // at the same cell: a click elsewhere still acts.
        assert!(send(&mut app, down, 6, CTRL).is_some());
        assert!(send(&mut app, down, 7, CTRL).is_some(), "another cell");
        assert!(send(&mut app, down, 7, CTRL).is_none(), "its repeat");
        assert!(send(&mut app, up, 7, CTRL).is_none());
        // With mouse capture off the click reaches nothing.
        app.mouse_capture = false;
        assert!(send(&mut app, down, 6, CTRL).is_none());
    }
    use ratatui::layout::Rect;

    /// Job control waits for the revoked helper, and refuses new clipboard admission.
    #[test]
    fn suspension_waits_for_revoked_native_clipboard_helper() {
        let mut app = AppState::new();
        let active = app.native_active.clone();
        let lifetime = app.native_copy.clone();
        let (entered, started) = std::sync::mpsc::sync_channel(1);
        let (finish, finished) = std::sync::mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                *active.lock().unwrap() += 1;
                entered.send(()).unwrap();
                finished.recv().unwrap();
                *active.lock().unwrap() -= 1;
            });
            started.recv().unwrap();
            app.request_suspend();
            let revoked = lifetime.is_cancelled();
            let epoch = app.system_clipboard_epoch();
            let ready_early = app.suspend_ready();
            finish.send(()).unwrap();
            assert!(revoked);
            assert_eq!(epoch, None);
            assert!(!ready_early);
        });
        assert!(app.suspend_ready());
    }

    /// At the layout floor all options remain reachable and a row click applies to the original tab.
    #[test]
    fn language_picker_preserves_target_and_focus_through_resize() {
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.screen.document = Some(crate::document::DocumentId(1));
        app.screen.loading = false;
        app.focus = Some(Control::Menu);
        let area = Rect::new(0, 0, 40, 8);
        let menu_layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(Input::Command(Command::Menu), &menu_layout);
        let menu_layout = LayoutSnapshot::for_app(area, &app, 2);
        let highlighting = menu::GROUPS
            .iter()
            .position(|(label, _)| *label == "Highlighting")
            .unwrap();
        for _ in 0..highlighting {
            app.input(
                Input::Command(Command::Move(Movement::Down, false)),
                &menu_layout,
            );
        }
        let menu_layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(
            Input::Command(Command::Move(Movement::Right, false)),
            &menu_layout,
        );
        app.input(
            Input::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &menu_layout,
        );
        let mut layout = LayoutSnapshot::for_app(area, &app, 2);
        for row in 1..Choice::options().count() {
            app.input(
                Input::Command(Command::Move(Movement::Down, false)),
                &layout,
            );
            layout = LayoutSnapshot::for_app(area, &app, row as u64 + 2);
            assert!(layout.contains(Control::LanguageRow(row)));
        }

        let tiny = LayoutSnapshot::for_app(Rect::new(0, 0, 39, 7), &app, 30);
        assert!(app.input(Input::Command(Command::Newline), &tiny).is_none());
        let last = Choice::options().count() - 1;
        assert!(matches!(app.modal, Some(Modal::Language { row, .. }) if row == last));
        let (x, y) = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find(|&(x, y)| layout.hit(x, y) == Some(Control::LanguageRow(last)))
            .unwrap();

        app.screen.tab = Some(TabId(2));
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let intent = app.input(
                Input::Pointer(MouseEvent {
                    kind,
                    column: x,
                    row: y,
                    modifiers: KeyModifiers::NONE,
                }),
                &layout,
            );
            if kind == MouseEventKind::Up(MouseButton::Left) {
                assert!(
                    matches!(intent, Some(Intent::Editor(Action::SetLanguage(TabId(1), choice))) if choice.name(None, &app.screen.syntax_config) == "YAML")
                );
            } else {
                assert!(intent.is_none());
            }
        }
        assert_eq!(app.focus, Some(Control::Menu));

        let layout = LayoutSnapshot::for_app(area, &app, 31);
        app.input(Input::Command(Command::Language), &layout);
        assert!(app.input(Input::Command(Command::Cancel), &tiny).is_none());
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Menu));
    }

    /// C12: the pin command has no key of its own. It asks the editor to toggle
    /// the active tab, from the Actions menu and from a key the user gave it,
    /// and says so when there is no session to pin a tab in.
    #[test]
    fn the_pin_command_runs_from_the_menu_and_a_user_binding() {
        let area = Rect::new(0, 0, 100, 26);
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.tab = Some(TabId(7));
        app.screen.session = Some(crate::editor::shared::SessionRow {
            id: crate::recovery::Id::fresh().unwrap(),
            membership: 1,
            label: "default".into(),
            name: None,
            default: true,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        });
        let toggles = |intent: Option<Intent>| {
            matches!(
                intent,
                Some(Intent::Editor(Action::Placement(
                    PlacementRequest::TogglePin(TabId(7))
                )))
            )
        };

        let mut menu = menu::Menu::default();
        menu.select(
            menu::GROUPS
                .iter()
                .position(|(name, _)| *name == "Tabs")
                .unwrap(),
        );
        let commands = menu.commands();
        let details = commands
            .iter()
            .position(|command| *command == Command::TabDetails)
            .unwrap();
        assert_eq!(commands[details + 1], Command::TogglePinTab);
        menu.row = details + 1;
        menu.commands_focused = true;
        app.modal = Some(Modal::Menu(menu));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(toggles(app.command(Command::Activate, &layout)));
        assert!(app.modal.is_none(), "the menu closes");
        assert_eq!(app.focus, Some(Control::Content));

        let map = &mut app.settings.applied.map;
        assert_eq!(map.shortcuts(Context::Global, Command::TogglePinTab), "");
        map.set_override(
            Context::Global,
            "toggle_pin_tab",
            vec!["F9".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        let key = || Input::Key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
        assert!(toggles(app.input(key(), &layout)));

        // Another tab is on its way to the front.
        app.switching = Some(1);
        assert!(app.input(key(), &layout).is_none());
        app.switching = None;
        app.screen.session = None;
        assert!(app.input(key(), &layout).is_none());
        assert_eq!(app.status.text(), "Pins and groups need a session.");
    }

    /// Tab Details uses the committed, native filename even when its stem is not UTF-8.
    #[test]
    fn tab_details_reports_auto_language_from_stored_name() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let mut app = AppState::new();
        app.screen.document = Some(crate::document::DocumentId(1));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        for (name, expected) in [
            (Some(&b"link.RS"[..]), "Rust"),
            (Some(&b"\xff.YmL"[..]), "YAML"),
            (Some(&b"document.rs.bak"[..]), "Plain Text"),
            (None, "Plain Text"),
        ] {
            app.screen.path = name.map(|bytes| PathBuf::from(OsStr::from_bytes(bytes)));
            app.input(Input::Command(Command::TabDetails), &layout);
            assert!(matches!(app.modal, Some(Modal::TabDetails { .. })));
            assert!(
                app.tab_details()
                    .lines()
                    .any(|line| line == format!("Language: {expected} (Auto)"))
            );
            app.input(Input::Command(Command::Cancel), &layout);
        }
    }

    /// Only a file is on the server of its session. A scratch is not, and neither is
    /// what came from a web address.
    #[test]
    fn tab_details_name_the_server_of_a_file() {
        let mut app = groups::tests::session("a.txt b.txt", "a.txt");
        let web1 = crate::ssh::address::Server::picked("web1", crate::ssh::address::Kind::Target);
        app.screen.session.as_mut().unwrap().server = Some(web1);
        let mut first = |tab: usize, path: Option<&str>| {
            let mut tabs = app.screen.tabs.to_vec();
            tabs[tab].path_hint = path.map(Arc::from);
            let id = tabs[tab].id;
            app.screen.tabs = tabs.into();
            if app.screen.tab == Some(id) {
                app.screen.path = path.map(PathBuf::from);
            }
            app.open_tab_details(Some(id), None);
            app.tab_details().lines().next().unwrap().to_owned()
        };
        assert_eq!(first(0, Some("/srv/a.txt")), "/srv/a.txt on web1");
        assert_eq!(first(0, None), "a.txt");
        assert_eq!(first(1, Some("/srv/b.txt")), "/srv/b.txt on web1");
        assert_eq!(first(1, None), "b.txt");
        assert_eq!(first(1, Some("https://e.com/b")), "https://e.com/b");
    }

    /// Save and Save As on a remote tab open the file browser with an empty
    /// name and send the chosen path as a local copy; both wait while the
    /// download or a check runs. Stdin tabs stay read-only.
    #[test]
    fn saving_a_remote_tab_asks_for_a_new_local_path() {
        use crate::editor::polling::{Activity, PollStatus};
        let area = Rect::new(0, 0, 80, 24);
        let remote = |stopped: bool, activity: Activity| crate::editor::StreamStatus {
            phase: if stopped { "Downloaded" } else { "Downloading" },
            stopped,
            remote: Some(Arc::new(crate::remote::Status {
                requested: crate::remote::Url::parse("https://example.com/a/0f3c9e.bin").unwrap(),
                fetched: None,
            })),
            poll: Some(PollStatus {
                activity,
                ..Default::default()
            }),
            ..Default::default()
        };
        for command in [Command::Save, Command::SaveAs] {
            let mut app = AppState::new();
            app.set_launch_directory("/tmp/launch".into());
            app.screen.document = Some(crate::document::DocumentId(1));
            app.screen.tab = Some(TabId(1));
            app.screen.loading = false;
            app.screen.can_replace = false;
            app.screen.document = None;
            app.screen.loading = true;
            app.screen.stream = Some(remote(false, Activity::Idle));
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            assert!(app.input(Input::Command(command), &layout).is_none());
            assert!(app.modal.is_none(), "{command:?} waits while connecting");
            assert_eq!(
                app.status.text(),
                crate::editor::remote_copy::WAIT_FOR_DOWNLOAD
            );
            app.screen.stream = Some(remote(true, Activity::Idle));
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            assert!(app.input(Input::Command(command), &layout).is_none());
            assert!(app.modal.is_none(), "{command:?}: nothing to save");
            assert_eq!(
                app.status.text(),
                crate::editor::remote_copy::NOTHING_TO_SAVE
            );
            app.message("Ready");
            app.screen.document = Some(crate::document::DocumentId(1));
            app.screen.loading = false;
            for (stopped, activity) in [(false, Activity::Idle), (true, Activity::Checking)] {
                app.screen.stream = Some(remote(stopped, activity));
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                assert!(app.input(Input::Command(command), &layout).is_none());
                assert!(app.modal.is_none(), "{command:?} waits");
                assert_eq!(
                    app.status.text(),
                    crate::editor::remote_copy::WAIT_FOR_DOWNLOAD
                );
            }

            app.screen.stream = Some(remote(true, Activity::Waiting));
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            app.input(Input::Command(command), &layout);
            let Some(Modal::Open(dialog)) = &app.modal else {
                panic!("{command:?} opens the file browser");
            };
            assert_eq!(dialog.mode, picker::Mode::SaveRemote);
            assert_eq!(
                dialog.field.text, "/tmp/launch/",
                "no file name is suggested"
            );
            assert_eq!(dialog.directory, std::path::Path::new("/tmp/launch"));
            app.picker_reply(picker::Reply {
                generation: app.picker_generation,
                result: Ok(picker::Outcome::File("/tmp/launch/copy.bin".into())),
            });
            let layout = LayoutSnapshot::for_app(area, &app, 2);
            let intent = app.finish_picker(&layout);
            assert!(
                matches!(
                    &intent,
                    Some(Intent::Editor(Action::SaveRemoteCopy(TabId(1), path)))
                        if path == std::path::Path::new("/tmp/launch/copy.bin")
                ),
                "{command:?}"
            );

            app.screen.stream = Some(crate::editor::StreamStatus {
                stopped: true,
                ..Default::default()
            });
            let layout = LayoutSnapshot::for_app(area, &app, 3);
            assert!(app.input(Input::Command(command), &layout).is_none());
            assert!(app.modal.is_none());
            assert_eq!(app.status.text(), "Document is read-only");
        }
    }

    /// Open Remote… validates against Remote settings before reaching the editor,
    /// and Tab Details describes a remote tab.
    #[test]
    fn open_url_checks_settings_and_details_describe_remote_tabs() {
        let mut app = AppState::new();
        app.screen.document = Some(crate::document::DocumentId(1));
        app.screen.tab = Some(TabId(1));
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(Input::Command(Command::OpenUrl), &layout);
        assert!(matches!(app.modal, Some(Modal::OpenRemote(_))));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(Input::Text("https://example.com/a.rs".into()), &layout);
        assert!(
            app.input(Input::Command(Command::Newline), &layout)
                .is_none()
        );
        assert_eq!(
            app.field_error.as_deref(),
            Some(crate::remote::Policy::DISABLED)
        );
        app.settings
            .applied
            .values
            .set_flag(crate::settings::Flag::RemoteEnabled, Some(true));
        assert!(
            app.input(Input::Command(Command::Newline), &layout)
                .is_none()
        );
        assert!(
            app.field_error
                .as_deref()
                .is_some_and(|error| error.contains("not in Allowed domains"))
        );
        app.settings.applied.domains = vec!["example.com".into()];
        let intent = app.input(Input::Command(Command::Newline), &layout);
        let Some(Intent::Editor(Action::OpenUrl(request))) = intent else {
            panic!("expected an OpenUrl request");
        };
        assert_eq!(request.url.to_string(), "https://example.com/a.rs");
        assert!(request.policy.enabled);
        assert!(app.modal.is_none());

        app.screen.stream = Some(crate::editor::StreamStatus {
            phase: "Downloaded",
            retained: 12,
            stopped: true,
            remote: Some(Arc::new(crate::remote::Status {
                requested: request.url.clone(),
                fetched: None,
            })),
            ..Default::default()
        });
        app.input(Input::Command(Command::TabDetails), &layout);
        let details = app.tab_details();
        assert!(
            details.contains("Remote file (read-only) — 12 bytes; Downloaded"),
            "{details}"
        );
        assert!(
            details.contains("URL: https://example.com/a.rs"),
            "{details}"
        );
        assert!(details.contains("Language: Rust (Auto)"), "{details}");
        assert!(
            app.input(Input::Command(Command::ToggleFollow), &layout)
                .is_none(),
            "remote tabs have no follow toggle"
        );
    }

    /// Startup URLs wait for the initial settings read and report refusals like
    /// failed paths, including in safe mode where no read happens.
    #[test]
    fn startup_urls_wait_for_settings_and_report_refusals() {
        let mut app = AppState::new();
        app.startup_urls = vec!["https://example.com/a".into(), "nope://x".into()];
        app.settings.starting = true;
        app.poll_settings(None);
        assert_eq!(app.startup_urls.len(), 2, "held until settings load");
        app.settings.starting = false;
        app.poll_settings(None);
        assert!(app.startup_urls.is_empty());
        let Some(Modal::Details(first, _)) = &app.modal else {
            panic!("expected an open error");
        };
        assert!(first.contains(crate::remote::Policy::DISABLED), "{first}");
        assert!(
            app.open_errors
                .front()
                .is_some_and(|(error, _)| error.contains("unsupported scheme")),
            "{:?}",
            app.open_errors
        );
    }

    /// A tab that disappears while Details is open cannot redirect refresh to the active tab.
    #[test]
    fn unavailable_tab_details_keeps_its_identity() {
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some(PathBuf::from("active.txt"));
        let missing = TabId(2);
        let pane = tabs::Pane::new(&app.screen);
        app.open_tab_details(Some(missing), Some(pane));
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert_eq!(app.tab_details(), "Tab is no longer available");
        assert!(!layout.contains(Control::RetryRefresh));
        assert!(
            app.input(Input::Command(Command::RetryRefresh), &layout)
                .is_none()
        );
        app.input(Input::Command(Command::Cancel), &layout);
        assert_eq!(tabs::tests::current(&app), None);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        for button in [tabs::Button::Details, tabs::Button::Close] {
            assert!(!layout.contains(Control::TabsButton(button)));
        }
        assert_eq!(app.screen.tab, Some(TabId(1)));
    }

    /// Cancelling a guarded close restores Tabs and retains its workspace opener.
    #[test]
    fn dismissing_restored_tabs_focuses_its_opener() {
        let mut app = AppState::new();
        let tab = TabId(1);
        app.screen.tabs = [crate::editor::TabSummary::sample(tab, "a.txt")].into();
        app.modal = Some(Modal::Confirm(After::Close(tab), None));
        app.opener = Some(Control::Tabs);
        app.guard_return = Some(Modal::Tabs(tabs::Pane::new(&app.screen)));
        app.guard_request = Some(10);
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(matches!(
            app.input(Input::Command(Command::Cancel), &layout),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert_eq!(tabs::tests::current(&app), Some(tabs::Row::Tab(tab)));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(Input::Command(Command::Cancel), &layout);
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Tabs));
    }

    /// Outside gestures cannot cancel a picker after resize or with mouse capture disabled.
    #[test]
    fn outside_picker_dismissal_requires_current_capture() {
        let mut app = AppState::new();
        app.focus = Some(Control::Menu);
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(matches!(
            app.input(Input::Command(Command::Open), &layout),
            Some(Intent::Picker(_))
        ));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        let outside = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        app.input(outside(down), &layout);
        let resized = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 3);
        app.sync_layout(&resized);
        assert!(app.input(outside(up), &resized).is_none());
        assert!(matches!(app.modal, Some(Modal::Open(_))));
        app.mouse_capture = false;
        app.input(outside(down), &resized);
        assert!(app.input(outside(up), &resized).is_none());
        assert!(matches!(app.modal, Some(Modal::Open(_))));
        app.mouse_capture = true;
        app.input(outside(down), &resized);
        assert!(matches!(
            app.input(outside(up), &resized),
            Some(Intent::CancelPicker)
        ));
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Menu));
    }

    /// Field paste is asynchronous, ordered with typing/submit, revocable, and cannot leak to text.
    #[test]
    fn field_paste_ordering_and_cancellation() {
        let mut app = AppState::new();
        app.open_picker(picker::Mode::Save, None, None);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        let mut spool = crate::spool::Spool::temporary();
        spool.append(b"destination").unwrap();
        let paste = Arc::new(spool);
        assert!(matches!(
            app.input(Input::Paste(paste.clone()), &layout),
            Some(Intent::Editor(Action::FieldPaste(_, _)))
        ));
        let generation = app.field_generation;
        app.input(Input::Text("X".into()), &layout);
        app.input(Input::Command(Command::Backspace), &layout);
        app.input(Input::Text(".txt".into()), &layout);
        assert!(
            app.input(Input::Command(Command::Newline), &layout)
                .is_none()
        );
        app.event(Event::FieldPaste(generation, Ok("destination".into())));
        let tiny = LayoutSnapshot::for_app(Rect::new(0, 0, 20, 4), &app, 2);
        assert!(app.tick(Duration::ZERO, &tiny).is_none());
        assert!(
            matches!(app.tick(Duration::ZERO, &layout), Some(Intent::Picker(picker::Request { operation: picker::Operation::Inspect { draft, purpose: picker::Inspect::Submit, .. }, .. })) if draft.ends_with("/destination.txt"))
        );
        app.open_go_to();
        app.input(Input::Paste(paste), &layout);
        let generation = app.field_generation;
        app.input(Input::Command(Command::Cancel), &layout);
        app.open_picker(picker::Mode::Save, None, None);
        app.event(Event::FieldPaste(generation, Ok("obsolete".into())));
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text.ends_with('/'))
        );
    }
    /// Dialog ownership protects work and routed text never leaks into the document.
    #[test]
    fn confirm_defaults_cancel_and_path_is_modal() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.expect_guard(1);
        app.event(Event::Guard(1, After::Quit, true));
        assert_eq!(app.focus, Some(Control::ConfirmCancel));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        assert!(app.input(Input::Text("ignored".into()), &layout).is_none());
        assert!(app.input(Input::Command(Command::Quit), &layout).is_none());
        assert!(matches!(
            app.input(Input::Command(Command::Newline), &layout),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(app.modal.is_none());
        app.open_picker(picker::Mode::Save, None, None);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 2);
        app.input(Input::Text("destination".into()), &layout);
        assert!(app.input(Input::Command(Command::Quit), &layout).is_none());
        assert!(
            matches!(app.input(Input::Command(Command::Newline),&layout),Some(Intent::Picker(picker::Request { operation: picker::Operation::Inspect { draft, purpose: picker::Inspect::Submit, .. }, .. })) if draft.ends_with("/destination"))
        );
    }
    /// A focus change during a mouse press cannot turn Save into Discard; new warnings cancel capture.
    #[test]
    fn clicked_confirmation_is_independent_of_keyboard_focus() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.expect_guard(1);
        app.event(Event::Guard(1, After::Quit, true));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let (x, y) = (0..24)
            .flat_map(|y| (0..80).map(move |x| (x, y)))
            .find(|(x, y)| layout.hit(*x, *y) == Some(Control::ConfirmSave))
            .unwrap();
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.input(mouse(MouseEventKind::Down(MouseButton::Left)), &layout);
        app.input(Input::Command(Command::Tab), &layout);
        assert_eq!(app.focus, Some(Control::ConfirmDiscard));
        assert!(matches!(
            app.input(mouse(MouseEventKind::Up(MouseButton::Left)), &layout),
            Some(Intent::Editor(Action::SaveGuard(After::Quit, None)))
        ));
        app.input(mouse(MouseEventKind::Down(MouseButton::Left)), &layout);
        app.expect_guard(2);
        app.event(Event::Uncertain(2, After::Quit, JobId(2)));
        assert!(app.capture.is_none());
        assert!(
            app.input(mouse(MouseEventKind::Up(MouseButton::Left)), &layout)
                .is_none()
        );
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm(After::Quit, Some(JobId(2))))
        ));
    }

    /// A tab list click survives the active document finishing its background open.
    #[test]
    fn tab_list_click_survives_active_document_installation() {
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        let selected = TabId(5);
        app.screen.tabs = Arc::from([crate::editor::TabSummary {
            scratch: true,
            ..crate::editor::TabSummary::sample(selected, "selected")
        }]);
        tabs::tests::open_on(&mut app, selected);
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let list_row = Control::TabsRow(tabs::Row::Tab(selected));
        let Rect {
            x: column, y: row, ..
        } = layout.target_area(list_row).unwrap();
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.input(mouse(MouseEventKind::Down(MouseButton::Left)), &layout);
        app.input(mouse(MouseEventKind::Up(MouseButton::Left)), &layout);
        app.input(mouse(MouseEventKind::Down(MouseButton::Left)), &layout);
        let mut loaded = app.screen.clone();
        loaded.document = Some(crate::document::DocumentId(1));
        loaded.loading = false;
        app.update(loaded, false);
        assert_eq!(layout.signature, LayoutSnapshot::signature(&app));
        app.sync_layout(&layout);
        assert!(matches!(
            app.input(mouse(MouseEventKind::Up(MouseButton::Left)), &layout),
            Some(Intent::Editor(Action::Switch(tab))) if tab == selected
        ));
    }
    /// Ingress rejection remains visible if an earlier paste finishes before the next frame.
    #[test]
    fn paste_rejection_survives_a_worker_update() {
        let mut app = AppState::new();
        app.screen.loading = false;
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.input(Input::PasteRejected("Busy: paste rejected".into()), &layout);
        let mut screen = app.screen.clone();
        screen.message = "Ready".into();
        app.update(screen, false);
        assert!(
            matches!(&app.modal, Some(Modal::Details(message, _)) if message.contains("paste rejected"))
        );
    }
    /// Cancel revokes asynchronous close/path replies, and a waiting Discard keeps editing modal.
    #[test]
    fn cancellation_revokes_late_dialog_and_quit_results() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.expect_guard(10);
        let checking = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 0);
        assert!(
            app.input(Input::Text("ignored while checking".into()), &checking)
                .is_none()
        );
        app.event(Event::Guard(10, After::Quit, true));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.focus = Some(Control::ConfirmSave);
        assert!(matches!(
            app.input(Input::Command(Command::Newline), &layout),
            Some(Intent::Editor(Action::SaveGuard(After::Quit, None)))
        ));
        app.expect_save_dialog(11);
        app.input(Input::Command(Command::Cancel), &layout);
        assert!(app.modal.is_none());
        app.event(Event::NeedSaveAs(11, TabId(1)));
        assert!(app.modal.is_none());
        assert!(app.event(Event::Guard(10, After::Quit, false)).is_none());
        assert!(
            app.event(Event::Saved(TabId(1), SaveResult::Saved, "Saved".into()))
                .is_none()
        );
        app.expect_guard(20);
        app.event(Event::Guard(20, After::Quit, true));
        app.focus = Some(Control::ConfirmDiscard);
        assert!(matches!(
            app.input(Input::Command(Command::Newline), &layout),
            Some(Intent::Editor(Action::Discard(After::Quit, None)))
        ));
        app.expect_guard(21);
        assert!(app.modal.is_some());
        assert!(app.input(Input::Text("ignored".into()), &layout).is_none());
        app.focus = Some(Control::ConfirmCancel);
        app.input(Input::Command(Command::Newline), &layout);
        assert!(app.modal.is_none());
        assert!(app.event(Event::Proceed(21, After::Quit)).is_none());
    }

    /// Autoscroll is timer-driven and release, overlays, focus loss and resize stop it immediately.
    #[test]
    fn timer_autoscroll_stops_with_capture() {
        for cancel in [
            Input::FocusLost,
            Input::Resize(80, 24),
            Input::Command(Command::Help),
        ] {
            let mut app = AppState::new();
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 3);
            app.capture = Some(Capture {
                control: Control::Content,
                generation: 3,
                press: 1,
                x: 20,
                y: 25,
                click: false,
            });
            assert!(matches!(
                app.tick(Duration::from_millis(50), &layout),
                Some(Intent::Editor(Action::Scroll(1, 0)))
            ));
            app.input(cancel, &layout);
            assert!(app.tick(Duration::from_millis(100), &layout).is_none());
        }
    }

    /// Holding the button at the first visible text cell never counts as leaving the viewport.
    #[test]
    fn first_text_column_does_not_autoscroll() {
        let mut app = AppState::new();
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.screen.loading = false;
        app.capture = Some(Capture {
            control: Control::Content,
            generation: 1,
            press: 1,
            x: 0,
            y: layout.content().y,
            click: false,
        });
        assert!(app.tick(Duration::from_millis(50), &layout).is_none());
    }

    /// Resize/focus loss invalidate captures; controls crossed by a text drag never activate.
    #[test]
    fn capture_and_stale_geometry_are_safe() {
        let mut app = AppState::new();
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let column = (0..layout.area.width)
            .find(|&column| layout.hit(column, 0) == Some(Control::Quit))
            .expect("Quit target in the workspace header");
        let pointer = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.input(pointer(MouseEventKind::Down(MouseButton::Left)), &layout);
        assert_eq!(
            app.capture.map(|capture| capture.control),
            Some(Control::Quit)
        );
        app.input(Input::FocusLost, &layout);
        assert!(
            app.input(pointer(MouseEventKind::Up(MouseButton::Left)), &layout)
                .is_none()
        );
        app.mouse_capture = false;
        assert!(
            app.input(pointer(MouseEventKind::Down(MouseButton::Left)), &layout)
                .is_none()
        );
        assert!(
            app.input(pointer(MouseEventKind::Up(MouseButton::Left)), &layout)
                .is_none()
        );
        assert!(app.capture.is_none());
        app.mouse_capture = true;
        app.input(pointer(MouseEventKind::Down(MouseButton::Left)), &layout);
        assert!(app.capture.is_some());
        app.input(Input::Resize(40, 8), &layout);
        assert!(
            app.input(pointer(MouseEventKind::Up(MouseButton::Left)), &layout)
                .is_none()
        );
    }
}

#[cfg(test)]
mod settings_guard_tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn unavailable_dialog_command_cannot_dispatch_into_covered_document() {
        let mut app = AppState::new();
        app.screen.document = Some(crate::document::DocumentId(1));
        app.screen.tab = Some(TabId(1));
        app.screen.loading = false;
        app.settings
            .applied
            .map
            .set_override(
                Context::Dialog,
                "retry_refresh",
                vec!["F9".parse().unwrap()],
            )
            .unwrap();
        app.settings.applied.map.revalidate().unwrap();
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.command(Command::Menu, &layout);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        assert!(
            app.input(
                Input::Key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)),
                &layout
            )
            .is_none(),
            "a local command unavailable in Actions must not reach the document",
        );
        assert!(matches!(app.modal, Some(Modal::Menu(menu)) if menu == menu::Menu::default()));
        app.command(Command::Cancel, &layout);
        let layout = LayoutSnapshot::for_app(area, &app, 3);
        app.command(Command::Help, &layout);
        let layout = LayoutSnapshot::for_app(area, &app, 4);
        app.input(
            Input::Key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)),
            &layout,
        );
        assert!(
            app.help && app.modal.is_none(),
            "Help must consume its disabled Save As"
        );
        assert!(
            app.input(
                Input::Key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)),
                &layout
            )
            .is_none()
        );
        assert!(
            app.help && app.modal.is_none(),
            "Help must consume its disabled Retry refresh"
        );
    }

    #[test]
    fn remapped_discard_requires_visible_focused_confirmation() {
        let mut app = AppState::new();
        app.settings
            .applied
            .map
            .set_override(Context::Dialog, "discard", vec!["F9".parse().unwrap()])
            .unwrap();
        app.settings.applied.map.revalidate().unwrap();
        let key = KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE);
        let area = Rect::new(0, 0, 40, 8);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(
            app.input(Input::Key(key), &layout).is_none(),
            "a workspace miss must not discard"
        );
        app.expect_guard_for(1, After::Quit);
        app.event(Event::Guard(1, After::Quit, true));
        assert_eq!(app.focus, Some(Control::ConfirmCancel));
        let visible = LayoutSnapshot::for_app(area, &app, 2);
        let obscured = LayoutSnapshot::for_app(Rect::new(0, 0, 39, 8), &app, 3);
        for code in [KeyCode::Tab, KeyCode::Tab, KeyCode::Enter, KeyCode::Esc] {
            assert!(
                app.input(
                    Input::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                    &obscured
                )
                .is_none()
            );
        }
        assert!(matches!(app.modal, Some(Modal::Confirm(After::Quit, _))));
        assert_eq!(app.focus, Some(Control::ConfirmCancel));
        assert!(
            app.input(Input::Key(key), &visible).is_none(),
            "Discard requires the Discard control to own focus"
        );
        app.focus = Some(Control::ConfirmDiscard);
        assert!(
            app.input(Input::Key(key), &obscured).is_none(),
            "a hidden Discard target must stay inactive"
        );
        assert!(matches!(
            app.input(Input::Key(key), &visible),
            Some(Intent::Editor(Action::Discard(After::Quit, None)))
        ));
    }

    #[test]
    fn startup_preview_accepts_only_default_bypass_and_clears_received_paste() {
        let mut app = AppState::new();
        app.screen.preview = Some("first text while settings load".into());
        app.settings.starting = true;
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &app, &layout))
            .unwrap();
        let row = |y| -> String {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        };
        assert!(row(2).contains("first text while settings load"));
        assert!(row(23).contains("Use defaults for this session"));
        assert!(row(23).contains("Preparing document"));
        assert!(app.input(Input::Command(Command::Quit), &layout).is_none());
        assert!(
            app.input(Input::Text("must stay out".into()), &layout)
                .is_none()
        );
        let paste = Cancellation::default();
        app.input(Input::PasteStarted(paste.clone()), &layout);
        assert!(paste.is_cancelled());
        app.input(Input::Notice("Paste cancelled".into()), &layout);
        assert!(app.paste.is_none());
        app.input(
            Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            &layout,
        );
        assert!(!app.settings.starting);
        assert!(app.settings.base.is_none());
    }
}

/// Tests added by the coverage review: input gates while a guard or a hidden
/// dialog waits, field editing, Go To, and paste feedback.
#[cfg(test)]
mod coverage_tests {
    use super::*;
    use ratatui::layout::Rect;

    const WIDE: Rect = Rect::new(0, 0, 80, 24);

    /// Two named tabs with the first active and the document focused.
    fn two_tabs() -> AppState {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.tabs = vec![
            crate::editor::TabSummary::sample(TabId(1), "one.txt"),
            crate::editor::TabSummary::sample(TabId(2), "two.txt"),
        ]
        .into();
        app.screen.tab = Some(TabId(1));
        app.screen.document = Some(crate::document::DocumentId(1));
        app.focus = Some(Control::Content);
        app
    }

    /// Give the active (first) tab a known line count.
    fn set_lines(app: &mut AppState, lines: u64) {
        let mut tabs = app.screen.tabs.to_vec();
        tabs[0].counts = Some(crate::editor::DocumentCounts { lines, bytes: 0 });
        app.screen.tabs = tabs.into();
    }

    fn layout(app: &mut AppState, area: Rect) -> LayoutSnapshot {
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        layout
    }

    /// Press and release the left button on `control`; the release's intent.
    fn click(app: &mut AppState, layout: &LayoutSnapshot, control: Control) -> Option<Intent> {
        let area = layout.target_area(control).expect("visible control");
        let mut intent = None;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            intent = app.input(
                Input::Pointer(MouseEvent {
                    kind,
                    column: area.x,
                    row: area.y,
                    modifiers: KeyModifiers::NONE,
                }),
                layout,
            );
        }
        intent
    }

    fn spool(text: &str) -> Arc<crate::spool::Spool> {
        let mut spool = crate::spool::Spool::temporary();
        spool.append(text.as_bytes()).unwrap();
        Arc::new(spool)
    }

    /// The text of the open single-line field dialog.
    fn field(app: &AppState) -> String {
        match &app.modal {
            Some(Modal::GoTo(text) | Modal::SessionName { text, .. }) => text.clone(),
            Some(Modal::OpenRemote(dialog)) => dialog.address.text.clone(),
            other => panic!("no field dialog: {other:?}"),
        }
    }

    /// While a quit or close guard waits for the editor's answer, header
    /// buttons, tab switches, tab closes and the menu do nothing, and a paste
    /// cannot reach the document after its dirty check.
    #[test]
    fn guard_in_flight_ignores_header_tab_close_and_paste() {
        for control in [
            Control::Tabs,
            Control::Sessions,
            Control::Menu,
            Control::Tab(TabId(2)),
            Control::TabClose(TabId(2)),
        ] {
            let mut app = two_tabs();
            let layout = layout(&mut app, WIDE);
            if layout.target_area(control).is_none() {
                // Sessions is drawn only with a profile; the rest always are.
                assert!(matches!(control, Control::Sessions), "{control:?} is drawn");
                continue;
            }
            app.expect_guard(9);
            let intent = click(&mut app, &layout, control);
            assert!(intent.is_none(), "{control:?}: {intent:?}");
            assert!(app.modal.is_none(), "{control:?} opened {:?}", app.modal);
            assert_eq!(app.screen.tab, Some(TabId(1)));
        }
        let mut app = two_tabs();
        let layout = layout(&mut app, WIDE);
        assert!(matches!(app.paste_target(), PasteTarget::Tab(Some(_))));
        app.expect_guard(3);
        assert!(!matches!(app.paste_target(), PasteTarget::Tab(_)));
        let intent = app.input(Input::Paste(spool("late")), &layout);
        assert!(intent.is_none(), "{intent:?}");
        // Commands such as Tabs, Settings and Close Tab wait too.
        for command in [Command::Tabs, Command::CloseTab, Command::Settings] {
            assert!(app.input(Input::Command(command), &layout).is_none());
            assert!(app.modal.is_none(), "{command:?}");
        }
    }

    /// Enter presses nothing in a window too small to draw: not a button of a
    /// dialog that has gone, for which it once called itself without end, and
    /// no tab.
    #[test]
    fn enter_presses_nothing_that_is_not_drawn() {
        let enter = || Input::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // Close asks from the pane. A click beside the pane closes it, the window
        // shrinks, and the end of the close gives the focus back to the button.
        let mut app = two_tabs();
        tabs::tests::open_on(&mut app, TabId(2));
        app.focus = Some(Control::TabsButton(tabs::Button::Close));
        let wide = layout(&mut app, WIDE);
        assert!(app.input(enter(), &wide).is_some());
        app.expect_guard(1);
        app.modal = None;
        let tiny = layout(&mut app, Rect::new(0, 0, 39, 7));
        app.event(Event::CloseSkipped(1, TabId(2)));
        app.sync_layout(&tiny);
        assert_eq!(app.focus, Some(Control::TabsButton(tabs::Button::Close)));
        assert!(app.input(enter(), &tiny).is_none());
        for focus in [
            Control::ConfirmDiscard,
            Control::Search(search::RESTORE),
            Control::TabClose(TabId(1)),
            Control::Tab(TabId(2)),
            Control::Menu,
        ] {
            app.focus = Some(focus);
            assert!(app.input(enter(), &tiny).is_none(), "{focus:?}");
            assert!(app.modal.is_none(), "{focus:?}");
        }
    }

    /// Keys sent to a dialog the terminal is too small to draw do nothing:
    /// no invisible button is pressed and focus does not move.
    #[test]
    fn hidden_dialog_keys_are_ignored_at_tiny_size() {
        let keys = [
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
        ];
        let mut failures = Vec::new();
        for setup in 0..6 {
            for key in keys {
                let mut app = two_tabs();
                let name = match setup {
                    0 => {
                        tabs::tests::open_on(&mut app, TabId(2));
                        app.focus = Some(Control::TabsButton(tabs::Button::Close));
                        "tabs"
                    }
                    1 => {
                        app.help = true;
                        app.focus = Some(Control::HelpQuit);
                        "help"
                    }
                    2 => {
                        app.open_go_to();
                        if let Some(Modal::GoTo(field)) = &mut app.modal {
                            field.push('3');
                        }
                        "go to"
                    }
                    3 => {
                        app.modal = Some(Modal::Details("x".into(), Some(TabId(2))));
                        app.focus = Some(Control::DetailsCloseTab);
                        "details"
                    }
                    4 => {
                        app.expect_guard(1);
                        app.event(Event::Guard(1, After::Close(TabId(1)), true));
                        app.focus = Some(Control::ConfirmDiscard);
                        "confirm"
                    }
                    _ => {
                        app.open_remote(picker::Mode::Open);
                        app.edit_field(FieldEdit::Text("https://example.com/a".into()));
                        "open remote"
                    }
                };
                let tiny = layout(&mut app, Rect::new(0, 0, 39, 7));
                let state = |app: &AppState| {
                    format!(
                        "{:?} {:?} {}",
                        app.modal.as_ref().map(std::mem::discriminant),
                        app.focus,
                        app.help
                    )
                };
                let before = state(&app);
                let intent = app.input(Input::Key(key), &tiny);
                let after = state(&app);
                if intent.is_some() || before != after {
                    failures.push(format!(
                        "{name} {:?}: {intent:?} ({before} => {after})",
                        key.code
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Tab presses at a size too small for the unsaved-changes prompt leave
    /// its focus on Cancel, so Enter after a resize cancels.
    #[test]
    fn tiny_confirmation_keeps_focus_on_cancel() {
        let mut app = two_tabs();
        app.expect_guard(1);
        app.event(Event::Guard(1, After::Quit, true));
        let focus = app.focus;
        let tiny = layout(&mut app, Rect::new(0, 0, 20, 4));
        for _ in 0..3 {
            assert!(app.input(Input::Command(Command::Tab), &tiny).is_none());
        }
        assert_eq!(app.focus, focus);
        let wide = layout(&mut app, WIDE);
        let intent = app.input(Input::Command(Command::Activate), &wide);
        assert!(
            matches!(intent, Some(Intent::Editor(Action::CancelGuard))),
            "{intent:?}"
        );
    }

    /// A paste started for one field is dropped when that field closes and
    /// another opens before the pasted text arrives.
    #[test]
    fn field_paste_for_a_closed_dialog_is_dropped() {
        let mut app = two_tabs();
        app.open_remote(picker::Mode::Open);
        let wide = layout(&mut app, WIDE);
        app.input(Input::PasteStarted(Cancellation::default()), &wide);
        assert!(matches!(app.paste, Some((_, PasteTarget::Field(_)))));
        // The dialog closes some other way (Escape would cancel the paste)
        // and another field opens before the pasted text arrives.
        app.modal = None;
        app.open_go_to();
        let wide = layout(&mut app, WIDE);
        let intent = app.input(Input::Paste(spool("https://late.example")), &wide);
        assert!(intent.is_none(), "{intent:?}");
        assert_eq!(field(&app), "");
        assert!(app.field_paste.is_none());
    }

    /// Paste feedback: cancelled, busy, read-only and unfocused pastes say
    /// why and change nothing.
    #[test]
    fn paste_feedback_for_cancelled_busy_read_only_and_unfocused() {
        // Cancelled while it was received.
        let mut app = two_tabs();
        let wide = layout(&mut app, WIDE);
        let cancel = Cancellation::default();
        app.input(Input::PasteStarted(cancel.clone()), &wide);
        cancel.cancel();
        assert!(app.input(Input::Paste(spool("x")), &wide).is_none());
        assert_eq!(app.status.text(), "Paste cancelled");
        // A second field paste while one is pending.
        let mut app = two_tabs();
        app.open_go_to();
        let wide = layout(&mut app, WIDE);
        assert!(matches!(
            app.input(Input::Paste(spool("1")), &wide),
            Some(Intent::Editor(Action::FieldPaste(..)))
        ));
        assert!(app.input(Input::Paste(spool("2")), &wide).is_none());
        assert_eq!(
            app.field_error.as_deref(),
            Some("Busy: field paste rejected; retry when ready")
        );
        // A stream tab is read-only.
        let mut app = two_tabs();
        app.screen.stream = Some(Default::default());
        let wide = layout(&mut app, WIDE);
        assert!(app.input(Input::Paste(spool("x")), &wide).is_none());
        assert_eq!(app.status.text(), "Document is read-only");
        // Nothing focused that takes a paste.
        let mut app = two_tabs();
        app.focus = Some(Control::Menu);
        let wide = layout(&mut app, WIDE);
        assert!(app.input(Input::Paste(spool("x")), &wide).is_none());
        assert_eq!(
            app.status.text(),
            "Paste requires editor or path field focus"
        );
    }

    /// A13/A8: Go To submits `[LINE][:CELL]` with plain or signed parts as
    /// a target the editor resolves. Malformed input and lines outside the
    /// document keep the prompt open with their message.
    #[test]
    fn go_to_submits_targets_and_refuses_lines_out_of_range() {
        use crate::go_to::{Cell, Line, MALFORMED, Target};
        let submit = |text: &str, counts: Option<u64>| {
            let mut app = two_tabs();
            if let Some(lines) = counts {
                set_lines(&mut app, lines);
            }
            app.open_go_to();
            let wide = layout(&mut app, WIDE);
            app.input(Input::Text(text.into()), &wide);
            let intent = app.input(Input::Command(Command::Activate), &wide);
            (app, intent)
        };
        for (text, line, cell) in [
            ("3", Line::At(2), Cell::Start),
            ("3:5", Line::At(2), Cell::At(4)),
            ("+3", Line::Down(3), Cell::Keep),
            ("-1:+2", Line::Up(1), Cell::Right(2)),
            (":3", Line::Caret, Cell::At(2)),
            (" 3", Line::At(2), Cell::Start),
        ] {
            let (app, intent) = submit(text, Some(10));
            match intent {
                Some(Intent::Editor(Action::GoTo(target))) => {
                    assert_eq!(target, Target { line, cell }, "{text:?}");
                }
                other => panic!("{text:?}: {other:?}"),
            }
            assert!(app.modal.is_none());
            assert_eq!(app.focus, Some(Control::Content));
        }
        for text in ["0", "3:0", "3:", "1:2:3", "x", "+", "999:abc"] {
            let (app, intent) = submit(text, Some(10));
            assert!(intent.is_none(), "{text:?}");
            assert_eq!(app.field_error.as_deref(), Some(MALFORMED), "{text:?}");
            assert!(matches!(app.modal, Some(Modal::GoTo(_))));
        }
        let (app, intent) = submit("11", Some(10));
        assert!(intent.is_none());
        assert_eq!(app.field_error.as_deref(), Some("Last line is 10"));
        // An unknown line count submits unchecked; the editor clamps.
        let (_, intent) = submit("11", None);
        assert!(matches!(intent, Some(Intent::Editor(Action::GoTo(_)))));
        // Editing the field clears a message.
        let (mut app, _) = submit("11", Some(10));
        let wide = layout(&mut app, WIDE);
        app.input(Input::Command(Command::Backspace), &wide);
        assert_eq!(app.field_error, None);
    }

    /// A13: Enter while the editor still has earlier input waits for it,
    /// showing `Working…`, and then checks and submits.
    #[test]
    fn go_to_waits_for_pending_input_before_checking() {
        let mut app = two_tabs();
        set_lines(&mut app, 10);
        app.open_go_to();
        let wide = layout(&mut app, WIDE);
        app.input(Input::Text("+5".into()), &wide);
        app.pending = true;
        assert!(
            app.input(Input::Command(Command::Activate), &wide)
                .is_none()
        );
        assert!(app.go_to_waiting);
        assert!(matches!(app.modal, Some(Modal::GoTo(_))));
        assert!(app.tick(Duration::ZERO, &wide).is_none(), "still pending");
        app.pending = false;
        let intent = app.tick(Duration::ZERO, &wide);
        assert!(matches!(intent, Some(Intent::Editor(Action::GoTo(_)))));
        assert!(!app.go_to_waiting);
        assert!(app.modal.is_none());
    }

    /// Review finding: closing a waiting prompt and opening Go To again
    /// starts fresh, and a wait that ends submits the field even if focus
    /// moved to `[×]`.
    #[test]
    fn go_to_waiting_resets_and_submits_the_field() {
        let mut app = two_tabs();
        set_lines(&mut app, 10);
        app.open_go_to();
        let wide = layout(&mut app, WIDE);
        app.input(Input::Text("3".into()), &wide);
        app.pending = true;
        app.input(Input::Command(Command::Activate), &wide);
        assert!(app.go_to_waiting);
        app.input(Input::Command(Command::Cancel), &wide);
        assert!(app.modal.is_none());
        app.open_go_to();
        assert!(!app.go_to_waiting, "a new prompt is not waiting");
        let wide = layout(&mut app, WIDE);
        app.pending = false;
        assert!(app.tick(Duration::ZERO, &wide).is_none());
        assert!(matches!(app.modal, Some(Modal::GoTo(_))));
        assert_eq!(app.field_error, None);
        // Waiting, then focus moves to the close button.
        app.input(Input::Text("4".into()), &wide);
        app.pending = true;
        app.input(Input::Command(Command::Activate), &wide);
        app.focus = Some(Control::PathCancel);
        app.pending = false;
        let intent = app.tick(Duration::ZERO, &wide);
        assert!(
            matches!(intent, Some(Intent::Editor(Action::GoTo(_)))),
            "{intent:?}"
        );
    }

    /// An empty Go To field asks for a line number (it takes no path).
    #[test]
    fn empty_go_to_asks_for_a_line_number() {
        let mut app = two_tabs();
        app.open_go_to();
        let wide = layout(&mut app, WIDE);
        assert!(
            app.input(Input::Command(Command::Activate), &wide)
                .is_none()
        );
        assert_eq!(app.field_error.as_deref(), Some("Enter a line number"));
    }

    /// Backspace in the Go To, Open Remote and session-name fields deletes a
    /// whole grapheme, as the search and path fields do. (Settings fields:
    /// `settings_ui::tests::backspace_deletes_a_whole_grapheme_in_a_settings_field`.)
    #[test]
    fn backspace_deletes_a_whole_grapheme_in_every_field() {
        for setup in 0..3 {
            let mut app = two_tabs();
            match setup {
                0 => app.open_go_to(),
                1 => assert!(app.open_remote(picker::Mode::Open).is_none()),
                _ => {
                    app.modal = Some(Modal::SessionName {
                        session: None,
                        text: String::new(),
                    });
                    app.focus = Some(Control::PathField);
                }
            }
            let wide = layout(&mut app, WIDE);
            app.input(Input::Text("ae\u{301}".into()), &wide);
            app.input(Input::Command(Command::Backspace), &wide);
            assert_eq!(field(&app), "a", "setup {setup}");
            app.input(Input::Text("👩\u{200d}👧".into()), &wide);
            app.input(Input::Command(Command::Backspace), &wide);
            assert_eq!(field(&app), "a", "setup {setup}");
            app.input(Input::Command(Command::Backspace), &wide);
            app.input(Input::Command(Command::Backspace), &wide);
            assert_eq!(field(&app), "", "setup {setup}");
        }
    }

    /// Close Tab for a tab that has gone meanwhile sends nothing.
    #[test]
    fn closing_a_tab_that_is_gone_sends_nothing() {
        let mut app = two_tabs();
        let wide = layout(&mut app, WIDE);
        app.focus = Some(Control::TabClose(TabId(2)));
        app.screen.tabs = vec![crate::editor::TabSummary::sample(TabId(1), "one.txt")].into();
        let intent = app.input(Input::Command(Command::Activate), &wide);
        assert!(intent.is_none(), "{intent:?}");
    }

    /// Escape while a document is still being prepared cancels that open:
    /// the active open while switching or before any tab exists, otherwise
    /// the loading tab's open. Escape during a slow settings load uses the
    /// defaults instead.
    #[test]
    fn escape_cancels_preparation_and_bypasses_a_slow_settings_load() {
        let mut app = two_tabs();
        app.screen.loading = true;
        let wide = layout(&mut app, WIDE);
        assert!(matches!(
            app.input(Input::Command(Command::Cancel), &wide),
            Some(Intent::Editor(Action::CancelOpen(TabId(1))))
        ));
        app.switching = Some(4);
        assert!(matches!(
            app.input(Input::Command(Command::Cancel), &wide),
            Some(Intent::Editor(Action::CancelActiveOpen(Some(4))))
        ));
        app.switching = None;
        app.screen.tab = None;
        assert!(matches!(
            app.input(Input::Command(Command::Cancel), &wide),
            Some(Intent::Editor(Action::CancelActiveOpen(None)))
        ));
        // A stream tab still receiving data is not an open to cancel.
        let mut app = two_tabs();
        app.screen.loading = true;
        app.screen.stream = Some(Default::default());
        let wide = layout(&mut app, WIDE);
        assert!(!matches!(
            app.input(Input::Command(Command::Cancel), &wide),
            Some(Intent::Editor(Action::CancelOpen(_)))
        ));

        let mut app = AppState::new();
        app.settings.starting = true;
        let wide = layout(&mut app, WIDE);
        assert!(app.command(Command::Cancel, &wide).is_none());
        assert!(!app.settings.starting);
        assert!(app.settings.base.is_none());
    }

    fn wheel(app: &mut AppState, layout: &LayoutSnapshot, up: bool) {
        let area = layout.overlay.unwrap_or(layout.area);
        app.input(
            Input::Pointer(MouseEvent {
                kind: if up {
                    MouseEventKind::ScrollUp
                } else {
                    MouseEventKind::ScrollDown
                },
                column: area.x + area.width / 2,
                row: area.y + area.height / 2,
                modifiers: KeyModifiers::NONE,
            }),
            layout,
        );
    }

    /// Help scrolls a line per arrow or page key and three per wheel step,
    /// up to its cap; Details scrolls by the wheel; Replace All's text stops
    /// at its end.
    #[test]
    fn help_and_dialog_text_scroll_with_keys_and_wheel() {
        let mut app = two_tabs();
        app.help = true;
        let wide = layout(&mut app, WIDE);
        let scroll = |app: &mut AppState, movement| {
            app.input(Input::Command(Command::Move(movement, false)), &wide);
            app.help_scroll
        };
        assert_eq!(scroll(&mut app, Movement::Down), 1);
        assert_eq!(scroll(&mut app, Movement::PageDown), 2);
        assert_eq!(scroll(&mut app, Movement::Up), 1);
        assert_eq!(scroll(&mut app, Movement::Home), 0);
        assert_eq!(scroll(&mut app, Movement::Up), 0);
        app.help_scroll = 2048;
        assert_eq!(scroll(&mut app, Movement::Down), 2048, "capped");
        app.help_scroll = 0;
        wheel(&mut app, &wide, false);
        assert_eq!(app.help_scroll, 3);
        wheel(&mut app, &wide, true);
        wheel(&mut app, &wide, true);
        assert_eq!(app.help_scroll, 0);

        let mut app = two_tabs();
        app.modal = Some(Modal::Details("line\n".repeat(200), None));
        app.focus = Some(Control::DetailsClose);
        let wide = layout(&mut app, WIDE);
        wheel(&mut app, &wide, false);
        wheel(&mut app, &wide, false);
        assert_eq!(app.help_scroll, 6);

        let mut app = two_tabs();
        app.search.query.literal = "a".into();
        let request = app.search_request(crate::editor::search::Operation::ReplaceAll);
        app.modal = Some(Modal::ReplaceAll(request));
        let small = layout(&mut app, Rect::new(0, 0, 40, 10));
        let limit = small.dialog_scroll_limit;
        assert!(limit > 0, "the Replace All text overflows a 40x10 screen");
        for _ in 0..(limit / 3 + 4) {
            wheel(&mut app, &small, false);
        }
        assert_eq!(app.help_scroll, limit, "clamped to the text's end");

        // The tab list moves its highlight three rows per wheel step.
        let mut app = two_tabs();
        app.screen.tabs = (1..=6)
            .map(|id| crate::editor::TabSummary::sample(TabId(id), &format!("{id}.txt")))
            .collect::<Vec<_>>()
            .into();
        tabs::tests::open_on(&mut app, TabId(1));
        let wide = layout(&mut app, WIDE);
        let current = |app: &AppState| tabs::tests::current(app).unwrap();
        wheel(&mut app, &wide, false);
        assert_eq!(current(&app), tabs::Row::Tab(TabId(4)));
        wheel(&mut app, &wide, true);
        assert_eq!(current(&app), tabs::Row::Tab(TabId(1)));
    }

    fn screen(app: &AppState, layout: &LayoutSnapshot) -> Vec<String> {
        let area = layout.area;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                .unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, layout))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    /// Syntax Theme opens on the active theme and marks it current; moving
    /// and Enter apply the highlighted theme and return focus to the opener.
    #[test]
    fn syntax_theme_picker_opens_on_current_and_applies_choice() {
        let mut app = two_tabs();
        let themes: Vec<String> = app
            .screen
            .syntax_config
            .themes()
            .map(str::to_owned)
            .collect();
        assert!(themes.len() >= 2, "bundled themes: {themes:?}");
        app.screen.syntax_theme = Arc::from(themes[1].as_str());
        let wide = layout(&mut app, WIDE);
        assert!(
            app.input(Input::Command(Command::SyntaxTheme), &wide)
                .is_none()
        );
        assert!(matches!(app.modal, Some(Modal::SyntaxTheme { row: 1, .. })));
        assert_eq!(app.focus, Some(Control::LanguageRow(1)));
        let wide = layout(&mut app, WIDE);
        let rows = screen(&app, &wide);
        let current = format!("{} (current)", themes[1]);
        assert!(rows.iter().any(|row| row.contains(&current)), "{rows:#?}");
        assert!(
            !rows
                .iter()
                .any(|row| row.contains(&format!("{} (current)", themes[0]))),
            "only the active theme is current"
        );

        app.input(Input::Command(Command::Move(Movement::Up, false)), &wide);
        assert!(matches!(app.modal, Some(Modal::SyntaxTheme { row: 0, .. })));
        let intent = app.input(Input::Command(Command::Newline), &wide);
        match intent {
            Some(Intent::Editor(Action::SyntaxTheme(name))) => {
                assert_eq!(name.as_ref(), themes[0]);
            }
            other => panic!("expected a theme change: {other:?}"),
        }
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));
    }
    /// Enter on a focused strip tab switches to it and on its × asks to
    /// close it; Tab moves through Help's controls.
    #[test]
    fn keyboard_activates_strip_tabs_closes_and_help_controls() {
        let mut app = two_tabs();
        let wide = layout(&mut app, WIDE);
        app.focus = Some(Control::Tab(TabId(2)));
        assert!(matches!(
            app.input(Input::Command(Command::Newline), &wide),
            Some(Intent::Editor(Action::Switch(TabId(2))))
        ));
        let mut app = two_tabs();
        let wide = layout(&mut app, WIDE);
        app.focus = Some(Control::TabClose(TabId(2)));
        assert!(matches!(
            app.input(Input::Command(Command::Activate), &wide),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));
        assert_eq!(
            app.focus,
            Some(Control::Content),
            "the × is gone with its tab"
        );

        let mut app = two_tabs();
        app.help = true;
        app.focus = None;
        let wide = layout(&mut app, WIDE);
        let mut seen = Vec::new();
        for _ in 0..8 {
            app.input(Input::Command(Command::Tab), &wide);
            let focus = app.focus.expect("Tab focuses a Help control");
            assert!(wide.contains(focus), "{focus:?} is drawn");
            seen.push(focus);
        }
        assert!(app.help, "Tab does not leave Help");
        assert!(seen.windows(2).any(|pair| pair[0] != pair[1]), "{seen:?}");
    }

    /// Cancelling the unsaved-changes prompt of a Quit or Close Tab chosen
    /// from the Actions menu returns to the menu where it was chosen.
    #[test]
    fn menu_quit_and_close_tab_return_to_the_menu_on_cancel() {
        for (target, after) in [
            (Command::Quit, After::Quit),
            (Command::CloseTab, After::Close(TabId(1))),
        ] {
            let mut app = two_tabs();
            let (category, row) = (0..menu::GROUPS.len())
                .find_map(|category| {
                    let menu = menu::Menu {
                        category,
                        row: 0,
                        commands_focused: true,
                    };
                    let row = menu.commands().iter().position(|&c| c == target)?;
                    Some((category, row))
                })
                .expect("the menu offers the command");
            let chosen = menu::Menu {
                category,
                row,
                commands_focused: true,
            };
            app.modal = Some(Modal::Menu(chosen));
            let wide = layout(&mut app, WIDE);
            let intent = app.input(Input::Command(Command::Newline), &wide);
            assert!(
                matches!(intent, Some(Intent::Editor(Action::Guard(asked))) if asked == after),
                "{target:?}: {intent:?}"
            );
            app.expect_guard_for(5, after);
            app.event(Event::Guard(5, after, true));
            assert!(matches!(app.modal, Some(Modal::Confirm(..))));
            let wide = layout(&mut app, WIDE);
            app.focus = Some(Control::ConfirmCancel);
            app.input(Input::Command(Command::Newline), &wide);
            assert!(
                matches!(app.modal, Some(Modal::Menu(menu)) if menu == chosen),
                "{target:?}: {:?}",
                app.modal
            );
        }
    }
    /// A scratch conflict during a guard cancels the guard in the editor
    /// and asks about the conflict; without a guard it only waits behind an
    /// open dialog.
    #[test]
    fn scratch_conflict_during_a_guard_cancels_it() {
        let conflict = || crate::editor::NamedConflict::sample(TabId(1));
        let mut app = two_tabs();
        app.expect_guard_for(3, After::Close(TabId(1)));
        assert!(matches!(
            app.event(Event::ScratchConflict(conflict(), "changed".into())),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(matches!(app.modal, Some(Modal::ScratchConflict(..))));
        assert_eq!(app.focus, Some(Control::KeepEditing));
        assert!(app.guard_request.is_none());

        // The guard's own prompt is replaced too.
        let mut app = two_tabs();
        app.expect_guard_for(4, After::Quit);
        app.event(Event::Guard(4, After::Quit, true));
        app.expect_guard_for(5, After::Quit);
        assert!(matches!(app.modal, Some(Modal::Confirm(..))));
        assert!(matches!(
            app.event(Event::ScratchConflict(conflict(), "changed".into())),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(matches!(app.modal, Some(Modal::ScratchConflict(..))));

        let mut app = two_tabs();
        assert!(
            app.event(Event::ScratchConflict(conflict(), "changed".into()))
                .is_none()
        );
        assert!(matches!(app.modal, Some(Modal::ScratchConflict(..))));

        let mut app = two_tabs();
        app.modal = Some(Modal::Details("busy".into(), None));
        assert!(
            app.event(Event::ScratchConflict(conflict(), "changed".into()))
                .is_none()
        );
        assert!(
            matches!(app.modal, Some(Modal::Details(..))),
            "not replaced"
        );
    }

    /// A skipped removal ends a batch only when it is that
    /// batch's last removal.
    #[test]
    fn remove_skipped_ends_only_its_own_batch() {
        let batch = || TabCloseBatch {
            remaining: Default::default(),
            position: 2,
            total: 2,
            removing: Some(TabId(2)),
            section: None,
            pane: None,
            from_menu: false,
            beside: None,
            closed: vec![TabId(2)],
            kept: Vec::new(),
        };
        let mut app = two_tabs();
        app.tab_close = Some(batch());
        app.guard_return = Some(Modal::Tabs(tabs::Pane::new(&app.screen)));
        assert!(app.event(Event::RemoveSkipped(TabId(1), true)).is_none());
        assert!(
            app.tab_close.is_some(),
            "another tab's skip changes nothing"
        );
        assert!(app.guard_return.is_some());
        app.event(Event::RemoveSkipped(TabId(2), true));
        assert!(app.tab_close.is_none());
        assert!(app.guard_return.is_none());
    }

    /// Open failures show one at a time, and only so many wait.
    #[test]
    fn open_errors_are_capped() {
        let mut app = two_tabs();
        for index in 0..OPEN_ERROR_LIMIT + 5 {
            if index % 2 == 0 {
                app.event(Event::OpenFailed(index.to_string()));
            } else {
                app.event(Event::TabOpenFailed(TabId(1), index.to_string()));
            }
        }
        assert!(matches!(&app.modal, Some(Modal::Details(first, None)) if first == "0"));
        assert_eq!(app.open_errors.len(), OPEN_ERROR_LIMIT);
        assert_eq!(app.open_errors.front().unwrap().0, "1");
        assert_eq!(app.open_errors.front().unwrap().1, Some(TabId(1)));
        assert_eq!(
            app.open_errors.back().unwrap().0,
            OPEN_ERROR_LIMIT.to_string()
        );
    }

    /// N5: a document click or typed text while the active tab is still
    /// opening (its read-only preview drawn, input not yet admitted) is not
    /// dropped silently. The status row says it was ignored, keeps saying so
    /// across progress frames, and clears once the tab is ready. Hovering
    /// does not raise it.
    #[test]
    fn input_while_opening_is_reported_until_the_tab_is_ready() {
        let mut app = two_tabs();
        let mut screen = app.screen.clone();
        screen.loading = true;
        screen.document = None;
        screen.message = "Loading 163 bytes (read-only preview)".into();
        app.update(screen.clone(), false);
        let wide = layout(&mut app, WIDE);
        let area = wide.target_area(Control::Content).expect("document area");
        let pointer = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: area.x,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert!(app.input(pointer(MouseEventKind::Moved), &wide).is_none());
        assert_eq!(app.status.text(), "Loading 163 bytes (read-only preview)");
        assert!(click(&mut app, &wide, Control::Content).is_none());
        assert_eq!(
            app.status.text(),
            format!("{INPUT_WHILE_LOADING} · Loading 163 bytes (read-only preview)")
        );
        screen.message = "Preparing 163/163 bytes".into();
        app.update(screen.clone(), false);
        assert_eq!(
            app.status.text(),
            format!("{INPUT_WHILE_LOADING} · Preparing 163/163 bytes")
        );
        let mut ready = screen.clone();
        ready.loading = false;
        ready.document = Some(crate::document::DocumentId(1));
        ready.message = "Ready".into();
        app.update(ready, false);
        assert_eq!(app.status.text(), "Ready");
        // Typed text while opening is reported the same way.
        app.update(screen.clone(), false);
        assert!(app.input(Input::Text("x".into()), &wide).is_none());
        assert_eq!(
            app.status.text(),
            format!("{INPUT_WHILE_LOADING} · Preparing 163/163 bytes")
        );
        // Switching to another tab ends the report for the opening one.
        let mut other = screen;
        other.tab = Some(TabId(2));
        app.update(other, false);
        assert_eq!(app.status.text(), "Preparing 163/163 bytes");
    }

    /// Ignored input is reported on the same status row that the next frame
    /// draws: a reported clipboard outcome is kept behind the prefix both
    /// when the input arrives and when the screen is published again.
    #[test]
    fn ignored_input_keeps_the_clipboard_outcome_on_every_path() {
        let mut app = two_tabs();
        let mut screen = app.screen.clone();
        screen.loading = true;
        screen.document = None;
        screen.message = COPIED_INTERNALLY.into();
        screen.clipboard_sequence = Some(7);
        app.update(screen.clone(), false);
        let outcome =
            format!("{COPIED_INTERNALLY} | Terminal copy failed: terminal not keeping up");
        app.report_clipboard(7, outcome.clone());
        assert_eq!(app.status.text(), outcome);
        let wide = layout(&mut app, WIDE);
        assert!(click(&mut app, &wide, Control::Content).is_none());
        let expected = format!("{INPUT_WHILE_LOADING} · {outcome}");
        assert_eq!(app.status.text(), expected, "when the input arrives");
        app.update(screen, false);
        assert_eq!(
            app.status.text(),
            expected,
            "when the screen is republished"
        );
    }
}
