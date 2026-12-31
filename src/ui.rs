//! Rendering, focus order, and pointer targets derive from the same immutable geometry.
use crate::settings::LineNumberStyle;
use crate::text::{Span, View};
use crate::{
    app::{Absence, AppState, Modal, menu, settings_ui},
    command::Command,
    editor::{After, LineEndingStatus, TabId, TabSummary},
    picker::{self, Mode},
    recovery::Id,
    settings::{ClipboardUnit, Context},
    syntax::{Choice, Foreground, Status as SyntaxStatus, ViewKey},
    text::safe,
};
use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span as StyledSpan},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
mod folder;
pub(crate) use folder::FolderLayout;
mod groups;
mod open_remote;
mod question;
mod search;
mod ssh;
mod strip;
mod tab_menu;
mod tabs;
mod unconnected;
pub(crate) use strip::{
    StripAnchor, StripKeys, StripStart, TabScroll, anchor_at, edge, has_anchor,
};

/// Blank terminal cells between adjacent buttons in the header and dialogs.
const BUTTON_GAP: u16 = 1;
/// File picker errors: light-yellow text on a red bar across the message row.
const PICKER_ERROR_STYLE: Style = Style::new().fg(Color::LightYellow).bg(Color::Red);
/// Smallest file picker box that keeps one list row above its separator rule.
const PICKER_RULED_HEIGHT: u16 = 7;
/// Label in front of the file picker's path field.
const PICKER_PATH_LABEL: &str = "Path ";
/// Row label before the server that a dialog lists.
const PICKER_SERVER_LABEL: &str = "Server ";
/// Link to the previous page, drawn at the left end of the picker's rule.
const PICKER_PREVIOUS_LINK: &str = "‹ Prev ";
/// Link to the next page, drawn at the right end of the picker's rule.
const PICKER_NEXT_LINK: &str = " Next ›";
/// The session button shows at most this many cells of the session name.
const SESSION_LABEL_MAX: u16 = 20;
/// What stays of a session's own name before the name of its server is cut.
const SESSION_NAME_START: u16 = 5;
/// What stays of a name in the Sessions pane before the state of its server
/// is cut.
const SESSION_ROW_NAME: u16 = 10;
/// Display and focus order for the right-hand header cluster.
const WORKSPACE_BUTTONS: [Control; 4] = [
    Control::Sessions,
    Control::Tabs,
    Control::Menu,
    Control::Quit,
];
/// Leave room for a heading and close target before using normal button spacing.
const MIN_TAB_STRIP_WIDTH: u16 = 12;
/// Rules, the folder divider and the status row use the terminal's own
/// foreground and background, so they read on light and dark themes alike.
/// Blue for folders and for switching (Tabs, Switch): a fixed shade from
/// xterm's 256-colour cube (#0087d7), so a theme cannot fade it the way
/// light themes fade cyan.
pub(crate) const ACCENT_BLUE: Color = Color::Indexed(32);
/// Orange for actions that change a name or place (Rename, Move, Replace
/// All) and for path separators and folder markers: a fixed shade (#d75f00)
/// that stays legible on light themes, unlike yellow.
pub(crate) const ACCENT_ORANGE: Color = Color::Indexed(166);

const STATUS_BAR_STYLE: Style = Style::new().fg(Color::Reset).bg(Color::Reset);

/// Every focused control: bold reverse video in the terminal's own colors.
/// A fixed accent such as cyan can vanish against a light background;
/// reversing the terminal's own colors always contrasts.
pub(crate) const FOCUS_STYLE: Style =
    Style::new().add_modifier(Modifier::BOLD.union(Modifier::REVERSED));

/// Stable visible control; text byte positions live in the prepared document view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Control {
    SettingsButton(settings_ui::Button),
    SettingsField,
    SettingsRow(usize),
    SettingsUnitButton(usize),
    SettingsUnit(ClipboardUnit),
    SettingsSection(settings_ui::Section),
    /// A second-level sidebar entry: a shortcut context or a Remote page.
    SettingsGroup(settings_ui::Group),
    /// A compact group selector arrow: previous (`false`) or next group.
    SettingsGroupStep(bool),
    SettingsFindRowsStep(bool),
    /// A compact-header arrow that selects the previous (`false`) or next section.
    SettingsSectionStep(bool),
    /// The `[ + ]` button at the top of the Allowed domains list.
    SettingsDomainAdd,
    /// The `[ - ]` button of the domain at this index.
    SettingsDomainRemove(usize),
    /// The text of the domain at this index; activating it edits the entry.
    SettingsDomainRow(usize),
    /// A row of an SSH page.
    SettingsSsh(settings_ui::Spot),
    /// The `[ - ]` button of a row of an SSH page.
    SettingsSshRemove(settings_ui::Spot),
    /// The one of an ssh option's two fields that is not being edited.
    SettingsSshCell,
    UseDefaults,
    Search(u8),
    SearchSurface,
    SearchList,
    SearchResult(u64),
    Content,
    WelcomeOpen,
    WelcomeNew,
    Menu,
    PaneOutside,
    Quit,
    Tabs,
    Sessions,
    SessionList,
    SessionRow(crate::recovery::Id),
    /// Reconnect in the row of a session.
    SessionReconnect(crate::recovery::Id),
    /// Reconnect on the page of a session that is not connected.
    Reconnect,
    SessionSwitch,
    SessionNew,
    SessionRename,
    SessionClose,
    /// Dismisses the Sessions pane, like Escape.
    SessionBack,
    CloseDiscardAll,
    CloseMoveAll,
    CloseSaveEach,
    CloseConfirm,
    CloseCancel,
    SessionNext,
    SessionPrevious,
    Tab(TabId),
    TabClose(TabId),
    TabDivider,
    /// `║`: ends the pinned tabs' area. Not interactive, like `TabDivider`.
    PinDivider,
    /// The slot for the pinned tabs that the strip has no room for.
    TabPins,
    /// A group's chip in the tab strip: collapses or expands the group.
    TabGroup(Id),
    /// `‹N`: shift the tab strip one unit toward the start.
    TabStripPrev,
    /// `N›`: shift the tab strip one unit toward the end.
    TabStripNext,
    TabList,
    TabsRow(crate::app::tabs::Row),
    TabsButton(crate::app::tabs::Button),
    /// The Tabs pane's filter, between its brackets.
    TabsFilter,
    /// Leaves the Tabs pane, or the session list of a move.
    TabListBack,
    MoveHere,
    /// The group chooser's list, with the name field of a new group.
    GroupList,
    GroupRow(crate::recovery::Id),
    /// **+ New Group**, the last row of the list.
    GroupNew,
    /// The new group's name. It takes clicks; the list has its focus.
    GroupName,
    GroupAdd,
    RecoveryList,
    RecoveryRow(usize),
    RecoveryOpen,
    RecoveryRetry,
    RecoveryDiscard,
    RecoveryPrevious,
    RecoveryNext,
    RetryRefresh,
    /// `[Follow: On|Off]` at the top right of a Stdin or Follow tab.
    ToggleFollow,
    /// `[Poll: On|Off|Waiting]` at the top right of a remote tab.
    TogglePoll,
    /// `[Refresh]` left of a remote tab's Poll toggle.
    RefreshRemote,
    /// Tab Details' Follow toggle for the tab it describes.
    DetailsFollow,
    /// Tab Details' Poll toggle for the tab it describes.
    DetailsPoll,
    /// Tab Details' Refresh button for the tab it describes.
    DetailsRefresh,
    RecoveryErrorRetry,
    RecoveryErrorCancel,
    PickerList,
    PickerRow(usize),
    PickerUp,
    PickerOpen,
    /// Open mode's Open Folder: open a folder as a new folder session.
    PickerOpenFolder,
    PickerPrevious,
    PickerNext,
    /// Goes back from the files of a server to the list of servers.
    PickerChange,
    /// The servers of Open Remote.
    ServerList,
    ServerRow(usize),
    HelpQuit,
    HelpSuspend,
    HelpClose,
    MenuCategory(usize),
    MenuItem(usize),
    LanguageRow(usize),
    PathField,
    PathSubmit,
    PathCancel,
    ConfirmSave,
    /// Save every unsaved file of the session that the question is about.
    ConfirmSaveAll,
    ConfirmDiscard,
    ConfirmCancel,
    /// **Delete** in the folder panel's Delete confirmation.
    FolderDeleteConfirm,
    /// **Delete Anyway** when the deletion would lose unsaved edits.
    FolderDeleteAnyway,
    /// **Cancel** in the Delete confirmation.
    FolderDeleteCancel,
    DetailsClose,
    /// **Close Tab** in an alert or Tab Details about a tab marked `!`.
    DetailsCloseTab,
    SaveErrorAs,
    KeepEditing,
    OpenSavedVersion,
    /// Put kept edits over the file that has changed on its server meanwhile.
    Overwrite,
    /// Keep the edits over a quit, as their server is not connected.
    KeepEdits,
    /// Keep those of every unsaved file of the session.
    KeepAllEdits,
    /// The tabs that Save All could not save.
    NotSavedList,
    NotSavedRow(usize),
    ShowTab,
    NotSavedClose,
    /// Write kept edits to a file on this computer before they are discarded.
    SaveKeptCopy,
    KeepSeparateScratch,
    DiscardScratchEdits,
    /// The side panel header's **⚙** button: open Folder Options.
    FolderOptions,
    /// The orange **‹** tab on the open panel's divider: collapse the panel.
    FolderCollapse,
    /// The collapsed panel's strip and its orange **›** tab: reopen the panel.
    FolderExpand,
    /// An action row button: 0 **+File**, 1 **+Dir**, 2 **Ren**, 3 **Del**.
    FolderAction(u8),
    /// The tree area; the keyboard focus target of the panel.
    FolderTree,
    /// The visible tree row with this index into the panel's rows.
    FolderRow(usize),
    /// The column between the panel and the document; drag to resize.
    FolderDivider,
    /// Folder Options: **Show hidden files**.
    FolderOptionHidden,
    /// Folder Options: **Show action buttons**.
    FolderOptionButtons,
    /// Folder Options: **Refresh**.
    FolderOptionsRefresh,
    /// Folder Options: **Close**.
    FolderOptionsClose,
    /// **Retry** under the missing-folder message that replaces the tree.
    FolderRetry,
    /// The side panel's inline name field (New File, New Folder, Rename).
    FolderName,
    /// A context menu item: 0 **New File**, 1 **New Folder**, 2 **Rename**,
    /// 3 **Delete**, 4 **Refresh**.
    FolderMenuItem(u8),
    /// An item of the context menu of tabs and groups.
    TabMenuItem(crate::app::tab_menu::Item),
    /// A part of the dialog for a question of `ssh`.
    Question(crate::app::question::Spot),
}
impl Control {
    /// Resolve buttons/menu items to the shared command handler.
    pub fn command(self) -> Option<Command> {
        match self {
            Self::SettingsButton(_)
            | Self::SettingsField
            | Self::SettingsRow(_)
            | Self::SettingsUnitButton(_)
            | Self::SettingsUnit(_)
            | Self::SettingsSection(_)
            | Self::SettingsGroup(_)
            | Self::SettingsGroupStep(_)
            | Self::SettingsFindRowsStep(_)
            | Self::SettingsSectionStep(_)
            | Self::SettingsDomainAdd
            | Self::SettingsDomainRemove(_)
            | Self::SettingsDomainRow(_)
            | Self::SettingsSsh(_)
            | Self::SettingsSshRemove(_)
            | Self::SettingsSshCell
            | Self::PaneOutside
            | Self::SearchSurface
            | Self::TabClose(_)
            | Self::TabDivider
            | Self::PinDivider
            | Self::TabGroup(_)
            | Self::TabStripPrev
            | Self::TabStripNext
            | Self::FolderAction(_)
            | Self::FolderTree
            | Self::FolderRow(_)
            | Self::FolderDivider
            | Self::FolderName
            | Self::FolderMenuItem(_)
            | Self::TabMenuItem(_) => None,
            Self::Reconnect => Some(Command::ReconnectServer),
            Self::FolderOptions => Some(Command::FolderOptions),
            Self::FolderCollapse | Self::FolderExpand => Some(Command::ToggleFolderPanel),
            Self::FolderRetry => Some(Command::RefreshFolderPanel),
            Self::UseDefaults => Some(Command::Cancel),
            Self::Search(0 | 1) => None,
            Self::Search(_) | Self::SearchList | Self::SearchResult(_) => Some(Command::Activate),
            Self::Content
            | Self::PathField
            | Self::Tab(_)
            | Self::TabList
            | Self::TabsFilter
            | Self::TabsRow(_)
            | Self::SessionRow(_)
            | Self::GroupList
            | Self::GroupRow(_)
            | Self::GroupNew
            | Self::GroupName
            | Self::Question(_)
            | Self::ServerRow(_)
            | Self::PickerRow(_) => None,
            Self::RecoveryRow(_) | Self::RecoveryList | Self::NotSavedRow(_) => None,
            Self::RetryRefresh => Some(Command::RetryRefresh),
            Self::WelcomeOpen => Some(Command::Open),
            Self::WelcomeNew => Some(Command::New),
            Self::ToggleFollow | Self::DetailsFollow => Some(Command::ToggleFollow),
            Self::TogglePoll | Self::DetailsPoll => Some(Command::TogglePoll),
            Self::RefreshRemote | Self::DetailsRefresh => Some(Command::RefreshRemote),
            Self::Menu => Some(Command::Menu),
            Self::TabPins => Some(Command::Tabs),
            Self::SaveErrorAs => Some(Command::SaveAs),
            Self::KeepEditing => Some(Command::Cancel),
            Self::Tabs => Some(Command::Tabs),
            Self::Sessions => Some(Command::Sessions),
            Self::Quit | Self::HelpQuit => Some(Command::Quit),
            Self::HelpSuspend => Some(Command::Suspend),
            Self::HelpClose
            | Self::PathCancel
            | Self::DetailsClose
            | Self::NotSavedClose
            | Self::TabListBack
            | Self::SessionBack => Some(Command::Cancel),
            _ => Some(Command::Activate),
        }
    }
    /// A button that answers a dialog. The next question, or the same one after
    /// a refusal, can have it in the same place for something else.
    pub(crate) fn answers(self) -> bool {
        use settings_ui::Button;
        match self {
            Self::SettingsButton(Button::Remove | Button::Back | Button::Discard)
            | Self::MoveHere
            | Self::GroupAdd
            | Self::RetryRefresh
            | Self::PickerOpen
            | Self::PathSubmit
            | Self::PathCancel
            | Self::ConfirmSave
            | Self::ConfirmSaveAll
            | Self::ConfirmDiscard
            | Self::NotSavedClose
            | Self::FolderDeleteAnyway
            | Self::DetailsClose
            | Self::DetailsCloseTab
            | Self::KeepEditing
            | Self::OpenSavedVersion
            | Self::Overwrite
            | Self::KeepEdits
            | Self::KeepAllEdits
            | Self::KeepSeparateScratch
            | Self::DiscardScratchEdits
            | Self::RecoveryErrorRetry => true,
            Self::TabsButton(button) => button.places(),
            _ => false,
        }
    }
    /// A click on it chooses what the buttons next to it are for: a row, a step
    /// to another page or key, or a field that names a folder or a group.
    pub(crate) fn chooses(self) -> bool {
        use settings_ui::Button;
        matches!(
            self,
            Self::TabsRow(_)
                | Self::SessionRow(_)
                | Self::SessionNext
                | Self::RecoveryRow(_)
                | Self::NotSavedRow(_)
                | Self::RecoveryPrevious
                | Self::RecoveryNext
                | Self::FolderRow(_)
                | Self::PathField
                | Self::GroupName
                | Self::SettingsButton(Button::PreviousKey | Button::NextKey)
        )
    }
    /// A button for what was chosen.
    pub(crate) fn is_for_choice(self) -> bool {
        matches!(
            self,
            Self::TabsButton(_)
                | Self::SessionSwitch
                | Self::SessionRename
                | Self::SessionClose
                | Self::MoveHere
                | Self::RecoveryOpen
                | Self::ShowTab
                | Self::RecoveryRetry
                | Self::RecoveryDiscard
                | Self::FolderAction(_)
                | Self::PickerOpen
                | Self::PickerOpenFolder
                | Self::GroupAdd
                | Self::SettingsButton(settings_ui::Button::Remove)
        )
    }
    /// Compact display labels fit the minimum 40×8 geometry.
    fn label(self) -> &'static str {
        match self {
            Self::SettingsButton(button) => button.label(),
            Self::SettingsField
            | Self::SettingsRow(_)
            | Self::SettingsUnitButton(_)
            | Self::SettingsSection(_) => "",
            Self::SettingsUnit(unit) => unit.label(),
            Self::SettingsGroup(group) => group.label(),
            Self::SettingsGroupStep(false) => "‹",
            Self::SettingsGroupStep(true) => "›",
            Self::SettingsFindRowsStep(false) => "−",
            Self::SettingsFindRowsStep(true) => "+",
            Self::SettingsSectionStep(false) => "‹",
            Self::SettingsSectionStep(true) => "›",
            Self::SettingsDomainAdd => "+",
            Self::SettingsDomainRemove(_) => "-",
            Self::SettingsDomainRow(_)
            | Self::SettingsSsh(_)
            | Self::SettingsSshRemove(_)
            | Self::SettingsSshCell => "",
            Self::UseDefaults => "Use defaults for this session",
            Self::WelcomeOpen => "Open File",
            Self::WelcomeNew => "New Scratch",
            Self::Search(_) | Self::SearchSurface | Self::SearchList | Self::SearchResult(_) => "",
            Self::Content
            | Self::PathField
            | Self::Tab(_)
            | Self::TabsRow(_)
            | Self::TabsButton(_)
            | Self::LanguageRow(_)
            | Self::PickerList
            | Self::PickerRow(_)
            | Self::TabsFilter
            | Self::TabList => "",
            Self::RecoveryList | Self::RecoveryRow(_) => "",
            Self::NotSavedList | Self::NotSavedRow(_) => "",
            Self::ShowTab => "Show Tab",
            Self::NotSavedClose => "Close",
            Self::RecoveryOpen => "Open",
            Self::RecoveryRetry => "Retry",
            Self::RecoveryDiscard => "Discard",
            Self::RecoveryPrevious => "Prev",
            Self::RecoveryNext => "Next",
            Self::RetryRefresh => "Retry refresh",
            // Stream controls take their text from the tab; see `stream_label`.
            Self::ToggleFollow
            | Self::TogglePoll
            | Self::RefreshRemote
            | Self::DetailsFollow
            | Self::DetailsPoll
            | Self::DetailsRefresh => "",
            Self::RecoveryErrorRetry => "Retry",
            Self::RecoveryErrorCancel => "Cancel quit",
            Self::Tabs => "Tabs",
            Self::Sessions => "Sessions",
            Self::SessionList | Self::SessionRow(_) => "",
            Self::SessionReconnect(_) | Self::Reconnect => "Reconnect",
            Self::SessionSwitch => "Switch",
            Self::SessionNew => "New",
            Self::SessionRename => "Rename",
            Self::SessionClose => "Close Session",
            Self::SessionBack => "Back",
            Self::CloseDiscardAll => "Discard All",
            Self::CloseMoveAll => "Move All",
            Self::CloseSaveEach => "Save Individually",
            Self::CloseConfirm => "Confirm",
            Self::CloseCancel => "Cancel",
            Self::SessionNext => "Next",
            Self::SessionPrevious => "Prev",
            Self::TabClose(_) => "×",
            Self::TabDivider => "│",
            Self::PinDivider => "║",
            Self::TabPins => "▪",
            Self::TabGroup(_) => "▸",
            Self::TabStripPrev => "‹",
            Self::TabStripNext => "›",
            Self::PaneOutside => "",
            Self::MoveHere => "Move Here",
            Self::GroupList | Self::GroupRow(_) | Self::GroupNew | Self::GroupName => "",
            Self::GroupAdd => "Add Here",
            Self::TabListBack => "Back",
            Self::PickerUp => "Up",
            Self::PickerOpen => "Open",
            Self::PickerOpenFolder => PICKER_OPEN_FOLDER,
            Self::PickerPrevious => "Prev",
            Self::PickerNext => "Next",
            Self::PickerChange => "Change",
            Self::ServerList | Self::ServerRow(_) => "",
            Self::Menu => "Menu",
            Self::Quit | Self::HelpQuit => "Quit",
            Self::HelpSuspend => "Suspend",
            Self::HelpClose | Self::DetailsClose => "Close",
            Self::DetailsCloseTab => "Close Tab",
            Self::MenuCategory(index) => menu::GROUPS[index].0,
            Self::MenuItem(_) => "",
            Self::PathSubmit => "OK",
            Self::PathCancel | Self::ConfirmCancel => "Cancel",
            Self::ConfirmSave => "Save",
            Self::ConfirmSaveAll => "Save All",
            Self::SaveErrorAs => "Save As",
            Self::KeepEditing => "Keep Editing",
            Self::OpenSavedVersion => "Open Saved Version",
            Self::Overwrite => "Overwrite",
            Self::KeepEdits => "Keep Edits",
            Self::KeepAllEdits => "Keep All",
            Self::SaveKeptCopy => "Save Copy to This Computer…",
            Self::KeepSeparateScratch => "Keep as Separate Scratch",
            Self::DiscardScratchEdits => "Discard",
            Self::ConfirmDiscard => "Discard",
            Self::FolderDeleteConfirm => "Delete",
            Self::FolderDeleteAnyway => "Delete Anyway",
            Self::FolderDeleteCancel => "Cancel",
            Self::FolderOptions => "⚙",
            Self::FolderCollapse => "‹",
            Self::FolderExpand => "›",
            Self::FolderAction(index) => folder::ACTION_LABELS[usize::from(index) % 4],
            Self::FolderTree | Self::FolderRow(_) | Self::FolderDivider => "",
            Self::FolderOptionHidden => "Show hidden files",
            Self::FolderOptionButtons => "Show action buttons",
            Self::FolderOptionsRefresh => "Refresh",
            Self::FolderOptionsClose => "Close",
            Self::FolderRetry => "Retry",
            Self::FolderName | Self::TabMenuItem(_) | Self::Question(_) => "",
            Self::FolderMenuItem(index) => {
                folder::MENU_LABELS[usize::from(index) % folder::MENU_LABELS.len()]
            }
        }
    }
}
/// One visible target, clipped to the frame before it can receive input.
#[derive(Clone, Copy, Debug)]
struct Target {
    control: Control,
    area: Rect,
}
/// Inputs that change geometry, row identity, or the document under a pointer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Signature {
    help: bool,
    modal: u8,
    detail: u64,
    active: Option<TabId>,
    tabs: Arc<[(TabId, u16)]>,
    welcome: bool,
    picker_revision: u64,
    picker_request: u64,
    switching: Option<u64>,
    search: Option<search::Signature>,
    search_minimized: bool,
    /// Labels of the live-tab controls: their widths size the buttons.
    stream: Option<String>,
    stream_confirmation: bool,
    settings_epoch: u64,
    settings_page: u64,
    settings_starting: bool,
    settings_save_state: Option<crate::settings::SaveState>,
    /// The session button's width follows the active session's name.
    /// The session's name, and how its connection stands.
    session: Option<(String, Option<&'static str>)>,
    /// The page in place of a text, which has a button.
    unconnected: Option<crate::editor::Unconnected>,
    /// Where the tab strip was scrolled to; `None` follows the active tab.
    strip_first: Option<StripStart>,
    /// The strip's pinned tabs and chips; empty under help or a dialog.
    strip_sections: Arc<strip::Sections>,
    /// The open Tabs pane's rows and buttons.
    tabs_pane: Option<tabs::Key>,
    /// The context menu of a tab or group, over what the other fields
    /// describe.
    tab_menu: Option<tab_menu::Key>,
    /// The question of `ssh` over all of it.
    question: Option<u64>,
    /// The side panel's session, chosen width, collapsed flag, action row,
    /// tree revision, first row and whether a message stands in place of the
    /// tree: everything that moves its targets or the document.
    folder: Option<(crate::recovery::Id, u16, bool, bool, u64, usize, bool)>,
    /// Whether this window shows line numbers; the editor lays out the gutter.
    pub(crate) line_numbers: bool,
}

impl Signature {
    /// Help, or the kind of dialog shown: what a scrolled text view belongs to.
    pub(crate) fn scroll_view(&self) -> (bool, u8) {
        (self.help, self.modal)
    }

    /// Take the widths of the tab and group labels from `next`, if it has the
    /// same tabs in the same places.
    fn take_label_widths(&mut self, next: &Self) {
        let ids = self.tabs.iter().map(|(id, _)| id);
        if ids.eq(next.tabs.iter().map(|(id, _)| id))
            && self.strip_sections.only_widths_differ(&next.strip_sections)
        {
            self.tabs.clone_from(&next.tabs);
            self.strip_sections.clone_from(&next.strip_sections);
        }
    }
}

/// Immutable frame geometry; hidden surfaces have no hit targets.
#[derive(Clone, Debug)]
pub(crate) struct LayoutSnapshot {
    pub area: Rect,
    pub generation: u64,
    /// Header and modal hit targets can change while the text geometry stays fixed.
    pub document_generation: u64,
    pub overlay: Option<Rect>,
    pub signature: Signature,
    targets: Vec<Target>,
    list_rows: u16,
    settings_unit_popup: Option<Rect>,
    search_window: Option<Rect>,
    search_bar: Option<Rect>,
    search_list: Option<Rect>,
    pub(crate) search_details_scroll_limit: u16,
    /// Last scroll offset of a scrolling text dialog (Replace All); 0 when it fits.
    pub(crate) dialog_scroll_limit: u16,
    /// Rows used by the bottom button group of a dialog that wraps its buttons.
    dialog_button_rows: u16,
    /// Rows used by the notice above the session list, if there is one.
    notice_rows: u16,
    /// The file picker's separator row between its list and Path field, when
    /// the picker is tall enough to draw one.
    picker_rule: Option<u16>,
    /// The row that names the server of a file dialog.
    picker_server: Option<u16>,
    /// The tab strip's window, when the workspace shows one.
    pub(crate) tab_scroll: Option<TabScroll>,
    /// The cells of the rule under the strip that show a group's color.
    group_rules: Vec<strip::GroupRule>,
    /// The folder side panel, when a folder session shows one.
    pub(crate) folder: Option<FolderLayout>,
    /// The dialog for a question of `ssh`, when it is what takes input.
    question: Option<question::Place>,
    /// The layout of the surface under the context menu of a tab or group, or
    /// under a question of `ssh`. It is drawn first and takes no input.
    under: Option<Box<Self>>,
}
impl LayoutSnapshot {
    /// The layout of the editor or the dialog on the screen, which a context
    /// menu of a tab or group or a question of `ssh` may partly cover.
    pub(crate) fn surface(&self) -> &Self {
        let mut layout = self;
        while let Some(under) = &layout.under {
            layout = under;
        }
        layout
    }

    /// Keep the document as the layout before this one had it, when nothing
    /// that the document depends on has changed.
    pub(crate) fn keep_document(&mut self, previous: &Self) {
        let covered = |layout: &Self| layout.surface().overlay.is_some();
        if previous.area == self.area
            && previous.content() == self.content()
            && covered(previous) == covered(self)
        {
            let mut layout = self;
            layout.document_generation = previous.document_generation;
            while let Some(under) = &mut layout.under {
                layout = under;
                layout.document_generation = previous.document_generation;
            }
        }
    }

    /// The non-modal window covers part of the editor's otherwise full viewport.
    pub(crate) fn search_bounds(&self) -> Option<Rect> {
        self.search_window
    }

    /// Whether `next` differs from this snapshot only in background state that
    /// never changes what an unmoved control does.
    ///
    /// That state is the welcome flag, which flips when startup finishes
    /// preparing the document, the session button's label, and the widths of
    /// the tab labels, which change while other tabs load. Every other
    /// signature input, the terminal size, and the generation-independent
    /// geometry checks stay with the caller. Use this together with an exact
    /// target comparison before keeping a press on a control across the change.
    pub(crate) fn only_background_changed(&self, next: &Self) -> bool {
        if self.area != next.area {
            return false;
        }
        let mut before = self.signature.clone();
        before.welcome = next.signature.welcome;
        before.session.clone_from(&next.signature.session);
        // Tree rows arriving or scrolling move only panel targets; the
        // caller's exact target comparison still guards a press on them.
        if let (Some(old), Some(new)) = (&mut before.folder, &next.signature.folder)
            && (old.0, old.1, old.2, old.3) == (new.0, new.1, new.2, new.3)
        {
            (old.4, old.5, old.6) = (new.4, new.5, new.6);
        }
        before.take_label_widths(&next.signature);
        before == next.signature
    }

    pub(crate) fn search_result_rows(&self) -> u16 {
        self.search_list.map_or(0, |list| list.height)
    }

    pub(crate) fn search_result_hit(&self, x: u16, y: u16) -> bool {
        self.search_list
            .is_some_and(|list| list.contains((x, y).into()))
    }

    /// Whether the window is too small for the workspace (under 40x8): only
    /// a hint to resize is drawn, and no document rows are visible.
    pub(crate) fn too_small(&self) -> bool {
        self.area.width < 40 || self.area.height < 8
    }

    /// The document's rows as the editor should lay them out: none while the
    /// window is too small to draw the workspace.
    pub(crate) fn document_size(&self) -> (u16, u16) {
        if self.too_small() {
            (0, 0)
        } else {
            let content = self.content();
            (content.width, content.height)
        }
    }

    /// Document viewport, including cells underneath an expanded search window.
    ///
    /// A folder session's side panel takes columns from its left.
    pub(crate) fn content(&self) -> Rect {
        let top = self.upper_rule().bottom();
        let bottom = self.lower_rule().y - u16::from(self.search_bar.is_some());
        let left = self.folder.map_or(0, |folder| folder.left);
        Rect::new(
            self.area.x + left,
            top,
            self.area.width.saturating_sub(left),
            bottom.saturating_sub(top),
        )
    }

    /// Terminal row immediately above the document.
    fn upper_rule(&self) -> Rect {
        Rect::new(
            self.area.x,
            self.area.y.saturating_add(1),
            self.area.width,
            1,
        )
    }

    /// Terminal row immediately above the status text.
    fn lower_rule(&self) -> Rect {
        Rect::new(
            self.area.x,
            self.area.y + self.area.height.saturating_sub(2),
            self.area.width,
            1,
        )
    }

    /// Full-width status text row.
    fn status_row(&self) -> Rect {
        Rect::new(
            self.area.x,
            self.area.y + self.area.height.saturating_sub(1),
            self.area.width,
            self.area.height.min(1),
        )
    }
    /// Base geometry retained for shell/scheduler tests.
    pub fn new(area: Rect, help: bool, generation: u64) -> Self {
        let mut result = Self {
            area,
            generation,
            document_generation: generation,
            overlay: None,
            signature: Signature {
                help,
                ..Signature::default()
            },
            targets: Vec::new(),
            list_rows: 0,
            settings_unit_popup: None,
            search_window: None,
            search_bar: None,
            search_list: None,
            search_details_scroll_limit: 0,
            dialog_scroll_limit: 0,
            dialog_button_rows: 1,
            notice_rows: 0,
            picker_rule: None,
            picker_server: None,
            tab_scroll: None,
            group_rules: Vec::new(),
            folder: None,
            question: None,
            under: None,
        };
        if area.width < 40 || area.height < 8 {
            return result;
        }
        if help {
            let overlay = result.overlay_rect(72, 20);
            result.overlay = Some(overlay);
            let y = overlay.bottom() - 2;
            result.add(Control::HelpQuit, Rect::new(overlay.x + 1, y, 7, 1));
            result.add(Control::HelpSuspend, Rect::new(overlay.x + 9, y, 11, 1));
            result.add(Control::HelpClose, Rect::new(overlay.x + 22, y, 9, 1));
        } else {
            result.add_workspace_buttons(None);
            result.add(Control::Content, result.content());
        }
        result
    }
    /// Stable key for changes that invalidate pointer capture or hit geometry.
    pub fn signature(app: &AppState) -> Signature {
        let (modal, detail) = match app.surface() {
            Some(Modal::ReplaceAll(_)) => (11, 0),
            None => (0, 0),
            Some(Modal::Menu(menu)) => (1, menu.layout_key()),
            Some(Modal::Language { row, .. }) => (12, *row as u64),
            Some(Modal::SyntaxTheme { row, .. }) => (14, *row as u64),
            // The box widens with the line count in its title.
            Some(Modal::GoTo(_)) => (2, app.active_line_count().unwrap_or(0)),
            Some(Modal::OpenRemote(dialog)) => {
                // The lines of the message push the list down.
                let mut row = DefaultHasher::new();
                app.field_error.hash(&mut row);
                (30, row.finish().rotate_left(16) ^ dialog.highlight as u64)
            }
            Some(Modal::Confirm(after, _)) => (
                3,
                after.target().map_or(0, |tab| tab.0) << 3
                    | u64::from(app.unsaved_files(*after).is_some()) << 2
                    | u64::from(app.may_keep(*after)) << 1
                    | u64::from(may_save(app, *after)),
            ),
            // The buttons depend on the named tab's state, which can
            // arrive after the dialog opened.
            Some(Modal::Details(..)) => (
                4,
                u64::from(app.details_refresh_target().is_some())
                    | u64::from(app.details_close_tab_target().is_some()) << 1,
            ),
            Some(Modal::SearchDetails(_)) => (18, 0),
            Some(Modal::TabDetails { tab, .. }) => (
                13,
                tab.map_or(0, |tab| tab.0.wrapping_mul(4))
                    | u64::from(app.details_refresh_target().is_some())
                    | u64::from(app.details_close_tab_target().is_some()) << 1,
            ),
            Some(Modal::About { .. }) => (16, 0),
            Some(Modal::FolderOptions) => (24, 0),
            Some(Modal::FolderDelete(dialog)) => (
                26,
                dialog.id << 3
                    | match dialog.stage {
                        crate::app::folder::delete::Stage::Confirm => 0,
                        crate::app::folder::delete::Stage::Checking => 2,
                        crate::app::folder::delete::Stage::Unsaved(_) => 4,
                    }
                    | u64::from(dialog.ready().is_some()),
            ),
            Some(Modal::FolderMenu(menu)) => (
                25,
                u64::from(menu.anchor.0) << 16 | u64::from(menu.anchor.1),
            ),
            Some(Modal::SettingsDiagnostic { .. }) => (17, 0),
            Some(Modal::SaveError(_)) => (5, 0),
            Some(Modal::SaveConflict(conflict, _, short)) => {
                (19, conflict.tab.0 << 1 | u64::from(short.is_some()))
            }
            Some(Modal::DiscardKept(dialog)) => (31, dialog.tab.0),
            Some(Modal::NotSaved(dialog)) => {
                let rows = (dialog.rows.len(), dialog.highlight, dialog.top);
                let mut place = DefaultHasher::new();
                (rows, &dialog.text).hash(&mut place);
                (32, place.finish())
            }
            Some(Modal::ScratchConflict(conflict, _)) => (22, conflict.tab.0),
            Some(Modal::PersistenceError(_)) => (10, 0),
            Some(Modal::Open(dialog)) => (6, dialog.highlight as u64),
            // What moves its targets is in `tabs_pane`.
            Some(Modal::Tabs(_)) => (7, 0),
            Some(Modal::Sessions(dialog)) => (
                20,
                dialog.revision
                    ^ ((dialog.highlight as u64) << 32)
                    ^ (u64::from(dialog.busy()) << 62)
                    ^ (u64::from(dialog.closing.is_some()) << 61)
                    // The length of the notice decides where the rows are.
                    ^ (dialog.error.as_ref().map_or(0, |e| e.len().min(4095) as u64 + 1) << 48)
                    ^ reconnect_rows(app, dialog).fold(0, |rows, row| {
                        let mut hash = DefaultHasher::new();
                        (rows, row).hash(&mut hash);
                        hash.finish()
                    }),
            ),
            Some(Modal::GroupChooser(dialog)) => {
                (27, dialog.revision ^ ((dialog.highlight as u64) << 32))
            }
            Some(Modal::RenameGroup(_)) => (28, 0),
            // Its key is in `tab_menu`.
            Some(Modal::TabMenu(_)) => (29, 0),
            Some(Modal::SessionName { .. }) => (21, 0),
            Some(Modal::CloseSession(dialog)) => (
                23,
                dialog.summary.as_ref().map_or(0, |summary| summary.plan) << 2
                    | dialog.stage as u64
                    | u64::from(dialog.note.is_some()) << 63,
            ),
            Some(Modal::Recovery(dialog)) => (8, dialog.revision),
            Some(Modal::DiscardRecovery(dialog, _)) => (9, dialog.revision),
            Some(Modal::Settings) => {
                let footer = app.settings_feedback().map_or(0, UnicodeWidthStr::width);
                // The lines of the text push the rows below them down.
                let mut row = DefaultHasher::new();
                let draft = app.settings_ui.as_deref();
                draft.and_then(|draft| draft.ssh_error()).hash(&mut row);
                (15, row.finish().rotate_left(16) ^ footer as u64)
            }
        };
        let (picker_revision, picker_request) = match app.surface() {
            Some(Modal::Open(dialog)) => (dialog.revision, dialog.generation),
            Some(Modal::OpenRemote(dialog)) => (dialog.revision, 0),
            Some(Modal::Recovery(dialog) | Modal::DiscardRecovery(dialog, _)) => {
                (dialog.revision, dialog.generation)
            }
            _ => (0, 0),
        };
        let strip = app.strip_keys.of(&app.screen);
        let strip_hidden = app.help || app.surface().is_some();
        Signature {
            help: app.help,
            modal,
            detail,
            active: app.screen.tab,
            tabs: if strip_hidden {
                strip.tabs
            } else {
                strip.widths
            },
            welcome: app.screen.tab.is_none() && !app.screen.loading,
            picker_revision,
            picker_request,
            switching: app.switching,
            search: app.search.open.then(|| search::Signature::new(app)),
            search_minimized: app.search.minimized,
            stream: (app.screen.stream.is_some() || app.details_stream().is_some())
                .then(|| stream_signature(app)),
            stream_confirmation: app.stream_confirmation.is_some(),
            settings_epoch: app.settings_generation,
            settings_page: app.settings_ui.as_ref().map_or(0, |draft| draft.generation),
            settings_starting: app.settings.starting,
            settings_save_state: app.settings_save_state,
            session: app.screen.session.as_ref().map(|session| {
                (
                    session.label.clone(),
                    app.session_absence().map(|it| it.word()),
                )
            }),
            unconnected: app.screen.unconnected.clone(),
            strip_first: app.strip_first(),
            strip_sections: if strip_hidden {
                Arc::default()
            } else {
                strip.sections
            },
            tabs_pane: match app.surface() {
                Some(Modal::Tabs(pane)) => Some(tabs::Key::new(&app.screen, pane)),
                _ => None,
            },
            tab_menu: match &app.modal {
                Some(Modal::TabMenu(menu)) => Some(tab_menu::Key::new(&app.screen, menu)),
                _ => None,
            },
            question: app.question().map(|dialog| dialog.id),
            folder: app.folder.as_ref().map(|panel| {
                (
                    panel.session,
                    panel.width,
                    panel.collapsed,
                    panel.show_buttons,
                    panel.tree.revision(),
                    panel.top,
                    panel.root_message().is_some(),
                )
            }),
            line_numbers: app.line_numbers_shown(),
        }
    }
    /// Modal targets replace all underlying controls, including at tiny sizes.
    pub fn for_app(area: Rect, app: &AppState, generation: u64) -> Self {
        let mut result = Self::for_surface(area, app, generation);
        if let Some(Modal::TabMenu(menu)) = &app.modal
            && !result.too_small()
        {
            result.add_tab_menu(app, menu);
        }
        if let Some(dialog) = app.question()
            && !result.too_small()
        {
            result.add_question(dialog);
        }
        result
    }

    /// The layout without a tab's or group's context menu and without a
    /// question of `ssh`.
    fn for_surface(area: Rect, app: &AppState, generation: u64) -> Self {
        let mut result = Self::new(area, app.help, generation);
        result.signature = Self::signature(app);
        if app.settings.starting {
            result.targets.clear();
            result.overlay = None;
            if area.width >= 40 && area.height >= 8 {
                result.add(
                    Control::UseDefaults,
                    Rect::new(area.x, area.bottom() - 1, area.width.min(34), 1),
                );
            }
            return result;
        }
        if area.width < 40 || area.height < 8 {
            return result;
        }
        // The panel keeps its columns under dialogs, so opening one never
        // resizes the document behind it.
        result.folder = app.folder.as_ref().and_then(|panel| {
            folder::place(
                area,
                result.upper_rule().bottom(),
                result.lower_rule().y,
                panel,
            )
        });
        if app.surface().is_none() {
            if !app.help {
                result.targets.retain(|target| {
                    target.control != Control::Content
                        && !WORKSPACE_BUTTONS.contains(&target.control)
                });
                result.add_workspace_buttons(Some(app));
                result.add_tab_strip(app);
                if let Some(page) = &app.screen.unconnected {
                    result.add(Control::Content, result.content());
                    result.add_unconnected(page);
                } else if result.signature.welcome {
                    for (offset, control) in [Control::WelcomeOpen, Control::WelcomeNew]
                        .into_iter()
                        .enumerate()
                    {
                        let content = result.content();
                        result.add(
                            control,
                            Rect::new(
                                content.x + 2,
                                content.y + offset as u16,
                                content.width.saturating_sub(4),
                                1,
                            ),
                        );
                    }
                } else {
                    result.add(Control::Content, result.content());
                }
                if let Some(panel) = &app.folder {
                    result.add_folder_targets(panel);
                }
                if let Some(stream) = &app.screen.stream {
                    result.add_stream_controls(app, stream.remote.is_some());
                }
                if app.search.open {
                    result.add_search_window(app);
                    // The empty-session prompt sits under the window: drop the rows it
                    // covers so they neither draw over its title nor take its clicks.
                    if let Some(window) = result.search_bounds() {
                        result.targets.retain(|target| {
                            !matches!(target.control, Control::WelcomeOpen | Control::WelcomeNew)
                                || target.area.intersection(window).is_empty()
                        });
                    }
                } else if app.search.minimized {
                    result.add_search_bar(app);
                }
            }
            return result;
        }
        // Go To leaves Find where it is: the editor keeps laying the
        // document out above the Find window, so the target it reveals is
        // not hidden once the prompt closes. Only the targets go.
        if matches!(app.surface(), Some(Modal::GoTo(_))) && !app.help {
            if app.search.open {
                result.add_search_window(app);
            } else if app.search.minimized {
                result.add_search_bar(app);
            }
        }
        result.targets.clear();
        let overlay = if matches!(app.surface(), Some(Modal::Settings)) {
            let width = area.width.min(100);
            let height = (area.height - 1).min(30);
            Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - 1 - height) / 2,
                width,
                height,
            )
        } else if let Some(Modal::SearchDetails(report)) = app.surface() {
            let width = result.overlay_rect(76, 22).width - 2;
            let lines = search::details(report, width).line_count(width);
            let overlay = result.overlay_rect(76, (lines + 5).clamp(8, 22) as u16);
            result.search_details_scroll_limit = lines
                .saturating_sub(usize::from(overlay.height - 3))
                .min(usize::from(u16::MAX)) as u16;
            overlay
        } else if matches!(app.surface(), Some(Modal::GoTo(_))) {
            result.go_to_rect(app.active_line_count())
        } else if matches!(app.surface(), Some(Modal::FolderOptions)) {
            result.overlay_rect(40, 8)
        } else if let Some(Modal::GroupChooser(dialog)) = app.surface() {
            result.group_chooser_rect(dialog)
        } else if matches!(app.surface(), Some(Modal::RenameGroup(_))) {
            result.group_rename_rect()
        } else if let Some(Modal::Tabs(pane)) = app.surface() {
            result.tabs_rect(&app.screen, pane)
        } else if matches!(app.surface(), Some(Modal::FolderDelete(_))) {
            result.overlay_rect(64, 12)
        } else if let Some(Modal::FolderMenu(menu)) = app.surface() {
            folder::menu_rect(area, menu)
        } else if matches!(
            app.surface(),
            Some(
                Modal::CloseSession(_) | Modal::DiscardKept(_) | Modal::SaveConflict(_, _, Some(_))
            )
        ) && area.height < 12
        {
            // Consent text must stay readable at 40×8: use every row for the dialog.
            let width = result.overlay_rect(76, 22).width;
            Rect::new(
                area.x + (area.width - width) / 2,
                area.y,
                width,
                area.height,
            )
        } else {
            result.overlay_rect(76, 22)
        };
        result.overlay = Some(overlay);
        if let Some(Modal::ReplaceAll(request)) = app.surface() {
            // Home, End and paging stop at the text's ends; see `move_replace_all_text`.
            let width = overlay.width.saturating_sub(2);
            let lines = Paragraph::new(replace_all_text(app, request))
                .wrap(Wrap { trim: false })
                .line_count(width);
            result.dialog_scroll_limit = lines
                .saturating_sub(usize::from(overlay.height.saturating_sub(3)))
                .min(usize::from(u16::MAX)) as u16;
        }
        let y = overlay.bottom() - 2;
        match app.surface() {
            Some(Modal::Settings) => {
                if let Some(draft) = &app.settings_ui {
                    let compact = settings_compact(overlay);
                    let writable = app.config_location.user_directory().is_some();
                    let body = settings_body(overlay, draft);
                    let inline = draft.inline_field();
                    if draft.show_sections() {
                        if compact {
                            result.add_settings_header(overlay, draft.section());
                        } else {
                            result.add_settings_sidebar(overlay, draft);
                        }
                        if let Some(group) = draft.group()
                            && settings_groups_inline(overlay, group.section())
                            && !draft.has_back()
                        {
                            result.add_group_selector(body, group);
                        }
                        let rows = settings_entries_area(overlay, body, draft, writable);
                        result.list_rows = rows.height;
                        if draft.domains_page() {
                            result.add_domain_list(rows, draft, writable);
                        }
                        if draft.ssh_shown() {
                            result.add_ssh_page(rows, draft);
                        }
                        let entries = if draft.domains_page() {
                            Vec::new()
                        } else {
                            draft.entries(rows.height)
                        };
                        for (offset, entry) in entries.into_iter().enumerate() {
                            let settings_ui::ListEntry::Row(row) = entry else {
                                continue;
                            };
                            let y = rows.y + offset as u16;
                            result.add(
                                Control::SettingsRow(row),
                                Rect::new(rows.x, y, rows.width, 1),
                            );
                            if row == settings_ui::FIND_MATCH_ROWS && writable {
                                let label = crate::settings::Scalar::FindMatchRows.label();
                                let x = rows.x + label.width() as u16 + 5;
                                for (increase, left) in [(false, x), (true, x + 8)] {
                                    result.add(
                                        Control::SettingsFindRowsStep(increase),
                                        Rect::new(left, y, 3, 1),
                                    );
                                }
                            }
                            if let Some((scalar, value, _)) = draft.clipboard_quantity(row) {
                                let gutter = scalar.label().width() as u16 + 2;
                                let number_width = (value.to_string().len().max(4) as u16 + 2)
                                    .min(rows.width - gutter - 8);
                                let number_x = rows.x + gutter;
                                if inline.is_some_and(|(index, _)| row == index) {
                                    result.add(
                                        Control::SettingsField,
                                        Rect::new(number_x + 1, y, number_width - 2, 1),
                                    );
                                }
                                result.add(
                                    Control::SettingsUnitButton(row),
                                    Rect::new(number_x + number_width + 1, y, 7, 1),
                                );
                            } else if let Some((index, operation)) = inline
                                && row == index
                            {
                                let gutter = operation.label().width() as u16 + 2;
                                result.add(
                                    Control::SettingsField,
                                    Rect::new(body.x + gutter, y, body.width - gutter, 1),
                                );
                            }
                        }
                    } else if draft.editing() {
                        result.add(
                            Control::SettingsField,
                            Rect::new(body.x, body.y + 2, body.width, 1),
                        );
                    }
                    for (row, buttons) in draft.buttons(
                        overlay.height - 2,
                        app.settings_save_state,
                        writable,
                        compact,
                        settings_utilities(overlay, draft),
                    ) {
                        let mut x = overlay.x + 1;
                        if buttons[0].align_right() {
                            let width: u16 = buttons
                                .iter()
                                .map(|button| button.label().width() as u16 + 3)
                                .sum();
                            x = overlay.right() - width;
                        }
                        for button in buttons {
                            let width = button.label().width() as u16 + 2;
                            result.add(
                                Control::SettingsButton(button),
                                Rect::new(x, overlay.y + 1 + row, width, 1),
                            );
                            x += width + 1;
                        }
                    }
                    if draft.show_diagnostic()
                        && app
                            .settings_feedback()
                            .is_some_and(|text| text.width() > usize::from(overlay.width - 2))
                    {
                        result.add(
                            Control::SettingsButton(settings_ui::Button::Diagnostic),
                            Rect::new(overlay.right() - 10, overlay.bottom() - 1, 9, 1),
                        );
                    }
                    if let Some((row, units)) = draft.unit_picker()
                        && let Some(anchor) = result.target_area(Control::SettingsUnitButton(row))
                    {
                        let height = units.len() as u16 + 2;
                        let below = anchor.bottom();
                        let y = if below + height < overlay.bottom() {
                            below
                        } else {
                            anchor.y.saturating_sub(height).max(overlay.y + 1)
                        };
                        let popup = Rect::new(anchor.x.min(overlay.right() - 9), y, 8, height);
                        result.settings_unit_popup = Some(popup);
                        // An outside click dismisses the dropdown without activating controls behind it.
                        result.add(Control::PaneOutside, overlay);
                        for (index, &unit) in units.iter().enumerate() {
                            result.add(
                                Control::SettingsUnit(unit),
                                Rect::new(
                                    popup.x + 1,
                                    popup.y + 1 + index as u16,
                                    popup.width - 2,
                                    1,
                                ),
                            );
                        }
                    }
                }
            }
            Some(Modal::ReplaceAll(_)) => {
                result.add(Control::Search(15), Rect::new(overlay.x + 2, y, 16, 1));
                result.add(Control::Search(16), Rect::new(overlay.x + 20, y, 10, 1));
            }
            Some(Modal::Menu(menu)) => {
                let (categories, commands) = menu_columns(overlay);
                result.list_rows = categories.height;
                for (column, selection, count, control) in [
                    (
                        categories,
                        menu.category,
                        menu::GROUPS.len(),
                        Control::MenuCategory as fn(usize) -> Control,
                    ),
                    (commands, menu.row, menu.commands().len(), Control::MenuItem),
                ] {
                    let start = list_start(selection, column.height);
                    for (row, index) in (start..count).take(usize::from(column.height)).enumerate()
                    {
                        result.add(
                            control(index),
                            Rect::new(column.x, column.y + row as u16, column.width, 1),
                        );
                    }
                }
            }
            Some(Modal::Language { row, .. } | Modal::SyntaxTheme { row, .. }) => {
                let rows = overlay.height.saturating_sub(3);
                result.list_rows = rows;
                let start = list_start(*row, rows);
                let count = match app.surface() {
                    Some(Modal::SyntaxTheme { config, .. }) => config.themes().count(),
                    _ => Choice::options().count(),
                };
                for index in start..(start + rows as usize).min(count) {
                    result.add(
                        Control::LanguageRow(index),
                        Rect::new(
                            overlay.x + 1,
                            overlay.y + 1 + (index - start) as u16,
                            overlay.width - 2,
                            1,
                        ),
                    );
                }
                result.add(Control::PathCancel, Rect::new(overlay.x + 1, y, 10, 1));
            }
            Some(Modal::OpenRemote(dialog)) => result.add_open_remote(app, overlay, dialog),
            Some(Modal::GoTo(_)) => {
                // Field, then `[Go]` at the right of the field row; `[×]` on
                // the top border's right end, where Find keeps its own.
                let right = overlay.right() - 1;
                result.add(
                    Control::PathField,
                    Rect::new(
                        overlay.x + 1,
                        overlay.y + 1,
                        overlay
                            .width
                            .saturating_sub(2 + GO_TO_SUBMIT.width() as u16 + 1),
                        1,
                    ),
                );
                result.add(
                    Control::PathSubmit,
                    Rect::new(right - GO_TO_SUBMIT.width() as u16, overlay.y + 1, 4, 1),
                );
                result.add(
                    Control::PathCancel,
                    Rect::new(right - GO_TO_CANCEL.width() as u16, overlay.y, 3, 1),
                );
            }
            Some(Modal::GroupChooser(dialog)) => result.add_group_chooser(overlay, dialog),
            Some(Modal::RenameGroup(_)) => result.add_group_rename(overlay),
            Some(Modal::SessionName { .. }) => {
                result.add(
                    Control::PathField,
                    Rect::new(overlay.x + 1, overlay.y + 2, overlay.width - 2, 1),
                );
                result.add_dialog_buttons(
                    overlay,
                    Some(Control::PathCancel),
                    &[button(Control::PathSubmit)],
                );
            }
            Some(Modal::Sessions(dialog)) => {
                let moving = dialog.choosing();
                let ready = !dialog.loading;
                let highlighted = dialog.rows.get(dialog.highlight);
                let regular = highlighted.is_some_and(|row| !row.default);
                // Every slot is laid out, available or not, so a button never moves
                // when the highlight changes which buttons apply.
                let (dismiss, slots) = if moving {
                    (
                        Control::TabListBack,
                        // A session whose folder is missing cannot be entered,
                        // so it takes no tabs either.
                        vec![(
                            Control::MoveHere,
                            highlighted.is_some_and(|row| row.folder_error.is_none())
                                && !dialog.busy(),
                        )],
                    )
                } else {
                    (
                        Control::SessionBack,
                        vec![
                            (Control::SessionNew, true),
                            (Control::SessionRename, regular),
                            (
                                Control::SessionSwitch,
                                highlighted.is_some_and(|row| row.folder_error.is_none()),
                            ),
                            (Control::SessionClose, regular),
                        ],
                    )
                };
                let inner = Rect::new(overlay.x + 1, overlay.y, overlay.width - 2, overlay.height);
                let full: Vec<_> = slots.iter().map(|&(control, _)| button(control)).collect();
                // Full labels when they fit beside Back on one row, else compact ones.
                let one_row = full
                    .iter()
                    .map(|(_, width)| width + BUTTON_GAP)
                    .sum::<u16>()
                    + button(dismiss).1
                    <= inner.width;
                let group: Vec<_> = if one_row {
                    full
                } else {
                    full.into_iter()
                        .map(|(control, width)| (control, compact_width(control, width)))
                        .collect()
                };
                // Paging controls take their own row above the buttons.
                let paging = u16::from(dialog.next.is_some() || !dialog.previous.is_empty());
                // Lay out the buttons first so the list knows how many rows remain.
                let with_dismiss = dialog_buttons(inner, y, Some(button(dismiss)), &group);
                // A notice wraps when the window has the rows for it, and is cut otherwise.
                let notice = if dialog.error.is_some() || dialog.busy() {
                    let lines = wrapped_rows(&sessions_notice(dialog), inner.width);
                    let room = overlay
                        .height
                        .saturating_sub(3 + with_dismiss.1 + paging)
                        .max(1);
                    lines.min(usize::from(room)) as u16
                } else {
                    0
                };
                result.notice_rows = notice;
                let (buttons, button_rows) = if ready {
                    // Back gives way rather than leave the list without a row;
                    // Escape and an outside click still dismiss the pane.
                    if overlay.height < 3 + with_dismiss.1 + notice + paging {
                        dialog_buttons(inner, y, None, &group)
                    } else {
                        with_dismiss
                    }
                } else {
                    (Vec::new(), 1)
                };
                let buttons: Vec<_> = buttons
                    .into_iter()
                    .filter(|(control, _)| {
                        slots
                            .iter()
                            .all(|&(slot, available)| slot != *control || available)
                    })
                    .collect();
                let rows = overlay
                    .height
                    .saturating_sub(2 + button_rows + notice + paging);
                result.list_rows = rows;
                result.add(
                    Control::SessionList,
                    Rect::new(
                        overlay.x + 1,
                        overlay.y + 1 + notice,
                        overlay.width - 2,
                        rows,
                    ),
                );
                for (line, row) in dialog
                    .rows
                    .iter()
                    .skip(list_start(
                        dialog.highlight.min(dialog.rows.len().saturating_sub(1)),
                        rows,
                    ))
                    .take(rows as usize)
                    .enumerate()
                {
                    result.add(
                        Control::SessionRow(row.id),
                        Rect::new(
                            overlay.x + 1,
                            overlay.y + 1 + notice + line as u16,
                            overlay.width - 2,
                            1,
                        ),
                    );
                }
                for id in reconnect_rows(app, dialog) {
                    if let Some(row) = result.target_area(Control::SessionRow(id)) {
                        let (control, width) = button(Control::SessionReconnect(id));
                        let x = row.right().saturating_sub(width);
                        result.add(control, Rect::new(x, row.y, width, 1));
                    }
                }
                for (control, area) in buttons {
                    result.add(control, area);
                }
                result.dialog_button_rows = button_rows;
                let paging_y = y + 1 - button_rows;
                for (control, start, available) in [
                    (Control::SessionPrevious, 0, !dialog.previous.is_empty()),
                    (Control::SessionNext, 7, dialog.next.is_some()),
                ] {
                    if available && ready {
                        result.add(
                            control,
                            Rect::new(overlay.x + 1 + start, paging_y - 1, 6, 1),
                        );
                    }
                }
            }
            Some(Modal::CloseSession(dialog)) => {
                let group: Vec<_> = [
                    Control::CloseSaveEach,
                    Control::CloseMoveAll,
                    Control::CloseDiscardAll,
                    Control::CloseConfirm,
                ]
                .into_iter()
                .filter(|control| dialog.controls().contains(control))
                .map(button)
                .collect();
                let dismiss = dialog
                    .controls()
                    .contains(&Control::CloseCancel)
                    .then_some(Control::CloseCancel);
                result.add_dialog_buttons(overlay, dismiss, &group);
            }
            Some(Modal::Recovery(dialog)) => {
                let rows = overlay.height.saturating_sub(4);
                result.list_rows = rows;
                result.add(
                    Control::RecoveryList,
                    Rect::new(overlay.x + 1, overlay.y + 1, overlay.width - 2, rows),
                );
                for (row, index) in (0..dialog.page.rows.len())
                    .skip(list_start(dialog.highlight, rows))
                    .take(rows as usize)
                    .enumerate()
                {
                    result.add(
                        Control::RecoveryRow(index),
                        Rect::new(
                            overlay.x + 1,
                            overlay.y + 1 + row as u16,
                            overlay.width - 2,
                            1,
                        ),
                    );
                }
                let first = overlay.bottom() - 3;
                result.add(Control::RecoveryOpen, Rect::new(overlay.x + 1, first, 6, 1));
                result.add(
                    Control::RecoveryRetry,
                    Rect::new(overlay.x + 8, first, 7, 1),
                );
                result.add(
                    Control::RecoveryDiscard,
                    Rect::new(overlay.x + 16, first, 9, 1),
                );
                result.add(Control::PathCancel, Rect::new(overlay.x + 26, first, 8, 1));
                if dialog.page.previous {
                    result.add(Control::RecoveryPrevious, Rect::new(overlay.x + 1, y, 6, 1));
                }
                if dialog.page.next {
                    result.add(Control::RecoveryNext, Rect::new(overlay.x + 8, y, 6, 1));
                }
            }
            Some(Modal::FolderDelete(dialog)) => {
                use crate::app::folder::delete::Stage;
                let confirm = match (&dialog.stage, dialog.ready()) {
                    (Stage::Confirm, Some(_)) => Some(Control::FolderDeleteConfirm),
                    (Stage::Unsaved(_), Some(_)) => Some(Control::FolderDeleteAnyway),
                    _ => None,
                };
                if dialog.can_cancel() {
                    let group: Vec<_> = confirm.into_iter().map(button).collect();
                    result.add_dialog_buttons(overlay, Some(Control::FolderDeleteCancel), &group);
                }
            }
            Some(Modal::DiscardRecovery(..)) => {
                result.add(Control::ConfirmDiscard, Rect::new(overlay.x + 1, y, 10, 1));
                result.add(Control::ConfirmCancel, Rect::new(overlay.x + 13, y, 10, 1));
            }
            Some(Modal::Tabs(pane)) => result.add_tabs_pane(overlay, app, pane),
            Some(Modal::Open(dialog)) => {
                // Rows: border, message, list, [rule], [Server], Path, buttons,
                // border. A box too short for one list row beside the rule
                // drops it, and one that is shorter still drops the server.
                let is_remote = dialog.remote().is_some();
                let changes = is_remote && !dialog.mode.destination();
                let server = u16::from(is_remote);
                let ruled = overlay.height >= PICKER_RULED_HEIGHT + server;
                let server = server * u16::from(overlay.height >= PICKER_RULED_HEIGHT);
                let rows = overlay.height.saturating_sub(5 + u16::from(ruled) + server);
                result.list_rows = rows;
                let x = overlay.x + 1;
                let width = overlay.width - 2;
                result.add(
                    Control::PickerList,
                    Rect::new(x, overlay.y + 2, width, rows),
                );
                let start = dialog.list_start(rows);
                for (offset, row) in (start..dialog.count().min(start + rows as usize)).enumerate()
                {
                    result.add(
                        Control::PickerRow(row),
                        Rect::new(x, overlay.y + 2 + offset as u16, width, 1),
                    );
                }
                let previous = dialog.page_request(true).is_some();
                let next = dialog.page_request(false).is_some();
                if ruled {
                    let rule = y - 2 - server;
                    result.picker_rule = Some(rule);
                    let link = PICKER_PREVIOUS_LINK.width() as u16;
                    if previous {
                        result.add(Control::PickerPrevious, Rect::new(x, rule, link, 1));
                    }
                    if next {
                        let link = PICKER_NEXT_LINK.width() as u16;
                        result.add(
                            Control::PickerNext,
                            Rect::new(x + width - link, rule, link, 1),
                        );
                    }
                }
                // Only what is inside the edges has the padding.
                let pad = picker_padding(dialog, overlay);
                let (x, width) = (x + pad, width - 2 * pad);
                let mut group = Vec::new();
                if server > 0 {
                    result.picker_server = Some(y - 2);
                }
                let label = picker_label_width(dialog);
                result.add(
                    Control::PathField,
                    Rect::new(x + label, y - 1, width - label, 1),
                );
                // After the field, which Tab reaches from the list as it does
                // in the dialogs for this computer.
                if changes {
                    let (control, cells) = button(Control::PickerChange);
                    if server > 0 {
                        result.add(control, Rect::new(x + width - cells, y - 2, cells, 1));
                    } else {
                        group.push((control, cells));
                    }
                }
                if !ruled && previous {
                    group.push((Control::PickerPrevious, 3));
                }
                if !ruled && next {
                    group.push((Control::PickerNext, 3));
                }
                group.push((Control::PickerOpen, dialog.mode.label().width() as u16 + 2));
                if dialog.mode == picker::Mode::Open {
                    group.push(button(Control::PickerOpenFolder));
                }
                group.push(button(Control::PathCancel));
                let mut up = dialog.parent().map(|_| button(Control::PickerUp));
                fit_picker_buttons(&mut up, &mut group, width);
                let (buttons, _) = dialog_buttons(Rect::new(x, overlay.y, width, 1), y, up, &group);
                for (control, area) in buttons {
                    result.add(control, area);
                }
            }
            Some(Modal::Confirm(after, _)) => {
                // Save and Keep Edits can change places while the question is open,
                // and from one question of a quit to the next. A click on them must
                // not meet Discard then.
                let buttons = app.question_buttons(*after);
                let wraps = confirm_buttons_wrap(buttons, overlay);
                let (keeps, saves) = (app.may_keep(*after), may_save(app, *after));
                let settles_all = app.unsaved_files(*after).is_some();
                let left = overlay.x + 1;
                let first = y - u16::from(wraps);
                if keeps {
                    result.add(Control::KeepEdits, Rect::new(left, first, 12, 1));
                } else if saves {
                    result.add(Control::ConfirmSave, Rect::new(left, first, 7, 1));
                }
                let discard = left + if buttons.to_keep { 13 } else { 8 };
                result.add(Control::ConfirmDiscard, Rect::new(discard, first, 10, 1));
                let all = if wraps { left } else { discard + 11 };
                if keeps && settles_all {
                    result.add(Control::KeepAllEdits, Rect::new(all, y, 10, 1));
                } else if saves && settles_all {
                    result.add(Control::ConfirmSaveAll, Rect::new(all, y, 10, 1));
                }
                let cancel = if buttons.for_all {
                    all + 12
                } else {
                    discard + 12
                };
                result.add(Control::ConfirmCancel, Rect::new(cancel, y, 10, 1));
            }
            Some(Modal::NotSaved(dialog)) => {
                let width = overlay.width - 2;
                let room = overlay.height.saturating_sub(4).max(1);
                let text = wrapped_rows(&safe(&dialog.text), width) as u16;
                let text = text.min(room);
                result.notice_rows = text;
                let list = Rect::new(
                    overlay.x + 1,
                    overlay.y + 1 + text,
                    width,
                    overlay.height.saturating_sub(3 + text),
                );
                result.list_rows = list.height;
                result.add(Control::NotSavedList, list);
                let rows = dialog.first(list.height)..dialog.rows.len();
                for (line, row) in rows.take(usize::from(list.height)).enumerate() {
                    let area = Rect::new(list.x, list.y + line as u16, list.width, 1);
                    result.add(Control::NotSavedRow(row), area);
                }
                let mut x = overlay.x + 1;
                for (control, width) in [button(Control::ShowTab), button(Control::NotSavedClose)] {
                    result.add(control, Rect::new(x, y, width, 1));
                    x += width + 2;
                }
            }
            Some(Modal::DiscardKept(dialog)) => {
                // Beside each other where they fit, else the copy above.
                let mut x = overlay.x + 1;
                if app.may_copy_kept(dialog) {
                    let (_, copy) = button(Control::SaveKeptCopy);
                    let above = kept_buttons_wrap(app, dialog, overlay);
                    result.add(
                        Control::SaveKeptCopy,
                        Rect::new(x, y - u16::from(above), copy, 1),
                    );
                    x += if above { 0 } else { copy + 1 };
                }
                result.add(Control::ConfirmDiscard, Rect::new(x, y, 10, 1));
                result.add(Control::ConfirmCancel, Rect::new(x + 12, y, 10, 1));
            }
            Some(Modal::SaveError(_)) => {
                result.add(Control::SaveErrorAs, Rect::new(overlay.x + 1, y, 11, 1));
                result.add(Control::PathCancel, Rect::new(overlay.x + 15, y, 10, 1));
            }
            Some(Modal::SaveConflict(_, _, Some(_))) => {
                let x = overlay.x + 1;
                let wide = !conflict_buttons_wrap(overlay, true);
                let above = y - u16::from(!wide);
                result.add(Control::KeepEditing, Rect::new(x, above, 14, 1));
                let mut x = if wide { x + 15 } else { x };
                // The smallest terminal has room for the short name only.
                let (_, saved) = button(Control::OpenSavedVersion);
                let is_short = overlay.right() < x + saved + 23;
                let saved = if is_short {
                    compact_width(Control::OpenSavedVersion, saved)
                } else {
                    saved
                };
                for (control, width) in [
                    (Control::OpenSavedVersion, saved),
                    button(Control::SaveErrorAs),
                    button(Control::Overwrite),
                ] {
                    result.add(control, Rect::new(x, y, width, 1));
                    x += width + 1;
                }
            }
            Some(Modal::SaveConflict(..)) => {
                let x = overlay.x + 1;
                let wide = !conflict_buttons_wrap(overlay, false);
                result.add(
                    Control::KeepEditing,
                    Rect::new(x, y - u16::from(!wide), 14, 1),
                );
                result.add(
                    Control::OpenSavedVersion,
                    Rect::new(if wide { x + 15 } else { x }, y, 20, 1),
                );
                result.add(
                    Control::SaveErrorAs,
                    Rect::new(x + if wide { 36 } else { 21 }, y, 9, 1),
                );
            }
            Some(Modal::ScratchConflict(..)) => {
                let x = overlay.x + 1;
                let wide = overlay.width >= 64;
                result.add(
                    Control::KeepEditing,
                    Rect::new(x, y - u16::from(!wide), 14, 1),
                );
                result.add(
                    Control::KeepSeparateScratch,
                    Rect::new(if wide { x + 15 } else { x }, y, 26, 1),
                );
                result.add(
                    Control::SaveErrorAs,
                    Rect::new(
                        if wide { x + 42 } else { x + 15 },
                        y - u16::from(!wide),
                        9,
                        1,
                    ),
                );
                result.add(
                    Control::DiscardScratchEdits,
                    Rect::new(
                        if wide { x + 52 } else { x + 25 },
                        y - u16::from(!wide),
                        9,
                        1,
                    ),
                );
            }
            Some(Modal::FolderMenu(_)) => {
                for index in 0..crate::app::folder::MENU_ITEMS {
                    result.add(
                        Control::FolderMenuItem(index),
                        Rect::new(
                            overlay.x + 1,
                            overlay.y + 1 + u16::from(index),
                            overlay.width.saturating_sub(2),
                            1,
                        ),
                    );
                }
            }
            Some(Modal::FolderOptions) => {
                let inner = overlay.width.saturating_sub(4);
                result.add(
                    Control::FolderOptionHidden,
                    Rect::new(overlay.x + 2, overlay.y + 1, inner, 1),
                );
                result.add(
                    Control::FolderOptionButtons,
                    Rect::new(overlay.x + 2, overlay.y + 2, inner, 1),
                );
                result.add(
                    Control::FolderOptionsRefresh,
                    Rect::new(overlay.x + 2, y, 9, 1),
                );
                result.add(
                    Control::FolderOptionsClose,
                    Rect::new(overlay.x + 12, y, 7, 1),
                );
            }
            Some(Modal::PersistenceError(_)) => {
                result.add(
                    Control::RecoveryErrorRetry,
                    Rect::new(overlay.x + 1, y, 7, 1),
                );
                result.add(Control::SaveErrorAs, Rect::new(overlay.x + 9, y, 10, 1));
                result.add(
                    Control::RecoveryErrorCancel,
                    Rect::new(overlay.x + 21, y, 13, 1),
                );
            }
            Some(
                Modal::Details(..)
                | Modal::SearchDetails(_)
                | Modal::TabDetails { .. }
                | Modal::About { .. }
                | Modal::SettingsDiagnostic { .. },
            ) => {
                let close = details_close_label(app).width() as u16 + 2;
                result.add(Control::DetailsClose, Rect::new(overlay.x + 2, y, close, 1));
                // Close Tab, when offered, comes next; it is left out first
                // when the frame is too narrow for it and what follows.
                let mut start = overlay.x + 13;
                let refresh = app.details_refresh_target().is_some();
                let stream = if refresh {
                    None
                } else {
                    app.details_stream()
                        .filter(|_| matches!(app.surface(), Some(Modal::TabDetails { .. })))
                };
                let controls: &[(Control, u16)] = match stream {
                    Some(stream) if stream.remote.is_some() => {
                        &[(Control::DetailsPoll, 15), (Control::DetailsRefresh, 9)]
                    }
                    Some(_) => &[(Control::DetailsFollow, 13)],
                    None => &[],
                };
                // What follows Close Tab, packed: Retry refresh, or the live
                // source's buttons. Close Tab is left out first when they
                // would not all fit inside the frame.
                let following: u16 = if refresh {
                    17
                } else {
                    controls
                        .iter()
                        .map(|&(control, _)| stream_label(app, control).width() as u16 + 3)
                        .sum::<u16>()
                        .saturating_sub(1)
                };
                if app.details_close_tab_target().is_some()
                    && start + 13 + following < overlay.right()
                {
                    result.add(Control::DetailsCloseTab, Rect::new(start, y, 11, 1));
                    start += 13;
                }
                if refresh {
                    result.add(Control::RetryRefresh, Rect::new(start, y, 17, 1));
                } else if !controls.is_empty() {
                    // Fixed slots keep buttons still while labels change;
                    // a narrow dialog packs them instead, and a button that
                    // still does not fit inside the frame is left out.
                    let inner = overlay.right().saturating_sub(1);
                    let slots: u16 = controls.iter().map(|(_, slot)| slot + 1).sum();
                    let packed = start + slots > inner + 1;
                    let mut x = start;
                    for &(control, slot) in controls {
                        let width = stream_label(app, control).width() as u16 + 2;
                        if x + width > inner {
                            break;
                        }
                        result.add(control, Rect::new(x, y, width, 1));
                        x += if packed { width } else { slot } + 1;
                    }
                }
            }
            Some(Modal::TabMenu(_)) | None => {}
        }
        result
    }
    /// Lay out a live tab's top-right buttons on the rule under the tab strip.
    ///
    /// Remote tabs get `[Refresh]` and `[Poll: …]`; Stdin and Follow tabs get
    /// `[Follow: …]`. Each button sits right-aligned in a fixed slot, so a
    /// label change never moves its neighbour. The buttons need 40 columns.
    /// The status bar carries no twin of them, to leave its width to text.
    fn add_stream_controls(&mut self, app: &AppState, remote: bool) {
        let area = self.area;
        if area.width >= MIN_STREAM_CONTROLS_WIDTH {
            let y = self.upper_rule().y;
            let controls: &[(Control, u16)] = if remote {
                &[(Control::RefreshRemote, 9), (Control::TogglePoll, 15)]
            } else {
                &[(Control::ToggleFollow, 13)]
            };
            let mut right = area.right();
            for &(control, slot) in controls.iter().rev() {
                let width = stream_label(app, control).width() as u16 + 2;
                self.add(control, Rect::new(right - width, y, width, 1));
                right -= slot + 1;
            }
        }
    }

    /// Lay out the one-row section header of a narrow or short Settings pane.
    ///
    /// Labels never change with width. When all of them fit, they show with
    /// one-cell gaps (or none, when only that fits). Otherwise `‹` and `›`
    /// arrows frame a window of sections that always includes the active one.
    fn add_settings_header(&mut self, overlay: Rect, active: settings_ui::Section) {
        let y = overlay.y + 1;
        let (shown, gap, arrows) = settings_header(overlay, active);
        let mut x = overlay.x + 1;
        if arrows {
            self.add(Control::SettingsSectionStep(false), Rect::new(x, y, 1, 1));
            self.add(
                Control::SettingsSectionStep(true),
                Rect::new(overlay.right() - 2, y, 1, 1),
            );
            x += 2;
        }
        for section in &settings_ui::Section::ALL[shown] {
            let width = section.label(true).width() as u16 + 2;
            self.add(
                Control::SettingsSection(*section),
                Rect::new(x, y, width, 1),
            );
            x += width + gap;
        }
    }

    /// Lay out the Allowed domains list: `[ + ]`, then one row per domain.
    ///
    /// Text and fields start [`settings_ui::DOMAIN_INDENT`] cells in on every
    /// row, so hiding a `[ + ]` or `[ - ]` never shifts them. A row's field or
    /// confirmation buttons sit at its right end. The list scrolls to keep
    /// the cursor visible.
    fn add_domain_list(&mut self, rows: Rect, draft: &settings_ui::Draft, writable: bool) {
        use settings_ui::{Button as B, DomainEntry, DomainRow};
        let entries: Vec<_> = draft.domain_entries().collect();
        let height = usize::from(rows.height);
        let start = list_start(draft.domain_cursor(), rows.height)
            .min(entries.len().saturating_sub(height));
        let text_x = rows.x + settings_ui::DOMAIN_INDENT;
        for (offset, entry) in entries.into_iter().skip(start).take(height).enumerate() {
            let y = rows.y + offset as u16;
            let state = draft.domain_row_state(entry);
            let buttons = match state {
                DomainRow::Idle => Vec::new(),
                DomainRow::Field(commit) => vec![commit, B::RowCancel],
                DomainRow::Confirm => vec![B::RowDelete, B::RowCancel],
            };
            let cells: u16 = buttons
                .iter()
                .map(|button| button.label().width() as u16 + 3)
                .sum::<u16>()
                .saturating_sub(1);
            let mut x = rows.right().saturating_sub(cells);
            let text = Rect::new(
                text_x,
                y,
                x.saturating_sub(text_x + u16::from(cells > 0)),
                1,
            );
            match (entry, state) {
                (DomainEntry::Add, DomainRow::Idle) if writable => {
                    self.add(Control::SettingsDomainAdd, Rect::new(rows.x, y, 5, 1));
                }
                (DomainEntry::Domain(index), DomainRow::Idle) => {
                    if writable {
                        self.add(
                            Control::SettingsDomainRemove(index),
                            Rect::new(rows.x, y, 5, 1),
                        );
                    }
                    self.add(Control::SettingsDomainRow(index), text);
                }
                (DomainEntry::Domain(index), DomainRow::Confirm) => {
                    self.add(Control::SettingsDomainRow(index), text);
                }
                (_, DomainRow::Field(_)) => self.add(Control::SettingsField, text),
                _ => {}
            }
            for button in buttons {
                let width = button.label().width() as u16 + 2;
                self.add(Control::SettingsButton(button), Rect::new(x, y, width, 1));
                x += width + 1;
            }
        }
    }

    /// Lay out the sidebar: one row per section, with the active section's
    /// groups listed directly below it when they fit there.
    ///
    /// Groups of the last section (Keyboard Shortcuts) fill the remaining
    /// rows and scroll to keep the active group visible. Groups of an
    /// earlier section (Remote) take one row each and push the following
    /// sections down.
    fn add_settings_sidebar(&mut self, overlay: Rect, draft: &settings_ui::Draft) {
        let bottom = overlay.bottom() - 2;
        let mut y = overlay.y + 1;
        for section in settings_ui::Section::ALL {
            let width = section.label(false).width() as u16 + 2;
            self.add(
                Control::SettingsSection(section),
                Rect::new(overlay.x + 1, y, width, 1),
            );
            y += 1;
            let Some(active) = draft.group().filter(|group| group.section() == section) else {
                continue;
            };
            if settings_groups_inline(overlay, section) {
                continue;
            }
            let groups = settings_ui::Group::of(section);
            let rows = if section == *settings_ui::Section::ALL.last().expect("sections") {
                bottom.saturating_sub(y)
            } else {
                groups.len() as u16
            };
            let index = groups
                .iter()
                .position(|group| *group == active)
                .unwrap_or(0);
            let start = list_start(index, rows);
            for group in groups.into_iter().skip(start).take(usize::from(rows)) {
                let control = Control::SettingsGroup(group);
                let width = control.label().width() as u16 + 2;
                self.add(control, Rect::new(overlay.x + 2, y, width, 1));
                y += 1;
            }
        }
    }

    /// Lay out the `‹ group ›` selector at the top of the body, used when the
    /// sidebar has no room for the active section's groups.
    fn add_group_selector(&mut self, body: Rect, group: settings_ui::Group) {
        let mut x = body.x;
        let group_width = settings_ui::Group::of(group.section())
            .into_iter()
            .map(|group| group.label().width() as u16 + 2)
            .max()
            .expect("a section with groups has at least one");
        for control in [
            Control::SettingsGroupStep(false),
            Control::SettingsGroup(group),
            Control::SettingsGroupStep(true),
        ] {
            let width = match control {
                Control::SettingsGroup(_) => group_width,
                _ => control.label().width() as u16 + 2,
            };
            self.add(control, Rect::new(x, body.y, width, 1));
            x += width + 1;
        }
    }

    /// Right-align the header buttons, adding their targets in display order.
    ///
    /// The session button carries the active session's name. It shrinks, down
    /// to one name cell and an ellipsis, so the tab strip keeps
    /// `MIN_TAB_STRIP_WIDTH` cells.
    fn add_workspace_buttons(&mut self, app: Option<&AppState>) {
        let mut buttons: Vec<(Control, u16)> = WORKSPACE_BUTTONS[1..]
            .iter()
            .map(|&control| (control, control.label().width() as u16 + 2))
            .collect();
        if let Some((app, session)) = app.and_then(|app| Some((app, app.screen.session.as_ref()?)))
        {
            let others = buttons
                .iter()
                .map(|(_, width)| width + BUTTON_GAP)
                .sum::<u16>();
            let room = self.area.width.saturating_sub(others + MIN_TAB_STRIP_WIDTH);
            // Size the button from the label it will show, so the gap stays one cell.
            let label = session_label(app, session, room.saturating_sub(2).max(2));
            buttons.insert(0, (Control::Sessions, label.width() as u16 + 2));
        }
        let mut right = self.area.right();
        let start = self.targets.len();
        for &(control, width) in buttons.iter().rev() {
            let x = right.saturating_sub(width);
            self.add(control, Rect::new(x, self.area.y, width, 1));
            right = x.saturating_sub(BUTTON_GAP);
        }
        self.targets[start..].reverse();
    }

    /// Add a dialog's bottom buttons and record how many rows they use.
    ///
    /// See [`dialog_buttons`] for the placement. Targets are added in focus
    /// order: `dismiss` first, then `group` left to right.
    fn add_dialog_buttons(
        &mut self,
        overlay: Rect,
        dismiss: Option<Control>,
        group: &[(Control, u16)],
    ) -> u16 {
        let inner = Rect::new(overlay.x + 1, overlay.y, overlay.width - 2, overlay.height);
        let dismiss = dismiss.map(|control| (control, control.label().width() as u16 + 2));
        let (targets, rows) = dialog_buttons(inner, overlay.bottom() - 2, dismiss, group);
        for (control, area) in targets {
            self.add(control, area);
        }
        self.dialog_button_rows = rows;
        rows
    }

    pub fn list_rows(&self) -> u16 {
        self.list_rows
    }

    /// The Go To box: three rows at the bottom right of the document area,
    /// bottom border just above the status rule. Find's width rule with a
    /// 42-cell cap, widened up to the window to fit the title.
    fn go_to_rect(&self, lines: Option<u64>) -> Rect {
        let content = self.content();
        let mut width = content.width.max(40).min(self.area.width).min(42);
        let needed = go_to_title(lines, u16::MAX).width() as u16 + GO_TO_CANCEL.width() as u16 + 2;
        if needed > width {
            width = needed.min(self.area.width);
        }
        let bottom = self.lower_rule().y;
        Rect::new(
            self.area.right() - width,
            bottom.saturating_sub(3).max(self.upper_rule().bottom()),
            width,
            3.min(bottom.saturating_sub(self.upper_rule().bottom())),
        )
    }

    /// Center an overlay entirely within a supported terminal geometry.
    fn overlay_rect(&self, max_width: u16, max_height: u16) -> Rect {
        let width = self.area.width.min(max_width).saturating_sub(4);
        let height = self.area.height.min(max_height).saturating_sub(2);
        Rect::new(
            self.area.x + (self.area.width - width) / 2,
            self.area.y + (self.area.height - height) / 2,
            width,
            height,
        )
    }
    /// Admit only nonempty visible controls.
    fn add(&mut self, control: Control, area: Rect) {
        if area.width > 0
            && area.height > 0
            && area.right() <= self.area.right()
            && area.bottom() <= self.area.bottom()
        {
            self.targets.push(Target { control, area });
        }
    }
    /// Report the scroll column under a pointer inside the Actions pane.
    pub(crate) fn menu_column(&self, x: u16, y: u16) -> Option<bool> {
        let (categories, commands) = menu_columns(self.overlay?);
        if categories.contains((x, y).into()) {
            Some(false)
        } else {
            commands.contains((x, y).into()).then_some(true)
        }
    }

    /// Test whether a focus target exists in this frame.
    pub fn contains(&self, control: Control) -> bool {
        self.target_area(control).is_some()
    }

    /// Geometry shared by painting and pointer placement inside a control.
    pub(crate) fn target_area(&self, control: Control) -> Option<Rect> {
        self.targets
            .iter()
            .find(|target| target.control == control)
            .map(|target| target.area)
    }
    /// Exclusive right/bottom boundaries; later targets are on top.
    pub fn hit(&self, x: u16, y: u16) -> Option<Control> {
        self.targets
            .iter()
            .rev()
            .find(|t| x >= t.area.x && x < t.area.right() && y >= t.area.y && y < t.area.bottom())
            .map(|t| t.control)
    }
    /// Cycle through only the currently visible interaction surface.
    pub fn next(&self, current: Option<Control>, backwards: bool) -> Option<Control> {
        self.next_when(current, backwards, |control| {
            !matches!(
                control,
                Control::PickerRow(_)
                    | Control::ServerRow(_)
                    | Control::TabsRow(_)
                    | Control::SessionRow(_)
                    | Control::SessionReconnect(_)
                    | Control::GroupRow(_)
                    | Control::GroupNew
                    | Control::GroupName
                    | Control::RecoveryRow(_)
                    | Control::NotSavedRow(_)
                    | Control::SearchSurface
                    | Control::Search(
                        crate::app::search::CLOSE
                            | crate::app::search::MINIMIZE
                            | crate::app::search::RESTORE
                    )
                    | Control::SearchResult(_)
                    | Control::TabDivider
                    | Control::PinDivider
                    | Control::FolderOptions
                    | Control::FolderCollapse
                    | Control::FolderExpand
                    | Control::FolderAction(_)
                    | Control::FolderRetry
                    | Control::FolderTree
                    | Control::FolderRow(_)
                    | Control::FolderDivider
            )
        })
    }

    /// In the Sessions pane, where only the button of the highlighted `row`
    /// takes part.
    pub(crate) fn next_in_sessions(
        &self,
        current: Option<Control>,
        backwards: bool,
        row: Option<crate::recovery::Id>,
    ) -> Option<Control> {
        self.next_when(current, backwards, |control| match control {
            Control::SessionReconnect(id) => Some(id) == row,
            Control::SessionRow(_) => false,
            _ => true,
        })
    }

    /// Treat the selected Settings section and row as roving focus groups.
    pub(crate) fn next_setting(
        &self,
        current: Option<Control>,
        backwards: bool,
        draft: &settings_ui::Draft,
    ) -> Option<Control> {
        let (section, group, row) = (draft.section(), draft.group(), draft.focus());
        let (selected, domain) = (draft.selected(), draft.domain_cursor());
        self.next_when(current, backwards, |control| match control {
            Control::SettingsSection(active) => active == section,
            Control::SettingsGroup(active) => Some(active) == group,
            Control::SettingsGroupStep(_)
            | Control::SettingsFindRowsStep(_)
            | Control::SettingsSectionStep(_) => false,
            Control::SettingsField | Control::SettingsRow(_) => control == row,
            Control::SettingsUnitButton(index) => index == selected,
            // Tab visits the cursor row's `[ + ]`/`[ - ]` and text, not every row.
            Control::SettingsDomainAdd => domain == 0,
            Control::SettingsDomainRemove(index) | Control::SettingsDomainRow(index) => {
                index + 1 == domain
            }
            Control::SettingsSsh(spot) | Control::SettingsSshRemove(spot) => {
                spot == draft.ssh_cursor()
            }
            _ => true,
        })
    }

    fn next_when(
        &self,
        current: Option<Control>,
        backwards: bool,
        visible: impl Fn(Control) -> bool,
    ) -> Option<Control> {
        let controls: Vec<_> = self.targets.iter().filter(|t| visible(t.control)).collect();
        let count = controls.len();
        if count == 0 {
            return None;
        }
        let index = controls.iter().position(|t| Some(t.control) == current);
        let next = match index {
            None => {
                if backwards {
                    count - 1
                } else {
                    0
                }
            }
            Some(i) => {
                if backwards {
                    (i + count - 1) % count
                } else {
                    (i + 1) % count
                }
            }
        };
        Some(controls[next].control)
    }
}
/// Use a sidebar when there is room for the full section labels and values.
pub(crate) const SETTINGS_SPLIT_WIDTH: u16 = 64;

/// Whether Settings uses the one-row section header instead of the sidebar.
///
/// The sidebar needs the split width and one row per section inside the border.
pub(crate) fn settings_compact(overlay: Rect) -> bool {
    overlay.width < SETTINGS_SPLIT_WIDTH
        || overlay.height < settings_ui::Section::ALL.len() as u16 + 2
}

/// Sections shown in the compact header, the cells between them, and
/// whether `‹`/`›` arrows frame them.
///
/// Every label is shown when they fit with one-cell gaps, or else with none.
/// Otherwise the window is the first that fits between the arrows and
/// includes `active`, so the header only scrolls as far as it must.
fn settings_header(
    overlay: Rect,
    active: settings_ui::Section,
) -> (std::ops::Range<usize>, u16, bool) {
    let widths: Vec<u16> = settings_ui::Section::ALL
        .iter()
        .map(|section| section.label(true).width() as u16 + 2)
        .collect();
    let count = widths.len();
    let room = overlay.width.saturating_sub(2);
    let labels: u16 = widths.iter().sum();
    if labels + count as u16 - 1 <= room {
        return (0..count, 1, false);
    }
    if labels <= room {
        return (0..count, 0, false);
    }
    // One arrow and one gap on each side.
    let room = room.saturating_sub(4);
    let end_from = |start: usize| {
        let mut used = 0;
        let mut end = start;
        while end < count && used + widths[end] + u16::from(end > start) <= room {
            used += widths[end] + u16::from(end > start);
            end += 1;
        }
        end.max(start + 1)
    };
    let active = active as usize;
    let start = (0..=active)
        .find(|&start| end_from(start) > active)
        .unwrap_or(active);
    (start..end_from(start), 1, true)
}

/// Whether `section`'s groups use the `‹ group ›` selector in the body
/// rather than sidebar rows.
///
/// The sidebar needs every section, the groups' rows, and the border and
/// footer. The last section's groups scroll, so one row is enough for them;
/// an earlier section's groups need a row each.
pub(crate) fn settings_groups_inline(overlay: Rect, section: settings_ui::Section) -> bool {
    let groups = if section == *settings_ui::Section::ALL.last().expect("sections") {
        1
    } else {
        settings_ui::Group::of(section).len() as u16
    };
    overlay.width < SETTINGS_SPLIT_WIDTH
        || overlay.height < settings_ui::Section::ALL.len() as u16 + groups + 3
}

/// Rows the inline group selector takes at the top of the body: 1 or 0.
///
/// A page with a Back button has none: its title names the page, and at the
/// minimum size the rows are needed for its content and that button.
fn settings_selector_rows(overlay: Rect, draft: &settings_ui::Draft) -> u16 {
    u16::from(
        !draft.has_back()
            && draft
                .group()
                .is_some_and(|group| settings_groups_inline(overlay, group.section())),
    )
}

/// Content geometry shared by settings fields, hit targets, and informational text.
fn settings_body(overlay: Rect, draft: &settings_ui::Draft) -> Rect {
    let (sidebar, header) = if draft.show_sections() {
        if settings_compact(overlay) {
            (0, 1)
        } else {
            (22, 0)
        }
    } else {
        (0, 0)
    };
    Rect::new(
        overlay.x + 1 + sidebar,
        overlay.y + 1 + header,
        overlay.width - 2 - sidebar,
        overlay.height - 3 - header,
    )
}

/// Leave room for one shortcut below the group selector and headings at 40×8.
fn settings_utilities(overlay: Rect, draft: &settings_ui::Draft) -> bool {
    draft.show_utilities()
        && if !settings_compact(overlay) {
            // At minimum height the last section shares the action row.
            overlay.height > settings_ui::Section::ALL.len() as u16 + 2
        } else {
            // The shortcut list needs its group selector and column
            // headings; other sections keep their utilities at 40×8.
            draft.shortcut_group().is_none() || overlay.height > 7
        }
}

/// Account for group selectors, column headings, and any utility row.
fn settings_entries_area(
    overlay: Rect,
    body: Rect,
    draft: &settings_ui::Draft,
    writable: bool,
) -> Rect {
    let compact = settings_compact(overlay);
    let before = settings_selector_rows(overlay, draft)
        + if draft.shortcut_group().is_some() {
            // Column headings.
            1
        } else {
            // A field's range hint, or the domain list's explanation, takes a
            // row. SSH pages have theirs among their rows.
            let hint = draft.inline_field().is_some() || draft.domains_page();
            u16::from(hint && !draft.ssh_shown())
        };
    let buttons = writable || draft.has_back();
    let after = u16::from(compact && buttons && settings_utilities(overlay, draft));
    Rect::new(
        body.x,
        body.y + before,
        body.width,
        body.height.saturating_sub(before + after),
    )
}

/// Split shortcut cells at the same position used by their headings.
fn shortcut_columns(row: Rect) -> (Rect, Rect) {
    let command = (row.width / 2).min(36);
    (
        Rect::new(row.x, row.y, command, 1),
        Rect::new(row.x + command + 1, row.y, row.width - command - 1, 1),
    )
}

/// Reserve a divider and a full-width command label below the scrollable columns.
fn menu_columns(overlay: Rect) -> (Rect, Rect) {
    let width = if overlay.width < 56 { 13 } else { 18 };
    let height = overlay.height - 3;
    let x = overlay.x + 1;
    let y = overlay.y + 1;
    (
        Rect::new(x, y, width, height),
        Rect::new(x + width + 1, y, overlay.width - width - 3, height),
    )
}

/// Place a dialog's bottom buttons within `inner`'s columns.
///
/// `dismiss` (Back or Cancel) sits at the left edge of the `bottom` row. The
/// `group` is right-aligned in the given order beside it. A group that does
/// not fit there moves whole to the row above when it fits on one row.
/// Otherwise its trailing buttons share the bottom row and the rest wrap
/// right-aligned onto the rows above. Returns the targets in focus order
/// (dismiss, then the group in order) and the number of rows used.
fn dialog_buttons(
    inner: Rect,
    bottom: u16,
    dismiss: Option<(Control, u16)>,
    group: &[(Control, u16)],
) -> (Vec<(Control, Rect)>, u16) {
    // Fill rows from the bottom so the fewest rows are used.
    let span = |buttons: &[(Control, u16)]| {
        buttons
            .iter()
            .map(|(_, width)| width + BUTTON_GAP)
            .sum::<u16>()
            .saturating_sub(BUTTON_GAP)
    };
    let beside = inner
        .width
        .saturating_sub(dismiss.map_or(0, |(_, width)| width + BUTTON_GAP));
    let whole_above = dismiss.is_some() && span(group) > beside && span(group) <= inner.width;
    let mut rows: Vec<Vec<(Control, u16)>> = vec![Vec::new()];
    if whole_above {
        rows.push(Vec::new());
    }
    let mut capacity = if whole_above { inner.width } else { beside };
    let mut used = 0;
    for &(control, width) in group.iter().rev() {
        let needed = width + if used == 0 { 0 } else { BUTTON_GAP };
        if used > 0 && used + needed > capacity {
            rows.push(Vec::new());
            capacity = inner.width;
            used = 0;
        }
        used += width + if used == 0 { 0 } else { BUTTON_GAP };
        rows.last_mut()
            .expect("current row")
            .insert(0, (control, width));
    }
    let mut placed = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let y = bottom.saturating_sub(index as u16);
        let width: u16 = row.iter().map(|(_, width)| width + BUTTON_GAP).sum();
        let mut x = inner
            .right()
            .saturating_sub(width.saturating_sub(BUTTON_GAP));
        for &(control, width) in row {
            placed.push((control, Rect::new(x, y, width, 1)));
            x += width + BUTTON_GAP;
        }
    }
    // Rows were placed bottom first; report the group in its own order.
    placed.sort_by_key(|(control, _)| {
        group
            .iter()
            .position(|(candidate, _)| candidate == control)
            .unwrap_or(usize::MAX)
    });
    let mut targets: Vec<_> = dismiss
        .map(|(control, width)| (control, Rect::new(inner.x, bottom, width, 1)))
        .into_iter()
        .collect();
    targets.extend(placed);
    (targets, rows.len() as u16)
}

/// The short label that a button takes where there is little room, if it has
/// one.
fn compact_label(control: Control) -> Option<&'static str> {
    match control {
        Control::PickerChange => Some("Back"),
        Control::SessionClose => Some("Close"),
        Control::OpenSavedVersion => Some("Open Saved"),
        _ => None,
    }
}

/// Width of a button using its compact label, if it has one.
fn compact_width(control: Control, width: u16) -> u16 {
    compact_label(control).map_or(width, |label| label.width() as u16 + 2)
}

/// After a folder session's name, show its folder dimmed, or in red with a
/// `!` the reason it cannot be used. Clipped with `…` to the row.
fn render_session_folder(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    label_width: u16,
    row: &crate::editor::shared::SessionRow,
) {
    let Some(folder) = &row.folder else {
        return;
    };
    let (text, style) = match &row.folder_error {
        Some(error) => (
            format!("! {}", safe(error)),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        None => (
            safe(&folder.to_string_lossy()),
            Style::default().add_modifier(Modifier::DIM),
        ),
    };
    render_beside(buffer, area, label_width, &text, style);
}

/// Show `text` after a session's name. Clipped with `…` to the row.
fn render_beside(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    label_width: u16,
    text: &str,
    style: Style,
) {
    let start = label_width.saturating_add(2);
    let Some(cells) = area.width.checked_sub(start).filter(|&cells| cells > 0) else {
        return;
    };
    let text = fit_cells(&safe(text), cells);
    buffer.set_stringn(area.x + start, area.y, &text, usize::from(cells), style);
}

/// The name of the session on screen for its button, in `cells` cells.
fn session_label(
    app: &AppState,
    session: &crate::editor::shared::SessionRow,
    cells: u16,
) -> String {
    session_standing(app, session, cells, SESSION_LABEL_MAX)
}

/// The name of the session on screen in `cells` cells, with how its connection
/// stands. The name has at most `most` cells, and gives way to that.
fn session_standing(
    app: &AppState,
    session: &crate::editor::shared::SessionRow,
    cells: u16,
    most: u16,
) -> String {
    let word = app.session_absence();
    let word = word.map_or_else(String::new, |absence| format!(" ({})", absence.word()));
    let room = cells.saturating_sub(word.width() as u16);
    if !word.is_empty() && room < 4 {
        return fit_cells(&(safe(&session.label) + &word), cells.min(most));
    }
    session_name(session, room.min(most)) + &word
}

/// The name of a session in `cells` cells. When it is on a server, the start of
/// the name gives way first, because the user has to see on which.
fn session_name(session: &crate::editor::shared::SessionRow, cells: u16) -> String {
    let label = safe(&session.label);
    let server = session.server.as_ref().and_then(|_| {
        let at = label.rfind(crate::recovery::catalog::registry::SERVER_FOLLOWS)?;
        (cells >= 2 * SESSION_NAME_START).then(|| label.split_at(at))
    });
    let Some((name, server)) = server else {
        return fit_cells(&label, cells);
    };
    let start = (name.width() as u16).min(SESSION_NAME_START);
    let end = (server.width() as u16).min(cells - start);
    fit_cells(name, cells - end) + &fit_cells(server, end)
}

/// A row of the Sessions pane in `cells` cells: `name`, and then `state`, which
/// stays whole as long as enough of the name does.
fn session_row(name: &str, state: &str, cells: u16) -> String {
    let room = cells.saturating_sub(state.width() as u16);
    if room < SESSION_ROW_NAME {
        return fit_cells(&format!("{name}{state}"), cells);
    }
    fit_cells(name, room) + state
}

/// Where the Sessions pane says that `row` is not connected, and what it says
/// there. It is the same column for every such row, and what matters less gives
/// way to the name.
fn state_column(
    app: &AppState,
    layout: &LayoutSnapshot,
    dialog: &crate::app::sessions::Dialog,
    row: &crate::editor::shared::SessionRow,
) -> Option<(u16, String)> {
    let button = |row: &crate::editor::shared::SessionRow| {
        layout.target_area(Control::SessionReconnect(row.id))
    };
    let start = layout.target_area(Control::SessionRow(row.id))?.x;
    let end = button(row)?.x.checked_sub(3)?;
    let fits = |x: &u16| *x >= start + SESSION_ROW_NAME + 3;
    let absence = app.absence(row).filter(|_| row.waits)?;
    let shown = dialog
        .rows
        .iter()
        .filter(|row| row.waits && button(row).is_some());
    let widest = shown.filter_map(|row| Some(app.absence(row)?.text().width() as u16));
    let column = end.checked_sub(widest.max()?).filter(fits);
    if let Some(x) = column {
        return Some((x, absence.text()));
    }
    let word = absence.word();
    let x = (end + 2).checked_sub(word.width() as u16).filter(fits)?;
    Some((x, word.to_owned()))
}

/// The sessions in the pane that offer Reconnect.
fn reconnect_rows(
    app: &AppState,
    dialog: &crate::app::sessions::Dialog,
) -> impl Iterator<Item = crate::recovery::Id> {
    let is_offered = !dialog.choosing() && !dialog.loading;
    let rows = dialog.rows.iter();
    let rows = rows.filter(move |row| is_offered && app.absence(row).is_some());
    rows.map(|row| row.id)
}

/// Whether the question about unsaved changes offers Save. To quit, nobody can
/// wait for a server that is away.
fn may_save(app: &AppState, after: After) -> bool {
    let tab = after.target().or(app.screen.tab);
    app.stream_confirmation.is_none() && !(after.quits() && app.unconnected_server(tab).is_some())
}

/// What the question about unsaved changes says of the button that settles all
/// files of a session at once, and the same where that has no room.
fn settles_all(unsaved: &crate::editor::Unsaved, keeps: bool) -> (String, String) {
    let label = safe(&unsaved.label);
    let count = crate::app::save_all::count_of(unsaved.files, "unsaved file", "unsaved files");
    if keeps {
        (
            format!("Keep All does so for the {count} in {label}."),
            format!("Keep All keeps {count}."),
        )
    } else {
        (
            format!("Save All saves the {count} in {label}."),
            format!("Save All saves {count}."),
        )
    }
}

/// Whether the buttons of the question about unsaved changes need two rows.
fn confirm_buttons_wrap(buttons: crate::editor::Buttons, overlay: Rect) -> bool {
    buttons.for_all && overlay.width < if buttons.to_keep { 48 } else { 43 }
}

/// Whether the buttons of a save conflict need two rows.
fn conflict_buttons_wrap(overlay: Rect, may_overwrite: bool) -> bool {
    overlay.width < if may_overwrite { 63 } else { 48 }
}

/// Whether the buttons of the question about kept edits need two rows.
fn kept_buttons_wrap(app: &AppState, dialog: &crate::app::kept::Dialog, overlay: Rect) -> bool {
    app.may_copy_kept(dialog) && overlay.width < button(Control::SaveKeptCopy).1 + 25
}

/// Lines from elsewhere as they can be shown.
fn safe_lines<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let lines: Vec<_> = lines.map(safe).collect();
    lines.join("\n")
}

/// How many rows `text` takes when it wraps in `cells` cells.
fn wrapped_rows(text: &str, cells: u16) -> usize {
    let text = Paragraph::new(text).wrap(Wrap { trim: false });
    text.line_count(cells)
}

/// Fit `text`, wrapped in `cells` cells, into `rows` rows, replacing its tail
/// with `…` when it needs more.
fn fit_rows(text: &str, cells: u16, rows: u16) -> String {
    let fits = |text: &str| wrapped_rows(text, cells) <= usize::from(rows);
    if fits(text) {
        return text.to_owned();
    }
    let cut = |end: usize| format!("{}…", &text[..end]);
    let ends: Vec<_> = text.grapheme_indices(true).map(|(at, _)| at).collect();
    let fitting = ends.partition_point(|end| fits(&cut(*end)));
    cut(fitting.checked_sub(1).map_or(0, |last| ends[last]))
}

/// Open mode's folder button label, then its compact forms for narrow dialogs.
const PICKER_OPEN_FOLDER_LABELS: [&str; 3] = ["Open Folder", "Folder", "Dir"];
const FOLLOW_REMOTE_TITLE: &str = " Follow Remote File ";
const PICKER_OPEN_FOLDER: &str = PICKER_OPEN_FOLDER_LABELS[0];

/// Button width for a label: the text plus its two bracket cells.
fn button(control: Control) -> (Control, u16) {
    (control, control.label().width() as u16 + 2)
}

/// Bring the buttons of a file dialog into one row of `width` cells, as a second
/// one would cover the path. Open Folder is shortened first (`[Folder]`, then
/// `[Dir]`), and then Change. In the smallest window even that can be too much
/// with the buttons for the pages, and what can be done in another way goes.
fn fit_picker_buttons(
    up: &mut Option<(Control, u16)>,
    group: &mut Vec<(Control, u16)>,
    width: u16,
) {
    let is_wide = |up: &Option<_>, group: &[(Control, u16)]| {
        let buttons = up.iter().chain(group);
        buttons.map(|(_, cells)| cells + BUTTON_GAP).sum::<u16>() > width + BUTTON_GAP
    };
    let place = |group: &[(Control, u16)], wanted| {
        let mut buttons = group.iter();
        buttons.position(|(control, _)| *control == wanted)
    };
    if let Some(folder) = place(group, Control::PickerOpenFolder) {
        for label in PICKER_OPEN_FOLDER_LABELS {
            group[folder].1 = label.width() as u16 + 2;
            if !is_wide(up, group) {
                return;
            }
        }
    }
    if let Some(change) = place(group, Control::PickerChange)
        && is_wide(up, group)
    {
        group[change].1 = compact_width(Control::PickerChange, group[change].1);
    }
    if is_wide(up, group) {
        group.retain(|(control, _)| *control != Control::PickerOpenFolder);
    }
    if is_wide(up, group) {
        *up = None;
    }
}

/// Fit `text` into `cells`, replacing its tail with `…` when it is too wide.
pub(crate) fn fit_cells(text: &str, cells: u16) -> String {
    let cells = usize::from(cells);
    if text.width() <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    let mut fitted = String::new();
    for grapheme in text.graphemes(true) {
        if fitted.width() + grapheme.width() + 1 > cells {
            break;
        }
        fitted.push_str(grapheme);
    }
    fitted.push('…');
    fitted
}

fn list_start(highlight: usize, rows: u16) -> usize {
    highlight.saturating_sub(rows.saturating_sub(1) as usize)
}

/// A tab's markers and name, as the tab strip and the Tabs pane show them.
fn tab_text(tab: &TabSummary) -> String {
    let remote = tab
        .stream
        .as_ref()
        .is_some_and(|stream| stream.remote.is_some());
    let progress = if tab.waiting {
        "…"
    } else if tab.loading {
        "↓"
    } else if tab.saving {
        "↑"
    } else if tab.queued_save {
        "⇡"
    } else {
        ""
    };
    let text = format!(
        "{}{}{}{progress} {}{}",
        if remote { "@" } else { "" },
        if tab.modified { "*" } else { "" },
        if tab.attention { "!" } else { "" },
        if tab.scratch { "~" } else { "" },
        tab.label
    );
    text.trim_start().to_owned()
}

/// One numbered row of the line-number gutter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GutterRow {
    /// A zero-based line, shown as its one-based number.
    Line(u64),
    /// The caret's zero-based line; left-aligned when numbering is relative.
    Caret(u64, bool),
    /// A distance from the caret's line, in Relative numbering.
    Distance(u64),
}

/// Dim numbers in the theme's own text color, so the gutter reads fainter
/// than the text on any theme and under `NO_COLOR`.
const GUTTER_STYLE: Style = Style::new().add_modifier(Modifier::DIM);
/// The caret's line number: bold and not dim.
const GUTTER_CARET_STYLE: Style = Style::new().add_modifier(Modifier::BOLD);

/// Draw the line-number gutter, `gutter` cells wide at the left of `area`:
/// one row per entry of `rows`, then blank rows. Each number fills all but
/// the last cell, which stays blank before the text.
fn render_gutter(frame: &mut Frame<'_>, area: Rect, gutter: u16, rows: &[GutterRow]) {
    let digits = usize::from(gutter.saturating_sub(1));
    for y in 0..area.height {
        let (text, style) = match rows.get(usize::from(y)) {
            Some(GutterRow::Line(line)) => (format!("{:>digits$} ", line + 1), GUTTER_STYLE),
            Some(GutterRow::Caret(line, false)) => {
                (format!("{:>digits$} ", line + 1), GUTTER_CARET_STYLE)
            }
            Some(GutterRow::Caret(line, true)) => {
                (format!("{:<digits$} ", line + 1), GUTTER_CARET_STYLE)
            }
            Some(GutterRow::Distance(distance)) => (format!("{distance:>digits$} "), GUTTER_STYLE),
            None => (" ".repeat(usize::from(gutter)), Style::new()),
        };
        frame
            .buffer_mut()
            .set_stringn(area.x, area.y + y, &text, usize::from(gutter), style);
    }
}

/// Render a prepared view without performing text reads or recomputing Unicode boundaries.
pub(crate) fn render(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot) {
    render_workspace(frame, app, layout.surface());
    frame
        .buffer_mut()
        .set_style(layout.status_row(), STATUS_BAR_STYLE);
    let question = layout.question.as_ref();
    if let Some(Modal::TabMenu(menu)) = &app.modal {
        let covered = layout.under.as_deref().filter(|_| question.is_some());
        tab_menu::render(frame, app, covered.unwrap_or(layout), menu);
    }
    if let Some(place) = question {
        question::render(frame, app, layout, place);
    }
}

/// Paint workspace surfaces and controls before applying the full status row colors.
fn render_workspace(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot) {
    let area = layout.area;
    if layout.too_small() {
        let context = app.key_context();
        let (context, command) = if context.has_global() {
            (Context::Global, Command::Quit)
        } else {
            (context, Command::Cancel)
        };
        let hint = app.settings.applied.map.portable_hint(context, command);
        let text = if app.settings.starting {
            "Escape uses defaults".to_owned()
        } else if matches!(app.surface(), Some(Modal::Settings))
            && app
                .settings_ui
                .as_ref()
                .is_some_and(|draft| draft.capturing())
        {
            format!("{hint} exit capture")
        } else {
            format!("{hint} {}", command.label())
        };
        let message = if area.height > 1 {
            format!("Resize to 40x8\n{text}")
        } else {
            format!("{text} | Resize to 40x8")
        };
        frame.render_widget(Paragraph::new(message), area);
        return;
    }
    let content = layout.content();
    for row in [layout.upper_rule(), layout.lower_rule()] {
        frame.render_widget(
            Block::new().borders(Borders::TOP).style(STATUS_BAR_STYLE),
            row,
        );
    }
    strip::render_rules(frame, layout);
    // The live-tab buttons are drawn over the rule, which shows between them.
    if app.screen.tabs.is_empty()
        && let Some(button) = layout
            .target_area(Control::Sessions)
            .or_else(|| layout.target_area(Control::Tabs))
    {
        frame.render_widget(
            Paragraph::new(if app.screen.loading {
                "Preparing document"
            } else {
                "No open tabs"
            }),
            Rect::new(area.x, area.y, button.x - area.x, 1),
        );
    }
    if app.switching.is_some() {
        frame.render_widget(
            Paragraph::new("Preparing tab view"),
            Rect::new(content.x, content.y, content.width, 1),
        );
    } else if let Some(page) = &app.screen.unconnected {
        unconnected::render(frame, page, content);
    } else if let Some(preview) = &app.screen.preview {
        let lines = preview.lines().take(usize::from(content.height));
        // The preview starts at the file's first line: number its rows too,
        // so the text does not jump when loading finishes.
        let gutter = crate::text::gutter_width(
            lines.clone().count() as u64,
            content.width,
            app.line_numbers_shown(),
        );
        let text_area = Rect::new(
            content.x + gutter,
            content.y,
            content.width - gutter,
            content.height,
        );
        let visible = lines
            .map(|line| {
                safe(
                    &line
                        .chars()
                        .take(usize::from(text_area.width))
                        .collect::<String>(),
                )
            })
            .collect::<Vec<_>>();
        if gutter > 0 {
            let numbers = (0..visible.len() as u64)
                .map(GutterRow::Line)
                .collect::<Vec<_>>();
            render_gutter(frame, content, gutter, &numbers);
        }
        frame.render_widget(Paragraph::new(visible.join("\n")), text_area);
    } else if let Some(view) = &app.screen.view {
        let gutter = view.gutter.min(content.width);
        if gutter > 0 {
            let caret_line = view.line;
            let relative =
                app.settings.applied.values.line_number_style() == LineNumberStyle::Relative;
            let numbers = (view.top..view.top + view.rows.len() as u64)
                .take(usize::from(content.height))
                .map(|line| {
                    if line == caret_line {
                        GutterRow::Caret(line, relative)
                    } else if relative {
                        GutterRow::Distance(line.abs_diff(caret_line))
                    } else {
                        GutterRow::Line(line)
                    }
                })
                .collect::<Vec<_>>();
            render_gutter(frame, content, gutter, &numbers);
        }
        // Text, decorations and the caret use the columns right of the gutter.
        let content = Rect::new(
            content.x + gutter,
            content.y,
            content.width - gutter,
            content.height,
        );
        let selection = app.screen.position.selection();
        let syntax = app
            .screen
            .tab
            .zip(app.screen.document)
            .and_then(|(tab, document)| {
                app.screen.syntax_projection.as_ref().filter(|projection| {
                    projection.key == ViewKey::new(tab, document, view)
                        && view.generation == layout.document_generation
                })
            });
        for (y, row) in view
            .rows
            .iter()
            .take(usize::from(content.height))
            .enumerate()
        {
            for glyph in &row.spans {
                let start = glyph.column.max(view.left);
                let end = (glyph.column + glyph.width).min(view.left + u64::from(content.width));
                if end <= start {
                    continue;
                }
                let x = content.x + (start - view.left) as u16;
                let width = (end - start) as u16;
                let cells = Rect::new(x, content.y + y as u16, width, 1);
                if glyph.unit.is_some() {
                    render_run(frame, glyph, &selection, start, cells);
                } else {
                    let selected =
                        glyph.bytes.start < selection.end && glyph.bytes.end > selection.start;
                    let clipped = glyph.column < view.left
                        || glyph.column + glyph.width > view.left + u64::from(content.width);
                    let text = if clipped {
                        "·".repeat(width as usize)
                    } else {
                        glyph.text.clone()
                    };
                    frame.render_widget(
                        Paragraph::new(text).style(selection_style(selected)),
                        cells,
                    );
                }
                if let Some(syntax) = syntax {
                    paint_syntax(
                        frame,
                        glyph,
                        &selection,
                        &syntax.ranges,
                        app.screen.syntax_palette,
                        start,
                        cells,
                    );
                }
            }
        }
        // The other selections take the selection colors over text and
        // syntax, exactly as the primary's cells were drawn.
        for other in app.screen.extra.iter() {
            let range = other.selection();
            for (x, y) in range_cells(view, content, &range) {
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                    cell.set_style(selection_style(true));
                }
            }
        }
        // Other occurrences of the selected word are underlined, and the
        // one the next Select Next Occurrence would take is also bold.
        // Colors are left alone, so the marks read on any theme.
        for hint in app.screen.hints.iter() {
            let next = app.screen.hint_next.as_ref() == Some(hint);
            for (x, y) in range_cells(view, content, hint) {
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                    cell.modifier.insert(Modifier::UNDERLINED);
                    if next {
                        cell.modifier.insert(Modifier::BOLD);
                    }
                }
            }
        }
        // Paint search decorations from exact logical ranges over the prepared
        // cell map. Grapheme-bisecting matches color the intersecting cells.
        let status = &app.screen.search;
        let ordinary = status.decorated.is_some_and(|(tab, revision, _, _, _)| {
            Some(tab) == app.screen.tab && revision == view.revision
        });
        let current = status
            .current
            .as_ref()
            .filter(|found| Some(found.tab) == app.screen.tab && found.revision == view.revision);
        for (range, selected) in status
            .decorations
            .iter()
            .filter(|_| ordinary)
            .map(|r| (r, false))
            .chain(current.map(|found| (&found.range, true)))
        {
            for (y, row) in view
                .rows
                .iter()
                .take(usize::from(content.height))
                .enumerate()
            {
                for span in &row.spans {
                    if range.start >= span.bytes.end || range.end <= span.bytes.start {
                        continue;
                    }
                    let columns = columns_for_range(span, range);
                    for column in columns.start.max(view.left)
                        ..columns.end.min(view.left + u64::from(content.width))
                    {
                        let style = Style::default()
                            .bg(if selected {
                                Color::Magenta
                            } else {
                                Color::Yellow
                            })
                            .fg(Color::Black);
                        if let Some(cell) = frame.buffer_mut().cell_mut((
                            content.x + (column - view.left) as u16,
                            content.y + y as u16,
                        )) {
                            cell.set_style(style);
                        }
                    }
                }
            }
        }
        // The terminal has one cursor, which the primary caret keeps. Every
        // other caret is its cell in reverse video, over any selection color.
        for other in app.screen.extra.iter() {
            if let Some((x, y)) = caret_cell(view, content, other.caret)
                && let Some(cell) = frame.buffer_mut().cell_mut((x, y))
            {
                cell.set_style(OTHER_CARET_STYLE);
            }
        }
        if !app.help
            && app.modal.is_none()
            && !app.screen.loading
            && !app.pending
            && view.generation == layout.document_generation
            && app.focus == Some(Control::Content)
            && let Some((x, y)) = view.cursor
            && x < content.width
            && y < content.height
            && let cursor = (content.x + x, content.y + y)
            && layout
                .search_bounds()
                .is_none_or(|window| !window.contains(cursor.into()))
        {
            frame.set_cursor_position(cursor);
        }
    }
    folder::render(frame, app, layout);
    render_status_bar(frame, app, layout);
    if let Some(window) = layout.search_bounds() {
        search::render(frame, app, layout, window);
    } else if let Some(bar) = layout.search_bar {
        search::render_bar(frame, app, layout, bar);
    }
    if let Some(overlay) = layout.overlay {
        if matches!(app.surface(), Some(Modal::Settings)) {
            render_settings(frame, app, layout, overlay);
            return;
        }
        clear_box(frame, overlay);
        if let Some(Modal::GoTo(field)) = app.surface() {
            render_go_to(frame, app, layout, overlay, field);
            return;
        }
        if let Some(Modal::GroupChooser(dialog)) = app.surface() {
            groups::render(frame, app, layout, overlay, dialog);
            return;
        }
        if let Some(Modal::RenameGroup(dialog)) = app.surface() {
            groups::render_rename(frame, app, layout, overlay, dialog);
            return;
        }
        if let Some(Modal::Tabs(pane)) = app.surface() {
            tabs::render(frame, app, layout, overlay, pane);
            return;
        }
        let activate = app
            .settings
            .applied
            .map
            .portable_hint(Context::Dialog, Command::Activate);
        let language_title = format!(" Language — {activate} to apply ");
        let theme_title = format!(" Syntax Theme — {activate} to apply ");
        let close_title = match app.surface() {
            Some(Modal::CloseSession(dialog)) => format!(" Close {} ", safe(&dialog.label)),
            _ => String::new(),
        };
        let move_title = match app.surface() {
            Some(Modal::Sessions(dialog)) => move_title(dialog, overlay.width - 2),
            _ => String::new(),
        };
        let title = match app.surface() {
            Some(Modal::Settings) => unreachable!(),
            Some(Modal::ReplaceAll(_)) => " Replace all — confirm scope ",
            Some(Modal::Menu(_)) => " Actions (wheel/arrows) ",
            Some(Modal::Language { .. }) => &language_title,
            Some(Modal::SyntaxTheme { .. }) => &theme_title,
            Some(Modal::Open(dialog)) => match dialog.mode {
                Mode::Open if dialog.remote().is_some() => " Open Remote ",
                Mode::Open => " Open file ",
                Mode::Follow if dialog.remote().is_some() => FOLLOW_REMOTE_TITLE,
                Mode::Follow => " Follow file ",
                Mode::Save => " Save As (new path) ",
                Mode::Export => " Export Retained Copy (new path) ",
                Mode::SaveRemote if app.partial_download() => {
                    " Save partial download as (new path) "
                }
                Mode::SaveRemote => " Save As (new path) ",
                Mode::Copy => " Save Copy to This Computer ",
            },
            Some(Modal::Sessions(d)) if d.moving.is_some() => &move_title,
            Some(Modal::Sessions(d)) if d.closing.is_some() => " Move scratches to ",
            Some(Modal::CloseSession(d))
                if d.stage == crate::app::closing::Stage::ConfirmDiscard =>
            {
                " Discard all scratches? "
            }
            Some(Modal::CloseSession(_)) => &close_title,
            Some(Modal::Sessions(_)) => " Sessions ",
            Some(Modal::SessionName {
                session: Some(_), ..
            }) => " Rename session ",
            Some(Modal::SessionName { session: None, .. }) => " New session ",
            Some(Modal::Recovery(_)) => " Recovery — retained scratches ",
            Some(Modal::DiscardRecovery(..)) => " Discard retained scratch? ",
            Some(
                Modal::GoTo(_)
                | Modal::GroupChooser(_)
                | Modal::RenameGroup(_)
                | Modal::Tabs(_)
                | Modal::TabMenu(_),
            ) => {
                unreachable!("draws its own box")
            }
            Some(Modal::OpenRemote(dialog)) if dialog.follows() => FOLLOW_REMOTE_TITLE,
            Some(Modal::OpenRemote(_)) => " Open Remote ",
            Some(Modal::Confirm(_, Some(_))) => " Destination may have changed ",
            Some(Modal::Confirm(..)) if app.stream_confirmation.is_some() => {
                " Discard stream history "
            }
            Some(Modal::Confirm(..)) => " Unsaved changes ",
            Some(Modal::DiscardKept(dialog)) if app.is_untitled(Some(dialog.tab)) => {
                " Unsaved changes "
            }
            Some(Modal::DiscardKept(_)) => " Kept edits ",
            Some(Modal::NotSaved(_)) => " Not saved ",
            Some(Modal::Details(..)) => " Details ",
            Some(Modal::SearchDetails(_)) => " Search Details ",
            Some(Modal::TabDetails { .. }) => " Tab Details ",
            Some(Modal::About { .. }) => " About ",
            Some(Modal::SettingsDiagnostic { .. }) => " Settings Details ",
            Some(Modal::SaveError(_)) => " Save failed — work retained ",
            Some(Modal::SaveConflict(..)) => " Save conflict — work retained ",
            Some(Modal::ScratchConflict(..)) => " Scratch conflict — work retained ",
            Some(Modal::PersistenceError(_)) => " Scratch persistence failed ",
            Some(Modal::FolderOptions) => " Folder Options ",
            Some(Modal::FolderMenu(_)) => "",
            Some(Modal::FolderDelete(dialog)) => &dialog.title(),
            None => " Help ",
        };
        let mut block = Block::default().title(title).borders(Borders::ALL);
        if matches!(
            app.surface(),
            Some(Modal::Sessions(_) | Modal::SessionName { .. } | Modal::CloseSession(_))
        ) {
            block = block.border_style(Style::default().fg(ACCENT_ORANGE));
        }
        frame.render_widget(block, overlay);
        if let Some(&Modal::Menu(menu)) = app.surface() {
            render_actions(frame, app, layout, overlay, menu);
            return;
        }
        if matches!(app.surface(), Some(Modal::FolderOptions)) {
            folder::render_options(frame, app, layout);
            return;
        }
        if let Some(Modal::FolderMenu(menu)) = app.surface() {
            folder::render_menu(frame, app, layout, menu);
            return;
        }
        let inner = Rect::new(
            overlay.x + 1,
            overlay.y + 1,
            overlay.width - 2,
            overlay.height
                - 3
                - u16::from(
                    matches!(app.surface(), Some(Modal::Confirm(after, _))
                            if confirm_buttons_wrap(app.question_buttons(*after), overlay))
                        || matches!(app.surface(), Some(Modal::SaveConflict(_, _, short))
                            if conflict_buttons_wrap(overlay, short.is_some()))
                        || matches!(app.surface(), Some(Modal::DiscardKept(dialog))
                            if kept_buttons_wrap(app, dialog, overlay))
                        || (matches!(app.surface(), Some(Modal::ScratchConflict(..)))
                            && overlay.width < 64)
                        || matches!(app.surface(), Some(Modal::CloseSession(_))
                            if layout.dialog_button_rows > 1),
                ),
        );
        // The rows of the session list come right after its notice.
        let inner = match layout.notice_rows {
            0 => inner,
            rows => Rect::new(inner.x, inner.y, inner.width, rows),
        };
        let text = match app.surface() {
            Some(Modal::Settings) => unreachable!(),
            Some(Modal::ReplaceAll(request)) => replace_all_text(app, request),
            Some(
                Modal::Menu(_)
                | Modal::Language { .. }
                | Modal::SyntaxTheme { .. }
                | Modal::SearchDetails(_)
                | Modal::GoTo(_)
                | Modal::GroupChooser(_)
                | Modal::RenameGroup(_)
                | Modal::OpenRemote(_)
                | Modal::SessionName { .. }
                | Modal::Open(_)
                | Modal::Tabs(_)
                | Modal::FolderOptions
                | Modal::FolderMenu(_)
                | Modal::TabMenu(_),
            ) => String::new(),
            Some(Modal::Sessions(dialog)) => {
                let notice = sessions_notice(dialog);
                match layout.notice_rows {
                    0 => notice,
                    rows => fit_rows(&notice, inner.width, rows),
                }
            }
            Some(Modal::CloseSession(dialog)) => dialog.text(),
            Some(Modal::FolderDelete(dialog)) => dialog.text(),
            Some(Modal::Recovery(dialog)) => {
                if dialog.loading {
                    "Loading retained scratches…".into()
                } else if dialog.page.rows.is_empty() {
                    "No unloaded scratches on this page".into()
                } else {
                    String::new()
                }
            }
            Some(Modal::DiscardRecovery(dialog, scratch)) => {
                let label = dialog
                    .page
                    .rows
                    .iter()
                    .find(|row| row.id == *scratch)
                    .map_or("Scratch", |row| row.label.as_str());
                format!("{label}\nPermanently remove these retained contents?")
            }
            Some(Modal::Confirm(after, uncertain)) => {
                if let Some(message) = &app.stream_confirmation {
                    // The source, with any batch progress, takes one line so
                    // the warning below it stays visible at 40×8.
                    let (source, warning) = message.split_once('\n').unwrap_or((message, ""));
                    let source = match &app.tab_close {
                        Some(batch) if batch.total > 1 && matches!(after, After::Close(_)) => {
                            format!("Close {} of {} — {source}", batch.position, batch.total)
                        }
                        _ => source.to_owned(),
                    };
                    format!("{}\n{warning}", fit_cells(&source, inner.width))
                } else {
                    let verb = if matches!(after, After::Close(_) | After::CloseSession(_)) {
                        "Close"
                    } else {
                        "Quit"
                    };
                    let verb = match &app.tab_close {
                        Some(batch) if batch.total > 1 && matches!(after, After::Close(_)) => {
                            format!("{verb} {} of {}", batch.position, batch.total)
                        }
                        _ => verb.to_owned(),
                    };
                    let id = after.target().or(app.screen.tab);
                    let label = app.tab_path_hint(id).map_or_else(
                        || app.tab_label(id).to_owned(),
                        |path| {
                            let server = app.tab_server(id);
                            let server = server.map_or_else(String::new, |server| {
                                format!(" on {}", safe(&server.name))
                            });
                            let room = usize::from(inner.width)
                                .saturating_sub(verb.len() + 3 + server.width());
                            tail_cells(path, room as u16) + &server
                        },
                    );
                    let server = app.unconnected_server(id).map(|server| safe(&server.name));
                    // What to know, and the same where it has to be short.
                    let (guidance, short) = match server {
                        _ if uncertain.is_some() => (
                            "A save may have changed the destination. Discard acknowledges this."
                                .into(),
                            "A save may have changed the file.".into(),
                        ),
                        // ede keeps the text of a tab without a file.
                        Some(server) if !may_save(app, *after) && app.is_untitled(id) => {
                            let guidance = format!(
                                "{server} is not connected. Discard gives up the save and keeps the \
                                 text."
                            );
                            (guidance, "Discard gives up only the save.".into())
                        }
                        Some(server) if !may_save(app, *after) => {
                            let guidance = format!(
                                "{server} is not connected, so this file cannot be saved now. Keep \
                                 Edits stores your text on this computer until you reconnect the \
                                 Session."
                            );
                            (guidance, "Keep Edits stores your text here.".into())
                        }
                        Some(server) => (
                            format!("{server} is not connected, so Save waits until it is."),
                            format!("Save waits for {server}."),
                        ),
                        None => (
                            "Save your changes before continuing?".into(),
                            "Save your changes?".to_owned(),
                        ),
                    };
                    let asks = format!("{verb} — {label}");
                    let failed = app.keep_failed.as_ref();
                    let failed =
                        failed.map(|reason| format!("Could not keep the edits: {}", safe(reason)));
                    let unsaved = app.unsaved_files(*after);
                    // The last file needs no word about others.
                    let several = unsaved.filter(|unsaved| unsaved.files > 1);
                    let (long, short) = match (app.saving_all(), several) {
                        (Some(progress), _) if unsaved.is_some() => (progress.clone(), progress),
                        (_, Some(unsaved)) => {
                            let (long, short) = settles_all(unsaved, !may_save(app, *after));
                            (format!("{guidance} {long}"), short)
                        }
                        _ => (guidance, short),
                    };
                    let text = |failed: Option<&str>, rest: &str| {
                        let lines = failed.into_iter().chain([asks.as_str(), rest]);
                        lines.collect::<Vec<_>>().join("\n")
                    };
                    let full = text(failed.as_deref(), &long);
                    let rows = |text: &str| wrapped_rows(text, inner.width) as u16;
                    if rows(&full) <= inner.height {
                        full
                    } else {
                        // The file matters more than the end of the reason.
                        let room = inner.height.saturating_sub(rows(&text(None, &short)));
                        let failed =
                            failed.map(|failed| fit_rows(&failed, inner.width, room.max(1)));
                        text(failed.as_deref(), &short)
                    }
                }
            }
            Some(Modal::SaveConflict(_, text, short)) => {
                let fits = |text: &str| {
                    let text = safe_lines(text.split('\n'));
                    wrapped_rows(&text, inner.width) <= usize::from(inner.height)
                };
                match short {
                    Some(short) if !fits(text) => safe_lines(short.text(inner.width).split('\n')),
                    _ => safe_lines(text.split('\n')),
                }
            }
            Some(Modal::DiscardKept(dialog)) => {
                let mut lines = app.kept_question_text(dialog);
                let rows = wrapped_rows(&lines.join("\n"), inner.width);
                if rows > usize::from(inner.height) {
                    // The question matters more than the end of a long name.
                    lines[0] = fit_cells(&lines[0], inner.width);
                }
                safe_lines(lines.iter().map(String::as_str))
            }
            Some(Modal::NotSaved(dialog)) => {
                fit_rows(&safe(&dialog.text), inner.width, layout.notice_rows)
            }
            Some(Modal::TabDetails { .. }) => app.tab_details(),
            Some(Modal::About { .. }) => app.about(),
            Some(Modal::SettingsDiagnostic { text, .. }) => safe_lines(text.split('\n')),
            Some(
                Modal::Details(text, _)
                | Modal::SaveError(text)
                | Modal::ScratchConflict(_, text)
                | Modal::PersistenceError(text),
            ) => safe(text),
            None => {
                let map = &app.settings.applied.map;
                let up = map.portable_hint(
                    Context::Dialog,
                    Command::Move(crate::command::Movement::Up, false),
                );
                let down = map.portable_hint(
                    Context::Dialog,
                    Command::Move(crate::command::Movement::Down, false),
                );
                let cancel = map.portable_hint(Context::Dialog, Command::Cancel);
                let actions = map.portable_hint(Context::Global, Command::Menu);
                let mut lines = vec![
                    format!("{up}/{down} scroll help; {cancel} closes"),
                    if app.enhanced_keyboard {
                        "Enhanced keys negotiated. Cmd needs terminal delivery.".into()
                    } else {
                        "Cmd aliases require terminal delivery.".into()
                    },
                    "Terminal paste inserts text through bracketed paste.".into(),
                    "Copy retains the full selection across tabs.".into(),
                    "Editor Paste reads the desktop locally, or ede's retained copy remotely."
                        .into(),
                    "Config clipboard.mode = \"internal\" keeps editor Copy and Cut private."
                        .into(),
                    "Settings → Clipboard sets the remote copy limit and tmux timeout.".into(),
                    "Several tmux clients? Detach the extras or enable Copy to all tmux clients."
                        .into(),
                    "Sharing can copy text to other computers with this pane active.".into(),
                    format!("{actions} opens Actions. Left/Right switches columns."),
                    "Mouse capture is under Actions → Settings.".into(),
                    "Click outside a pane to dismiss it. Confirmations need a choice.".into(),
                    "Selection modifiers vary; tmux: copy mode.".into(),
                    "Tab × closes that tab. Tabs lists hidden entries.".into(),
                    "In the header, ▪ marks a pinned tab. Click a group's name to collapse or expand it."
                        .into(),
                    "In Tabs, the bottom border names what the buttons act on.".into(),
                    "In Tabs, Space checks a tab: Multi Select acts on several at once.".into(),
                    "In the header, reverse video marks the active tab. * modified, ! attention."
                        .into(),
                    "Tabs: … waiting, ↓ loading, ⇡ queued save, ↑ saving".into(),
                    "F5 opens Settings by default. Choose a section to see its settings.".into(),
                    "Actions → Help → About shows the app version and configuration path.".into(),
                ];
                if app.config_location.safe() {
                    lines.splice(
                        1..1,
                        [
                            "Safe config uses bundled settings. Reload disabled.".into(),
                            app.config_location.display_file().map_or_else(
                                || "Configuration path unavailable".into(),
                                |path| format!("Expected config file {path}"),
                            ),
                        ],
                    );
                } else if app.config_location.user_directory().is_none() {
                    lines.insert(
                        1,
                        "Config unavailable. Use an absolute XDG_CONFIG_HOME or HOME.".into(),
                    );
                }
                lines.extend(app.settings.applied.map.rows.iter().map(|row| {
                    let keys = row
                        .keys()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" / ");
                    format!(
                        "{} • {} • {}",
                        row.identifier(),
                        row.command.label(),
                        if keys.is_empty() { "Unbound" } else { &keys }
                    )
                }));
                lines.join("\n")
            }
        };
        if let Some(Modal::Open(dialog)) = app.surface() {
            render_picker_body(frame, app, layout, dialog, inner);
        } else if let Some(Modal::SessionName { text, .. }) = app.surface() {
            frame.render_widget(
                Paragraph::new("Name (optional)"),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            render_field(
                frame,
                app,
                text,
                Rect::new(inner.x, inner.y + 1, inner.width, 1),
            );
            if let Some(error) = &app.field_error {
                frame.render_widget(
                    Paragraph::new(safe(error)),
                    Rect::new(inner.x, inner.y + 2, inner.width, 1),
                );
            }
        } else if let Some(Modal::OpenRemote(dialog)) = app.surface() {
            open_remote::render(frame, app, layout, dialog, overlay);
        } else {
            let paragraph = if let Some(Modal::SearchDetails(report)) = app.surface() {
                search::details(report, inner.width)
            } else {
                Paragraph::new(text)
            };
            frame.render_widget(
                paragraph.wrap(Wrap { trim: false }).scroll((
                    if app.help
                        || matches!(
                            app.surface(),
                            Some(
                                Modal::Details(..)
                                    | Modal::SearchDetails(_)
                                    | Modal::TabDetails { .. }
                                    | Modal::About { .. }
                                    | Modal::SettingsDiagnostic { .. }
                                    | Modal::ReplaceAll(_)
                                    | Modal::SaveError(_)
                                    | Modal::PersistenceError(_)
                            )
                        )
                    {
                        app.help_scroll
                    } else {
                        0
                    },
                    0,
                )),
                inner,
            );
        }
    }
    for target in &layout.targets {
        if (layout.search_bounds().is_some() || layout.search_bar.is_some())
            && matches!(
                target.control,
                Control::Search(_)
                    | Control::SearchSurface
                    | Control::SearchList
                    | Control::SearchResult(_)
            )
        {
            continue;
        }
        if strip::render(frame, app, layout, target.control, target.area) {
            continue;
        }
        if AppState::folder_control(target.control) {
            // Drawn by `folder::render`.
            continue;
        }
        if matches!(target.control, Control::WelcomeOpen | Control::WelcomeNew) {
            let command = target.control.command().expect("welcome action");
            let key = app
                .settings
                .applied
                .map
                .portable_hint(Context::Global, command);
            let label = if key.is_empty() {
                target.control.label().to_owned()
            } else {
                format!("{} ({key})", target.control.label())
            };
            let style = if app.focus == Some(target.control) {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            frame.render_widget(Paragraph::new(label).style(style), target.area);
            continue;
        }
        let row = match (target.control, app.surface()) {
            (Control::SessionRow(id), Some(Modal::Sessions(dialog))) if !dialog.loading => dialog
                .rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.id == id)
                .map(|(index, row)| {
                    let marker = if app
                        .screen
                        .session
                        .as_ref()
                        .is_some_and(|active| active.id == id)
                    {
                        ">"
                    } else {
                        " "
                    };
                    let has_changed_key = row.server.as_ref().is_some_and(|server| {
                        let connections = app.connections.as_ref();
                        connections.is_some_and(|all| all.has_changed_key(server))
                    });
                    let note = if has_changed_key {
                        " (key changed)"
                    } else {
                        ""
                    };
                    let word = match app.absence(row) {
                        Some(Absence::Away(away)) => format!(" ({})", away.word()),
                        _ => String::new(),
                    };
                    let end = state_column(app, layout, dialog, row)
                        .map(|(x, _)| x.saturating_sub(1))
                        .or_else(|| Some(layout.target_area(Control::SessionReconnect(id))?.x));
                    let cells = end.map_or(u16::MAX, |end| end.saturating_sub(target.area.x + 1));
                    let name = format!("{marker} {}", safe(&row.label));
                    let state = format!("{word}{note}");
                    (session_row(&name, &state, cells), index == dialog.highlight)
                }),
            (Control::PickerOpenFolder, Some(Modal::Open(_))) => {
                let cells = layout
                    .target_area(Control::PickerOpenFolder)
                    .map_or(0, |area| area.width);
                let label = PICKER_OPEN_FOLDER_LABELS
                    .into_iter()
                    .find(|label| label.width() as u16 + 2 <= cells)
                    .unwrap_or(PICKER_OPEN_FOLDER_LABELS[2]);
                let focused = app.focus == Some(Control::PickerOpenFolder);
                let text = if focused {
                    format!(">{label}<")
                } else {
                    format!("[{label}]")
                };
                Some((text, focused))
            }
            (Control::PickerOpen, Some(modal @ (Modal::Open(_) | Modal::OpenRemote(_)))) => {
                let label = match modal {
                    Modal::Open(dialog) => dialog.mode.label(),
                    Modal::OpenRemote(dialog) => dialog.mode.label(),
                    _ => unreachable!("only these two"),
                };
                let focused = app.focus == Some(Control::PickerOpen);
                let text = if focused {
                    format!(">{label}<")
                } else {
                    format!("[{label}]")
                };
                Some((text, focused))
            }
            (Control::PickerRow(index), Some(Modal::Open(dialog))) => {
                dialog.row(index).and_then(|row| {
                    let selected = index == dialog.highlight;
                    Some((
                        format!(
                            "{}{} {}",
                            " ".repeat(usize::from(picker_padding(dialog, layout.overlay?))),
                            if selected { ">" } else { " " },
                            row.label()
                        ),
                        selected,
                    ))
                })
            }
            (Control::ServerRow(index), Some(Modal::OpenRemote(dialog))) => {
                open_remote::row_text(dialog, index, target.area)
                    .map(|text| (text, index == dialog.highlight))
            }
            (Control::LanguageRow(index), Some(Modal::Language { tab, selected, row })) => {
                Choice::options().nth(index).map(|choice| {
                    let active = app.screen.tab == Some(*tab);
                    let name = if choice == Choice::Auto && active {
                        let detected = Choice::Auto
                            .name(app.screen.path.as_deref(), &app.screen.syntax_config);
                        format!("Auto ({detected})")
                    } else if choice == Choice::Auto {
                        "Auto".to_owned()
                    } else {
                        choice.name(None, &app.screen.syntax_config).to_owned()
                    };
                    let selection = if active {
                        app.screen.syntax_language
                    } else {
                        *selected
                    };
                    let current = if choice == selection {
                        " (current)"
                    } else {
                        ""
                    };
                    (format!("{name}{current}"), index == *row)
                })
            }
            (Control::LanguageRow(index), Some(Modal::SyntaxTheme { config, row })) => {
                config.themes().nth(index).map(|name| {
                    let current = if app.screen.syntax_theme.as_ref() == name {
                        " (current)"
                    } else {
                        ""
                    };
                    (format!("{name}{current}"), index == *row)
                })
            }
            (Control::NotSavedRow(index), Some(Modal::NotSaved(dialog))) => {
                dialog.row(index, target.area.width)
            }
            (Control::RecoveryRow(index), Some(Modal::Recovery(dialog))) => {
                dialog.page.rows.get(index).map(|row| {
                    (
                        format!(
                            "{} {}",
                            if index == dialog.highlight { ">" } else { " " },
                            row.label
                        ),
                        index == dialog.highlight,
                    )
                })
            }
            _ => None,
        };
        if let Some((label, focused)) = row {
            let style = if focused && matches!(target.control, Control::SessionRow(_)) {
                HIGHLIGHT_STYLE
            } else if focused {
                FOCUS_STYLE
            } else {
                Style::default()
            };
            let mut area = target.area;
            if let Control::SessionRow(id) = target.control
                && let Some(button) = layout.target_area(Control::SessionReconnect(id))
            {
                area.width = button.x.saturating_sub(area.x + 1);
            }
            let label_width = label.width() as u16;
            let session = match (target.control, app.surface()) {
                (Control::SessionRow(id), Some(Modal::Sessions(dialog))) => {
                    let row = dialog.rows.iter().find(|row| row.id == id);
                    row.map(|row| (dialog, row))
                }
                _ => None,
            };
            let dim = Style::default().add_modifier(Modifier::DIM);
            let style = match session {
                Some((_, row)) if row.waits && !focused => dim,
                _ => style,
            };
            frame.render_widget(Paragraph::new(label).style(style), target.area);
            if let Some((dialog, row)) = session {
                match app.absence(row) {
                    Some(Absence::NotConnected { .. }) => {
                        if let Some((x, text)) = state_column(app, layout, dialog, row) {
                            let buffer = frame.buffer_mut();
                            let cells = usize::from(area.right().saturating_sub(x));
                            buffer.set_stringn(x, area.y, &text, cells, dim);
                            area.width = x.saturating_sub(area.x + 1);
                        }
                        render_session_folder(frame.buffer_mut(), area, label_width, row);
                    }
                    Some(absence) => {
                        let style = dim;
                        let mut text = absence.text();
                        let cells = area.width.saturating_sub(label_width + 2);
                        // What comes next matters more than what was.
                        if text.width() > usize::from(cells)
                            && let Some((_, next)) = text.split_once(" · ")
                        {
                            text = next.to_owned();
                        }
                        render_beside(frame.buffer_mut(), area, label_width, &text, style);
                    }
                    None => {
                        let kept = app.kept_on_this_computer(row).filter(|text| {
                            let cells = area.width.saturating_sub(label_width + 2);
                            text.width() <= usize::from(cells)
                        });
                        if let Some(text) = kept {
                            let x = area.right() - text.width() as u16;
                            let buffer = frame.buffer_mut();
                            buffer.set_stringn(x, area.y, &text, text.len(), dim);
                            area.width = x.saturating_sub(area.x + 2);
                        }
                        render_session_folder(frame.buffer_mut(), area, label_width, row);
                    }
                }
            }
            continue;
        }
        if matches!(
            target.control,
            Control::Content
                | Control::PathField
                | Control::PickerList
                | Control::ServerList
                | Control::TabsFilter
                | Control::TabList
                | Control::SessionList
                | Control::RecoveryList
                | Control::NotSavedList
        ) {
            continue;
        }
        if matches!(
            target.control,
            Control::PickerPrevious | Control::PickerNext
        ) {
            let focused = app.focus == Some(target.control);
            let previous = target.control == Control::PickerPrevious;
            let (text, style) = if layout.picker_rule.is_some() {
                let link = if previous {
                    PICKER_PREVIOUS_LINK
                } else {
                    PICKER_NEXT_LINK
                };
                let style = if focused {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                (link.to_owned(), style)
            } else {
                let arrow = if previous { '‹' } else { '›' };
                let text = if focused {
                    format!(">{arrow}<")
                } else {
                    format!("[{arrow}]")
                };
                (text, button_style(None, focused))
            };
            frame.render_widget(Paragraph::new(text).style(style), target.area);
            continue;
        }
        if let Control::Search(index @ (15 | 16)) = target.control {
            let label = app.search.label(index);
            let focused = app.focus == Some(target.control);
            let text = if focused {
                format!(">{label}<")
            } else {
                format!("[{label}]")
            };
            let color = (index == 15).then_some(ACCENT_ORANGE);
            frame.render_widget(
                Paragraph::new(text).style(button_style(color, focused)),
                target.area,
            );
            continue;
        }
        render_button(
            frame,
            &button_label(app, target),
            button_color(app, target.control),
            app.focus == Some(target.control),
            target.area,
        );
        if target.control == Control::Sessions && app.waits() {
            let dim = Style::default().add_modifier(Modifier::DIM);
            frame.buffer_mut().set_style(target.area, dim);
        }
    }
}

/// A button in its role color: `[label]`, or `>label<` while it has the focus.
fn render_button(
    frame: &mut Frame<'_>,
    label: &str,
    color: Option<Color>,
    focused: bool,
    area: Rect,
) {
    let label = if focused {
        format!(">{label}<")
    } else {
        format!("[{label}]")
    };
    let style = button_style(color, focused);
    frame.render_widget(Paragraph::new(label).style(style), area);
}

/// Give feedback the full width before placing document fields at the right.
fn render_status_bar(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot) {
    let status = layout.status_row();
    let start = layout
        .target_area(Control::UseDefaults)
        .map_or(status.x, |control| control.right());
    let width = status.right() - start;
    let row = Rect::new(start, status.y, width, 1);
    let messages = footer_messages(app, layout, width);
    let available = usize::from(width).saturating_sub(footer_text_width(&messages) + 1);
    frame.render_widget(Paragraph::new(messages), row);
    let fields = app.active_document_fields();
    let suffix = footer_document_fields(&fields, available);
    if !suffix.is_empty() {
        let width = footer_text_width(&suffix) as u16;
        frame.render_widget(
            Paragraph::new(suffix),
            Rect::new(row.right() - width, row.y, width, 1),
        );
    }
}

/// Reserve fields in priority order and write fitted fields in display order.
fn footer_document_fields(fields: &crate::app::DocumentFields, mut available: usize) -> String {
    let ending = match fields.line_ending {
        LineEndingStatus::Known(ending) => Some(ending.label()),
        _ => None,
    };
    // With several carets the count joins the position while both fit;
    // otherwise the plain position is tried, as with one caret.
    let counted = fields
        .carets
        .as_ref()
        .map(|carets| format!("{} · {carets}", fields.cursor))
        .filter(|counted| footer_text_width("│ ") + footer_text_width(counted) <= available);
    let cursor = counted.as_deref().unwrap_or(fields.cursor.as_str());
    let mut visible = [None; 5];
    for (index, divider, value) in [
        (0, "│ ", Some(cursor)),
        (3, " │ ", ending),
        (4, " │ ", fields.file_type),
        (1, " │ ", fields.lines.as_deref()),
        (2, " · ", fields.size.as_deref()),
    ] {
        let Some(value) = value else {
            continue;
        };
        let width = footer_text_width(divider) + footer_text_width(value);
        if width > available {
            break;
        }
        available -= width;
        visible[index] = Some((divider, value));
    }
    let mut suffix = String::new();
    for (divider, value) in visible.into_iter().flatten() {
        suffix.push_str(divider);
        suffix.push_str(value);
    }
    suffix
}

/// Measure the terminal cells Paragraph uses, including when adjacent graphemes ligate.
fn footer_text_width(text: &str) -> usize {
    StyledSpan::raw(text)
        .styled_graphemes(Style::new())
        .map(|grapheme| usize::from(grapheme.symbol.cell_width()))
        .sum()
}

/// Compose the current feedback in its existing order, with dedicated states taking over.
fn footer_messages(app: &AppState, layout: &LayoutSnapshot, width: u16) -> String {
    if let Some(paste) = app.receiving_paste_status() {
        return paste;
    }
    if app.guard_waiting() {
        let cancel = app
            .settings
            .applied
            .map
            .portable_hint(Context::Dialog, Command::Cancel);
        let waits = app.screen.save_all_status();
        return match waits {
            Some(waits) => format!("{waits} | {cancel} cancels{}", app.guarded_action()),
            None => format!("Waiting for tab state or save | {cancel} cancels"),
        };
    }
    if app.surface().is_none() && !app.help && app.reports_clipboard() {
        return app.status.text().to_owned();
    }
    let severity = match app.status.severity {
        crate::status::Severity::Info => "",
        crate::status::Severity::Warning => "Warning: ",
        crate::status::Severity::Error => "Error: ",
    };
    let syntax = match (
        matches!(app.screen.syntax_status, SyntaxStatus::Fallback(_)),
        app.screen.syntax_notice.is_some(),
    ) {
        (true, true) => "Plain syntax | Config error | ",
        (true, false) => "Plain syntax | ",
        (false, true) => "Syntax config error | ",
        (false, false) => "",
    };
    let config = if app.config_location.safe() {
        "Safe config | "
    } else if app.settings_save_state == Some(crate::settings::SaveState::Finishing) {
        "Finishing save | "
    } else if app.settings.diagnostic.is_some() {
        "Settings error | "
    } else if app.settings_saved {
        "Settings saved | "
    } else if app.settings.user_config {
        "User config | "
    } else {
        ""
    };
    let mut messages = format!(
        "{config}{syntax}{severity}{}{}",
        app.status.text(),
        if app.pending { " | working" } else { "" },
    );
    if layout.search_bar.is_some() {
        if let Some(message) = search::minimized_status(app)
            && footer_text_width(&messages) + 3 + footer_text_width(&message) <= usize::from(width)
        {
            messages.push_str(" | ");
            messages.push_str(&message);
        }
    } else if !app.search.open
        && !app.search.minimized
        && !app.screen.search.message.is_empty()
        // The idle instruction is for the search fields, which are closed.
        && app.screen.search.message != crate::editor::search::IDLE_MESSAGE
    {
        messages.push_str(" | ");
        messages.push_str(&app.screen.search.message);
    }
    messages
}

/// Render the two navigation columns and a full-width caption for the selected command.
fn render_actions(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    overlay: Rect,
    menu: menu::Menu,
) {
    let (categories, _) = menu_columns(overlay);
    for y in categories.y..categories.bottom() {
        frame.render_widget(Paragraph::new("│"), Rect::new(categories.right(), y, 1, 1));
    }
    for target in &layout.targets {
        let focused = app.focus == Some(target.control);
        let style = if focused {
            FOCUS_STYLE
        } else {
            Style::default()
        };
        let label = match target.control {
            Control::MenuCategory(index) => format!(
                "{}{}",
                if menu.category == index { "›" } else { " " },
                menu::GROUPS[index].0,
            ),
            Control::MenuItem(index) => {
                let command = menu.commands()[index];
                let name = command.label();
                let (left, right) = if focused { ('>', '<') } else { (' ', ' ') };
                if name.width() + 2 > usize::from(target.area.width) {
                    let prefix: String = name
                        .chars()
                        .take(usize::from(target.area.width - 3))
                        .collect();
                    format!("{left}{prefix}…{right}")
                } else {
                    format!("{left}{name}{right}")
                }
            }
            _ => continue,
        };
        frame.render_widget(Paragraph::new(label).style(style), target.area);
    }

    let command = menu.commands()[menu.row];
    let label = match command {
        Command::MouseCapture if app.mouse_capture => "Mouse capture: enabled (toggle)".into(),
        Command::MouseCapture => "Mouse capture: paused (toggle)".into(),
        Command::ReloadHighlighting | Command::ReloadSettings
            if app.config_location.user_directory().is_none() =>
        {
            format!("{} (disabled)", command.label())
        }
        Command::SaveCopy if app.session_server().is_none() => {
            format!("{} (disabled)", command.label())
        }
        Command::DisconnectServer | Command::ReconnectServer if !app.is_offered(command) => {
            format!("{} (disabled)", command.label())
        }
        _ if app.is_held_up(command) => format!("{} (disabled)", command.label()),
        _ => {
            let map = &app.settings.applied.map;
            let mut keys = map.shortcuts(Context::Global, command);
            if keys.is_empty() {
                keys = map.shortcuts(Context::Editor, command);
            }
            if keys.is_empty() {
                keys = map.shortcuts(Context::Folder, command);
            }
            if keys.is_empty() {
                command.label().into()
            } else {
                format!("{}  {keys}", command.label())
            }
        }
    };
    frame.render_widget(
        Paragraph::new(label),
        Rect::new(overlay.x + 1, overlay.bottom() - 2, overlay.width - 2, 1),
    );
}

/// Highlighted list rows share one look in Sessions, the chooser and Tabs. The
/// text is black like that of the group chips: iTerm2 brightens bold text in one
/// of the first eight colors, which makes gray of their black.
const HIGHLIGHT_STYLE: Style = Style::new()
    .fg(Color::Indexed(16))
    .bg(Color::Cyan)
    .add_modifier(Modifier::BOLD);

/// Text inside a button's brackets, fitted to the button's laid-out width.
/// Every live-tab control label, so a layout is rebuilt when one changes
/// width (Poll: Off → Waiting, Follow: On → Off).
fn stream_signature(app: &AppState) -> String {
    [
        Control::ToggleFollow,
        Control::TogglePoll,
        Control::DetailsFollow,
        Control::DetailsPoll,
    ]
    .map(|control| stream_label(app, control))
    .join("|")
}

/// Narrowest workspace that shows a live tab's top-right buttons.
pub(crate) const MIN_STREAM_CONTROLS_WIDTH: u16 = 40;

/// Text of a live tab's control, from the state of the tab it acts on.
///
/// Workspace and status-bar controls act on the active tab; Tab Details
/// controls act on the tab the dialog describes.
pub(crate) fn stream_label(app: &AppState, control: Control) -> String {
    use crate::editor::polling::Activity;
    let stream = match control {
        Control::DetailsFollow | Control::DetailsPoll | Control::DetailsRefresh => {
            app.details_stream()
        }
        _ => app.screen.stream.as_ref(),
    };
    let on = |on: bool| if on { "On" } else { "Off" };
    match control {
        Control::RefreshRemote | Control::DetailsRefresh => "Refresh".into(),
        Control::ToggleFollow | Control::DetailsFollow => format!(
            "Follow: {}",
            on(stream.is_some_and(|stream| stream.following))
        ),
        _ => {
            let poll = stream.and_then(|stream| stream.poll.as_ref());
            if poll.is_some_and(|poll| poll.activity == Activity::Waiting) {
                "Poll: Waiting".into()
            } else {
                format!("Poll: {}", on(poll.is_some_and(|poll| poll.enabled)))
            }
        }
    }
}

fn button_label(app: &AppState, target: &Target) -> String {
    let cells = target.area.width.saturating_sub(2);
    match target.control {
        Control::DetailsClose => details_close_label(app).to_owned(),
        Control::ToggleFollow
        | Control::TogglePoll
        | Control::RefreshRemote
        | Control::DetailsFollow
        | Control::DetailsPoll
        | Control::DetailsRefresh => stream_label(app, target.control),
        Control::Sessions => app.screen.session.as_ref().map_or_else(
            || target.control.label().to_owned(),
            |session| session_label(app, session, cells),
        ),
        control => match compact_label(control) {
            Some(short) if control.label().width() > usize::from(cells) => short.to_owned(),
            _ => control.label().to_owned(),
        },
    }
}

/// The details dialogs' close button: **Dismiss** on an alert (an open or
/// close error), which leaves any tab it is about open, else **Close**.
fn details_close_label(app: &AppState) -> &'static str {
    if matches!(app.surface(), Some(Modal::Details(..))) {
        "Dismiss"
    } else {
        Control::DetailsClose.label()
    }
}

/// Role colors for buttons; `None` keeps the terminal's default foreground.
fn button_color(app: &AppState, control: Control) -> Option<Color> {
    Some(match control {
        // The theme's blue is unreadably dark on some profiles (Terminal.app's
        // default dark); Tabs already takes the fixed blue.
        Control::Sessions => ACCENT_ORANGE,
        Control::Tabs | Control::SessionSwitch => ACCENT_BLUE,
        Control::Menu => Color::Magenta,
        Control::Quit
        | Control::SessionClose
        | Control::CloseDiscardAll
        | Control::CloseConfirm
        | Control::FolderDeleteConfirm
        | Control::FolderDeleteAnyway
        | Control::Overwrite => Color::Red,
        Control::SessionNew | Control::MoveHere | Control::GroupAdd => Color::Green,
        Control::PathSubmit
            if matches!(
                app.surface(),
                Some(Modal::SessionName { .. } | Modal::RenameGroup(_))
            ) =>
        {
            Color::Green
        }
        Control::SessionRename => ACCENT_ORANGE,
        _ => return None,
    })
}

/// Clear the place of a box over the surface that is already drawn. A wide
/// character that reaches into it from the left goes as a whole: a terminal
/// would show its second half where the border belongs.
fn clear_box(frame: &mut Frame<'_>, area: Rect) {
    let buffer = frame.buffer_mut();
    if let Some(left) = area.x.checked_sub(1) {
        for y in area.y..area.bottom() {
            if let Some(cell) = buffer.cell_mut((left, y))
                && cell.symbol().width() > 1
            {
                cell.set_symbol(" ");
            }
        }
    }
    frame.render_widget(Clear, area);
}

/// A button's look: its role color, or [`FOCUS_STYLE`] while focused, so
/// meaning and a distinct focus indicator survive any terminal palette.
fn button_style(color: Option<Color>, focused: bool) -> Style {
    if focused {
        FOCUS_STYLE
    } else {
        color.map_or_else(Style::default, |color| Style::default().fg(color))
    }
}

/// Display the right end of an editable field using the prepared hit geometry.
fn render_settings(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot, overlay: Rect) {
    let Some(draft) = &app.settings_ui else {
        return;
    };
    let compact = settings_compact(overlay);
    clear_box(frame, overlay);
    frame.render_widget(
        Block::default()
            .title(draft.title(&app.settings, &app.config_location, overlay.width))
            .borders(Borders::ALL),
        overlay,
    );
    let body = settings_body(overlay, draft);
    if draft.show_sections() && !compact {
        for y in body.y..body.bottom() {
            frame.render_widget(Paragraph::new("│"), Rect::new(body.x - 1, y, 1, 1));
        }
    }
    let selector = settings_selector_rows(overlay, draft);
    if draft.shortcut_group().is_some() {
        let y = body.y + selector;
        let (command, shortcut) = shortcut_columns(Rect::new(body.x, y, body.width, 1));
        let header = Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        frame.render_widget(Paragraph::new("Command").style(header), command);
        frame.render_widget(Paragraph::new("Shortcut").style(header), shortcut);
        for (offset, entry) in draft.entries(layout.list_rows()).into_iter().enumerate() {
            if let settings_ui::ListEntry::Heading(heading) = entry {
                frame.render_widget(
                    Paragraph::new(heading).style(Style::default().add_modifier(Modifier::BOLD)),
                    Rect::new(body.x, y + 1 + offset as u16, body.width, 1),
                );
            }
        }
    }
    if draft.show_sections() && draft.shortcut_group().is_none() && !draft.domains_page() {
        let writable = app.config_location.user_directory().is_some();
        let rows = settings_entries_area(overlay, body, draft, writable);
        for (offset, entry) in draft.entries(layout.list_rows()).into_iter().enumerate() {
            if let settings_ui::ListEntry::Heading(heading) = entry {
                frame.render_widget(
                    Paragraph::new(heading).style(Style::default().add_modifier(Modifier::BOLD)),
                    Rect::new(rows.x, rows.y + offset as u16, rows.width, 1),
                );
            }
        }
    }
    for (row, text) in draft.lines(&app.settings) {
        frame.render_widget(
            Paragraph::new(text),
            Rect::new(body.x, body.y + selector + row, body.width, 1),
        );
    }
    if let Some(message) = app.settings_feedback() {
        let details = layout.contains(Control::SettingsButton(settings_ui::Button::Diagnostic));
        // Domain entry errors are shown in red while the list is open.
        let style = if draft.domains_page() {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        frame.render_widget(
            Paragraph::new(safe(message)).style(style),
            Rect::new(
                overlay.x + 1,
                overlay.bottom() - 1,
                overlay.width - 2 - if details { 10 } else { 0 },
                1,
            ),
        );
    }
    for target in &layout.targets {
        let focus = app.focus == Some(target.control);
        let style = if focus { FOCUS_STYLE } else { Style::default() };
        match target.control {
            Control::SettingsButton(button) => {
                use settings_ui::Button as B;
                let (open, close) = if focus { ('>', '<') } else { ('[', ']') };
                let foreground = match button {
                    B::Save | B::SaveAndExit | B::RowAdd | B::RowSave => Some(Color::Green),
                    B::Discard | B::DiscardAndExit | B::DiscardCapture | B::RowDelete => {
                        Some(Color::Red)
                    }
                    _ => None,
                };
                frame.render_widget(
                    Paragraph::new(format!("{open}{}{close}", button.label()))
                        .style(button_style(foreground, focus)),
                    target.area,
                );
            }
            Control::SettingsSection(section) => {
                let (open, close) = if focus { ('>', '<') } else { ('[', ']') };
                let style = if section == draft.section() {
                    style.add_modifier(Modifier::REVERSED)
                } else {
                    style
                };
                frame.render_widget(
                    Paragraph::new(format!("{open}{}{close}", section.label(compact))).style(style),
                    target.area,
                );
            }
            Control::SettingsGroup(group) => {
                let active = draft.group() == Some(group);
                let style = if active {
                    style.add_modifier(Modifier::REVERSED)
                } else {
                    style
                };
                let (open, close) = if focus {
                    ('>', '<')
                } else if settings_groups_inline(overlay, group.section()) {
                    ('[', ']')
                } else {
                    (' ', ' ')
                };
                frame.render_widget(
                    Paragraph::new(format!("{open}{}{close}", target.control.label())).style(style),
                    target.area,
                );
            }
            Control::SettingsGroupStep(_) => {
                frame.render_widget(
                    Paragraph::new(format!("[{}]", target.control.label())),
                    target.area,
                );
            }
            Control::SettingsSectionStep(next) => {
                // Dim an arrow with no hidden section on its side.
                let hidden = !layout.contains(Control::SettingsSection(if next {
                    *settings_ui::Section::ALL.last().expect("sections")
                } else {
                    settings_ui::Section::ALL[0]
                }));
                let style = if hidden {
                    Style::default()
                } else {
                    Style::default().add_modifier(Modifier::DIM)
                };
                frame.render_widget(
                    Paragraph::new(target.control.label()).style(style),
                    target.area,
                );
            }
            Control::SettingsDomainAdd | Control::SettingsDomainRemove(_) => {
                let color = if target.control == Control::SettingsDomainAdd {
                    Color::Green
                } else {
                    Color::Red
                };
                let (open, close) = if focus { ('>', '<') } else { ('[', ']') };
                frame.render_widget(
                    Paragraph::new(format!("{open} {} {close}", target.control.label()))
                        .style(button_style(Some(color), focus)),
                    target.area,
                );
            }
            Control::SettingsDomainRow(index) => {
                let text = draft.domain_at(index).map(safe).unwrap_or_default();
                frame.render_widget(
                    Paragraph::new(fit_cells(&text, target.area.width)).style(style),
                    target.area,
                );
            }
            Control::SettingsFindRowsStep(increase) => {
                let rows = draft.find_match_rows();
                let at_bound = if increase {
                    rows == crate::settings::Scalar::FindMatchRows.maximum()
                } else {
                    rows == 1
                };
                let style = if at_bound {
                    Style::default().add_modifier(Modifier::DIM)
                } else {
                    style
                };
                frame.render_widget(
                    Paragraph::new(format!("[{}]", target.control.label())).style(style),
                    target.area,
                );
            }
            Control::SettingsField => {
                let text = tail_cells(&safe(&draft.field), target.area.width);
                frame.render_widget(Clear, target.area);
                if focus {
                    let column = (text.width() as u16).min(target.area.width.saturating_sub(1));
                    frame.set_cursor_position((target.area.x + column, target.area.y));
                }
                frame.render_widget(Paragraph::new(text).style(style), target.area);
            }
            Control::SettingsRow(index) if draft.shortcut_group().is_some() => {
                let (command, shortcut) = shortcut_columns(target.area);
                let (title, value) = draft.shortcut_columns(index, shortcut.width);
                let marker = if focus { '>' } else { ' ' };
                frame.render_widget(
                    Paragraph::new(format!("{marker}{title}")).style(style),
                    command,
                );
                frame.render_widget(Paragraph::new(value).style(style), shortcut);
            }
            Control::SettingsRow(index) => {
                let label = if let Some((scalar, number, _)) = draft.clipboard_quantity(index)
                    && let Some(button) = layout.target_area(Control::SettingsUnitButton(index))
                {
                    let gutter = scalar.label().width() as u16 + 2;
                    let width = button.x - target.area.x - gutter - 3;
                    let editing = draft.inline_field().is_some_and(|(row, _)| row == index);
                    let number = if editing {
                        String::new()
                    } else {
                        tail_cells(&number.to_string(), width)
                    };
                    format!(
                        "{}{} [{number:<width$}]",
                        if focus || editing { '>' } else { ' ' },
                        scalar.label(),
                        width = usize::from(width),
                    )
                } else {
                    match draft.inline_field() {
                        Some((row, operation)) if row == index => {
                            format!(">{} ", operation.label())
                        }
                        _ => format!(
                            "{}{}{}",
                            if focus { '>' } else { ' ' },
                            draft.row_label(index),
                            // A window-only state the saved value does not show.
                            match app.window_line_numbers() {
                                Some(shown) if index == settings_ui::LINE_NUMBERS => {
                                    if shown {
                                        " (this window: On)"
                                    } else {
                                        " (this window: Off)"
                                    }
                                }
                                _ => "",
                            }
                        ),
                    }
                };
                frame.render_widget(Paragraph::new(label).style(style), target.area);
            }
            Control::SettingsUnitButton(row) => {
                if let Some((_, _, unit)) = draft.clipboard_quantity(row) {
                    frame.render_widget(
                        Paragraph::new(format!("[{} ▾]", unit.label())).style(style),
                        target.area,
                    );
                }
            }
            _ => {}
        }
    }
    if draft.ssh_shown() {
        let writable = app.config_location.user_directory().is_some();
        let rows = settings_entries_area(overlay, body, draft, writable);
        ssh::render(frame, app.focus, draft, layout, rows);
    }
    if let Some(popup) = layout.settings_unit_popup {
        clear_box(frame, popup);
        frame.render_widget(Block::bordered(), popup);
        for target in &layout.targets {
            if let Control::SettingsUnit(unit) = target.control {
                let style = if app.focus == Some(target.control) {
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                } else {
                    Style::default()
                };
                frame.render_widget(
                    Paragraph::new(format!(" [{}]", unit.label())).style(style),
                    target.area,
                );
            }
        }
    }
}

/// Draw the file picker around its list: the message row at the top, the
/// separator rule, and the `Path` label and field. Buttons, paging links, and
/// list rows are drawn with the other hit targets.
fn render_picker_body(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    dialog: &picker::Dialog,
    inner: Rect,
) {
    let overlay = layout.overlay.unwrap_or(inner);
    let pad = picker_padding(dialog, overlay);
    let edge = " ".repeat(usize::from(pad));
    let width = inner.width;
    let cells = width.saturating_sub(2 * pad);
    let message = Rect::new(inner.x, inner.y, width, 1);
    if let Some(error) = &app.field_error {
        // Without a list there is room for all that `ssh` had to say.
        let is_empty = dialog.remote().is_some() && dialog.count() == 0;
        let area = Rect {
            height: if is_empty { 1 + layout.list_rows } else { 1 },
            ..message
        };
        open_remote::render_message(frame, &safe(error), PICKER_ERROR_STYLE, area, pad);
    } else if let Some(note) = picker_note(app, dialog, cells) {
        frame.render_widget(
            Paragraph::new(format!("{edge}{note}")).style(groups::DIM),
            message,
        );
    }
    if let Some(remote) = dialog.remote() {
        let x = inner.x + pad;
        if dialog.reading && remote.waits_for().is_none() {
            let row = Rect::new(x, inner.y + 1, cells, u16::from(layout.list_rows > 0));
            frame.render_widget(Paragraph::new("Reading…").style(groups::DIM), row);
        }
        if let Some(y) = layout.picker_server {
            let change = layout.target_area(Control::PickerChange);
            let end = change.map_or(x + cells, |button| button.x - 1);
            render_server(frame, remote, Rect::new(x, y, end - x, 1));
        }
    }
    if let Some(rule) = layout.picker_rule {
        frame.render_widget(
            Paragraph::new("─".repeat(usize::from(width))),
            Rect::new(inner.x, rule, width, 1),
        );
    }
    if let Some(area) = layout.target_area(Control::PathField) {
        frame.render_widget(
            Paragraph::new(PICKER_PATH_LABEL.trim_end()),
            Rect::new(inner.x + pad, area.y, area.x - inner.x - pad, 1),
        );
        render_picker_field(frame, dialog, app.focus == Some(Control::PathField), area);
    }
}

/// Blank cells inside the edges of the box: Open, Open Remote and Follow Remote
/// File have them.
fn picker_padding(dialog: &picker::Dialog, overlay: Rect) -> u16 {
    let follows_there = dialog.mode == Mode::Follow && dialog.remote().is_some();
    if dialog.mode == Mode::Open || follows_there {
        open_remote::padding(overlay)
    } else {
        0
    }
}

/// `Path ` and `Server ` begin their rows. Both have the same width.
fn picker_label_width(dialog: &picker::Dialog) -> u16 {
    if dialog.remote().is_some() {
        PICKER_SERVER_LABEL.width() as u16
    } else {
        PICKER_PATH_LABEL.width() as u16
    }
}

/// `Server NAME  USER@HOST[:PORT]`, the address dim.
fn render_server(frame: &mut Frame<'_>, remote: &picker::Remote, area: Rect) {
    let name = safe(remote.name());
    let name = fit_cells(
        &name,
        area.width
            .saturating_sub(PICKER_SERVER_LABEL.width() as u16),
    );
    let start = format!("{PICKER_SERVER_LABEL}{name}");
    let rest = usize::from(area.width).saturating_sub(start.width() + 2);
    let address = remote.address().map_or_else(String::new, |address| {
        format!("  {}", fit_cells(&safe(&address), rest as u16))
    });
    let line = Line::from(vec![
        StyledSpan::raw(start),
        StyledSpan::styled(address, groups::DIM),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// The picker's non-error note, highest priority first: the login, the
/// native-path note, what is missing in the list, the Export extent, the
/// guarded Save target, what the dialog is for, then `Loading…`.
fn picker_note(app: &AppState, dialog: &picker::Dialog, width: u16) -> Option<String> {
    let fit = |text: &str| Some(fit_cells(text, width));
    if let Some(text) = dialog.remote().and_then(|remote| remote.waits_for()) {
        return fit(&safe(&text));
    }
    if dialog.field.native_only {
        return fit("Native path. Select row or type to replace.");
    }
    if let Some(count) = dialog.cut() {
        let count = crate::text::grouped(count as u64);
        return fit(&format!(
            "Showing {count} entries. Type a name to open another."
        ));
    }
    if dialog.mode == Mode::Export {
        let prefix_only = app
            .screen
            .stream
            .as_ref()
            .is_some_and(|stream| !stream.retry);
        let text = match (prefix_only, width >= 60) {
            (true, true) => "Only the committed prefix will be copied. Enter a new path.",
            (false, true) => "Export the complete retained extent to a new path.",
            (true, false) => "Only the committed prefix is copied",
            (false, false) => "Export the complete retained extent",
        };
        return Some(fit_cells(text, width));
    }
    if dialog.mode == Mode::Save
        && let Some(label) = app.guarded_save_label()
    {
        let prefix = app.close_progress.as_ref().map_or_else(
            || "Save ".to_owned(),
            |progress| format!("{progress}: Save "),
        );
        // The session on screen can be on another computer than the tab.
        let suffix = if dialog.remote().is_none() && app.session_server().is_some() {
            " on this computer"
        } else {
            ""
        };
        let room = width.saturating_sub((prefix.width() + suffix.width()) as u16);
        return Some(format!("{prefix}{}{suffix}", tail_cells(label, room)));
    }
    if dialog.mode == Mode::Copy {
        return fit("On this computer. The Tab stays where it is.");
    }
    if dialog.remote().is_none() && app.session_server().is_some() {
        match dialog.mode {
            Mode::Open => return fit("On this computer. A file opens in a new local Session."),
            Mode::Follow => {
                return fit("On this computer. The file is followed in a new local Session.");
            }
            _ => {}
        }
    }
    (dialog.loading && !dialog.reading).then(|| "Loading…".to_owned())
}

/// Render escaped path text with its component colors, selection, and caret,
/// all taken from the same draft and its horizontal scroll window.
fn render_picker_field(frame: &mut Frame<'_>, dialog: &picker::Dialog, focused: bool, area: Rect) {
    render_text_field(frame, &dialog.field, focused, area, |at, part| {
        let segments = &mut dialog.paint.iter();
        if part == "/" {
            Style::new().fg(ACCENT_ORANGE)
        } else if let Some(segment) =
            segments.find(|segment| segment.range.start < at + part.len() && at < segment.range.end)
        {
            Style::new().fg(match segment.tint {
                picker::Tint::Directory => ACCENT_BLUE,
                picker::Tint::File => Color::Green,
                picker::Tint::Invalid => Color::Red,
            })
        } else {
            Style::new()
        }
    });
}

/// Draw the part of a field's text around its caret. `style` gets each
/// grapheme with its place in the text.
fn render_text_field(
    frame: &mut Frame<'_>,
    field: &picker::Field,
    focused: bool,
    area: Rect,
    style: impl Fn(usize, &str) -> Style,
) {
    let (start, caret) = field.window(usize::from(area.width));
    let mut used = 0;
    let mut spans = Vec::new();
    for (offset, part) in field.text[start..].grapheme_indices(true) {
        let display = safe(part);
        let cells = display.width();
        if used + cells > usize::from(area.width) {
            break;
        }
        used += cells;
        let mut style = style(start + offset, part);
        if focused && field.selected {
            style = style.add_modifier(Modifier::REVERSED);
        }
        spans.push(StyledSpan::styled(display, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    if focused {
        frame.set_cursor_position((area.x + caret as u16, area.y));
    }
}

/// Go To's submit button, at the right of its field row.
const GO_TO_SUBMIT: &str = "[Go]";
/// Go To's close button, at the right end of its top border.
const GO_TO_CANCEL: &str = "[×]";

/// The Go To title that fits a box `width` cells wide, with `[×]` beside
/// it: the syntax and the range, then the range alone, then just `Go to`.
/// The range is left out while the line count is unknown.
pub(crate) fn go_to_title(lines: Option<u64>, width: u16) -> String {
    let range = lines
        .map(|lines| format!(" · 1–{lines}"))
        .unwrap_or_default();
    let room = usize::from(width.saturating_sub(GO_TO_CANCEL.width() as u16 + 2));
    [
        format!(" Go to [±]line[:[±]cell]{range} "),
        format!(" Go to{range} "),
        " Go to ".to_owned(),
    ]
    .into_iter()
    .find(|title| title.width() <= room)
    .unwrap_or_else(|| " Go to ".to_owned())
}

/// Draw the compact Go To box: the title and `[×]` on the top border, the
/// field and `[Go]` on its one row, and an error or `Working…` in red on
/// the bottom border.
fn render_go_to(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    overlay: Rect,
    field: &str,
) {
    let mut block = Block::default()
        .title(go_to_title(app.active_line_count(), overlay.width))
        .borders(Borders::ALL);
    let note = if app.go_to_waiting {
        Some("Working…".to_owned())
    } else {
        app.field_error.as_deref().map(safe)
    };
    if let Some(note) = note {
        block = block.title_bottom(Line::styled(
            format!(" {note} "),
            Style::default().fg(Color::Red),
        ));
    }
    frame.render_widget(block, overlay);
    for (control, label, color) in [
        (Control::PathSubmit, GO_TO_SUBMIT, None),
        (Control::PathCancel, GO_TO_CANCEL, Some(Color::Red)),
    ] {
        if let Some(area) = layout.target_area(control) {
            let style = if app.focus == Some(control) {
                FOCUS_STYLE
            } else {
                color.map_or_else(Style::default, |color| Style::default().fg(color))
            };
            frame.render_widget(Paragraph::new(label).style(style), area);
        }
    }
    if let Some(area) = layout.target_area(Control::PathField) {
        render_field(frame, app, field, area);
    }
}

fn render_field(frame: &mut Frame<'_>, app: &AppState, field: &str, area: Rect) {
    let field = safe(field);
    let width = field.width();
    let offset = width.saturating_sub(area.width.saturating_sub(1) as usize);
    frame.render_widget(Paragraph::new(field).scroll((0, offset as u16)), area);
    if app.focus == Some(Control::PathField) {
        frame.set_cursor_position((area.x + (width - offset) as u16, area.y));
    }
}

/// Keep the basename visible in a clipped directory: the text's tail after
/// `…`, never splitting a grapheme cluster and never wider than `width`
/// (empty at width 0).
fn tail_cells(text: &str, width: u16) -> String {
    if text.width() <= usize::from(width) {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut left = usize::from(width - 1);
    let mut start = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        let cells = grapheme.width();
        if cells > left {
            break;
        }
        left -= cells;
        start = index;
    }
    format!("…{}", &text[start..])
}

/// Draw a prepared stride run in at most three full substrings and two clipped tokens.
/// All byte/cell boundaries come from the worker; drawing does no Unicode segmentation.
fn render_run(frame: &mut Frame<'_>, span: &Span, selection: &Range<u64>, start: u64, area: Rect) {
    let (bytes, cells) = span.unit.expect("prepared run");
    let (bytes, cells) = (u64::from(bytes), u64::from(cells));
    let end = start + u64::from(area.width);
    let first = (start - span.column).div_ceil(cells);
    let last = (end - span.column) / cells;
    let partial_end = end.min(span.column + first * cells);
    for (lo, hi, index) in [
        (start, partial_end, (start - span.column) / cells),
        ((span.column + last * cells).max(partial_end), end, last),
    ] {
        if hi > lo {
            let byte = span.bytes.start + index * bytes;
            let style = selection_style(byte < selection.end && byte + bytes > selection.start);
            frame.render_widget(
                Paragraph::new("·".repeat((hi - lo) as usize)).style(style),
                Rect::new(area.x + (lo - start) as u16, area.y, (hi - lo) as u16, 1),
            );
        }
    }
    if first >= last {
        return;
    }
    let (selected_start, selected_end) = if selection.is_empty() {
        (first, first)
    } else {
        (
            (selection.start.saturating_sub(span.bytes.start) / bytes).clamp(first, last),
            (selection
                .end
                .saturating_sub(span.bytes.start)
                .div_ceil(bytes))
            .clamp(first, last),
        )
    };
    for (lo, hi, selected) in [
        (first, selected_start, false),
        (selected_start, selected_end, true),
        (selected_end, last, false),
    ] {
        if hi > lo {
            frame.render_widget(
                Paragraph::new(&span.text[(lo * bytes) as usize..(hi * bytes) as usize])
                    .style(selection_style(selected)),
                Rect::new(
                    area.x + (span.column + lo * cells - start) as u16,
                    area.y,
                    ((hi - lo) * cells) as u16,
                    1,
                ),
            );
        }
    }
}
/// A caret other than the primary: reverse video in the terminal's own
/// colors, so it shows on a selection as well as on plain text.
const OTHER_CARET_STYLE: Style = Style::new()
    .fg(Color::Reset)
    .bg(Color::Reset)
    .add_modifier(Modifier::REVERSED);

/// The screen cells of `view` that show any byte of `range`, left to right
/// and top to bottom. `content` is the text area right of the gutter. A
/// grapheme that the range bisects contributes all of its cells.
fn range_cells(view: &View, content: Rect, range: &Range<u64>) -> Vec<(u16, u16)> {
    let mut cells = Vec::new();
    if range.is_empty() {
        return cells;
    }
    let right = view.left + u64::from(content.width);
    for (y, row) in view
        .rows
        .iter()
        .take(usize::from(content.height))
        .enumerate()
    {
        for span in &row.spans {
            if range.start >= span.bytes.end || range.end <= span.bytes.start {
                continue;
            }
            let columns = columns_for_range(span, range);
            for column in columns.start.max(view.left)..columns.end.min(right) {
                cells.push((
                    content.x + (column - view.left) as u16,
                    content.y + y as u16,
                ));
            }
        }
    }
    cells
}

/// The screen cell a caret at byte `offset` occupies: the cell of the
/// grapheme that starts there, or the blank cell after the last character
/// for a caret at the end of its line. `None` when the caret is outside the
/// rows or scrolled out of the text columns.
fn caret_cell(view: &View, content: Rect, offset: u64) -> Option<(u16, u16)> {
    let right = view.left + u64::from(content.width);
    for (y, row) in view
        .rows
        .iter()
        .take(usize::from(content.height))
        .enumerate()
    {
        let column = if let Some(span) = row
            .spans
            .iter()
            .find(|span| span.bytes.start <= offset && offset < span.bytes.end)
        {
            match span.unit {
                Some((bytes, cells)) => {
                    span.column + (offset - span.bytes.start) / u64::from(bytes) * u64::from(cells)
                }
                None => span.column,
            }
        } else if offset == row.end {
            match row.spans.last() {
                // The line continues past the retained spans: off screen.
                Some(last) if last.bytes.end != row.end => continue,
                Some(last) => last.column + last.width,
                // No retained span: an empty line, unless the view is
                // scrolled right past the end of a shorter line.
                None if view.left == 0 => 0,
                None => continue,
            }
        } else {
            continue;
        };
        if column < view.left || column >= right {
            return None;
        }
        return Some((
            content.x + (column - view.left) as u16,
            content.y + y as u16,
        ));
    }
    None
}

/// Shared occupied-cell selection styling for full and clipped run fragments.
/// Convert a byte intersection into the terminal cells used to paint it.
fn columns_for_range(span: &Span, range: &Range<u64>) -> Range<u64> {
    let Some((bytes, cells)) = span.unit else {
        return span.column..span.column + span.width;
    };
    let (bytes, cells) = (u64::from(bytes), u64::from(cells));
    let start = range.start.saturating_sub(span.bytes.start) / bytes;
    let end = range
        .end
        .min(span.bytes.end)
        .saturating_sub(span.bytes.start)
        .div_ceil(bytes);
    span.column + start * cells..span.column + end * cells
}

fn selection_style(selected: bool) -> Style {
    if selected {
        Style::default().bg(Color::Blue).fg(Color::White)
    } else {
        Style::default()
    }
}

/// Paint foreground only on visible, unselected cells of a validated glyph interval.
fn paint_syntax(
    frame: &mut Frame<'_>,
    glyph: &Span,
    selection: &Range<u64>,
    ranges: &[crate::syntax::Styled],
    palette: crate::syntax::Palette,
    left: u64,
    area: Rect,
) {
    let first = ranges.partition_point(|range| u64::from(range.end) <= glyph.bytes.start);
    let unit = glyph
        .unit
        .map(|(bytes, cells)| (u64::from(bytes), u64::from(cells)));
    for range in ranges[first..]
        .iter()
        .take_while(|range| u64::from(range.start) < glyph.bytes.end)
    {
        let (lo, hi) = unit.map_or(
            (glyph.column, glyph.column + glyph.width),
            |(bytes, cells)| {
                (
                    glyph.column
                        + u64::from(range.start).saturating_sub(glyph.bytes.start) / bytes * cells,
                    glyph.column
                        + (u64::from(range.end).min(glyph.bytes.end) - glyph.bytes.start) / bytes
                            * cells,
                )
            },
        );
        let foreground = match palette.color(range.category) {
            Foreground::Ansi(index) => Color::Indexed(index),
            Foreground::Rgb(r, g, b) => Color::Rgb(r, g, b),
        };
        for column in lo.max(left)..hi.min(left + u64::from(area.width)) {
            let (start, end) =
                unit.map_or((glyph.bytes.start, glyph.bytes.end), |(bytes, cells)| {
                    let start = glyph.bytes.start + (column - glyph.column) / cells * bytes;
                    (start, start + bytes)
                });
            if start < selection.end && selection.start < end {
                continue;
            }
            if let Some(cell) = frame
                .buffer_mut()
                .cell_mut((area.x + (column - left) as u16, area.y))
            {
                cell.fg = foreground;
            }
        }
    }
}
/// What the session list says above its rows.
fn sessions_notice(dialog: &crate::app::sessions::Dialog) -> String {
    if dialog.loading {
        "Loading sessions…".into()
    } else if let Some(error) = &dialog.error {
        safe(error)
    } else if dialog.pending.is_some() {
        "Moving tabs…".into()
    } else if dialog.close_busy {
        "Moving scratches and closing…".into()
    } else if dialog.choosing() && dialog.rows.is_empty() {
        "No destination. Create a session.".into()
    } else {
        String::new()
    }
}

/// The title of the session list while it chooses a destination, in `cells`
/// cells. For a group it names what moves, and a long name is cut before the
/// tab count after it.
fn move_title(dialog: &crate::app::sessions::Dialog, cells: u16) -> String {
    let moving = dialog.moving.as_ref();
    let Some((name, tabs)) = moving.and_then(|selection| selection.group()) else {
        return " Move to session ".into();
    };
    let (name, count) = (safe(name), groups::tab_count(tabs));
    let full = format!(" Move group {name} · {count} to session ");
    if full.width() <= usize::from(cells) {
        return full;
    }
    let around = format!(" Move group  · {count} ").width() as u16;
    let name = fit_cells(&name, cells.saturating_sub(around).max(1));
    format!(" Move group {name} · {count} ")
}

/// Body of the Replace All confirmation, shared by drawing and the scroll limit.
fn replace_all_text(app: &AppState, request: &crate::editor::search::SearchRequest) -> String {
    format!(
        "{}\nFind: {}\nReplace: {}\nMatch case: {} | Whole word: {}\n{}",
        replace_all_scope(app, request),
        crate::app::search::display(&request.query.literal),
        crate::app::search::display(&request.replacement),
        request.query.match_case,
        request.query.whole_word,
        if request.count.is_some() {
            "Unopened files open as tabs; one undo step each; no disk save."
        } else {
            "One undo step per changed document; no disk save."
        }
    )
}

/// The first line of the Replace All confirmation: its scope, or for
/// Current session in a folder session, the count of what will change.
fn replace_all_scope(app: &AppState, request: &crate::editor::search::SearchRequest) -> String {
    use crate::editor::search::folder::{grouped, plural};
    let Some(token) = request.count else {
        return if request.all {
            "Current session"
        } else {
            "Current tab"
        }
        .into();
    };
    match app.screen.search.counted {
        Some((counted, counts)) if counted == token => {
            let matches = counts.tab_matches + counts.file_matches;
            let text = if !counts.complete {
                "Counting stopped; search again before replacing".into()
            } else if matches == 0 {
                "No matches to replace".into()
            } else {
                let question = format!(
                    "Replace {} {} in {} {} and {} unopened {}?",
                    grouped(matches),
                    plural(matches, "match", "matches"),
                    grouped(counts.tabs),
                    plural(counts.tabs, "tab", "tabs"),
                    grouped(counts.files),
                    plural(counts.files, "file", "files")
                );
                match counts.limited {
                    // Files past the limit are neither counted nor changed.
                    Some(limit) => {
                        format!(
                            "{question}\n{}; later files are not changed.",
                            limit.notice()
                        )
                    }
                    None => question,
                }
            };
            let server = request.folder.as_ref().and_then(|it| it.server.as_ref());
            match server.filter(|_| counts.only_tabs && counts.complete) {
                Some(server) => format!(
                    "{text}\nNot connected to {}: files that are not open are not changed.",
                    safe(&server.name)
                ),
                None => text,
            }
        }
        _ => format!(
            "Counting matches… {} so far",
            grouped(app.screen.search.rows.live)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A question between those with Save All that has none, as that about a stream.
    /// Discard and Cancel stay where they were.
    #[test]
    fn a_question_without_save_all_keeps_the_places() {
        use crate::editor::{Buttons, Event, Unsaved};
        for area in [Rect::new(0, 0, 100, 30), Rect::new(0, 0, 40, 8)] {
            let places = [3, 0].map(|files| {
                let mut app = AppState::new();
                app.screen.tab = Some(TabId(1));
                app.expect_guard(1);
                let unsaved = Unsaved {
                    files,
                    label: "docs".into(),
                    buttons: Buttons {
                        for_all: true,
                        to_keep: false,
                        from_cancel: true,
                    },
                };
                app.event(Event::Unsaved(1, After::Quit, unsaved));
                app.event(Event::Guard(1, After::Quit, true));
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                assert_eq!(
                    layout.target_area(Control::ConfirmSaveAll).is_some(),
                    files > 0
                );
                [Control::ConfirmDiscard, Control::ConfirmCancel]
                    .map(|button| layout.target_area(button).unwrap())
            });
            assert_eq!(places[0], places[1]);
        }
    }

    #[test]
    fn a_long_session_name_leaves_room_for_its_state() {
        let state = "  (reconnecting)";
        let name = "The notes of a whole year @ web1";
        assert_eq!(session_row("Notes", state, 40), "Notes  (reconnecting)");
        assert_eq!(session_row(name, state, 60), format!("{name}{state}"));
        assert_eq!(
            session_row(name, state, 30),
            "The notes of …  (reconnecting)"
        );
        // A name of some letters says more than the state.
        assert_eq!(session_row(name, state, 20), "The notes of a whol…");
    }

    /// O02: after Find closes, the footer does not keep the search fields'
    /// idle instruction, which invalidating the search leaves behind; a
    /// real result (such as a replacement count) still shows there.
    #[test]
    fn closed_find_leaves_no_field_instruction_in_the_footer() {
        let mut app = AppState::new();
        let area = Rect::new(0, 0, 80, 24);
        std::sync::Arc::make_mut(&mut app.screen.search).message =
            crate::editor::search::IDLE_MESSAGE.into();
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let footer = footer_messages(&app, &layout, 80);
        assert!(!footer.contains("press Find"), "{footer:?}");
        std::sync::Arc::make_mut(&mut app.screen.search).message = "Replaced 3 matches".into();
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let footer = footer_messages(&app, &layout, 80);
        assert!(footer.ends_with(" | Replaced 3 matches"), "{footer:?}");
    }
    use crate::app::Intent;
    use crate::editor::{Action, After};
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    const WIDE: Rect = Rect::new(0, 0, 80, 24);
    const COMPACT: Rect = Rect::new(0, 0, 40, 8);

    /// N2: below 40x8 only the resize hint is drawn, so the editor is told
    /// the document has no rows; at a drawable size it gets the content area.
    #[test]
    fn document_size_is_empty_while_only_the_resize_hint_is_drawn() {
        let app = AppState::new();
        for (width, height) in [(30, 5), (39, 24), (80, 7), (1, 1), (0, 0)] {
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, width, height), &app, 1);
            assert!(layout.too_small(), "{width}x{height}");
            assert_eq!(layout.document_size(), (0, 0), "{width}x{height}");
        }
        for area in [COMPACT, WIDE] {
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            let content = layout.content();
            assert!(!layout.too_small(), "{area:?}");
            assert!(content.height > 0, "{area:?}");
            assert_eq!(layout.document_size(), (content.width, content.height));
        }
    }

    /// Only the welcome flag, the session label and the widths of tab labels
    /// count as background changes; any other signature input or a resize does
    /// not.
    #[test]
    fn only_background_changed_accepts_only_background_state() {
        let mut base = LayoutSnapshot::new(WIDE, false, 1);
        base.signature.tabs = vec![(TabId(1), 9), (TabId(2), 9)].into();
        let changed = |edit: fn(&mut LayoutSnapshot)| {
            let mut next = base.clone();
            edit(&mut next);
            base.only_background_changed(&next)
        };
        assert!(changed(|_| {}));
        assert!(changed(|next| next.signature.welcome = true));
        assert!(changed(
            |next| next.signature.session = Some(("Session 1".into(), None))
        ));
        assert!(!changed(|next| next.area = COMPACT));
        assert!(!changed(|next| {
            next.signature.active = Some(crate::editor::TabId(1));
        }));
        assert!(changed(
            |next| Arc::make_mut(&mut next.signature.tabs)[1].1 = 7
        ));
        assert!(!changed(
            |next| Arc::make_mut(&mut next.signature.tabs).swap(0, 1)
        ));
        assert!(!changed(|next| next.signature.tabs = [(TabId(1), 9)].into()));
        assert!(!changed(|next| next.signature.modal = 15));
        assert!(!changed(|next| next.signature.settings_starting = true));
        assert!(!changed(|next| next.signature.settings_epoch = 1));
        assert!(!changed(|next| next.signature.settings_page = 1));
    }

    fn session(label: &str) -> crate::editor::shared::SessionRow {
        crate::editor::shared::SessionRow {
            id: crate::recovery::Id::fresh().unwrap(),
            membership: 1,
            label: label.into(),
            name: Some(label.into()),
            default: false,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        }
    }

    /// An app attached to `name` with one tab per label, the first one active.
    fn workspace(name: &str, labels: &[&str]) -> AppState {
        let mut app = AppState::new();
        app.screen.session = Some(session(name));
        app.screen.tabs = labels
            .iter()
            .enumerate()
            .map(|(index, label)| TabSummary::sample(TabId(index as u64 + 1), label))
            .collect();
        app.screen.tab = Some(TabId(1));
        app
    }

    fn draw(app: &mut AppState, area: Rect) -> (LayoutSnapshot, ratatui::buffer::Buffer) {
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal.draw(|frame| render(frame, app, &layout)).unwrap();
        (layout, terminal.backend().buffer().clone())
    }

    /// One screen row as text. A wide character's trailing cell is skipped.
    fn line(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        let mut text = String::new();
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            text.push_str(symbol);
            x += (symbol.width() as u16).max(1);
        }
        text
    }

    /// Six tabs whose names exceed the 30-cell heading limit, the last active.
    fn long_tabs() -> AppState {
        let labels: Vec<String> = (1..=6)
            .map(|n| format!("quarterly-release-planning-{n}.txt"))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut app = workspace("Work", &labels);
        app.screen.tab = Some(TabId(6));
        app
    }

    fn pointer(app: &mut AppState, layout: &LayoutSnapshot, kind: MouseEventKind, x: u16) {
        app.input(
            crate::input::Input::Pointer(crossterm::event::MouseEvent {
                kind,
                column: x,
                row: 0,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }),
            layout,
        );
    }

    fn click(app: &mut AppState, layout: &LayoutSnapshot, control: Control) -> u16 {
        let x = layout.target_area(control).expect("visible control").x;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            pointer(app, layout, kind, x);
        }
        x
    }

    /// U6. Headings show up to 30 cells and truncate with an ellipsis; when
    /// tabs do not fit, headings shrink toward 16 cells and counted arrows
    /// mark the hidden sides.
    /// A1b: only Open offers Open Folder; Save, Export, Follow and a remote
    /// tab's Save never do, at any size.
    #[test]
    fn only_the_open_picker_offers_open_folder() {
        use crate::picker::{Dialog, Mode};
        for (width, height) in [(80, 24), (40, 8)] {
            for mode in [
                Mode::Open,
                Mode::Save,
                Mode::Export,
                Mode::Follow,
                Mode::SaveRemote,
            ] {
                let mut app = AppState::new();
                app.modal = Some(Modal::Open(Box::new(Dialog::new("/tmp".into(), mode))));
                let layout = LayoutSnapshot::for_app(Rect::new(0, 0, width, height), &app, 1);
                assert_eq!(
                    layout.contains(Control::PickerOpenFolder),
                    mode == Mode::Open,
                    "{mode:?} at {width}×{height}"
                );
            }
        }
    }

    /// The accents come from xterm's fixed 256-colour cube, which themes do
    /// not repaint, and each keeps at least 3:1 contrast (WCAG's floor for
    /// non-text and large text) on black, white, and common near-black and
    /// near-white backgrounds.
    #[test]
    fn accents_are_fixed_shades_that_read_on_light_and_dark() {
        fn rgb(index: u8) -> [f64; 3] {
            const LEVELS: [f64; 6] = [0.0, 95.0, 135.0, 175.0, 215.0, 255.0];
            let cube = usize::from(index - 16);
            [LEVELS[cube / 36], LEVELS[cube / 6 % 6], LEVELS[cube % 6]]
        }
        fn luminance([r, g, b]: [f64; 3]) -> f64 {
            let linear = |c: f64| {
                let c = c / 255.0;
                if c <= 0.039_28 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        for accent in [ACCENT_BLUE, ACCENT_ORANGE] {
            let Color::Indexed(index) = accent else {
                panic!("{accent:?} is a themed color");
            };
            assert!((16..=231).contains(&index), "{index} is outside the cube");
            let accent = luminance(rgb(index));
            for background in [0.0, 30.0, 245.0, 255.0] {
                let background = luminance([background; 3]);
                let (high, low) = (accent.max(background), accent.min(background));
                let ratio = (high + 0.05) / (low + 0.05);
                assert!(ratio >= 3.0, "{index} on {background}: {ratio:.2}");
            }
        }
    }

    /// Dialog buttons show focus as bold reverse video in the terminal's own
    /// colors, whatever their role color, so focus reads on light themes.
    #[test]
    fn focused_dialog_buttons_use_reverse_video() {
        use crate::picker::Mode;
        for control in [
            Control::PickerOpen,
            Control::PickerOpenFolder,
            Control::PathCancel,
        ] {
            let mut app = picker_app(Mode::Open, false, false);
            app.focus = Some(control);
            let (layout, buffer) = draw(&mut app, WIDE);
            let rect = layout.target_area(control).unwrap();
            let cell = &buffer[(rect.x, rect.y)];
            assert_eq!(cell.symbol(), ">", "{control:?}");
            assert!(
                cell.modifier.contains(Modifier::REVERSED | Modifier::BOLD),
                "{control:?}"
            );
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Reset, Color::Reset),
                "{control:?}"
            );
        }
    }

    #[test]
    fn tab_strip_truncates_and_marks_hidden_tabs() {
        let mut app = long_tabs();
        app.screen.tabs = app.screen.tabs[..1].into();
        app.screen.tab = Some(TabId(1));
        let (layout, buffer) = draw(&mut app, WIDE);
        let header = line(&buffer, 0);
        assert!(
            header.starts_with("│quarterly-release-planning-1… ×│"),
            "{header}"
        );
        assert_eq!(
            layout.target_area(Control::Tab(TabId(1))).unwrap().width,
            30
        );

        let mut app = long_tabs();
        let (layout, buffer) = draw(&mut app, WIDE);
        let header = line(&buffer, 0);
        assert!(header.starts_with("‹4  │quarterly-"), "{header}");
        assert!(!header.contains('›'), "{header}");
        for id in [5, 6] {
            let area = layout.target_area(Control::Tab(TabId(id))).unwrap();
            assert!((16..30).contains(&area.width), "{id}: {area:?}");
        }
        assert!(layout.target_area(Control::Tab(TabId(4))).is_none());
        assert!(layout.target_area(Control::TabStripNext).is_none());
        let order: Vec<_> = layout.targets.iter().map(|t| t.control).collect();
        let prev = order
            .iter()
            .position(|&c| c == Control::TabStripPrev)
            .unwrap();
        let first = order
            .iter()
            .position(|&c| c == Control::Tab(TabId(5)))
            .unwrap();
        assert!(
            prev < first,
            "the left arrow precedes the headings in focus order"
        );

        // The arrow keeps at least three heading cells at 40 columns.
        let mut app = long_tabs();
        let (layout, buffer) = draw(&mut app, COMPACT);
        let header = line(&buffer, 0);
        assert!(header.starts_with("‹5 │"), "{header}");
        assert!(layout.target_area(Control::Tab(TabId(6))).unwrap().width >= 2);
        assert!(header.contains('×'), "{header}");
    }

    /// U6. Arrows, the wheel and keyboard activation shift the strip by one
    /// tab within bounds; clicking a visible heading keeps the strip in place,
    /// and a switch from elsewhere brings the active tab back into view.
    #[test]
    fn tab_strip_scrolls_by_arrow_wheel_and_keyboard() {
        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        click(&mut app, &layout, Control::TabStripPrev);
        let (layout, buffer) = draw(&mut app, WIDE);
        let header = line(&buffer, 0);
        assert!(header.starts_with("‹3  │quarterly-"), "{header}");
        assert!(header.contains("1›│ [Work]"), "{header}");
        assert!(layout.target_area(Control::Tab(TabId(4))).is_some());
        assert_eq!(
            app.screen.tab,
            Some(TabId(6)),
            "scrolling keeps the active tab"
        );

        // Wheel up or left shows earlier tabs; down or right later ones.
        for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollLeft] {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, kind, 20);
        }
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(
            line(&buffer, 0).starts_with("‹1  │"),
            "{}",
            line(&buffer, 0)
        );
        pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(!line(&buffer, 0).contains('‹'), "{}", line(&buffer, 0));
        pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        let (layout, _) = draw(&mut app, WIDE);
        assert!(
            layout.target_area(Control::Tab(TabId(1))).is_some(),
            "stops at the first tab"
        );
        for _ in 0..6 {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, MouseEventKind::ScrollRight, 20);
        }
        let (_, buffer) = draw(&mut app, WIDE);
        assert!(
            line(&buffer, 0).starts_with("‹4  │"),
            "stops at the last tab"
        );
        // The stored position is the clamped one, so a narrower window keeps it.
        let (_, buffer) = draw(&mut app, COMPACT);
        assert!(line(&buffer, 0).starts_with("‹4 │"), "{}", line(&buffer, 0));
        let (layout, _) = draw(&mut app, WIDE);
        // Scrolling past the end is not remembered: one notch back moves.
        pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(
            line(&buffer, 0).starts_with("‹3  │"),
            "{}",
            line(&buffer, 0)
        );
        pointer(&mut app, &layout, MouseEventKind::ScrollDown, 20);
        let (layout, _) = draw(&mut app, WIDE);

        // Enter on a focused arrow shifts the strip too.
        app.focus = Some(Control::TabStripPrev);
        app.input(crate::input::Input::Command(Command::Activate), &layout);
        let (layout, _) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(4))).is_some());

        // Clicking a visible heading switches without moving the strip.
        click(&mut app, &layout, Control::Tab(TabId(4)));
        app.screen.tab = Some(TabId(4));
        let (layout, _) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(4))).is_some());
        assert!(layout.target_area(Control::Tab(TabId(5))).is_some());

        // A switch made elsewhere returns the strip to show the active tab.
        app.screen.tab = Some(TabId(1));
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(1))).is_some());
        assert!(
            line(&buffer, 0).contains("4›│ [Work]"),
            "{}",
            line(&buffer, 0)
        );
    }

    /// U6. A divider separates the strip from the header buttons, and while
    /// tabs are hidden the headings start after a fixed left-arrow slot, so
    /// they do not shift as the arrow appears, disappears or gains a digit.
    #[test]
    fn tab_strip_divider_and_steady_left_slot() {
        let mut app = workspace("Work", &["notes.md", "todo.txt"]);
        let (layout, buffer) = draw(&mut app, WIDE);
        let header = line(&buffer, 0);
        assert!(header.starts_with("│notes.md ×│todo.txt ×│ "), "{header}");
        assert!(header.contains(" │ [Work]"), "{header}");
        let button = layout.target_area(Control::Sessions).unwrap().x;
        assert_eq!(layout.tab_scroll.unwrap().area.right(), button - 2);
        assert_eq!(layout.hit(button - 2, 0), Some(Control::TabDivider));
        assert_eq!(layout.hit(button - 1, 0), None);
        assert_eq!(layout.target_area(Control::Tab(TabId(1))).unwrap().x, 1);

        let mut app = long_tabs();
        let mut columns = Vec::new();
        for step in 0..6 {
            let (layout, buffer) = draw(&mut app, WIDE);
            let scroll = layout.tab_scroll.unwrap();
            let first = app.screen.tabs[scroll.start].id;
            columns.push(layout.target_area(Control::Tab(first)).unwrap().x);
            assert!(
                line(&buffer, 0).contains("│ [Work]"),
                "{}",
                line(&buffer, 0)
            );
            if step == 4 {
                assert!(!line(&buffer, 0).contains('‹'), "{}", line(&buffer, 0));
            }
            pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        }
        assert!(columns.iter().all(|&x| x == 5), "{columns:?}");

        // The last heading's divider and the header divider never double up,
        // and the right arrow sits directly before the header divider.
        for width in 40..=120 {
            for count in 1..=6 {
                let mut app = long_tabs();
                app.screen.tabs = app.screen.tabs[..count].into();
                app.screen.tab = Some(TabId(count as u64));
                let (layout, buffer) = draw(&mut app, Rect::new(0, 0, width, 8));
                let header = line(&buffer, 0);
                assert!(!header.contains("││"), "{width}: {header}");
                if let Some(next) = layout.target_area(Control::TabStripNext) {
                    let divider = layout.tab_scroll.unwrap().area.right();
                    assert_eq!(next.right(), divider, "{width}: {header}");
                }
            }
        }

        // On the narrowest strips the arrows are kept or dropped for the
        // whole scroll, so the heading column never jumps as a count gains
        // a digit.
        for width in [40, 41, 42] {
            let labels: Vec<String> = (1..=13)
                .map(|n| format!("quarterly-release-planning-{n}.txt"))
                .collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let mut app = workspace("a-very-long-session-name-here", &labels);
            app.screen.tab = Some(TabId(1));
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..14 {
                let (layout, _) = draw(&mut app, Rect::new(0, 0, width, 24));
                let scroll = layout.tab_scroll.unwrap();
                let first = app.screen.tabs[scroll.start].id;
                seen.insert((
                    layout.target_area(Control::Tab(first)).unwrap().x,
                    layout.contains(Control::TabStripNext)
                        || layout.contains(Control::TabStripPrev),
                ));
                pointer(&mut app, &layout, MouseEventKind::ScrollDown, 1);
            }
            assert_eq!(seen.len(), 1, "{width}: {seen:?}");
        }

        // Two-digit counts fit the same slot.
        let labels: Vec<String> = (1..=20)
            .map(|n| format!("quarterly-release-planning-{n}.txt"))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut app = workspace("Work", &labels);
        app.screen.tab = Some(TabId(20));
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(
            line(&buffer, 0).starts_with("‹18 │quarterly-"),
            "{}",
            line(&buffer, 0)
        );
        assert_eq!(layout.target_area(Control::Tab(TabId(19))).unwrap().x, 5);
    }

    /// C6. With 150 tabs both arrows show three-digit counts whole, the
    /// headings keep their column. Arrows need a strip of 11 cells with up to
    /// 100 tabs and 13 beyond; a narrower one has none.
    #[test]
    fn tab_strip_shows_three_digit_counts() {
        let labels: Vec<String> = (1..=150)
            .map(|n| format!("quarterly-release-planning-{n}.txt"))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let last = TabId(150);
        // Strips of 13 cells, the narrowest with arrows at this many tabs.
        let narrow = Rect::new(0, 0, 42, 8);
        let mut app = workspace("Work", &labels);
        for (active, area, prev, next) in [
            (TabId(1), WIDE, 0, 148),
            (last, WIDE, 148, 0),
            (TabId(1), narrow, 0, 149),
            (last, narrow, 149, 0),
            (TabId(125), narrow, 124, 25),
            (TabId(26), narrow, 25, 124),
        ] {
            app.screen.tab = Some(active);
            let (layout, buffer) = draw(&mut app, area);
            let header = line(&buffer, 0);
            let scroll = layout.tab_scroll.unwrap();
            assert_eq!((scroll.start, scroll.total - scroll.end), (prev, next));
            if prev > 0 {
                assert!(header.starts_with(&format!("{:<4}│", format!("‹{prev}"))));
            }
            if next > 0 {
                assert!(header.contains(&format!("{next}›│")), "{header}");
            }
            let first = app.screen.tabs[scroll.start].id;
            assert_eq!(layout.target_area(Control::Tab(first)).unwrap().x, 5);
        }
        for (count, narrowest) in [(2, 11), (11, 11), (100, 11), (101, 13), (150, 13)] {
            let mut app = workspace("Work", &labels[..count]);
            app.screen.tab = Some(TabId(1));
            for width in 40..=43 {
                let (layout, _) = draw(&mut app, Rect::new(0, 0, width, 8));
                let strip = layout.tab_scroll.unwrap().area.width;
                assert_eq!(strip, width - 29);
                assert_eq!(
                    layout.contains(Control::TabStripNext),
                    strip >= narrowest,
                    "{count} tabs in {strip} cells"
                );
            }
        }
    }

    /// U6. A scroll position does not return after switching away and back,
    /// a heading click with nothing hidden pins nothing, and a focused
    /// arrow that disappears hands focus to the nearest heading.
    #[test]
    fn tab_strip_scroll_is_forgotten_and_keeps_keyboard_focus() {
        let mut app = long_tabs();
        for _ in 0..5 {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        }
        let (layout, _) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(6))).is_none());
        app.screen.tab = Some(TabId(3));
        draw(&mut app, WIDE);
        app.screen.tab = Some(TabId(6));
        let (layout, _) = draw(&mut app, WIDE);
        assert!(
            layout.target_area(Control::Tab(TabId(6))).is_some(),
            "{:?}",
            layout.tab_scroll
        );

        // Everything fits: a heading click and a wheel notch pin nothing,
        // so a narrower window still shows the active tab.
        let wide = Rect::new(0, 0, 160, 24);
        let mut app = workspace(
            "Work",
            &[
                "f-1.txt", "f-2.txt", "f-3.txt", "f-4.txt", "f-5.txt", "f-6.txt",
            ],
        );
        let (layout, _) = draw(&mut app, wide);
        pointer(&mut app, &layout, MouseEventKind::ScrollDown, 2);
        click(&mut app, &layout, Control::Tab(TabId(6)));
        app.screen.tab = Some(TabId(6));
        let (layout, _) = draw(&mut app, Rect::new(0, 0, 50, 24));
        assert!(
            layout.target_area(Control::Tab(TabId(6))).is_some(),
            "{:?}",
            layout.tab_scroll
        );

        // Enter on `‹1` scrolls to the start; focus moves to the first heading.
        let mut app = long_tabs();
        for _ in 0..3 {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        }
        let (layout, _) = draw(&mut app, WIDE);
        app.focus = Some(Control::TabStripPrev);
        app.input(crate::input::Input::Command(Command::Activate), &layout);
        let (layout, _) = draw(&mut app, WIDE);
        assert!(!layout.contains(Control::TabStripPrev));
        assert_eq!(app.focus, Some(Control::Tab(TabId(1))));
        // Enter on the right arrow at the end moves focus to the last heading.
        for _ in 0..4 {
            let (layout, _) = draw(&mut app, WIDE);
            app.focus = Some(Control::TabStripNext);
            app.input(crate::input::Input::Command(Command::Activate), &layout);
        }
        let (layout, _) = draw(&mut app, WIDE);
        assert!(!layout.contains(Control::TabStripNext));
        assert_eq!(app.focus, Some(Control::Tab(TabId(6))));
    }

    /// U1, U6. Space activates a focused header button or strip control,
    /// like Enter, through the real key mapping.
    #[test]
    fn space_activates_header_and_strip_controls() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let space =
            || crate::input::Input::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        app.focus = Some(Control::TabStripPrev);
        assert!(app.input(space(), &layout).is_none());
        let (layout, _) = draw(&mut app, WIDE);
        assert_eq!(layout.tab_scroll.unwrap().start, 3, "the strip scrolled");

        app.focus = Some(Control::Tabs);
        app.input(space(), &layout);
        assert!(matches!(app.modal, Some(Modal::Tabs(_))), "{:?}", app.modal);

        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        app.focus = Some(Control::Sessions);
        app.input(space(), &layout);
        assert!(
            matches!(app.modal, Some(Modal::Sessions(_))),
            "{:?}",
            app.modal
        );
    }

    /// U6. A heading switch keeps the strip only until the editor has
    /// handled it: a refused or no-op switch forgets the position, and any
    /// other switch request forgets a scroll even if the editor's screens
    /// never show the intermediate tab.
    #[test]
    fn tab_strip_pins_end_with_their_switch() {
        // Delivers a screen with the given active tab and acknowledgement.
        fn screen(app: &mut AppState, tab: u64, acknowledged: u64) {
            let mut next = app.screen.clone();
            next.tab = Some(TabId(tab));
            next.acknowledged = acknowledged;
            app.update(next, false);
        }
        let narrow = Rect::new(0, 0, 50, 24);

        // Refused as busy: the switch is never submitted.
        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        click(&mut app, &layout, Control::Tab(TabId(5)));
        screen(&mut app, 6, 1);
        let (layout, _) = draw(&mut app, narrow);
        assert!(layout.target_area(Control::Tab(TabId(6))).is_some());

        // Submitted but handled without switching: forgotten once acknowledged.
        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        click(&mut app, &layout, Control::Tab(TabId(5)));
        app.tab_switch_submitted(7);
        screen(&mut app, 6, 6);
        assert!(
            app.strip_first().is_some(),
            "kept while the switch is pending"
        );
        screen(&mut app, 6, 7);
        let (layout, _) = draw(&mut app, narrow);
        assert!(layout.target_area(Control::Tab(TabId(6))).is_some());

        // Lands: the strip stays where it was.
        let mut app = long_tabs();
        let (layout, _) = draw(&mut app, WIDE);
        pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        let (layout, _) = draw(&mut app, WIDE);
        click(&mut app, &layout, Control::Tab(TabId(4)));
        app.tab_switch_submitted(9);
        screen(&mut app, 4, 9);
        let (layout, _) = draw(&mut app, WIDE);
        assert_eq!(layout.tab_scroll.unwrap().start, 3);

        // Clicking the active heading in a scrolled strip keeps the strip:
        // the switch it sends is the strip's own.
        let mut app = long_tabs();
        app.screen.tab = Some(TabId(5));
        let (layout, _) = draw(&mut app, WIDE);
        pointer(&mut app, &layout, MouseEventKind::ScrollDown, 20);
        let (layout, _) = draw(&mut app, WIDE);
        let start = layout.tab_scroll.unwrap().start;
        let x = layout.target_area(Control::Tab(TabId(5))).unwrap().x;
        let mut intents = Vec::new();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            intents.push(app.input(
                crate::input::Input::Pointer(crossterm::event::MouseEvent {
                    kind,
                    column: x,
                    row: 0,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                }),
                &layout,
            ));
        }
        assert!(matches!(
            intents.as_slice(),
            [None, Some(Intent::Editor(Action::Switch(TabId(5))))]
        ));
        app.tab_switch_submitted(20);
        screen(&mut app, 5, 20);
        let (layout, _) = draw(&mut app, WIDE);
        assert_eq!(layout.tab_scroll.unwrap().start, start);

        // Clicking B and then A before B lands sends both switches, so A,
        // the last click, wins.
        let mut app = long_tabs();
        app.screen.tab = Some(TabId(5));
        let (layout, _) = draw(&mut app, WIDE);
        let switch_to = |app: &mut AppState, tab: u64| {
            let x = layout.target_area(Control::Tab(TabId(tab))).unwrap().x;
            let mut last = None;
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                last = app.input(
                    crate::input::Input::Pointer(crossterm::event::MouseEvent {
                        kind,
                        column: x,
                        row: 0,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    }),
                    &layout,
                );
            }
            last
        };
        assert!(matches!(
            switch_to(&mut app, 4),
            Some(Intent::Editor(Action::Switch(TabId(4))))
        ));
        app.tab_switch_submitted(30);
        assert!(matches!(
            switch_to(&mut app, 5),
            Some(Intent::Editor(Action::Switch(TabId(5))))
        ));

        // A window wide enough for every tab forgets the scroll, so
        // narrowing again shows the active tab.
        let mut app = long_tabs();
        for _ in 0..5 {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        }
        let (layout, _) = draw(&mut app, Rect::new(0, 0, 260, 24));
        assert_eq!(layout.tab_scroll.unwrap().last_start, 0, "every tab fits");
        let (layout, _) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(6))).is_some());

        // A switch requested elsewhere forgets a scroll at once, so a quick
        // away-and-back that the screens never show cannot restore it.
        let mut app = long_tabs();
        for _ in 0..5 {
            let (layout, _) = draw(&mut app, WIDE);
            pointer(&mut app, &layout, MouseEventKind::ScrollUp, 20);
        }
        app.tab_switch_submitted(12);
        screen(&mut app, 6, 13);
        let (layout, _) = draw(&mut app, WIDE);
        assert!(layout.target_area(Control::Tab(TabId(6))).is_some());
    }

    /// U1. The session button carries the name, truncates to keep 12 tab-strip
    /// cells, and the header buttons are separated by inert one-cell gaps.
    #[test]
    fn session_button_shows_and_fits_the_session_name() {
        let long = "Quarterly planning and release notes";
        for (area, name, label) in [
            (WIDE, "Session 1", "[Session 1]"),
            (WIDE, long, "[Quarterly planning …]"),
            (COMPACT, "Session 1", "[Sess…]"),
            (COMPACT, "Work", "[Work]"),
            (COMPACT, long, "[Quar…]"),
            (COMPACT, "A", "[A]"),
            (WIDE, "A", "[A]"),
            // Wide characters truncate to whole graphemes; the button fits the label.
            (Rect::new(0, 0, 41, 8), "界界界界界界界界界界", "[界界…]"),
        ] {
            let mut app = workspace(name, &["a.txt"]);
            let (layout, buffer) = draw(&mut app, area);
            let header = line(&buffer, 0);
            let expected = format!("{label} [Tabs] [Menu] [Quit]");
            assert!(header.ends_with(&expected), "{name} at {area:?}: {header}");
            let button = layout.target_area(Control::Sessions).unwrap();
            assert_eq!(button.width as usize, label.width(), "{header}");
            assert!(
                button.x >= MIN_TAB_STRIP_WIDTH,
                "tab strip keeps 12 cells: {header}"
            );
            let mut x = button.x;
            for control in WORKSPACE_BUTTONS {
                let area = layout.target_area(control).unwrap();
                assert_eq!(area.x, x, "{control:?} follows a one-cell gap: {header}");
                if control != Control::Quit {
                    assert_eq!(layout.hit(area.right(), 0), None, "gap after {control:?}");
                }
                x = area.right() + 1;
            }
            assert_eq!(x - 1, area.width, "right-aligned: {header}");
        }
    }

    /// The header says on which server the session is, also when its own name is long.
    #[test]
    fn session_button_keeps_the_name_of_the_server() {
        use crate::ssh::address::{Kind, Server};
        let label = |name: &str, server: &str, cells: u16| {
            let mut app = workspace(name, &[]);
            let session = app.screen.session.as_mut().unwrap();
            session.server = Some(Server::picked(server, Kind::Target));
            session.label = format!("{name} @ {server}");
            session_name(app.screen.session.as_ref().unwrap(), cells)
        };
        for (name, server, cells, expected) in [
            ("Session 3", "web1", 20, "Session 3 @ web1"),
            ("api-gateway-service", "web1", 20, "api-gateway-… @ web1"),
            ("notes", "production-eu-1", 20, "notes @ production-…"),
            ("api-gateway", "production-eu-1", 20, "api-… @ production-…"),
            ("a @ b and more", "web1", 16, "a @ b an… @ web1"),
            ("api-gateway", "web1", 9, "api-gate…"),
            ("界界界界界界", "web1", 16, "界界界界… @ web1"),
        ] {
            let fitted = label(name, server, cells);
            assert_eq!(fitted, expected);
            assert!(fitted.width() <= usize::from(cells));
        }
    }

    /// U1. Click and keyboard activation of the session button open Sessions.
    #[test]
    fn session_button_opens_the_sessions_pane() {
        use crate::input::Input;
        for keyboard in [false, true] {
            let mut app = workspace("Work", &["a.txt"]);
            let (layout, _) = draw(&mut app, WIDE);
            let button = layout.target_area(Control::Sessions).unwrap();
            let intent = if keyboard {
                app.focus = Some(Control::Sessions);
                app.input(Input::Command(Command::Activate), &layout)
            } else {
                let press = |kind| {
                    Input::Pointer(crossterm::event::MouseEvent {
                        kind,
                        column: button.x + 2,
                        row: 0,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    })
                };
                use crossterm::event::{MouseButton, MouseEventKind};
                app.input(press(MouseEventKind::Down(MouseButton::Left)), &layout);
                app.input(press(MouseEventKind::Up(MouseButton::Left)), &layout)
            };
            assert!(
                matches!(
                    intent,
                    Some(crate::app::Intent::Editor(
                        crate::editor::Action::ListSessions(None)
                    ))
                ),
                "keyboard {keyboard}: {intent:?}"
            );
            assert!(matches!(app.modal, Some(Modal::Sessions(_))));
        }
    }

    /// U2. Header buttons use the role colors.
    #[test]
    fn header_buttons_use_role_colors() {
        let mut app = workspace("Work", &["a.txt", "b.txt"]);
        let (layout, buffer) = draw(&mut app, WIDE);
        for (control, color) in [
            // Orange, not the theme's blue, which is too dark to read on
            // some dark profiles (Terminal.app's default).
            (Control::Sessions, ACCENT_ORANGE),
            (Control::Tabs, ACCENT_BLUE),
            (Control::Menu, Color::Magenta),
            (Control::Quit, Color::Red),
        ] {
            let area = layout.target_area(control).unwrap();
            assert_eq!(buffer[(area.x + 1, 0)].fg, color, "{control:?}");
        }
    }

    #[test]
    fn document_fields_disappear_in_priority_order() {
        let mut fields = crate::app::DocumentFields {
            cursor: "Ln 12, Col 8".into(),
            carets: None,
            lines: Some("248 lines".into()),
            size: Some("6.2 KiB".into()),
            line_ending: LineEndingStatus::Known(crate::document::Newline::Lf),
            file_type: Some("Rust"),
        };
        let thresholds = [
            "",
            "│ Ln 12, Col 8",
            "│ Ln 12, Col 8 │ LF",
            "│ Ln 12, Col 8 │ LF │ Rust",
            "│ Ln 12, Col 8 │ 248 lines │ LF │ Rust",
            "│ Ln 12, Col 8 │ 248 lines · 6.2 KiB │ LF │ Rust",
        ];
        for available in 0..=80 {
            let expected = thresholds
                .iter()
                .rfind(|text| footer_text_width(text) <= available);
            assert_eq!(
                &footer_document_fields(&fields, available),
                expected.unwrap(),
                "{available}"
            );
        }
        fields.line_ending = LineEndingStatus::Detecting;
        assert_eq!(
            footer_document_fields(&fields, 80),
            "│ Ln 12, Col 8 │ 248 lines · 6.2 KiB │ Rust"
        );
    }

    #[test]
    fn status_bar_preserves_visible_feedback_and_controls() {
        use crate::{
            document::Cancellation,
            editor::StreamStatus,
            input::Input,
            status::{Severity, StatusMessage},
        };
        use std::sync::Arc;

        fn set_status(app: &mut AppState, severity: Severity, message: &str) {
            app.show_notice(StatusMessage::new(severity, message));
        }

        let mut failures = Vec::new();
        for width in [40, 80] {
            let area = Rect::new(0, 0, width, 24);
            let mut app = AppState::new();
            app.screen.tab = Some(TabId(1));
            let paste_hint = format!("Receiving paste | kill -USR1 {}", std::process::id());
            let unicode_warning = format!("Warning: {}", "لا".repeat(16));
            for (state, prefix, cursor_at) in [
                ("short", "Ready", 40),
                (
                    "warning",
                    "Warning: A very long warning keeps its whole visible prefix even in a narrow terminal.",
                    81,
                ),
                ("unicode warning", unicode_warning.as_str(), 80),
                (
                    "notices",
                    "User config | Syntax config error | Error: Read | working | Cancelled",
                    81,
                ),
                ("working", "User config | Ready | working", 80),
                ("minimized", "Ready | Searching…", 40),
                ("clipboard", "Desktop clipboard unavailable", 80),
                (
                    "guard",
                    "Waiting for tab state or save | Escape cancels",
                    80,
                ),
                (
                    "guard and save all",
                    "Save All: 3 of 10 saved | Escape cancels Quit",
                    80,
                ),
                ("paste", paste_hint.as_str(), 80),
                ("cancelling", "Cancelling paste", 40),
                ("follow", "Ready", 40),
            ] {
                match state {
                    "short" => set_status(&mut app, Severity::Info, "Ready"),
                    "warning" | "unicode warning" => set_status(
                        &mut app,
                        Severity::Warning,
                        prefix.trim_start_matches("Warning: "),
                    ),
                    "notices" => {
                        app.settings.user_config = true;
                        app.screen.syntax_notice = Some(Arc::from("invalid query"));
                        app.pending = true;
                        Arc::make_mut(&mut app.screen.search).message = "Cancelled".into();
                        set_status(&mut app, Severity::Error, "Read");
                    }
                    "working" => {
                        app.screen.syntax_notice = None;
                        Arc::make_mut(&mut app.screen.search).message.clear();
                        set_status(&mut app, Severity::Info, "Ready");
                    }
                    "minimized" => {
                        app.settings.user_config = false;
                        app.pending = false;
                        app.search.minimized = true;
                        Arc::make_mut(&mut app.screen.search).busy = true;
                    }
                    "clipboard" => {
                        app.search.minimized = false;
                        app.pending = true;
                        set_status(&mut app, Severity::Info, prefix);
                    }
                    "guard" => app.expect_guard(1),
                    "guard and save all" => {
                        app.expect_guard_for(1, After::Quit);
                        app.screen.save_all = Some(crate::editor::SaveAllProgress {
                            saved: 3,
                            total: 10,
                            waits_for: None,
                        });
                    }
                    "paste" => {
                        let layout = LayoutSnapshot::for_app(area, &app, 1);
                        app.input(Input::PasteStarted(Cancellation::default()), &layout);
                    }
                    "cancelling" => assert!(app.cancel_receiving_paste()),
                    "follow" => {
                        app = AppState::new();
                        app.screen.tab = Some(TabId(1));
                        app.screen.stream = Some(StreamStatus::default());
                        set_status(&mut app, Severity::Info, "Ready");
                    }
                    _ => unreachable!(),
                }
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                terminal.draw(|frame| render(frame, &app, &layout)).unwrap();
                let buffer = terminal.backend().buffer();
                let row: String = (0..width).map(|x| buffer[(x, 23)].symbol()).collect();
                eprintln!("{width} {state}: {row:?}");
                let prefix: String = prefix.chars().take(width as usize).collect();
                if !row.starts_with(&prefix) {
                    failures.push(format!("{width} {state}: expected {prefix:?} in {row:?}"));
                }
                let cursor = row
                    .split_once("Follow: ")
                    .map_or(row.as_str(), |(head, _)| head);
                if width >= cursor_at && !cursor.trim_end().ends_with("│ Ln …, Col …") {
                    failures.push(format!("{width} {state}: missing right-aligned position"));
                } else if width < cursor_at && cursor.contains('│') {
                    failures.push(format!("{width} {state}: position must yield to messages"));
                }
                if (0..width).any(|x| {
                    let cell = &buffer[(x, 23)];
                    cell.fg != Color::Reset || cell.bg != Color::Reset
                }) {
                    failures.push(format!("{width} {state}: incomplete footer colors"));
                }
                if state == "follow" {
                    assert_eq!(layout.hit(width - 1, 23), None);
                    assert!(!row.contains("Follow"), "{width}: {row:?}");
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn help_explains_unavailable_configuration_directory() {
        let mut app = AppState::new();
        app.help = true;
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(frame, &app, &layout)).unwrap();
        let buffer = terminal.backend().buffer();
        let message = "Config unavailable. Use an absolute XDG_CONFIG_HOME or HOME.";
        assert!((0..24).any(|y| {
            let line: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
            line.contains(message)
        }));
    }

    /// Compact ASCII spans paint only the selected cells, preserving their individual hit positions.
    #[test]
    fn ascii_span_selection_is_cell_exact() {
        use crate::{
            document::{Cancellation, Document, Edit, OpenOptions, TextRange},
            text::{Checkpoints, Position, Text, ViewRequest},
        };
        use std::sync::Arc;
        let mut document = Document::new(OpenOptions::default()).unwrap();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: "abcdef",
                }],
                &Cancellation::default(),
            )
            .unwrap();
        let snapshot = document.snapshot().unwrap();
        let cancel = Cancellation::default();
        let position = Position {
            caret: 4,
            anchor: 2,
        };
        let view = Text::new(&snapshot, &cancel)
            .view(
                ViewRequest {
                    position,
                    top: 0,
                    left: 0,
                    width: 80,
                    height: 20,
                    reveal: crate::text::Reveal::None,
                    gutter: 0,
                    generation: 1,
                },
                &mut Checkpoints::default(),
                &crate::text::LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.rows[0].spans.len(), 1);
        assert_eq!(view.rows[0].hit(3), 3);
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.position = position;
        app.screen.view = Some(Arc::new(view));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(frame, &app, &layout)).unwrap();
        for x in 0..6 {
            assert_eq!(
                terminal.backend().buffer()[(x, 2)].bg,
                if (2..4).contains(&x) {
                    Color::Blue
                } else {
                    Color::Reset
                }
            );
        }
    }

    /// Lay out `text` with a 4-cell gutter, caret at `caret`, from `top`.
    fn gutter_view(text: &str, caret: u64, top: u64) -> crate::text::View {
        use crate::{
            document::{Cancellation, Document, Edit, OpenOptions, TextRange},
            text::{Checkpoints, Position, Text, ViewRequest},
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
        Text::new(&snapshot, &Cancellation::default())
            .view(
                ViewRequest {
                    position: Position {
                        caret,
                        anchor: caret,
                    },
                    top,
                    left: 0,
                    width: 80,
                    height: 20,
                    reveal: crate::text::Reveal::None,
                    gutter: 4,
                    generation: 1,
                },
                &mut Checkpoints::default(),
                &crate::text::LayoutBudget::shared(),
            )
            .unwrap()
    }

    /// Render `app` at 80×24 and return the buffer.
    fn draw_80x24(app: &AppState) -> ratatui::buffer::Buffer {
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), app, 1);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(frame, app, &layout)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// Text of buffer row `y` from column `x`, `width` cells.
    fn cells(buffer: &ratatui::buffer::Buffer, x: u16, y: u16, width: u16) -> String {
        (x..x + width).map(|x| buffer[(x, y)].symbol()).collect()
    }

    /// A1/A12: Absolute numbers are right-aligned and dim with the caret's
    /// number bold; Relative shows the caret's own number left-aligned and
    /// bold and distances elsewhere; rows past the end stay blank; the text
    /// and the caret start after the gutter; the gutter takes no selection.
    #[test]
    fn gutter_numbers_absolute_and_relative() {
        use std::sync::Arc;
        let mut app = AppState::new();
        app.screen.loading = false;
        set_lines(&mut app, 3);
        app.screen.document = Some(crate::document::DocumentId(1));
        app.focus = Some(Control::Content);
        // Caret on line 2 ("bb" starts at byte 3), selection over line 1.
        app.screen.position = crate::text::Position {
            caret: 4,
            anchor: 0,
        };
        app.screen.view = Some(Arc::new(gutter_view("aa\nbb\ncc", 4, 0)));
        let buffer = draw_80x24(&app);
        assert_eq!(cells(&buffer, 0, 2, 6), "  1 aa");
        assert_eq!(cells(&buffer, 0, 3, 6), "  2 bb");
        assert_eq!(cells(&buffer, 0, 4, 6), "  3 cc");
        assert_eq!(cells(&buffer, 0, 5, 6), "      ");
        assert!(buffer[(2, 2)].modifier.contains(Modifier::DIM));
        assert!(buffer[(2, 3)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(2, 3)].modifier.contains(Modifier::DIM));
        assert_eq!(
            buffer[(2, 2)].bg,
            Color::Reset,
            "no selection in the gutter"
        );
        assert_eq!(buffer[(4, 2)].bg, Color::Blue, "the text is selected");

        app.settings.applied.values.line_number_style = Some(LineNumberStyle::Relative);
        let buffer = draw_80x24(&app);
        assert_eq!(cells(&buffer, 0, 2, 6), "  1 aa");
        assert_eq!(cells(&buffer, 0, 3, 6), "2   bb");
        assert_eq!(cells(&buffer, 0, 4, 6), "  1 cc");
        assert!(buffer[(0, 3)].modifier.contains(Modifier::BOLD));

        // The caret's line scrolled off: every row shows its distance.
        app.screen.position = crate::text::Position::default();
        app.screen.view = Some(Arc::new(gutter_view("aa\nbb\ncc\ndd", 0, 2)));
        let buffer = draw_80x24(&app);
        assert_eq!(cells(&buffer, 0, 2, 6), "  2 cc");
        assert_eq!(cells(&buffer, 0, 3, 6), "  3 dd");
        assert!(!buffer[(2, 2)].modifier.contains(Modifier::BOLD));
    }

    /// A8: every selection takes the selection colors; each caret other
    /// than the primary is its cell in reverse video, at a line end, on an
    /// empty line and at the start of a backward selection; occurrences are
    /// underlined and the next one bold; the gutter takes none of it; and
    /// the status row counts the carets.
    #[test]
    fn other_selections_carets_and_hints_are_painted() {
        use crate::text::Position;
        use std::sync::Arc;
        let mut app = AppState::new();
        app.screen.loading = false;
        set_lines(&mut app, 4);
        app.screen.document = Some(crate::document::DocumentId(1));
        app.focus = Some(Control::Content);
        // "abc def" / "xy" / "" / "abc"; text starts at column 4, row 2.
        app.screen.view = Some(Arc::new(gutter_view("abc def\nxy\n\nabc", 3, 0)));
        app.screen.position = Position {
            anchor: 0,
            caret: 3,
        };
        app.screen.extra = Arc::from([
            // Backward over "def": the caret is its first cell.
            Position {
                anchor: 7,
                caret: 4,
            },
            // Forward over "xy": the caret is the blank cell after it.
            Position {
                anchor: 8,
                caret: 10,
            },
            // A bare caret on the empty line.
            Position {
                anchor: 11,
                caret: 11,
            },
        ]);
        let occurrence = 12..15;
        app.screen.hints = Arc::from(vec![occurrence.clone()]);
        let buffer = draw_80x24(&app);
        let selected = |x: u16, y: u16| buffer[(x, y)].bg == Color::Blue;
        let reversed = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::REVERSED);
        assert_eq!(cells(&buffer, 0, 2, 11), "  1 abc def");
        // Primary selection, then the gap, then the backward selection.
        assert!((4..7).all(|x| selected(x, 2)) && !selected(7, 2));
        assert!(
            reversed(8, 2) && !selected(8, 2),
            "caret over its selection"
        );
        assert!(selected(9, 2) && selected(10, 2) && !selected(11, 2));
        assert!(!reversed(7, 2), "the primary keeps the terminal cursor");
        // "xy" selected, with its caret after the last character.
        assert!(selected(4, 3) && selected(5, 3));
        assert!(reversed(6, 3) && !selected(6, 3));
        // The empty line's caret sits in the first text column.
        assert!(reversed(4, 4));
        assert_eq!(
            (0..80u16)
                .flat_map(|x| (2..6u16).map(move |y| (x, y)))
                .filter(|&(x, y)| reversed(x, y))
                .count(),
            3,
            "exactly the three other carets"
        );
        // Nothing reaches the gutter.
        assert!((0..4u16).all(|x| (2..6u16).all(|y| !selected(x, y) && !reversed(x, y))));
        // The other occurrence is underlined, and keeps its colors.
        let underlined = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::UNDERLINED);
        assert!((4..7).all(|x| underlined(x, 5) && !selected(x, 5)));
        assert!(!underlined(7, 5) && !underlined(4, 2));
        assert!(!buffer[(4, 5)].modifier.contains(Modifier::BOLD));
        let status: String = cells(&buffer, 0, 23, 80);
        assert!(status.contains("Ln 1, Col 4 · 4 carets"), "{status}");

        // The occurrence the next Select Next would take is also bold.
        app.screen.hint_next = Some(occurrence);
        let buffer = draw_80x24(&app);
        assert!((4..7).all(|x| {
            buffer[(x, 5)]
                .modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        }));

        // One caret again: no count and no reverse video.
        app.screen.extra = Arc::default();
        app.screen.hints = Arc::default();
        let buffer = draw_80x24(&app);
        let status: String = cells(&buffer, 0, 23, 80);
        assert!(
            status.contains("Ln 1, Col 4") && !status.contains("caret"),
            "{status}"
        );
        assert!(!(0..80u16).any(|x| buffer[(x, 3)].modifier.contains(Modifier::REVERSED)));
    }

    /// A8: the caret count joins the position while both fit, and gives way
    /// to the plain position before the field is dropped.
    #[test]
    fn the_caret_count_yields_to_the_plain_position() {
        let fields = crate::app::DocumentFields {
            cursor: "Ln 12, Col 8".into(),
            carets: Some("3 carets".into()),
            lines: None,
            size: None,
            line_ending: LineEndingStatus::Hidden,
            file_type: None,
        };
        let counted = "│ Ln 12, Col 8 · 3 carets";
        let plain = "│ Ln 12, Col 8";
        let (counted_width, plain_width) = (footer_text_width(counted), footer_text_width(plain));
        assert_eq!(footer_document_fields(&fields, counted_width), counted);
        assert_eq!(footer_document_fields(&fields, counted_width - 1), plain);
        assert_eq!(footer_document_fields(&fields, plain_width), plain);
        assert_eq!(footer_document_fields(&fields, plain_width - 1), "");
    }

    /// A8: a caret scrolled out of the text columns is not drawn.
    #[test]
    fn a_caret_outside_the_columns_has_no_cell() {
        let view = gutter_view("abc def\nxy", 0, 0);
        let content = Rect::new(4, 2, 76, 20);
        assert_eq!(caret_cell(&view, content, 0), Some((4, 2)));
        assert_eq!(caret_cell(&view, content, 7), Some((11, 2)));
        assert_eq!(caret_cell(&view, content, 10), Some((6, 3)));
        let narrow = Rect::new(4, 2, 3, 20);
        assert_eq!(caret_cell(&view, narrow, 2), Some((6, 2)));
        assert_eq!(caret_cell(&view, narrow, 5), None, "right of the columns");
        assert_eq!(
            caret_cell(&view, Rect::new(4, 2, 76, 1), 9),
            None,
            "below the rows"
        );
    }

    /// A1: the loading preview numbers its rows from line 1, and the
    /// window's toggle hides the numbers.
    #[test]
    fn loading_preview_numbers_its_rows() {
        let mut app = AppState::new();
        app.screen.preview = Some("first\nsecond".into());
        let buffer = draw_80x24(&app);
        assert_eq!(cells(&buffer, 0, 2, 9), "  1 first");
        assert_eq!(cells(&buffer, 0, 3, 10), "  2 second");
        app.settings.applied.values.line_numbers = Some(false);
        let buffer = draw_80x24(&app);
        assert_eq!(cells(&buffer, 0, 2, 5), "first");
    }

    /// A9: the Go To box sits at the bottom right above the status rule,
    /// 42 cells wide at 80 columns and 40 at 40 columns; long titles widen
    /// it up to the window, then shorten.
    #[test]
    fn go_to_box_geometry_and_titles() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.modal = Some(Modal::GoTo(String::new()));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        assert_eq!(layout.overlay, Some(Rect::new(38, 19, 42, 3)));
        assert_eq!(
            layout.target_area(Control::PathSubmit),
            Some(Rect::new(75, 20, 4, 1))
        );
        assert_eq!(
            layout.target_area(Control::PathCancel),
            Some(Rect::new(76, 19, 3, 1))
        );
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        assert_eq!(layout.overlay, Some(Rect::new(0, 3, 40, 3)));

        assert_eq!(
            go_to_title(Some(201), 42),
            " Go to [±]line[:[±]cell] · 1–201 "
        );
        assert_eq!(go_to_title(None, 42), " Go to [±]line[:[±]cell] ");
        assert_eq!(go_to_title(Some(99_999), 40).width(), 33 + 2);
        assert_eq!(go_to_title(Some(100_000), 40), " Go to · 1–100000 ");
        assert_eq!(go_to_title(Some(10_000_000), 42), " Go to · 1–10000000 ");
        assert_eq!(go_to_title(Some(u64::MAX), 20), " Go to ");
        set_lines(&mut app, 10_000_000);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        assert_eq!(layout.overlay.unwrap().width, 43, "widened to fit");
    }

    /// Give a single active tab a known line count.
    fn set_lines(app: &mut AppState, lines: u64) {
        let mut tab = crate::editor::TabSummary::sample(TabId(1), "one.txt");
        tab.counts = Some(crate::editor::DocumentCounts { lines, bytes: 0 });
        app.screen.tabs = vec![tab].into();
        app.screen.tab = Some(TabId(1));
    }

    /// Modal targets and all rendered cells remain safe at zero/minimum/large dimensions.
    #[test]
    fn geometry_render_and_modal_isolation() {
        for (width, height) in [(0, 0), (1, 1), (39, 7), (40, 8), (80, 24), (200, 100)] {
            for modal in [
                None,
                Some(Modal::Menu(menu::Menu {
                    category: menu::GROUPS
                        .iter()
                        .position(|(label, _)| *label == "Help")
                        .unwrap(),
                    row: 2,
                    commands_focused: true,
                })),
                Some(Modal::GoTo("test".into())),
                Some(Modal::Confirm(After::Quit, None)),
            ] {
                let mut app = AppState::new();
                app.modal = modal;
                let layout = LayoutSnapshot::for_app(Rect::new(0, 0, width, height), &app, 1);
                app.sync_layout(&layout);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| render(frame, &app, &layout)).unwrap();
                for target in &layout.targets {
                    assert!(target.area.right() <= width && target.area.bottom() <= height);
                    assert_eq!(
                        layout.hit(target.area.x, target.area.y),
                        Some(target.control)
                    );
                }
                if app.modal.is_some() {
                    assert!(!layout.contains(Control::Content));
                }
                assert_eq!(layout.hit(width, height), None);
            }
        }
    }

    /// Click a control anywhere on screen and return what it asks for.
    /// A click on `control` that is no part of a double-click.
    fn press_control(app: &mut AppState, layout: &LayoutSnapshot, control: Control) -> String {
        let area = layout.target_area(control).expect("visible control");
        app.forget_click();
        let mut intent = None;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            intent = app.input(
                crate::input::Input::Pointer(crossterm::event::MouseEvent {
                    kind,
                    column: area.x,
                    row: area.y,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                }),
                layout,
            );
        }
        describe(intent)
    }

    /// The editor action an intent carries, as `Debug` text, or `None`.
    fn describe(intent: Option<Intent>) -> String {
        match intent {
            Some(Intent::Editor(action)) => format!("{action:?}"),
            None => "None".into(),
            Some(other) => format!("{other:?}"),
        }
    }

    fn remote_stream(poll: crate::editor::polling::PollStatus) -> crate::editor::StreamStatus {
        crate::editor::StreamStatus {
            remote: Some(std::sync::Arc::new(crate::remote::Status {
                requested: crate::remote::Url::parse("https://example.com/data.json").unwrap(),
                fetched: None,
            })),
            stopped: true,
            poll: Some(poll),
            ..Default::default()
        }
    }

    /// Live tabs put their toggles at the top right of the rule under the
    /// tab strip, in fixed slots, with the rule running between and after
    /// them; they act on the active tab and hide below 40 columns. The
    /// status bar has no twin of them.
    #[test]
    fn live_tab_controls_sit_top_right_and_act_on_the_tab() {
        use crate::editor::polling::{Activity, PollStatus};
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "data.json")].into();
        app.screen.stream = Some(remote_stream(PollStatus {
            enabled: true,
            delay: 60,
            ..Default::default()
        }));
        let (layout, buffer) = draw(&mut app, WIDE);
        let poll = layout.target_area(Control::TogglePoll).unwrap();
        let refresh = layout.target_area(Control::RefreshRemote).unwrap();
        assert_eq!(poll.y, 1, "the rule under the tab strip");
        assert_eq!((poll.right(), poll.width), (80, 10));
        assert_eq!((refresh.right(), refresh.y), (80 - 16, 1));
        assert!(
            line(&buffer, 1).ends_with("──[Refresh]──────[Poll: On]"),
            "{}",
            line(&buffer, 1)
        );
        assert!(!line(&buffer, 23).contains("Poll"), "{}", line(&buffer, 23));

        // A wider label keeps Refresh where it was.
        app.screen
            .stream
            .as_mut()
            .unwrap()
            .poll
            .as_mut()
            .unwrap()
            .activity = Activity::Waiting;
        let (layout, buffer) = draw(&mut app, WIDE);
        assert_eq!(layout.target_area(Control::RefreshRemote), Some(refresh));
        assert!(
            line(&buffer, 1).ends_with("─[Refresh]─[Poll: Waiting]"),
            "{}",
            line(&buffer, 1)
        );
        assert_eq!(
            press_control(&mut app, &layout, Control::RefreshRemote),
            "None",
            "a waiting check refuses Refresh"
        );
        assert_eq!(app.status.text(), crate::editor::polling::CHECK_RUNNING);

        app.screen
            .stream
            .as_mut()
            .unwrap()
            .poll
            .as_mut()
            .unwrap()
            .activity = Activity::Idle;
        let (layout, _) = draw(&mut app, WIDE);
        assert_eq!(
            press_control(&mut app, &layout, Control::TogglePoll),
            "TogglePoll(TabId(1))"
        );
        assert_eq!(
            press_control(&mut app, &layout, Control::RefreshRemote),
            "RefreshRemote(TabId(1))"
        );

        // Turning Poll on is refused while the master switch is off.
        app.screen
            .stream
            .as_mut()
            .unwrap()
            .poll
            .as_mut()
            .unwrap()
            .enabled = false;
        let (layout, _) = draw(&mut app, WIDE);
        assert_eq!(
            press_control(&mut app, &layout, Control::TogglePoll),
            "None"
        );
        assert_eq!(app.status.text(), crate::editor::polling::POLL_OFF);

        // Stdin and Follow tabs get Follow alone.
        app.screen.stream = Some(crate::editor::StreamStatus::default());
        let (layout, buffer) = draw(&mut app, WIDE);
        assert!(!layout.contains(Control::TogglePoll));
        assert!(
            line(&buffer, 1).ends_with("──[Follow: On]"),
            "{}",
            line(&buffer, 1)
        );
        assert!(
            !line(&buffer, 23).contains("Follow"),
            "{}",
            line(&buffer, 23)
        );
        assert_eq!(
            press_control(&mut app, &layout, Control::ToggleFollow),
            "ToggleFollow(TabId(1))"
        );

        let (layout, _) = draw(&mut app, Rect::new(0, 0, 39, 24));
        assert!(!layout.contains(Control::ToggleFollow));
        let (layout, _) = draw(&mut app, Rect::new(0, 0, 40, 24));
        assert!(layout.contains(Control::ToggleFollow));
    }

    /// A picker over `/tmp/project` listing two files, with list focus.
    fn picker_app(mode: Mode, previous: bool, next: bool) -> AppState {
        let mut app = AppState::new();
        let mut dialog = crate::picker::Dialog::new("/tmp/project".into(), mode);
        let mut page = crate::picker::Page::files("/tmp/project".into(), &["a.txt", "b.txt"]);
        page.previous = previous;
        page.next = next;
        dialog.accept(page, true);
        app.modal = Some(Modal::Open(Box::new(dialog)));
        app.focus = Some(Control::PickerList);
        app
    }

    /// The text between the overlay's side borders on row `y`.
    fn overlay_row(buffer: &ratatui::buffer::Buffer, overlay: Rect, y: u16) -> String {
        (overlay.x + 1..overlay.right() - 1)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    /// The column where `needle` starts in row `y` of the overlay.
    fn overlay_column(
        buffer: &ratatui::buffer::Buffer,
        overlay: Rect,
        y: u16,
        needle: &str,
    ) -> u16 {
        let row = overlay_row(buffer, overlay, y);
        let at = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} in {row:?}"));
        overlay.x + 1 + row[..at].width() as u16
    }

    /// A1. The picker keeps a blank message row, separates the list from a
    /// `Path` row without a Tab hint, and right-aligns Open and Cancel with Up
    /// alone at the left.
    #[test]
    fn picker_layout_has_message_row_rule_and_right_aligned_buttons() {
        let mut app = picker_app(Mode::Open, false, false);
        let (layout, buffer) = draw(&mut app, WIDE);
        let overlay = layout.overlay.unwrap();
        let message = overlay_row(&buffer, overlay, overlay.y + 1);
        assert!(message.trim().is_empty(), "{message:?}");
        assert!(
            !(0..overlay.height)
                .any(|y| overlay_row(&buffer, overlay, overlay.y + y).contains("Dir "))
        );
        let rule = overlay_row(&buffer, overlay, overlay.bottom() - 4);
        assert!(rule.chars().all(|c| c == '─'), "{rule:?}");
        let path = overlay_row(&buffer, overlay, overlay.bottom() - 3);
        assert!(path.starts_with(" Path /tmp/project/"), "{path:?}");
        assert!(!path.contains("[Tab]"), "{path:?}");
        let buttons = overlay_row(&buffer, overlay, overlay.bottom() - 2);
        assert!(buttons.starts_with(" [Up] "), "{buttons:?}");
        assert!(
            buttons.ends_with(" [Open] [Open Folder] [Cancel] "),
            "{buttons:?}"
        );
        assert_eq!(
            layout.next(Some(Control::PickerOpen), false),
            Some(Control::PickerOpenFolder)
        );
        assert_eq!(
            layout.target_area(Control::PathCancel).unwrap().right(),
            overlay.right() - 2
        );
        assert_eq!(layout.list_rows(), overlay.height - 6);
        assert_eq!(
            layout.target_area(Control::PickerList).unwrap().y,
            overlay.y + 2
        );
        assert!(layout.target_area(Control::PickerPrevious).is_none());
        assert!(layout.target_area(Control::PickerNext).is_none());
    }

    /// A2. Errors fill the message row in red with light-yellow text; notes
    /// are plain dim text.
    #[test]
    fn picker_messages_style_errors_and_notes() {
        let mut app = picker_app(Mode::Open, false, false);
        app.field_error = Some("Entry does not exist".into());
        let (layout, buffer) = draw(&mut app, WIDE);
        let overlay = layout.overlay.unwrap();
        let y = overlay.y + 1;
        assert!(overlay_row(&buffer, overlay, y).starts_with(" Entry does not exist"));
        for x in [overlay.x + 1, overlay.right() - 2] {
            let cell = &buffer[(x, y)];
            assert_eq!(cell.bg, Color::Red, "{x}");
            assert_eq!(cell.fg, Color::LightYellow, "{x}");
        }

        let mut app = picker_app(Mode::Export, false, false);
        let (layout, buffer) = draw(&mut app, WIDE);
        let overlay = layout.overlay.unwrap();
        let y = overlay.y + 1;
        assert!(overlay_row(&buffer, overlay, y).starts_with("Export the complete"));
        let cell = &buffer[(overlay.x + 1, y)];
        assert!(cell.modifier.contains(Modifier::DIM));
        assert_ne!(cell.bg, Color::Red);
    }

    /// A3. Separators are yellow, directories cyan, an Open file green, and an
    /// occupied Save As destination red.
    #[test]
    fn picker_path_colors_components() {
        for (mode, file) in [(Mode::Open, Color::Green), (Mode::Save, Color::Red)] {
            let mut app = picker_app(mode, false, false);
            let (layout, buffer) = draw(&mut app, WIDE);
            let overlay = layout.overlay.unwrap();
            let y = overlay.bottom() - 3;
            let x = overlay_column(&buffer, overlay, y, "/tmp");
            assert_eq!(buffer[(x, y)].fg, ACCENT_ORANGE);
            assert_eq!(buffer[(x + 1, y)].fg, ACCENT_BLUE);
            assert_eq!(buffer[(x + 4, y)].fg, ACCENT_ORANGE);
            assert_eq!(buffer[(x + 5, y)].fg, ACCENT_BLUE);
            let Some(Modal::Open(dialog)) = &mut app.modal else {
                unreachable!()
            };
            dialog.mirror_row();
            let (_, buffer) = draw(&mut app, WIDE);
            let x = overlay_column(&buffer, overlay, y, "a.txt");
            assert_eq!(buffer[(x, y)].fg, file, "{mode:?}");
            assert_eq!(buffer[(x - 1, y)].fg, ACCENT_ORANGE);
        }
    }

    /// A5. Clicking a directory segment browses it; clicking the file name
    /// only moves the caret.
    #[test]
    fn picker_segment_click_browses_that_directory() {
        let mut app = picker_app(Mode::Open, false, false);
        let Some(Modal::Open(dialog)) = &mut app.modal else {
            unreachable!()
        };
        dialog.mirror_row();
        let (layout, buffer) = draw(&mut app, WIDE);
        let overlay = layout.overlay.unwrap();
        let y = overlay.bottom() - 3;
        let press = |app: &mut AppState, x: u16| {
            let mut intent = None;
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                intent = app.input(
                    crate::input::Input::Pointer(crossterm::event::MouseEvent {
                        kind,
                        column: x,
                        row: y,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    }),
                    &layout,
                );
            }
            intent
        };
        let file = overlay_column(&buffer, overlay, y, "a.txt");
        assert!(!matches!(
            press(&mut app, file + 1),
            Some(Intent::Picker(crate::picker::Request {
                operation: crate::picker::Operation::Browse { .. },
                ..
            }))
        ));
        assert!(matches!(&app.modal, Some(Modal::Open(dialog))
            if dialog.field.text == "/tmp/project/a.txt"
                && dialog.field.caret == "/tmp/project/a".len()));
        assert_eq!(app.focus, Some(Control::PathField));
        let tmp = overlay_column(&buffer, overlay, y, "tmp");
        let Some(Intent::Picker(request)) = press(&mut app, tmp + 1) else {
            panic!("segment click did not browse");
        };
        assert!(matches!(
            request.operation,
            crate::picker::Operation::Browse { directory, enter: true, .. }
                if directory == std::path::Path::new("/tmp")
        ));
        assert_eq!(app.focus, Some(Control::PathField));

        // After a list selection, a segment click still leaves the primary
        // button acting on the Path field, as Enter in the field does.
        let Some(Modal::Open(dialog)) = &mut app.modal else {
            unreachable!()
        };
        dialog.mirror_row();
        assert!(!dialog.field_target);
        let Some(Intent::Picker(_)) = press(&mut app, tmp + 1) else {
            panic!("segment click did not browse");
        };
        assert!(matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field_target));
    }

    /// The smallest box that keeps the rule (a 40×9 terminal) still shows one
    /// list row, the rule with its paging links, and every control.
    #[test]
    fn picker_smallest_ruled_size_keeps_one_list_row() {
        let mut app = picker_app(Mode::Open, true, true);
        let (layout, buffer) = draw(&mut app, Rect::new(0, 0, 40, 9));
        let overlay = layout.overlay.unwrap();
        assert_eq!(overlay.height, PICKER_RULED_HEIGHT);
        assert_eq!(layout.list_rows(), 1);
        let rule = overlay_row(&buffer, overlay, overlay.bottom() - 4);
        assert!(
            rule.starts_with("‹ Prev ─") && rule.ends_with("─ Next ›"),
            "{rule:?}"
        );
        let buttons = overlay_row(&buffer, overlay, overlay.bottom() - 2);
        assert!(
            buttons.starts_with("[Up] ") && buttons.ends_with(" [Open] [Open Folder] [Cancel]"),
            "{buttons:?}"
        );
    }

    /// A6. Paging links sit on the rule and take focus before the Path field.
    #[test]
    fn picker_paging_sits_on_the_rule() {
        let mut app = picker_app(Mode::Open, true, true);
        let (layout, buffer) = draw(&mut app, WIDE);
        let overlay = layout.overlay.unwrap();
        let y = overlay.bottom() - 4;
        let rule = overlay_row(&buffer, overlay, y);
        assert!(rule.starts_with("‹ Prev ─"), "{rule:?}");
        assert!(rule.ends_with("─ Next ›"), "{rule:?}");
        assert_eq!(layout.target_area(Control::PickerPrevious).unwrap().y, y);
        assert_eq!(
            layout.target_area(Control::PickerNext).unwrap().right(),
            overlay.right() - 1
        );
        let buttons = overlay_row(&buffer, overlay, overlay.bottom() - 2);
        assert!(!buttons.contains("Prev") && !buttons.contains("Next"));
        assert_eq!(
            layout.next(Some(Control::PickerList), false),
            Some(Control::PickerPrevious)
        );
        assert_eq!(
            layout.next(Some(Control::PickerNext), false),
            Some(Control::PathField)
        );
        app.focus = Some(Control::PickerNext);
        let (_, buffer) = draw(&mut app, WIDE);
        let x = layout.target_area(Control::PickerNext).unwrap().x;
        assert!(buffer[(x, y)].modifier.contains(Modifier::REVERSED));
    }

    /// A7. At 40×8 the rule is dropped to keep one list row, and paging moves
    /// to compact buttons beside Open and Cancel.
    #[test]
    fn picker_minimum_size_keeps_a_list_row_and_compact_paging() {
        for (mode, label) in [(Mode::Open, "[Open] [Dir]"), (Mode::Follow, "[Follow]")] {
            let mut app = picker_app(mode, true, true);
            let (layout, buffer) = draw(&mut app, COMPACT);
            let overlay = layout.overlay.unwrap();
            assert_eq!(layout.list_rows(), 1);
            assert!(!overlay_row(&buffer, overlay, overlay.bottom() - 4).contains('─'));
            assert!(overlay_row(&buffer, overlay, overlay.bottom() - 3).starts_with("Path "));
            let buttons = overlay_row(&buffer, overlay, overlay.bottom() - 2);
            assert!(buttons.starts_with("[Up] "), "{buttons:?}");
            assert!(
                buttons.ends_with(&format!("[‹] [›] {label} [Cancel]")),
                "{buttons:?}"
            );
            for control in [
                Control::PickerList,
                Control::PathField,
                Control::PickerUp,
                Control::PickerPrevious,
                Control::PickerNext,
                Control::PickerOpen,
                Control::PathCancel,
            ] {
                assert!(layout.contains(control), "{control:?}");
            }
            assert_eq!(
                layout.next(Some(Control::PickerUp), false),
                Some(Control::PickerPrevious)
            );
        }
    }

    /// Saving a remote tab titles the file browser Save As, or Save partial
    /// download as when the download failed part-way.
    #[test]
    fn saving_a_remote_tab_titles_partial_downloads() {
        for (phase, title) in [
            ("Downloaded", " Save As (new path) "),
            (
                crate::editor::INCOMPLETE_DOWNLOAD,
                " Save partial download as (new path) ",
            ),
        ] {
            let mut app = AppState::new();
            app.screen.tab = Some(TabId(1));
            app.screen.stream = Some(crate::editor::StreamStatus {
                phase,
                stopped: true,
                ..remote_stream(Default::default())
            });
            app.modal = Some(Modal::Open(Box::new(crate::picker::Dialog::new(
                "/tmp".into(),
                Mode::SaveRemote,
            ))));
            let (layout, buffer) = draw(&mut app, WIDE);
            let top = line(&buffer, layout.overlay.unwrap().y);
            assert!(top.contains(title), "{top}");
        }
    }

    /// A label that changes width rebuilds the layout, so a reused layout
    /// never clips `[Poll: Waiting]` or `[Follow: Off]`.
    #[test]
    fn stream_label_changes_rebuild_the_layout() {
        use crate::editor::polling::{Activity, PollStatus};
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.screen.stream = Some(remote_stream(PollStatus::default()));
        let before = LayoutSnapshot::signature(&app);
        app.screen
            .stream
            .as_mut()
            .unwrap()
            .poll
            .as_mut()
            .unwrap()
            .activity = Activity::Waiting;
        assert_ne!(LayoutSnapshot::signature(&app), before);

        app.screen.stream = Some(crate::editor::StreamStatus::default());
        let before = LayoutSnapshot::signature(&app);
        app.screen.stream.as_mut().unwrap().following = false;
        assert_ne!(LayoutSnapshot::signature(&app), before);
    }

    /// At the 40-column minimum, Tab Details keeps its buttons inside the frame.
    #[test]
    fn tab_details_buttons_stay_inside_a_narrow_dialog() {
        use crate::editor::polling::{Activity, PollStatus};
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "data.json")].into();
        app.screen.stream = Some(remote_stream(PollStatus::default()));
        app.modal = Some(crate::app::Modal::TabDetails {
            tab: Some(TabId(1)),
            pane: None,
            resolved: None,
        });
        for width in [40, 41, 42, 80] {
            for activity in [Activity::Idle, Activity::Waiting] {
                app.screen
                    .stream
                    .as_mut()
                    .unwrap()
                    .poll
                    .as_mut()
                    .unwrap()
                    .activity = activity;
                let (layout, _) = draw(&mut app, Rect::new(0, 0, width, 24));
                let close = layout.target_area(Control::DetailsClose).unwrap();
                // The frame's right border is two cells inside the screen.
                let inner = width - 3;
                assert!(layout.contains(Control::DetailsPoll), "{width}");
                for control in [Control::DetailsPoll, Control::DetailsRefresh] {
                    if let Some(area) = layout.target_area(control) {
                        assert!(area.right() <= inner, "{width} {control:?} {area:?}");
                        assert_eq!(area.y, close.y);
                    }
                }
            }
            assert!(layout_has_refresh(&mut app, width));
        }
    }

    /// An alert (an open or close error) offers **Dismiss**, since it
    /// leaves the tab open; information dialogs keep **Close**. The focus
    /// highlight covers exactly the bracketed label, no trailing cells.
    #[test]
    fn details_buttons_name_what_they_do_and_fit_their_label() {
        let mut app = AppState::new();
        for (modal, label) in [
            (
                Modal::Details("x: Cannot open binary file".into(), None),
                "Dismiss",
            ),
            (
                Modal::About {
                    settings_focus: None,
                },
                "Close",
            ),
        ] {
            app.modal = Some(modal);
            app.focus = Some(Control::DetailsClose);
            let (layout, buffer) = draw(&mut app, Rect::new(0, 0, 80, 24));
            let rect = layout.target_area(Control::DetailsClose).unwrap();
            assert_eq!(rect.width as usize, label.len() + 2, "{label}");
            let text: String = (rect.x..rect.right())
                .map(|x| buffer[(x, rect.y)].symbol().to_owned())
                .collect();
            assert_eq!(text, format!(">{label}<"));
            let after = &buffer[(rect.right(), rect.y)];
            assert!(
                !after.modifier.contains(Modifier::REVERSED),
                "{label}: highlight runs past the button"
            );
        }
    }

    fn layout_has_refresh(app: &mut AppState, width: u16) -> bool {
        use crate::editor::polling::Activity;
        app.screen
            .stream
            .as_mut()
            .unwrap()
            .poll
            .as_mut()
            .unwrap()
            .activity = Activity::Idle;
        draw(app, Rect::new(0, 0, width, 24))
            .0
            .contains(Control::DetailsRefresh)
    }

    /// Close Tab never crowds a live tab's Poll and Refresh out of Tab
    /// Details: it is left out first when they would not all fit, and shown
    /// when there is room.
    #[test]
    fn close_tab_never_crowds_out_live_source_buttons() {
        use crate::editor::polling::PollStatus;
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        let mut parked = TabSummary::sample(TabId(2), "data.json");
        parked.attention = true;
        parked.stream = Some(remote_stream(PollStatus {
            enabled: true,
            delay: 90,
            ..Default::default()
        }));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "a.txt"), parked].into();
        app.modal = Some(crate::app::Modal::TabDetails {
            tab: Some(TabId(2)),
            pane: None,
            resolved: None,
        });
        for width in [40u16, 50, 60, 80] {
            let (layout, _) = draw(&mut app, Rect::new(0, 0, width, 24));
            let poll = layout.contains(Control::DetailsPoll);
            let refresh = layout.contains(Control::DetailsRefresh);
            if layout.contains(Control::DetailsCloseTab) {
                assert!(poll && refresh, "{width}: Close Tab crowded them out");
            }
            if width == 80 {
                assert!(layout.contains(Control::DetailsCloseTab), "room at 80");
            }
        }
    }

    /// Tab Details shows a remote tab's polling state and offers Poll and
    /// Refresh for the tab it describes, even when that tab is parked.
    #[test]
    fn tab_details_describe_polling_and_act_on_their_tab() {
        use crate::editor::polling::{Outcome, PollStatus};
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        let mut parked = TabSummary::sample(TabId(2), "data.json");
        parked.stream = Some(remote_stream(PollStatus {
            enabled: true,
            delay: 90,
            last: Some(("10:00:00".into(), Outcome::Failed("timed out".into()))),
            next: Some("10:01:30".into()),
            ..Default::default()
        }));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "a.txt"), parked].into();
        app.modal = Some(crate::app::Modal::TabDetails {
            tab: Some(TabId(2)),
            pane: None,
            resolved: None,
        });
        let text = app.tab_details();
        assert!(text.contains("Poll: on; delay 90 s"), "{text}");
        assert!(
            text.contains("Last check: 10:00:00, failed: timed out"),
            "{text}"
        );
        assert!(text.contains("Next check: 10:01:30"), "{text}");
        let (layout, _) = draw(&mut app, WIDE);
        assert!(!layout.contains(Control::DetailsFollow));
        assert_eq!(
            press_control(&mut app, &layout, Control::DetailsPoll),
            "TogglePoll(TabId(2))"
        );
        assert_eq!(
            press_control(&mut app, &layout, Control::DetailsRefresh),
            "RefreshRemote(TabId(2))"
        );
        assert_eq!(
            describe(app.input(
                crate::input::Input::Command(crate::command::Command::TogglePoll),
                &layout
            )),
            "TogglePoll(TabId(2))"
        );
    }

    /// Remote tabs carry the `@` marker and no other styling.
    #[test]
    fn remote_tabs_are_marked_with_at() {
        let mut tab = TabSummary::sample(TabId(1), "data.json");
        assert_eq!(tab_text(&tab), "data.json");
        tab.stream = Some(crate::editor::StreamStatus {
            remote: Some(std::sync::Arc::new(crate::remote::Status {
                requested: crate::remote::Url::parse("https://example.com/data.json").unwrap(),
                fetched: None,
            })),
            ..Default::default()
        });
        assert_eq!(tab_text(&tab), "@ data.json");
        tab.stream.as_mut().unwrap().remote = None;
        assert_eq!(tab_text(&tab), "data.json");
    }

    /// Section selectors and action colors remain legible at both supported layouts.
    #[test]
    fn settings_section_geometry_and_footer_colors() {
        use crate::input::Input;
        use settings_ui::{Button, Section};

        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        for (width, height) in [(40, 8), (64, 8), (80, 9), (64, 10), (80, 24)] {
            let area = Rect::new(0, 0, width, height);
            if app.modal.is_none() {
                let workspace = LayoutSnapshot::for_app(area, &app, 1);
                app.input(Input::Command(Command::Settings), &workspace);
            }
            let layout = LayoutSnapshot::for_app(area, &app, 2);
            let overlay = layout.overlay.unwrap();
            let area_of = |control| {
                layout
                    .targets
                    .iter()
                    .find(|target| target.control == control)
                    .unwrap()
                    .area
            };
            // Settings opens on Editor, the first section, above or left of the rest.
            let editor = area_of(Control::SettingsSection(Section::Editor));
            let limits = area_of(Control::SettingsSection(Section::Highlighting));
            let recovery = area_of(Control::SettingsSection(Section::Recovery));
            let value = area_of(Control::SettingsRow(0));
            // At 40 columns the compact header scrolls; Remote and Keys are past the arrow.
            let scrolled = layout.contains(Control::SettingsSectionStep(true));
            assert_eq!(scrolled, width == 40, "{width}x{height}");
            if scrolled {
                assert!(!layout.contains(Control::SettingsSection(Section::Keyboard)));
                let next = area_of(Control::SettingsSectionStep(true));
                assert!(recovery.right() < next.x && next.right() < overlay.right());
                assert_eq!(editor.x, area_of(Control::SettingsSectionStep(false)).x + 2);
            }
            let remote = if scrolled {
                Rect::new(overlay.right() - 2, editor.y, 1, 1)
            } else {
                area_of(Control::SettingsSection(Section::Remote))
            };
            let keys = if scrolled {
                remote
            } else {
                area_of(Control::SettingsSection(Section::Keyboard))
            };
            // The sidebar needs one row per section; shorter panes use the header.
            assert_eq!(
                settings_compact(overlay),
                width < SETTINGS_SPLIT_WIDTH || height < 10,
                "{width}x{height}"
            );
            if settings_compact(overlay) {
                assert!(editor.x < limits.x && limits.x < recovery.x && value.y > limits.y);
                assert!(recovery.x < remote.x && remote.x <= keys.x);
                assert!(keys.right() < overlay.right(), "header fits at {width}");
            } else {
                assert!(editor.y < limits.y && limits.y < recovery.y && value.x > limits.right());
                assert!(recovery.y < remote.y && remote.y < keys.y);
                assert!(keys.bottom() < overlay.bottom(), "sidebar fits at {height}");
            }
            let save = area_of(Control::SettingsButton(Button::Save));
            let discard = area_of(Control::SettingsButton(Button::Discard));
            let exit = area_of(Control::SettingsButton(Button::Exit));
            assert_eq!(exit.right() + 1, overlay.right());
            assert_eq!(save.y, overlay.bottom() - 2);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| render(frame, &app, &layout)).unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(save.x, save.y)].fg, Color::Green);
            assert_eq!(buffer[(discard.x, discard.y)].fg, Color::Red);
            assert_eq!(buffer[(exit.x, exit.y)].fg, Color::Reset);
            assert_eq!(buffer[(value.x, value.y)].symbol(), ">");
        }
    }
    /// The scrolled compact header keeps the active section visible, its
    /// arrows step through sections, and labels never change with width.
    #[test]
    fn compact_settings_header_scrolls_to_the_active_section() {
        use crate::input::Input;
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent};
        use settings_ui::Section;

        let mut app = AppState::new();
        let area = Rect::new(0, 0, 40, 8);
        let workspace = LayoutSnapshot::for_app(area, &app, 1);
        app.input(Input::Command(Command::Settings), &workspace);
        for (step, expected) in [
            (true, Section::Highlighting),
            (true, Section::Clipboard),
            (true, Section::Recovery),
            (true, Section::Remote),
            (true, Section::Ssh),
            (true, Section::Keyboard),
            (false, Section::Ssh),
            (false, Section::Remote),
        ] {
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            let arrow = layout
                .target_area(Control::SettingsSectionStep(step))
                .unwrap();
            app.input(
                Input::Pointer(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: arrow.x,
                    row: arrow.y,
                    modifiers: KeyModifiers::NONE,
                }),
                &layout,
            );
            app.input(
                Input::Pointer(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: arrow.x,
                    row: arrow.y,
                    modifiers: KeyModifiers::NONE,
                }),
                &layout,
            );
            assert_eq!(app.settings_ui.as_ref().unwrap().section(), expected);
            let layout = LayoutSnapshot::for_app(area, &app, 2);
            let active = layout
                .target_area(Control::SettingsSection(expected))
                .expect("the active section stays visible");
            assert!(active.right() <= layout.overlay.unwrap().right() - 3);
        }
        let (_, buffer) = draw(&mut app, area);
        assert!(line(&buffer, 1).contains("Remote<"), "{}", line(&buffer, 1));
        assert!(!line(&buffer, 1).contains("Web"));
        for width in [48, 54, 80] {
            let overlay = Rect::new(0, 0, width, 8);
            let (shown, gap, arrows) = settings_header(overlay, Section::Editor);
            assert_eq!((shown, arrows), (0..7, false), "{width}");
            assert_eq!(gap, u16::from(width >= 54), "{width}");
        }
    }

    /// Remote's pages respond to clicks and the wheel in the sidebar, and
    /// to the selector arrows in a compact pane.
    #[test]
    fn remote_pages_respond_to_the_mouse() {
        use crate::app::settings_ui::{Group, RemotePage, Section};
        fn press(app: &mut AppState, area: Rect, control: Control, kinds: &[MouseEventKind]) {
            let layout = LayoutSnapshot::for_app(area, app, 1);
            let target = layout.target_area(control).expect("visible control");
            for kind in kinds {
                app.input(
                    crate::input::Input::Pointer(crossterm::event::MouseEvent {
                        kind: *kind,
                        column: target.x + 1,
                        row: target.y,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    }),
                    &layout,
                );
            }
        }
        let click = [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ];
        let group = |app: &AppState| app.settings_ui.as_ref().unwrap().group();
        let protocols = Group::Remote(RemotePage::Protocols);
        let http = Group::Remote(RemotePage::Http);

        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        let area = Rect::new(0, 0, 80, 24);
        let workspace = LayoutSnapshot::for_app(area, &app, 1);
        app.input(crate::input::Input::Command(Command::Settings), &workspace);
        press(
            &mut app,
            area,
            Control::SettingsSection(Section::Remote),
            &click,
        );
        assert_eq!(group(&app), Some(protocols));
        press(&mut app, area, Control::SettingsGroup(http), &click);
        assert_eq!(group(&app), Some(http));
        assert_eq!(app.focus, Some(Control::SettingsGroup(http)));
        press(
            &mut app,
            area,
            Control::SettingsGroup(http),
            &[MouseEventKind::ScrollUp],
        );
        assert_eq!(
            group(&app),
            Some(protocols),
            "the wheel moves between pages"
        );
        press(
            &mut app,
            area,
            Control::SettingsGroup(protocols),
            &[MouseEventKind::ScrollDown],
        );
        assert_eq!(group(&app), Some(http));

        let area = Rect::new(0, 0, 50, 16);
        press(&mut app, area, Control::SettingsGroupStep(false), &click);
        assert_eq!(group(&app), Some(protocols));
        press(&mut app, area, Control::SettingsGroupStep(false), &click);
        assert_eq!(group(&app), Some(protocols), "the first page stays put");
        press(&mut app, area, Control::SettingsGroupStep(true), &click);
        assert_eq!(group(&app), Some(http));
        let (layout, _) = draw(&mut app, area);
        assert!(!layout.contains(Control::SettingsGroup(protocols)));
    }

    /// Remote's pages render indented under it in the sidebar, the HTTP
    /// page shows the SSL rows, and a compact pane shows the page selector
    /// on the HTTP page but not on its SSL domain list.
    #[test]
    fn remote_settings_render_pages_under_remote() {
        use crate::app::settings_ui::{Group, RemotePage, Section};
        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        let area = Rect::new(0, 0, 100, 30);
        let workspace = LayoutSnapshot::for_app(area, &app, 1);
        app.input(crate::input::Input::Command(Command::Settings), &workspace);
        app.settings_ui
            .as_mut()
            .unwrap()
            .selected_for_test(Group::Remote(RemotePage::Http));
        let (layout, buffer) = draw(&mut app, area);
        let remote = layout
            .target_area(Control::SettingsSection(Section::Remote))
            .unwrap();
        let screen: Vec<String> = (0..area.height).map(|y| line(&buffer, y)).collect();
        let text = screen.join("\n");
        assert!(
            screen[usize::from(remote.y + 1)].contains(" Protocols "),
            "{text}"
        );
        assert!(
            screen[usize::from(remote.y + 2)].contains(" HTTP "),
            "{text}"
        );
        assert!(
            screen[usize::from(remote.y + 3)].contains("[SSH]"),
            "{text}"
        );
        assert!(
            screen[usize::from(remote.y + 4)].contains("[Keyboard Shortcuts]"),
            "{text}"
        );
        assert!(text.contains("Settings · Remote › HTTP ·"), "{text}");
        assert!(text.contains("SSL"), "{text}");
        assert!(text.contains("Skip SSL Verification · Off"), "{text}");
        assert!(text.contains("Only for these domains (0) ›"), "{text}");

        let area = Rect::new(0, 0, 50, 16);
        let (layout, buffer) = draw(&mut app, area);
        let selector = layout
            .target_area(Control::SettingsGroup(Group::Remote(RemotePage::Http)))
            .unwrap();
        assert!(
            line(&buffer, selector.y).contains("[‹] [HTTP"),
            "{}",
            line(&buffer, selector.y)
        );
        app.focus = Some(
            app.settings_ui
                .as_mut()
                .unwrap()
                .open_skip_domains_for_test(),
        );
        let (layout, buffer) = draw(&mut app, area);
        let plus = layout.target_area(Control::SettingsDomainAdd).unwrap();
        assert!(
            !layout.contains(Control::SettingsGroup(Group::Remote(RemotePage::Http))),
            "a domain list shows no page selector"
        );
        assert!(
            line(&buffer, plus.y - 1).contains("Each domain also skips its subdomains"),
            "{}",
            line(&buffer, plus.y - 1)
        );
        assert!(line(&buffer, 0).contains("Only for these domains"));
    }

    /// The Allowed domains page draws a green `[ + ]`, red `[ - ]` buttons,
    /// and aligned text, and scrolls to keep the cursor visible.
    #[test]
    fn domain_list_renders_colored_buttons_and_scrolls() {
        use crate::{command::Movement, input::Input};

        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        app.settings.applied.domains = (0..12).map(|i| format!("d{i}.example")).collect();
        let area = Rect::new(0, 0, 80, 14);
        let workspace = LayoutSnapshot::for_app(area, &app, 1);
        app.input(Input::Command(Command::Settings), &workspace);
        app.focus = Some(app.settings_ui.as_mut().unwrap().open_domains_for_test());
        assert!(app.settings_ui.as_ref().unwrap().domains_page());
        let (layout, buffer) = draw(&mut app, area);
        let plus = layout.target_area(Control::SettingsDomainAdd).unwrap();
        let minus = layout
            .target_area(Control::SettingsDomainRemove(0))
            .unwrap();
        assert_eq!(buffer[(plus.x + 2, plus.y)].symbol(), "+");
        // Focused, `[ + ]` trades its green for the shared focus look.
        assert_eq!(app.focus, Some(Control::SettingsDomainAdd));
        let plus_cell = &buffer[(plus.x + 2, plus.y)];
        assert_eq!(plus_cell.fg, Color::Reset);
        assert!(plus_cell.modifier.contains(Modifier::REVERSED));
        let focus = app.focus.replace(Control::SettingsDomainRemove(0));
        let (_, unfocused) = draw(&mut app, area);
        assert_eq!(unfocused[(plus.x + 2, plus.y)].fg, Color::Green);
        app.focus = focus;
        assert_eq!(buffer[(minus.x + 2, minus.y)].symbol(), "-");
        assert_eq!(buffer[(minus.x + 2, minus.y)].fg, Color::Red);
        let row = line(&buffer, minus.y);
        assert!(row.contains("[ - ] d0.example"), "{row}");
        assert!(line(&buffer, plus.y - 1).contains("also allows its subdomains"));
        assert!(
            !layout.contains(Control::SettingsDomainRow(11)),
            "list is longer than the pane"
        );
        for _ in 0..12 {
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            app.input(
                Input::Command(Command::Move(Movement::Down, false)),
                &layout,
            );
        }
        let (layout, _) = draw(&mut app, area);
        assert_eq!(app.focus, Some(Control::SettingsDomainRow(11)));
        assert!(layout.contains(Control::SettingsDomainRow(11)));
        assert!(!layout.contains(Control::SettingsDomainAdd));
    }

    /// A wide Unicode run clipped at both sides paints exact selected occupied cells.
    #[test]
    fn unicode_run_clipping_and_selection() {
        use ratatui::{Terminal, backend::TestBackend};
        let span = Span {
            bytes: 0..90,
            column: 0,
            width: 60,
            text: "界".repeat(30),
            unit: Some((3, 2)),
        };
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        let mut painted = None;
        terminal
            .draw(|frame| {
                render_run(frame, &span, &(0..6), 1, Rect::new(0, 0, 40, 1));
                // Backend diffs omit trailing wide-character cells; inspect the
                // prepared frame's occupied-cell styling before that conversion.
                painted = Some(frame.buffer_mut().clone());
            })
            .unwrap();
        let buffer = painted.as_ref().unwrap();
        assert_eq!(buffer[(0, 0)].symbol(), "·");
        assert_eq!(buffer[(39, 0)].symbol(), "·");
        assert_eq!(buffer[(1, 0)].symbol(), "界");
        for x in 0..40 {
            assert_eq!(
                buffer[(x, 0)].bg,
                if x < 3 { Color::Blue } else { Color::Reset },
                "cell {x}"
            );
        }
    }
}

/// Tests added by the coverage review: clipping helpers and dialogs that no
/// other test draws.
#[cfg(test)]
mod coverage_tests {
    use super::*;

    /// Clipped text never splits a grapheme cluster and never exceeds its
    /// width; at width 0 nothing is drawn, not even the ellipsis.
    #[test]
    fn clipping_keeps_graphemes_whole_and_within_width() {
        for (text, width, tail, fit) in [
            ("abcde\u{301}fgh", 4, "…fgh", "abc…"),
            ("abcde\u{301}fgh", 5, "…e\u{301}fgh", "abcd…"),
            // The ZWJ sequence is one grapheme two cells wide.
            ("xx👩\u{200d}👧yy", 4, "…yy", "xx…"),
            ("xx👩\u{200d}👧yy", 5, "…👩\u{200d}👧yy", "xx👩\u{200d}👧…"),
            ("界界界", 4, "…界", "界…"),
            ("abc", 0, "", ""),
            ("abc", 3, "abc", "abc"),
            ("a界", 2, "…", "a…"),
        ] {
            let width: u16 = width;
            assert_eq!(tail_cells(text, width), tail, "tail {text:?} {width}");
            assert_eq!(fit_cells(text, width), fit, "fit {text:?} {width}");
            assert!(tail_cells(text, width).width() <= usize::from(width));
            assert!(fit_cells(text, width).width() <= usize::from(width));
        }
    }
    /// The Replace All confirmation's first line names the scope, and for a
    /// folder session's count it refuses an incomplete or empty count.
    #[test]
    fn replace_all_scope_names_scope_and_count_state() {
        use crate::editor::search::{Counts, Operation};
        let mut app = AppState::new();
        app.search.query.literal = "a".into();
        let mut request = app.search_request(Operation::ReplaceAll);
        request.count = None;
        request.all = false;
        assert_eq!(replace_all_scope(&app, &request), "Current tab");
        request.all = true;
        assert_eq!(replace_all_scope(&app, &request), "Current session");

        request.count = Some(5);
        let counted = |app: &mut AppState, token, counts| {
            std::sync::Arc::make_mut(&mut app.screen.search).counted = Some((token, counts));
        };
        let found = Counts {
            tabs: 1,
            tab_matches: 2,
            files: 1,
            file_matches: 1,
            complete: true,
            limited: None,
            only_tabs: false,
        };
        counted(
            &mut app,
            5,
            Counts {
                complete: false,
                ..found
            },
        );
        assert_eq!(
            replace_all_scope(&app, &request),
            "Counting stopped; search again before replacing"
        );
        counted(
            &mut app,
            5,
            Counts {
                tab_matches: 0,
                file_matches: 0,
                ..found
            },
        );
        assert_eq!(replace_all_scope(&app, &request), "No matches to replace");
        counted(&mut app, 5, found);
        assert!(
            replace_all_scope(&app, &request)
                .starts_with("Replace 3 matches in 1 tab and 1 unopened file?"),
            "{}",
            replace_all_scope(&app, &request)
        );
        counted(&mut app, 4, found);
        assert!(
            !replace_all_scope(&app, &request).starts_with("Replace"),
            "a count for an earlier request is not shown"
        );
    }
}
