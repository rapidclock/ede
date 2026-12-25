//! Draft editing, navigation, and publication for the Settings pane.

use super::*;
use crate::document::Newline;
use crate::settings::{
    AddCaretClick, Base, Chord, ClipboardUnit, Flag, LineNumberStyle, Revision, SaveState, Scalar,
    Update,
};
use unicode_width::UnicodeWidthStr;

mod shortcuts;
pub(crate) use shortcuts::group_label;
use shortcuts::{Category, command_label};
mod ssh;
mod test_login;
pub(crate) use ssh::{Cell, Row, RowState, Spot, SshPage, WIDE};
use ssh::{Edit, Pane};

/// One general (non-shortcut) row of the Settings list.
///
/// Variants are declared in display order, and a variant's discriminant is its
/// row index: general rows occupy indices `0..GENERAL_ROWS`, and keyboard
/// shortcut rows follow. Rows of one section must stay contiguous and sections
/// must follow [`Section::ALL`]; within Remote, rows of one [`RemotePage`] stay
/// contiguous too. SSH has one row for each [`SshPage`], which stands for the
/// whole page and is never drawn. To add a setting, add a variant at its place, list it in
/// [`General::ALL`], and give it a section, a heading when it starts a group,
/// and, for a plain numeric field, a [`Scalar`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum General {
    LineNumbers,
    LineNumberStyle,
    AddCaretClick,
    OccurrenceHints,
    DefaultLineEnding,
    FindMatchRows,
    DocumentLimit,
    LineLimit,
    ParseTimeout,
    RemoteCopyLimit,
    TmuxTimeout,
    TmuxCopyAll,
    CheckpointInterval,
    RemoteHttp,
    RemoteHttps,
    RemoteEnabled,
    FollowRedirects,
    MaxRedirects,
    RedirectsLeaveDomains,
    RedirectsHttpsToHttp,
    PollEnabled,
    PollDelay,
    AllowedDomains,
    SkipVerification,
    SkipDomains,
    SshTargets,
    SshOptions,
    SshConnection,
}

impl General {
    /// Every general row in display order; index `i` holds the variant with discriminant `i`.
    const ALL: [Self; 28] = [
        Self::LineNumbers,
        Self::LineNumberStyle,
        Self::AddCaretClick,
        Self::OccurrenceHints,
        Self::DefaultLineEnding,
        Self::FindMatchRows,
        Self::DocumentLimit,
        Self::LineLimit,
        Self::ParseTimeout,
        Self::RemoteCopyLimit,
        Self::TmuxTimeout,
        Self::TmuxCopyAll,
        Self::CheckpointInterval,
        Self::RemoteHttp,
        Self::RemoteHttps,
        Self::RemoteEnabled,
        Self::FollowRedirects,
        Self::MaxRedirects,
        Self::RedirectsLeaveDomains,
        Self::RedirectsHttpsToHttp,
        Self::PollEnabled,
        Self::PollDelay,
        Self::AllowedDomains,
        Self::SkipVerification,
        Self::SkipDomains,
        Self::SshTargets,
        Self::SshOptions,
        Self::SshConnection,
    ];

    /// The row at a list index, or `None` for shortcut rows.
    fn at(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// The list index of this row.
    const fn index(self) -> usize {
        self as usize
    }

    /// The sidebar section that shows this row.
    const fn section(self) -> Section {
        match self {
            Self::LineNumbers
            | Self::LineNumberStyle
            | Self::AddCaretClick
            | Self::OccurrenceHints
            | Self::DefaultLineEnding
            | Self::FindMatchRows => Section::Editor,
            Self::DocumentLimit | Self::LineLimit | Self::ParseTimeout => Section::Highlighting,
            Self::RemoteCopyLimit | Self::TmuxTimeout | Self::TmuxCopyAll => Section::Clipboard,
            Self::CheckpointInterval => Section::Recovery,
            Self::RemoteHttp
            | Self::RemoteHttps
            | Self::RemoteEnabled
            | Self::FollowRedirects
            | Self::MaxRedirects
            | Self::RedirectsLeaveDomains
            | Self::RedirectsHttpsToHttp
            | Self::PollEnabled
            | Self::PollDelay
            | Self::AllowedDomains
            | Self::SkipVerification
            | Self::SkipDomains => Section::Remote,
            Self::SshTargets | Self::SshOptions | Self::SshConnection => Section::Ssh,
        }
    }

    /// The Remote page that lists this row, or `None` outside Remote.
    const fn remote_page(self) -> Option<RemotePage> {
        match self {
            Self::RemoteHttp | Self::RemoteHttps => Some(RemotePage::Protocols),
            Self::RemoteEnabled
            | Self::FollowRedirects
            | Self::MaxRedirects
            | Self::RedirectsLeaveDomains
            | Self::RedirectsHttpsToHttp
            | Self::PollEnabled
            | Self::PollDelay
            | Self::AllowedDomains
            | Self::SkipVerification
            | Self::SkipDomains => Some(RemotePage::Http),
            _ => None,
        }
    }

    /// The SSH page this row stands for, or `None` outside SSH.
    const fn ssh_page(self) -> Option<SshPage> {
        match self {
            Self::SshTargets => Some(SshPage::Targets),
            Self::SshOptions => Some(SshPage::Options),
            Self::SshConnection => Some(SshPage::Connection),
            _ => None,
        }
    }

    /// The group heading shown above this row when it starts a group.
    const fn heading(self) -> Option<&'static str> {
        match self {
            Self::LineNumbers => Some("Line numbers"),
            Self::AddCaretClick => Some("Multiple carets"),
            Self::DefaultLineEnding => Some("General"),
            Self::RemoteHttp => Some("HTTP"),
            Self::RemoteEnabled => Some("General"),
            Self::FollowRedirects => Some("Redirects"),
            Self::PollEnabled => Some("Polling"),
            Self::AllowedDomains => Some("Allowed Domains"),
            Self::SkipVerification => Some("SSL"),
            _ => None,
        }
    }

    /// The domain list page this row opens, if it is a link row.
    const fn domain_list(self) -> Option<DomainList> {
        match self {
            Self::AllowedDomains => Some(DomainList::Allowed),
            Self::SkipDomains => Some(DomainList::Skip),
            _ => None,
        }
    }

    /// The on/off setting this row toggles, if it is a toggle.
    const fn flag(self) -> Option<Flag> {
        match self {
            Self::RemoteEnabled => Some(Flag::RemoteEnabled),
            Self::RemoteHttp => Some(Flag::Http),
            Self::RemoteHttps => Some(Flag::Https),
            Self::FollowRedirects => Some(Flag::FollowRedirects),
            Self::RedirectsLeaveDomains => Some(Flag::LeaveDomains),
            Self::RedirectsHttpsToHttp => Some(Flag::HttpsToHttp),
            Self::PollEnabled => Some(Flag::PollEnabled),
            Self::SkipVerification => Some(Flag::SkipVerification),
            _ => None,
        }
    }

    /// The schema field edited through this row's numeric value, if any.
    const fn scalar(self) -> Option<Scalar> {
        match self {
            Self::FindMatchRows => Some(Scalar::FindMatchRows),
            Self::DocumentLimit => Some(Scalar::Document),
            Self::LineLimit => Some(Scalar::Line),
            Self::ParseTimeout => Some(Scalar::Timeout),
            Self::RemoteCopyLimit => Some(Scalar::RemoteCopyLimit),
            Self::TmuxTimeout => Some(Scalar::TmuxTimeout),
            Self::CheckpointInterval => Some(Scalar::Checkpoint),
            Self::MaxRedirects => Some(Scalar::MaxRedirects),
            Self::PollDelay => Some(Scalar::PollDelay),
            Self::LineNumbers
            | Self::LineNumberStyle
            | Self::AddCaretClick
            | Self::OccurrenceHints
            | Self::DefaultLineEnding
            | Self::TmuxCopyAll
            | Self::RemoteEnabled
            | Self::PollEnabled
            | Self::RemoteHttp
            | Self::RemoteHttps
            | Self::FollowRedirects
            | Self::RedirectsLeaveDomains
            | Self::RedirectsHttpsToHttp
            | Self::AllowedDomains
            | Self::SkipVerification
            | Self::SkipDomains
            | Self::SshTargets
            | Self::SshOptions
            | Self::SshConnection => None,
        }
    }
}

/// A first-level page of the Remote section, listed under **Remote** in the
/// sidebar. Its rows are contiguous in [`General::ALL`].
///
/// The two domain lists are a further level, shown as [`Page::Domains`]
/// while their link row stays selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemotePage {
    /// `Remote › Protocols`: which protocols may be used.
    Protocols,
    /// `Remote › HTTP`: General, Redirects, Polling, Allowed Domains, SSL.
    Http,
}

impl RemotePage {
    /// Every page, in sidebar order.
    pub(crate) const ALL: [Self; 2] = [Self::Protocols, Self::Http];

    /// Sidebar and breadcrumb label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Protocols => "Protocols",
            Self::Http => "HTTP",
        }
    }
}

/// The second level of the Settings sidebar, listed under its section:
/// a keyboard shortcut context, a Remote page or an SSH page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Group {
    Shortcuts(Context),
    Remote(RemotePage),
    Ssh(SshPage),
}

impl Group {
    /// Sidebar and selector label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Shortcuts(context) => group_label(context),
            Self::Remote(page) => page.label(),
            Self::Ssh(page) => page.label(),
        }
    }

    /// The section that lists this group.
    pub(crate) const fn section(self) -> Section {
        match self {
            Self::Shortcuts(_) => Section::Keyboard,
            Self::Remote(_) => Section::Remote,
            Self::Ssh(_) => Section::Ssh,
        }
    }

    /// Every group of `section`, in sidebar order; empty for sections without groups.
    pub(crate) fn of(section: Section) -> Vec<Self> {
        match section {
            Section::Keyboard => Context::ALL.into_iter().map(Self::Shortcuts).collect(),
            Section::Remote => RemotePage::ALL.into_iter().map(Self::Remote).collect(),
            Section::Ssh => SshPage::ALL.into_iter().map(Self::Ssh).collect(),
            _ => Vec::new(),
        }
    }

    /// The group `delta` places away within its section, clamped to its ends.
    fn adjacent(self, delta: isize) -> Self {
        let groups = Self::of(self.section());
        let index = groups.iter().position(|group| *group == self).unwrap_or(0);
        groups[index.saturating_add_signed(delta).min(groups.len() - 1)]
    }
}

/// Which domain list page is shown: both use the same `[ + ]`/`[ - ]` list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DomainList {
    /// Remote › HTTP › Allowed domains (`remote.http.allowed_domains`).
    Allowed,
    /// Remote › HTTP › Only for these domains (`remote.http.ssl.domains`).
    Skip,
}

impl DomainList {
    /// Page title and link row label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Allowed => "Allowed domains",
            Self::Skip => "Only for these domains",
        }
    }

    /// The explanation shown above the list.
    const fn explanation(self) -> &'static str {
        match self {
            Self::Allowed => "Each domain also allows its subdomains",
            Self::Skip => "Each domain also skips its subdomains",
        }
    }
}

/// The Show line numbers row, which can also show this window's own state.
pub(crate) const LINE_NUMBERS: usize = General::LineNumbers.index();
/// The Find match rows stepper row, which the layout gives extra hit targets.
pub(crate) const FIND_MATCH_ROWS: usize = General::FindMatchRows.index();
/// Number of general rows; shortcut rows start at this index.
const GENERAL_ROWS: usize = General::ALL.len();

/// Map numeric rows edited through the inline field to the settings schema.
///
/// Find match rows uses its stepper instead, so it is excluded here.
fn row_scalar(row: usize) -> Option<Scalar> {
    General::at(row)
        .filter(|row| *row != General::FindMatchRows)
        .and_then(General::scalar)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    Scalar(Scalar),
    /// A text field on a row of the Allowed domains list.
    Domain(DomainEdit),
    /// A text field on a row of an SSH page.
    Ssh(Edit),
    Add,
    Replace,
}

/// Which Allowed domains row a field edits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DomainEdit {
    /// The `[ + ]` row; Add inserts the entry directly below it.
    Add,
    /// The domain at this index; Save replaces it.
    Edit(usize),
}

impl Operation {
    /// Whether this edit happens in a field on its own list row.
    const fn inline(self) -> bool {
        matches!(self, Self::Scalar(_) | Self::Domain(_) | Self::Ssh(_))
    }

    /// Label shown before an inline field.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Scalar(scalar) => scalar.label(),
            Self::Domain(_) | Self::Ssh(_) | Self::Add | Self::Replace => "",
        }
    }
}

/// Cells taken by a list row's `[ + ]` or `[ - ]` button and its gap.
///
/// Domain text and fields always start this far in, whether or not the
/// button is shown, so nothing shifts sideways while editing.
pub(crate) const DOMAIN_INDENT: u16 = 6;

/// What one Allowed domains row shows besides its text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DomainRow {
    /// The `[ + ]` or `[ - ]` button.
    Idle,
    /// A text field and the given commit button, then `[Cancel]`.
    Field(Button),
    /// `[Delete] [Cancel]`.
    Confirm,
}

/// A row of the Allowed domains list, in display order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DomainEntry {
    /// The `[ + ]` row at the top.
    Add,
    /// The domain at this index of the draft list.
    Domain(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Confirmation {
    Exit,
    Discard,
    Reload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Page {
    List,
    UnitPicker(ClipboardUnit),
    Binding,
    Edit(Operation),
    Capture(Operation),
    Preview(Operation, Chord),
    Confirm(Confirmation),
    Writing {
        exit: bool,
    },
    /// The Allowed domains list with no row being edited.
    Domains,
    /// The domain at this index shows `[Delete] [Cancel]`.
    DomainDelete(usize),
    /// This row of an SSH page shows `[Delete] [Cancel]`.
    SshDelete(Spot),
}

/// Settings categories share a draft while exposing disjoint editor rows.
///
/// Declared in sidebar order: everyday editing first, the long shortcut list last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    Editor,
    Highlighting,
    Clipboard,
    Recovery,
    Remote,
    Ssh,
    Keyboard,
}

impl Section {
    pub(crate) const ALL: [Self; 7] = [
        Self::Editor,
        Self::Highlighting,
        Self::Clipboard,
        Self::Recovery,
        Self::Remote,
        Self::Ssh,
        Self::Keyboard,
    ];

    /// Sidebar label, or the shorter header label for narrow panes.
    pub(crate) const fn label(self, compact: bool) -> &'static str {
        match (self, compact) {
            (Self::Editor, _) => "Editor",
            (Self::Highlighting, true) => "Syntax",
            (Self::Highlighting, false) => "Highlighting",
            (Self::Recovery, true) => "Rec",
            (Self::Recovery, false) => "Recovery",
            (Self::Clipboard, true) => "Clip",
            (Self::Clipboard, false) => "Clipboard",
            (Self::Remote, _) => "Remote",
            (Self::Ssh, _) => "SSH",
            (Self::Keyboard, true) => "Keys",
            (Self::Keyboard, false) => "Keyboard Shortcuts",
        }
    }

    fn adjacent(self, delta: isize) -> Self {
        Self::ALL[(self as usize)
            .saturating_add_signed(delta)
            .min(Self::ALL.len() - 1)]
    }
}

/// Stable targets for pane-local actions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Button {
    PreviousKey,
    NextKey,
    Edit,
    Exit,
    Add,
    Replace,
    Remove,
    Defaults,
    Back,
    Capture,
    Accept,
    DiscardCapture,
    Discard,
    KeepEditing,
    Save,
    SaveAndExit,
    DiscardAndExit,
    Reload,
    Restore,
    CancelSave,
    Diagnostic,
    /// Add the entry typed in the `[ + ]` row of a list.
    RowAdd,
    /// Take what was typed in place of the row's value.
    RowSave,
    /// Remove the list entry awaiting confirmation.
    RowDelete,
    /// Close a row's field or confirmation without changes.
    RowCancel,
    /// Log in to the target of the page, to see whether it works.
    Test,
    /// End that login.
    StopTest,
}

impl Button {
    /// Primary and confirmation controls align together at the right of the pane.
    pub(crate) fn align_right(self) -> bool {
        matches!(
            self,
            Self::Save
                | Self::Discard
                | Self::Exit
                | Self::SaveAndExit
                | Self::DiscardAndExit
                | Self::KeepEditing
                | Self::CancelSave
        )
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::PreviousKey => "Prev",
            Self::NextKey => "Next",
            Self::Edit => "Edit",
            Self::Exit => "Exit",
            Self::Add => "Add",
            Self::Replace => "Replace",
            Self::Remove => "Remove",
            Self::Defaults => "Use defaults",
            Self::Back => "Back",
            Self::Capture => "Capture",
            Self::Accept => "Accept",
            Self::DiscardCapture | Self::Discard => "Discard",
            Self::KeepEditing => "Keep Editing",
            Self::Save => "Save",
            Self::SaveAndExit => "Save and Exit",
            Self::DiscardAndExit => "Discard and Exit",
            Self::Reload => "Reload",
            Self::Restore => "Restore Defaults",
            Self::CancelSave => "Cancel Save",
            Self::Diagnostic => "Details",
            Self::RowAdd => "Add",
            Self::RowSave => "Save",
            Self::RowDelete => "Delete",
            Self::RowCancel => "Cancel",
            Self::Test => "Test",
            Self::StopTest => "Stop",
        }
    }
}

/// Category labels occupy a display row without becoming editable targets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListEntry {
    Heading(&'static str),
    Row(usize),
}

/// One working revision and its publication base, including unaccepted field text.
#[derive(Debug)]
pub(crate) struct Draft {
    base: Option<Base>,
    original: Revision,
    revision: Revision,
    shortcut_order: Vec<usize>,
    page: Page,
    return_page: Page,
    selected: usize,
    chord: usize,
    pub(crate) generation: u64,
    pub(crate) field: String,
    feedback: Option<String>,
    blocked: Option<Chord>,
    field_action: Option<Button>,
    /// Allowed domains cursor: 0 is the `[ + ]` row, `i + 1` is domain `i`.
    domain: usize,
    /// On a domain row, whether focus is on its text rather than its `[ - ]`.
    domain_text: bool,
    /// The SSH pages.
    ssh: Pane,
}

impl Draft {
    fn new(settings: &settings::Service) -> Self {
        let rows = &settings.applied.map.rows;
        let mut shortcut_order: Vec<_> = (GENERAL_ROWS..GENERAL_ROWS + rows.len()).collect();
        shortcut_order.sort_by_key(|index| {
            let row = &rows[index - GENERAL_ROWS];
            (
                row.context as usize,
                Category::for_command(row.context, row.command),
                row.command.id(),
            )
        });
        Self {
            base: settings.base.clone(),
            original: settings.applied.clone(),
            revision: settings.applied.clone(),
            shortcut_order,
            page: Page::List,
            return_page: Page::List,
            selected: 0,
            chord: 0,
            generation: 0,
            field: String::new(),
            feedback: None,
            blocked: None,
            field_action: None,
            domain: 0,
            domain_text: true,
            ssh: Pane::new(),
        }
    }

    fn index(&self) -> usize {
        self.selected - GENERAL_ROWS
    }

    fn count(&self) -> usize {
        GENERAL_ROWS + self.revision.map.rows.len()
    }

    fn changed(&self) -> bool {
        self.original != self.revision
    }

    fn dirty(&self) -> bool {
        let page = if matches!(self.page, Page::Confirm(_)) {
            self.return_page
        } else {
            self.page
        };
        self.changed()
            || match page {
                Page::Edit(Operation::Scalar(scalar)) => {
                    self.field != self.revision.values.get(scalar).to_string()
                }
                Page::Edit(Operation::Domain(DomainEdit::Add)) => !self.field.trim().is_empty(),
                Page::Edit(Operation::Domain(DomainEdit::Edit(index))) => {
                    self.domains().get(index) != Some(&self.field)
                }
                Page::Edit(Operation::Ssh(edit)) => self.ssh_field_dirty(edit),
                Page::Edit(Operation::Add) | Page::Capture(Operation::Add) => {
                    !self.field.is_empty()
                }
                Page::Edit(Operation::Replace) | Page::Capture(Operation::Replace) => {
                    self.revision.map.rows[self.index()]
                        .keys()
                        .get(self.chord)
                        .is_some_and(|key| self.field != key.to_string())
                }
                Page::Preview(..) => true,
                _ => false,
            }
    }

    /// Describe a general setting with its current draft value.
    pub(crate) fn row_label(&self, index: usize) -> String {
        match General::at(index).expect("general setting row") {
            General::FindMatchRows => {
                let value = Scalar::FindMatchRows;
                return format!(
                    "{}    [−] {:>2}  [+]  1–{}",
                    value.label(),
                    self.find_match_rows(),
                    value.maximum()
                );
            }
            General::LineNumbers => {
                return format!(
                    "Show line numbers · {}",
                    if self.revision.values.line_numbers() {
                        "On"
                    } else {
                        "Off"
                    }
                );
            }
            General::LineNumberStyle => {
                return format!(
                    "Numbering · {}",
                    self.revision.values.line_number_style().label()
                );
            }
            General::AddCaretClick => {
                return format!(
                    "Add-caret click · {}",
                    self.revision.values.add_caret_click().label()
                );
            }
            General::OccurrenceHints => {
                return format!(
                    "Highlight occurrences · {}",
                    if self.revision.values.occurrence_hints() {
                        "On"
                    } else {
                        "Off"
                    }
                );
            }
            General::DefaultLineEnding => {
                return format!(
                    "Default line ending · {}",
                    self.revision.values.default_line_ending().label()
                );
            }
            General::AllowedDomains => {
                return format!(
                    "{} ({}) ›",
                    DomainList::Allowed.label(),
                    self.revision.domains.len()
                );
            }
            General::SkipDomains => {
                return format!(
                    "{} ({}) ›",
                    DomainList::Skip.label(),
                    self.revision.skip_domains.len()
                );
            }
            row if let Some(page) = row.ssh_page() => return page.label().into(),
            row if let Some(flag) = row.flag() => {
                return format!(
                    "{} · {}",
                    flag.label(),
                    if self.revision.values.flag(flag) {
                        "On"
                    } else {
                        "Off"
                    }
                );
            }
            General::TmuxCopyAll => {
                return format!(
                    "Copy to all tmux clients · {}",
                    if self.revision.values.tmux_copy_all.unwrap_or_default() {
                        "On"
                    } else {
                        "Off"
                    }
                );
            }
            _ => {}
        }
        let scalar = row_scalar(index).expect("numeric setting row");
        let source = if self.revision.values.override_value(scalar).is_some() {
            "override"
        } else {
            "default"
        };
        format!(
            "{} {} ({source})",
            scalar.label(),
            self.revision.values.get(scalar)
        )
    }

    /// Describe the two controls belonging to one clipboard quantity.
    pub(crate) fn clipboard_quantity(&self, row: usize) -> Option<(Scalar, u64, ClipboardUnit)> {
        let values = self.revision.values;
        let (scalar, unit) = match General::at(row)? {
            General::RemoteCopyLimit => (Scalar::RemoteCopyLimit, values.copy_unit()),
            General::TmuxTimeout => (Scalar::TmuxTimeout, values.timeout_unit()),
            _ => return None,
        };
        Some((scalar, values.get(scalar), unit))
    }

    /// Return the anchor row and all options when a unit dropdown is open.
    pub(crate) fn unit_picker(&self) -> Option<(usize, &'static [ClipboardUnit])> {
        if !matches!(self.page, Page::UnitPicker(_)) {
            return None;
        }
        let units = match General::at(self.selected)? {
            General::RemoteCopyLimit => &ClipboardUnit::SIZE[..],
            General::TmuxTimeout => &ClipboardUnit::TIME[..],
            _ => return None,
        };
        Some((self.selected, units))
    }

    /// Apply the chosen unit if the resulting size or duration fits.
    fn apply_clipboard_unit(&mut self, unit: ClipboardUnit) {
        let mut values = self.revision.values;
        match General::at(self.selected) {
            Some(General::RemoteCopyLimit) => {
                values.remote_copy_unit = if unit == self.original.values.copy_unit() {
                    self.original.values.remote_copy_unit
                } else {
                    Some(unit)
                };
            }
            Some(General::TmuxTimeout) => {
                values.tmux_timeout_unit = if unit == self.original.values.timeout_unit() {
                    self.original.values.tmux_timeout_unit
                } else {
                    Some(unit)
                };
            }
            _ => unreachable!("clipboard unit row"),
        }
        self.feedback = match values.validate_clipboard() {
            Ok(()) => {
                self.revision.values = values;
                None
            }
            Err(error) => Some(error),
        };
    }

    /// Toggle sharing in the draft and explain the effect when enabling it.
    fn toggle_tmux_sharing(&mut self) {
        let enabled = !self.revision.values.tmux_copy_all.unwrap_or_default();
        self.revision.values.tmux_copy_all = Some(enabled);
        self.feedback = enabled.then(|| "Shares copied text with other attached computers".into());
    }

    /// Flip a Remote toggle; returning to the applied value restores its override state.
    fn toggle_flag(&mut self, flag: Flag) {
        let enabled = !self.revision.values.flag(flag);
        let value = if enabled == self.original.values.flag(flag) {
            self.original.values.flag_override(flag)
        } else {
            Some(enabled)
        };
        self.revision.values.set_flag(flag, value);
        self.feedback = if flag == Flag::RemoteEnabled
            && enabled
            && self.revision.domains.is_empty()
        {
            Some("Add Allowed domains under HTTP before opening URLs".into())
        } else if flag == Flag::SkipVerification && enabled && self.revision.skip_domains.is_empty()
        {
            Some("Add domains under Only for these domains; an empty list skips nothing".into())
        } else if flag == Flag::PollEnabled && !enabled {
            Some("Saving turns polling off in every remote tab".into())
        } else {
            None
        };
    }

    /// Current draft height for the Find match list in either mode.
    pub(crate) fn find_match_rows(&self) -> u64 {
        self.revision.values.get(Scalar::FindMatchRows)
    }

    /// Flip Show line numbers. Returning to the applied value restores its
    /// override state; otherwise On is stored as unset, so saving writes the
    /// key only when numbers are off.
    fn toggle_line_numbers(&mut self) {
        let shown = !self.revision.values.line_numbers();
        self.revision.values.line_numbers = if shown == self.original.values.line_numbers() {
            self.original.values.line_numbers
        } else {
            (!shown).then_some(false)
        };
    }

    /// Switch Numbering between Absolute and Relative, storing Absolute as
    /// unset unless the applied value was written that way.
    fn toggle_line_number_style(&mut self) {
        let style = self.revision.values.line_number_style().other();
        self.revision.values.line_number_style =
            if style == self.original.values.line_number_style() {
                self.original.values.line_number_style
            } else {
                (style != LineNumberStyle::Absolute).then_some(style)
            };
    }

    /// Step Add-caret click to its next choice, storing the default, Ctrl,
    /// as unset unless the applied value was written that way.
    fn step_add_caret_click(&mut self) {
        let click = self.revision.values.add_caret_click().next();
        self.revision.values.add_caret_click = if click == self.original.values.add_caret_click() {
            self.original.values.add_caret_click
        } else {
            (click != AddCaretClick::Ctrl).then_some(click)
        };
    }

    /// Flip Highlight occurrences, storing On as unset unless the applied
    /// value was written that way.
    fn toggle_occurrence_hints(&mut self) {
        let shown = !self.revision.values.occurrence_hints();
        self.revision.values.occurrence_hints = if shown == self.original.values.occurrence_hints()
        {
            self.original.values.occurrence_hints
        } else {
            (!shown).then_some(false)
        };
    }

    /// Returning to the applied value restores its original override state.
    fn toggle_default_line_ending(&mut self) {
        let ending = match self.revision.values.default_line_ending() {
            Newline::Lf => Newline::CrLf,
            Newline::CrLf => Newline::Lf,
        };
        self.revision.values.default_line_ending =
            if ending == self.original.values.default_line_ending() {
                self.original.values.default_line_ending
            } else {
                Some(ending)
            };
    }

    /// Format a shortcut row for the two display columns.
    pub(crate) fn shortcut_columns(&self, index: usize, width: u16) -> (&'static str, String) {
        let row = &self.revision.map.rows[index - GENERAL_ROWS];
        let keys = row.keys();
        let mut shortcut = if keys.is_empty() {
            "Unbound".to_owned()
        } else {
            keys.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" / ")
        };
        if keys.len() > 1 && shortcut.width() > usize::from(width) {
            shortcut = format!("{} +{}", keys[0], keys.len() - 1);
        }
        let sourced = format!(
            "{shortcut} · {}",
            if row.override_keys.is_some() {
                "Custom"
            } else {
                "Default"
            }
        );
        if sourced.width() <= usize::from(width) {
            shortcut = sourced;
        }
        (command_label(row.context, row.command), shortcut)
    }

    /// Expose the exact config key when a binding is open.
    pub(crate) fn binding_id(&self) -> Option<String> {
        if self.section() == Section::Keyboard
            && matches!(
                self.page,
                Page::Binding | Page::Edit(_) | Page::Capture(_) | Page::Preview(..)
            )
        {
            Some(self.revision.map.rows[self.index()].identifier())
        } else {
            None
        }
    }

    /// The displayed group and its visible focus exist only in the shortcut list.
    pub(crate) fn shortcut_group(&self) -> Option<Context> {
        (self.page == Page::List && self.section() == Section::Keyboard)
            .then(|| self.revision.map.rows[self.index()].context)
    }

    fn group_rows(&self, context: Context) -> &[usize] {
        let compare = |index: &usize| self.revision.map.rows[index - GENERAL_ROWS].context as usize;
        let id = context as usize;
        let start = self
            .shortcut_order
            .partition_point(|index| compare(index) < id);
        let end = self
            .shortcut_order
            .partition_point(|index| compare(index) <= id);
        &self.shortcut_order[start..end]
    }

    fn row_start(&self) -> usize {
        self.shortcut_group().map_or_else(
            || self.page_rows().start,
            |context| self.group_rows(context)[0],
        )
    }

    /// The sidebar group shown as active, if the section has groups.
    ///
    /// Shortcut groups exist only in the shortcut list. Remote and SSH pages
    /// stay marked on the pages that are opened from them too.
    pub(crate) fn group(&self) -> Option<Group> {
        if let Some(context) = self.shortcut_group() {
            return Some(Group::Shortcuts(context));
        }
        let remote = self.remote_page().map(Group::Remote);
        remote
            .or_else(|| self.ssh_page().map(Group::Ssh))
            .filter(|_| self.show_sections())
    }

    /// The first row of `group`.
    fn group_start(&self, group: Group) -> usize {
        match group {
            Group::Shortcuts(context) => self.group_rows(context)[0],
            Group::Remote(page) => General::ALL
                .iter()
                .find(|row| row.remote_page() == Some(page))
                .expect("every Remote page has a row")
                .index(),
            Group::Ssh(page) => General::ALL
                .iter()
                .find(|row| row.ssh_page() == Some(page))
                .expect("every SSH page has a row")
                .index(),
        }
    }

    fn section_focus(&self) -> Control {
        self.group().map_or(
            Control::SettingsSection(self.section()),
            Control::SettingsGroup,
        )
    }

    /// Resolve the category of the selected logical row.
    pub(crate) fn section(&self) -> Section {
        General::at(self.selected).map_or(Section::Keyboard, General::section)
    }

    /// The Remote page of the selected row, or `None` outside Remote.
    fn remote_page(&self) -> Option<RemotePage> {
        General::at(self.selected).and_then(General::remote_page)
    }

    /// The domain list the selected link row opens; Allowed domains otherwise.
    pub(crate) fn domain_list(&self) -> DomainList {
        General::at(self.selected)
            .and_then(General::domain_list)
            .unwrap_or(DomainList::Allowed)
    }

    /// The draft entries of [`Self::domain_list`].
    fn domains(&self) -> &[String] {
        match self.domain_list() {
            DomainList::Allowed => &self.revision.domains,
            DomainList::Skip => &self.revision.skip_domains,
        }
    }

    /// The draft entries of [`Self::domain_list`], for editing.
    fn domains_mut(&mut self) -> &mut Vec<String> {
        match self.domain_list() {
            DomainList::Allowed => &mut self.revision.domains,
            DomainList::Skip => &mut self.revision.skip_domains,
        }
    }

    /// Whether a domain list, or one of its row edits, is shown.
    pub(crate) fn domains_page(&self) -> bool {
        matches!(
            self.page,
            Page::Domains | Page::DomainDelete(_) | Page::Edit(Operation::Domain(_))
        )
    }

    /// The list indices of the page that shows the selected row.
    ///
    /// Outside Remote this is the whole section.
    fn page_rows(&self) -> std::ops::Range<usize> {
        let section = self.section();
        let Some(page) = self.remote_page() else {
            return self.section_rows(section);
        };
        let mut rows = General::ALL
            .iter()
            .filter(|row| row.remote_page() == Some(page))
            .map(|row| row.index());
        let start = rows.next().expect("every Remote page has a row");
        start..rows.next_back().unwrap_or(start) + 1
    }

    /// The contiguous list indices shown under a section.
    fn section_rows(&self, section: Section) -> std::ops::Range<usize> {
        if section == Section::Keyboard {
            return GENERAL_ROWS..self.count();
        }
        let mut rows = General::ALL
            .iter()
            .filter(|row| row.section() == section)
            .map(|row| row.index());
        let start = rows.next().expect("every general section has a row");
        start..rows.next_back().unwrap_or(start) + 1
    }

    pub(crate) fn show_sections(&self) -> bool {
        matches!(
            self.page,
            Page::List | Page::UnitPicker(_) | Page::SshDelete(_)
        ) || self.inline_field().is_some()
            || self.domains_page()
    }

    /// Whether the page was opened from a row of another one, to which
    /// `[Back]` leads. Such a page shows no group selector: its title names it,
    /// and at the minimum size the rows are needed.
    pub(crate) fn has_back(&self) -> bool {
        self.domains_page() || self.ssh_deep()
    }

    /// Rows of the Allowed domains list in display order.
    pub(crate) fn domain_entries(&self) -> impl Iterator<Item = DomainEntry> {
        std::iter::once(DomainEntry::Add).chain((0..self.domains().len()).map(DomainEntry::Domain))
    }

    /// The draft's domain at `index`.
    pub(crate) fn domain_at(&self, index: usize) -> Option<&str> {
        self.domains().get(index).map(String::as_str)
    }

    /// The selected list index: a general row or a shortcut row.
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The Allowed domains row under the cursor.
    pub(crate) fn domain_cursor(&self) -> usize {
        self.domain
    }

    /// What a domain list row currently shows: a field, a confirmation, or neither.
    pub(crate) fn domain_row_state(&self, entry: DomainEntry) -> DomainRow {
        match (self.page, entry) {
            (Page::Edit(Operation::Domain(DomainEdit::Add)), DomainEntry::Add) => {
                DomainRow::Field(Button::RowAdd)
            }
            (Page::Edit(Operation::Domain(DomainEdit::Edit(edit))), DomainEntry::Domain(index))
                if edit == index =>
            {
                DomainRow::Field(Button::RowSave)
            }
            (Page::DomainDelete(delete), DomainEntry::Domain(index)) if delete == index => {
                DomainRow::Confirm
            }
            _ => DomainRow::Idle,
        }
    }

    /// The breadcrumb of the page shown, such as `Remote › HTTP`.
    fn breadcrumb(&self, compact: bool) -> String {
        let section = self.section().label(compact);
        if let Some(pages) = self.ssh_breadcrumb() {
            return format!("{section} › {pages}");
        }
        match self.remote_page() {
            Some(page) if self.domains_page() => {
                format!(
                    "{section} › {} › {}",
                    page.label(),
                    self.domain_list().label()
                )
            }
            Some(page) => format!("{section} › {}", page.label()),
            None => section.into(),
        }
    }

    pub(crate) fn show_utilities(&self) -> bool {
        matches!(self.page, Page::List | Page::Domains)
    }

    pub(crate) fn title(
        &self,
        settings: &settings::Service,
        location: &settings::Location,
        width: u16,
    ) -> String {
        let dirty = if self.dirty() { " *" } else { "" };
        if let Some(id) = self.binding_id() {
            let title = format!(" Binding · {id}{dirty} ");
            return if title.width() <= usize::from(width - 2) {
                title
            } else {
                format!(" {id}{dirty} ")
            };
        }
        let state = if location.safe() {
            "Safe config"
        } else if settings.user_config {
            "User config"
        } else {
            "Defaults"
        };
        let context = self.breadcrumb(width < crate::ui::SETTINGS_SPLIT_WIDTH);
        let title = format!(" Settings · {context} · {state}{dirty} ");
        if title.width() <= usize::from(width.saturating_sub(2)) {
            return title;
        }
        let title = format!(" {context}{dirty} ");
        if title.width() <= usize::from(width.saturating_sub(2)) {
            return title;
        }
        let last = context.rsplit(" › ").next().unwrap_or(&context);
        format!(" {last}{dirty} ")
    }

    pub(crate) fn feedback<'a>(&'a self, settings: &'a settings::Service) -> Option<&'a str> {
        // What is wrong with a value on an SSH page is shown under its row.
        let feedback = self.feedback.as_deref();
        feedback
            .filter(|_| !matches!(self.page, Page::Edit(Operation::Ssh(_))))
            .or(settings.diagnostic.as_deref())
            .or(settings.note.as_deref())
    }

    pub(crate) fn editing(&self) -> bool {
        matches!(self.page, Page::Edit(_))
    }

    /// Show the Allowed domains page, for layout tests outside this module.
    #[cfg(test)]
    pub(crate) fn open_domains_for_test(&mut self) -> Control {
        self.selected = General::AllowedDomains.index();
        self.page = Page::Domains;
        self.focus()
    }

    /// Select the first row of `group`, for layout tests outside this module.
    #[cfg(test)]
    pub(crate) fn selected_for_test(&mut self, group: Group) {
        self.select(self.group_start(group));
    }

    /// Show the Only for these domains page, for layout tests outside this module.
    #[cfg(test)]
    pub(crate) fn open_skip_domains_for_test(&mut self) -> Control {
        self.selected = General::SkipDomains.index();
        self.page = Page::Domains;
        self.focus()
    }

    /// Move the Allowed domains cursor by `delta` rows, clamped to the list.
    fn move_domain(&mut self, delta: isize) {
        self.domain = self
            .domain
            .saturating_add_signed(delta)
            .min(self.domains().len());
        self.generation = self.generation.wrapping_add(1);
    }

    /// Focus for the Allowed domains cursor when no row is being edited.
    fn domain_focus(&self) -> Control {
        match self.domain.checked_sub(1) {
            None => Control::SettingsDomainAdd,
            Some(index) if self.domain_text => Control::SettingsDomainRow(index),
            Some(index) => Control::SettingsDomainRemove(index),
        }
    }

    /// A scalar's input occupies the value column of its actual list row.
    pub(crate) fn inline_field(&self) -> Option<(usize, Operation)> {
        match self.page {
            Page::Edit(operation) if operation.inline() => Some((self.selected, operation)),
            _ => None,
        }
    }

    pub(crate) fn capturing(&self) -> bool {
        matches!(self.page, Page::Capture(_))
    }

    /// Keep the selected command visible, including categories when the pane has room.
    pub(crate) fn entries(&self, capacity: u16) -> Vec<ListEntry> {
        let capacity = usize::from(capacity);
        if capacity == 0 || !self.show_sections() || self.ssh_shown() {
            return Vec::new();
        }
        let mut entries = Vec::new();
        if let Some(context) = self.shortcut_group() {
            let mut last = None;
            for &index in self.group_rows(context) {
                let row = &self.revision.map.rows[index - GENERAL_ROWS];
                let heading = Category::for_command(context, row.command).label();
                if capacity > 1 && Some(heading) != last {
                    entries.push(ListEntry::Heading(heading));
                    last = Some(heading);
                }
                entries.push(ListEntry::Row(index));
            }
        } else {
            for index in self.page_rows() {
                if capacity > 1
                    && let Some(heading) = General::at(index).and_then(General::heading)
                {
                    entries.push(ListEntry::Heading(heading));
                }
                entries.push(ListEntry::Row(index));
            }
        }
        let selected = entries
            .iter()
            .position(|entry| matches!(entry, ListEntry::Row(row) if *row == self.selected))
            .unwrap_or(0);
        let start = selected
            .saturating_sub(capacity / 2)
            .min(entries.len().saturating_sub(capacity));
        entries.into_iter().skip(start).take(capacity).collect()
    }

    /// Row numbers are relative to the pane interior.
    pub(crate) fn buttons(
        &self,
        height: u16,
        save_state: Option<SaveState>,
        writable: bool,
        compact: bool,
        show_utilities: bool,
    ) -> Vec<(u16, Vec<Button>)> {
        use Button as B;
        let footer = height - 1;
        match self.page {
            Page::Confirm(Confirmation::Exit) => {
                return if compact {
                    vec![
                        (footer - 1, vec![B::SaveAndExit, B::DiscardAndExit]),
                        (footer, vec![B::KeepEditing]),
                    ]
                } else {
                    vec![(
                        footer,
                        vec![B::SaveAndExit, B::DiscardAndExit, B::KeepEditing],
                    )]
                };
            }
            Page::Confirm(_) => return vec![(footer, vec![B::Discard, B::KeepEditing])],
            Page::Writing { .. } => {
                return if save_state == Some(SaveState::Staging) {
                    vec![(footer, vec![B::CancelSave])]
                } else {
                    Vec::new()
                };
            }
            _ => {}
        }
        let mut result = vec![(footer, vec![B::Save, B::Discard, B::Exit])];
        match self.page {
            Page::List | Page::Domains if show_utilities && (writable || self.has_back()) => {
                let row = if compact { footer - 1 } else { footer };
                let mut buttons = Vec::new();
                if self.has_back() {
                    buttons.push(B::Back);
                }
                buttons.extend(self.ssh_test_button());
                if writable && !self.ssh_deep() {
                    buttons.extend([B::Reload, B::Restore]);
                }
                result.push((row, buttons));
            }
            Page::Binding if writable => {
                let mut keys = vec![B::PreviousKey, B::NextKey, B::Add];
                let mut edits = vec![B::Defaults, B::Back];
                if !self.revision.map.rows[self.index()].keys().is_empty() {
                    keys.push(B::Replace);
                    edits.insert(0, B::Remove);
                }
                result.extend([(2, keys), (3, edits)]);
            }
            Page::Binding => result.push((3, vec![B::PreviousKey, B::NextKey, B::Back])),
            Page::Edit(operation) if operation.inline() => {}
            Page::Edit(_) => result.push((3, vec![B::Capture, B::Accept, B::Back])),
            Page::Capture(_) => result.push((3, vec![B::Back])),
            Page::Preview(..) => result.push((3, vec![B::DiscardCapture, B::Accept])),
            _ => {}
        }
        result
    }

    /// Confirmation and write status reserve the pane for their own actions.
    pub(crate) fn show_diagnostic(&self) -> bool {
        !matches!(self.page, Page::Confirm(_) | Page::Writing { .. })
    }

    pub(crate) fn lines(&self, settings: &settings::Service) -> Vec<(u16, String)> {
        match self.page {
            Page::List
            | Page::UnitPicker(_)
            | Page::SshDelete(_)
            | Page::Edit(Operation::Ssh(_)) => Vec::new(),
            Page::Binding => {
                let row = &self.revision.map.rows[self.index()];
                let value = row.keys().get(self.chord).map_or_else(
                    || "Unbound".into(),
                    |chord| format!("{}/{} {chord}", self.chord + 1, row.keys().len()),
                );
                let source = if row.override_keys.is_some() {
                    "Custom"
                } else {
                    "Default"
                };
                vec![
                    (0, command_label(row.context, row.command).into()),
                    (1, format!("{value} ({source})")),
                ]
            }
            Page::Domains | Page::DomainDelete(_) | Page::Edit(Operation::Domain(_)) => {
                vec![(0, self.domain_list().explanation().into())]
            }
            Page::Edit(Operation::Scalar(scalar)) => vec![(
                0,
                format!(
                    "Range {}–{} · default {}",
                    scalar.minimum(),
                    scalar.maximum(),
                    scalar.default()
                ),
            )],
            Page::Edit(op) => vec![
                (0, {
                    let row = &self.revision.map.rows[self.index()];
                    command_label(row.context, row.command).into()
                }),
                (
                    1,
                    match op {
                        Operation::Scalar(_) | Operation::Domain(_) | Operation::Ssh(_) => {
                            unreachable!()
                        }
                        Operation::Add => "Type a shortcut to add".into(),
                        Operation::Replace => "Type the replacement shortcut".into(),
                    },
                ),
            ],
            Page::Capture(_) => vec![(1, "Press a shortcut to preview".into())],
            Page::Preview(_, chord) => vec![
                (0, "Captured shortcut".into()),
                (1, chord.to_string()),
                (2, "Accept adds it to the draft".into()),
            ],
            Page::Confirm(decision) => vec![(
                0,
                match decision {
                    Confirmation::Exit => "Exit with unsaved settings?",
                    Confirmation::Discard => "Discard unsaved settings?",
                    Confirmation::Reload => "Discard draft and reload settings?",
                }
                .into(),
            )],
            Page::Writing { .. } => vec![(
                0,
                match settings.save_state() {
                    Some(SaveState::Finishing) => "Finishing save",
                    Some(SaveState::Cancelled) => "Cancelling save…",
                    _ => "Saving settings…",
                }
                .into(),
            )],
        }
    }

    /// Take in a write the toggle made while this draft was open: the new
    /// base and applied values, keeping the user's edits. A Show line
    /// numbers row the user left alone follows the saved value.
    fn rebase(&mut self, service: &settings::Service) {
        let before = self.original.values.line_numbers;
        self.base = service.base.clone();
        self.original = service.applied.clone();
        if self.revision.values.line_numbers == before {
            self.revision.values.line_numbers = self.original.values.line_numbers;
        }
        self.generation = self.generation.wrapping_add(1);
    }

    fn reset(&mut self, service: &settings::Service) {
        let (selected, domain, domain_text) = (self.selected, self.domain, self.domain_text);
        let generation = self.generation.wrapping_add(1);
        let before = std::mem::replace(self, Self::new(service));
        self.selected = selected.min(self.count() - 1);
        self.domain = domain.min(self.domains().len());
        self.domain_text = domain_text;
        self.renew_ssh(before.ssh, &before.revision);
        self.generation = generation;
    }

    fn adjacent(&mut self, delta: isize) {
        match self.page {
            Page::List if self.ssh_shown() => {
                self.move_ssh(delta);
                return;
            }
            Page::List => {
                if let Some(context) = self.shortcut_group() {
                    let rows = self.group_rows(context);
                    let index = rows
                        .iter()
                        .position(|row| *row == self.selected)
                        .unwrap_or(0);
                    self.selected = rows[index.saturating_add_signed(delta).min(rows.len() - 1)];
                } else {
                    let rows = self.page_rows();
                    self.selected = self
                        .selected
                        .saturating_add_signed(delta)
                        .clamp(rows.start, rows.end - 1);
                }
                self.chord = 0;
            }
            Page::Domains => {
                self.move_domain(delta);
                return;
            }
            Page::Binding => {
                self.chord = self.chord.saturating_add_signed(delta).min(
                    self.revision.map.rows[self.index()]
                        .keys()
                        .len()
                        .saturating_sub(1),
                );
            }
            _ => {}
        }
        self.generation = self.generation.wrapping_add(1);
    }

    fn update_keys(&mut self, op: Option<(Operation, Chord)>) -> Result<(), String> {
        let index = self.index();
        let row = &mut self.revision.map.rows[index];
        let mut keys = row.keys().to_vec();
        match op {
            Some((Operation::Add, chord)) if keys.len() < 8 => {
                self.chord = keys.len();
                keys.push(chord);
            }
            Some((Operation::Add, _)) => return Err("At most eight shortcuts per command".into()),
            Some((Operation::Replace, chord)) => {
                *keys.get_mut(self.chord).ok_or("Select a shortcut first")? = chord;
            }
            Some((Operation::Scalar(_) | Operation::Domain(_) | Operation::Ssh(_), _)) => {
                unreachable!()
            }
            None if self.chord < keys.len() => {
                keys.remove(self.chord);
                self.chord = self.chord.min(keys.len().saturating_sub(1));
            }
            None => return Ok(()),
        }
        row.override_keys = Some(keys);
        self.revalidate();
        Ok(())
    }

    fn revalidate(&mut self) {
        self.feedback = self.revision.map.revalidate().err();
        self.generation = self.generation.wrapping_add(1);
    }

    fn accept_field(&mut self) -> Result<Page, String> {
        match self.page {
            Page::Edit(Operation::Scalar(scalar)) => {
                let value = scalar.validate(self.field.parse().ok()).map_err(|_| {
                    format!(
                        "Enter a whole number from {} to {}",
                        scalar.minimum(),
                        scalar.maximum()
                    )
                })?;
                if value != self.revision.values.get(scalar) {
                    let mut values = self.revision.values;
                    values.set(scalar, Some(value));
                    values.validate_clipboard()?;
                    self.revision.values = values;
                }
                Ok(Page::List)
            }
            Page::Edit(Operation::Domain(edit)) => {
                if edit == DomainEdit::Add && self.field.trim().is_empty() {
                    return Ok(Page::Domains);
                }
                let domain = crate::remote::normalize_domain(&self.field)?;
                let replacing = match edit {
                    DomainEdit::Add => None,
                    DomainEdit::Edit(index) => Some(index),
                };
                if let Some(other) = self
                    .domains()
                    .iter()
                    .enumerate()
                    .find(|(index, entry)| **entry == domain && Some(*index) != replacing)
                {
                    return Err(format!("{} is already listed", crate::text::safe(other.1)));
                }
                match replacing {
                    None => self.domains_mut().insert(0, domain),
                    Some(index) => {
                        *self
                            .domains_mut()
                            .get_mut(index)
                            .ok_or("That domain was removed")? = domain;
                    }
                }
                Ok(Page::Domains)
            }
            Page::Edit(Operation::Ssh(edit)) => {
                self.accept_ssh(edit)?;
                Ok(Page::List)
            }
            Page::Edit(operation) => {
                let chord = self.field.parse::<Chord>().map_err(str::to_owned)?;
                self.update_keys(Some((operation, chord)))?;
                Ok(Page::Binding)
            }
            Page::Preview(operation, chord) => {
                self.update_keys(Some((operation, chord)))?;
                Ok(Page::Binding)
            }
            _ => Ok(self.page),
        }
    }

    /// The control that holds focus on the current page.
    pub(crate) fn focus(&self) -> Control {
        use Button as B;
        match self.page {
            Page::List if self.ssh_shown() => self.ssh_focus(),
            Page::List => Control::SettingsRow(self.selected),
            Page::UnitPicker(unit) => Control::SettingsUnit(unit),
            Page::Edit(_) => Control::SettingsField,
            Page::Confirm(_) => Control::SettingsButton(B::KeepEditing),
            Page::Preview(..) => Control::SettingsButton(B::DiscardCapture),
            Page::Binding => Control::SettingsButton(B::PreviousKey),
            Page::Writing { .. } => Control::SettingsButton(B::CancelSave),
            Page::Domains => self.domain_focus(),
            Page::DomainDelete(_) | Page::SshDelete(_) => Control::SettingsButton(B::RowCancel),
            _ => Control::SettingsButton(B::Back),
        }
    }
}

impl AppState {
    /// Inline feedback takes precedence over a service diagnostic.
    pub(crate) fn settings_feedback(&self) -> Option<&str> {
        self.field_error
            .as_deref()
            .or_else(|| self.settings_ui.as_ref()?.feedback(&self.settings))
    }

    pub(super) fn open_settings(&mut self) {
        self.settings_saved = false;
        let draft = self
            .settings_ui
            .get_or_insert_with(|| Box::new(Draft::new(&self.settings)));
        draft.ssh.writable = self.config_location.user_directory().is_some();
        self.opener = self.focus;
        self.help = false;
        self.modal = Some(Modal::Settings);
        self.focus = Some(draft.focus());
        self.capture = None;
        self.field_paste = None;
        self.field_generation = self.field_generation.wrapping_add(1);
        self.dirty = true;
    }

    pub(super) fn close_settings(&mut self) {
        self.settings_ui = None;
        self.modal = None;
        self.focus = self.opener.take().or(Some(Control::Content));
        self.capture = None;
        self.field_paste = None;
        self.field_generation = self.field_generation.wrapping_add(1);
        self.dirty = true;
        self.show_open_error();
    }

    /// A write the line-number toggle made: rebase an open draft instead of
    /// resetting it, so unsaved Settings edits survive.
    pub(super) fn settings_written_by_toggle(&mut self) {
        if let Some(draft) = self.settings_ui.as_mut() {
            draft.rebase(&self.settings);
            self.dirty = true;
        }
    }

    pub(super) fn settings_updated(&mut self, update: Update) {
        self.settings_saved = update == Update::WriteApplied;
        let Some(draft) = self.settings_ui.as_mut() else {
            return;
        };
        match update {
            Update::ReadApplied
                if !draft.dirty()
                    && matches!(draft.page, Page::List | Page::Binding | Page::Domains) =>
            {
                let page = draft.page;
                draft.reset(&self.settings);
                self.switch_settings(page);
            }
            Update::WriteApplied if draft.page == (Page::Writing { exit: true }) => {
                self.close_settings();
                if let Some(note) = self.settings.note.take() {
                    self.message(&note);
                }
            }
            Update::WriteApplied => {
                draft.reset(&self.settings);
                self.switch_settings(Page::List);
            }
            Update::Cancelled if matches!(draft.page, Page::Writing { .. }) => {
                draft.feedback = Some("Settings save cancelled".into());
                self.switch_settings(Page::List);
            }
            Update::Diagnostic if matches!(draft.page, Page::Writing { .. }) => {
                draft.show_refusal(self.settings.refusal.clone());
                self.switch_settings(Page::List);
            }
            _ => {}
        }
    }

    fn switch_settings(&mut self, page: Page) {
        if let Some(draft) = self.settings_ui.as_mut() {
            draft.page = page;
            draft.generation = draft.generation.wrapping_add(1);
            draft.field_action = None;
            self.focus = Some(draft.focus());
        }
        self.capture = None;
        self.field_generation = self.field_generation.wrapping_add(1);
        self.field_paste = None;
        self.field_submit = None;
        self.field_error = None;
        self.dirty = true;
    }

    pub(super) fn settings_key(
        &mut self,
        key: KeyEvent,
        command: Option<Command>,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        let draft = self.settings_ui.as_deref_mut()?;
        let raw = Chord::delivered(key);
        if draft.blocked.is_some() {
            if draft.blocked == raw {
                if key.kind == KeyEventKind::Release {
                    draft.blocked = None;
                }
                if layout.overlay.is_some() || command != Some(Command::Cancel) {
                    return None;
                }
            } else if key.kind == KeyEventKind::Press {
                draft.blocked = None;
            }
        }
        // A key that is held starts a test, and does not end it as well.
        let tests = matches!(
            self.focus,
            Some(Control::SettingsButton(Button::Test | Button::StopTest))
        );
        let activates =
            command.is_none_or(|command| matches!(command, Command::Activate | Command::Newline));
        if key.kind == KeyEventKind::Repeat && tests && activates {
            return None;
        }
        if let Page::Capture(operation) = draft.page {
            if layout.overlay.is_none() {
                if command == Some(Command::Cancel) && key.kind == KeyEventKind::Press {
                    self.switch_settings(Page::Edit(operation));
                }
                return None;
            }
            if key.kind != KeyEventKind::Press {
                return None;
            }
            if let Some(chord) = raw {
                draft.blocked = Some(chord);
                self.switch_settings(Page::Preview(operation, chord));
            } else {
                draft.feedback = Some("Unsupported chord. Try typing it instead.".into());
                self.dirty = true;
            }
            return None;
        }
        if draft.page == Page::Domains
            && key.kind == KeyEventKind::Press
            && key.code == KeyCode::Delete
            && key.modifiers.is_empty()
            && let Some(index) = draft.domain.checked_sub(1)
        {
            self.settings_domain(Control::SettingsDomainRemove(index), layout);
            return None;
        }
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Delete
            && key.modifiers.is_empty()
            && let Some(Control::SettingsSsh(spot) | Control::SettingsSshRemove(spot)) = self.focus
            && draft.page == Page::List
        {
            self.settings_ssh(Control::SettingsSshRemove(spot), layout);
            return None;
        }
        if let Some(command) = command {
            let old_page = draft.page;
            self.settings_command(command, layout);
            if let Some(draft) = self.settings_ui.as_deref_mut()
                && matches!(draft.page, Page::Capture(_))
                && draft.page != old_page
            {
                draft.blocked = raw;
            }
        } else if self.focus == Some(Control::SettingsField)
            && draft.editing()
            && layout.overlay.is_some()
            && let Some(ch) = crate::input::text(key)
        {
            self.edit_field(FieldEdit::Text(ch.to_string()));
        }
        None
    }

    pub(super) fn settings_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        use Button as B;
        let draft = self.settings_ui.as_ref()?;
        if let Page::UnitPicker(current) = draft.page {
            self.settings_unit_command(command, current, layout);
            return None;
        }
        if command == Command::Cancel {
            if layout.overlay.is_some() && !self.cancel_receiving_paste() {
                self.settings_back(layout);
            }
            return None;
        }
        let area = layout.overlay?;
        let button = match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                let backwards = command == Command::FocusPrevious;
                match layout.next_setting(self.focus, backwards, draft) {
                    Some(Control::SettingsSshCell) => self.settings_ssh_cell(),
                    next => self.focus = next,
                }
                self.dirty = true;
                return None;
            }
            Command::Move(movement, _) => {
                let compact = crate::ui::settings_compact(area);
                let unit = Control::SettingsUnitButton(draft.selected);
                let row = Control::SettingsRow(draft.selected);
                if draft.page == Page::List && layout.contains(unit) {
                    let next = match (self.focus, movement) {
                        (Some(current), Movement::Right) if current == row => Some(unit),
                        (Some(current), Movement::Left) if current == unit => Some(row),
                        _ => None,
                    };
                    if let Some(next) = next {
                        self.focus = Some(next);
                        self.dirty = true;
                        return None;
                    }
                }
                if self.focus == Some(Control::SettingsRow(FIND_MATCH_ROWS))
                    && matches!(movement, Movement::Left | Movement::Right)
                {
                    self.settings_step_find_rows(movement == Movement::Right, layout);
                    return None;
                }
                if let Some(Control::SettingsGroup(group)) = self.focus {
                    let section = group.section();
                    let inline = crate::ui::settings_groups_inline(area, section);
                    let groups = Group::of(section);
                    let first = groups.first() == Some(&group);
                    let last = groups.last() == Some(&group);
                    let step = match movement {
                        // In the sidebar, Up from the first group returns to
                        // its section and Down from the last group moves on
                        // to the next section.
                        Movement::Up if !inline && first => {
                            self.focus = Some(Control::SettingsSection(section));
                            self.dirty = true;
                            return None;
                        }
                        Movement::Down if !inline && last && section != Section::Keyboard => {
                            self.settings_section(section.adjacent(1), layout);
                            return None;
                        }
                        Movement::Up if !inline => -1,
                        Movement::Down if !inline => 1,
                        Movement::Left if inline => -1,
                        Movement::Right if inline => 1,
                        Movement::Home | Movement::Start => -(groups.len() as isize),
                        Movement::End | Movement::Finish => groups.len() as isize,
                        Movement::Left | Movement::Up => {
                            self.focus = Some(Control::SettingsSection(section));
                            self.dirty = true;
                            return None;
                        }
                        Movement::Right | Movement::Down => {
                            self.focus = Some(draft.focus());
                            self.dirty = true;
                            return None;
                        }
                        _ => return None,
                    };
                    self.settings_group_adjacent(step);
                    return None;
                }
                if let Some(Control::SettingsSection(section)) = self.focus {
                    // The active section's groups sit directly below it in
                    // the sidebar. Inline, only the last section's selector
                    // is reached by Down; other sections move on.
                    if section == draft.section()
                        && draft.group().is_some()
                        && (!crate::ui::settings_groups_inline(area, section)
                            || section == Section::Keyboard)
                        && !compact
                        && movement == Movement::Down
                    {
                        self.focus = Some(draft.section_focus());
                        self.dirty = true;
                        return None;
                    }
                    let delta = match movement {
                        Movement::Up if !compact => -1,
                        Movement::Down if !compact => 1,
                        Movement::Left if compact => -1,
                        Movement::Right if compact => 1,
                        Movement::Home | Movement::Start => -(Section::ALL.len() as isize),
                        Movement::End | Movement::Finish => Section::ALL.len() as isize,
                        Movement::Right | Movement::Down => {
                            self.focus = Some(drawn_group_focus(draft, layout));
                            self.dirty = true;
                            return None;
                        }
                        _ => return None,
                    };
                    self.settings_section(section.adjacent(delta), layout);
                    return None;
                }
                if draft.page == Page::Domains {
                    let on_text = matches!(self.focus, Some(Control::SettingsDomainRow(_)));
                    let on_row = matches!(
                        self.focus,
                        Some(
                            Control::SettingsDomainAdd
                                | Control::SettingsDomainRemove(_)
                                | Control::SettingsDomainRow(_)
                        )
                    );
                    match movement {
                        Movement::Right if on_row && draft.domain > 0 => {
                            if let Some(draft) = self.settings_ui.as_deref_mut() {
                                draft.domain_text = true;
                                self.focus = Some(draft.focus());
                            }
                            self.dirty = true;
                            return None;
                        }
                        Movement::Left
                            if on_text && self.config_location.user_directory().is_some() =>
                        {
                            // A writable list has a `[ - ]` left of the text.
                            if let Some(draft) = self.settings_ui.as_deref_mut() {
                                draft.domain_text = false;
                                self.focus = Some(draft.focus());
                            }
                            self.dirty = true;
                            return None;
                        }
                        Movement::Left if on_row => {
                            self.settings_up_level();
                            return None;
                        }
                        Movement::Up if on_row && draft.domain == 0 && compact => {
                            // A list shows no page selector; go to the header.
                            let focus = draft.section_focus();
                            self.focus = Some(if layout.contains(focus) {
                                focus
                            } else {
                                Control::SettingsSection(draft.section())
                            });
                            self.dirty = true;
                            return None;
                        }
                        Movement::Right | Movement::Left => return None,
                        _ => {}
                    }
                }
                if draft.page == Page::List && self.settings_ssh_move(movement, layout) {
                    return None;
                }
                let draft = self.settings_ui.as_deref()?;
                if draft.page == Page::List
                    && matches!(self.focus, Some(Control::SettingsRow(_)))
                    && (movement == Movement::Left && !compact
                        || movement == Movement::Up
                            && compact
                            && draft.selected == draft.row_start())
                {
                    self.focus = Some(draft.section_focus());
                    self.dirty = true;
                    return None;
                }
                let page = layout.list_rows().max(1) as isize;
                let all = if draft.ssh_shown() {
                    draft.ssh_spots().len() as isize
                } else {
                    draft.count() as isize
                };
                let step = match movement {
                    Movement::Up | Movement::Left => -1,
                    Movement::Down | Movement::Right => 1,
                    Movement::PageUp => -page,
                    Movement::PageDown => page,
                    Movement::Home | Movement::Start => -all,
                    Movement::End | Movement::Finish => all,
                };
                self.settings_adjacent(step);
                return None;
            }
            Command::FieldBackspace if self.focus == Some(Control::SettingsField) => {
                self.edit_field(FieldEdit::Backspace);
                return None;
            }
            Command::Activate | Command::Newline => match self.focus {
                Some(Control::SettingsButton(button))
                    if layout.contains(Control::SettingsButton(button)) =>
                {
                    button
                }
                Some(Control::SettingsRow(row)) if layout.contains(Control::SettingsRow(row)) => {
                    self.settings_row(row, layout);
                    return None;
                }
                Some(Control::SettingsUnitButton(row)) => {
                    self.open_settings_unit_picker(row, layout);
                    return None;
                }
                Some(Control::SettingsSection(section))
                    if layout.contains(Control::SettingsSection(section)) =>
                {
                    self.focus = Some(drawn_group_focus(draft, layout));
                    self.dirty = true;
                    return None;
                }
                Some(Control::SettingsGroup(group))
                    if layout.contains(Control::SettingsGroup(group)) =>
                {
                    self.focus = Some(draft.focus());
                    self.dirty = true;
                    return None;
                }
                Some(
                    control @ (Control::SettingsDomainAdd
                    | Control::SettingsDomainRemove(_)
                    | Control::SettingsDomainRow(_)),
                ) => {
                    self.settings_domain(control, layout);
                    return None;
                }
                Some(control @ (Control::SettingsSsh(_) | Control::SettingsSshRemove(_))) => {
                    self.settings_ssh(control, layout);
                    return None;
                }
                Some(Control::SettingsField) => B::Accept,
                _ => return None,
            },
            Command::EditSetting | Command::SelectRow => B::Edit,
            Command::AddShortcut => B::Add,
            Command::ReplaceShortcut => B::Replace,
            Command::RemoveShortcut => B::Remove,
            Command::UseDefaults => B::Defaults,
            Command::CaptureShortcut => B::Capture,
            Command::AcceptSetting => B::Accept,
            Command::DiscardCapture => B::DiscardCapture,
            Command::KeepEditing => B::KeepEditing,
            Command::DiscardDraft => match (draft.page, self.focus) {
                (
                    Page::Confirm(Confirmation::Exit),
                    Some(Control::SettingsButton(B::DiscardAndExit)),
                ) => B::DiscardAndExit,
                (Page::Confirm(_), Some(Control::SettingsButton(B::Discard))) => B::Discard,
                (Page::Confirm(_), _) => return None,
                _ => B::Discard,
            },
            Command::SettingsOptions | Command::SettingsInfo => {
                if matches!(draft.page, Page::List | Page::Binding) {
                    self.open_about(self.focus.or(Some(draft.focus())));
                }
                return None;
            }
            Command::ReloadSettings => B::Reload,
            Command::SaveSettings => B::Save,
            Command::CancelSave => B::CancelSave,
            Command::RestoreDefaults => B::Restore,
            _ => return None,
        };
        self.settings_button(button, layout);
        None
    }

    pub(super) fn settings_adjacent(&mut self, delta: isize) {
        if let Some(draft) = self.settings_ui.as_deref_mut() {
            draft.adjacent(delta);
            if matches!(draft.page, Page::List | Page::Domains) {
                self.focus = Some(draft.focus());
            }
            self.capture = None;
            self.dirty = true;
        }
    }

    /// The open dropdown owns keyboard input until a selection or dismissal.
    fn settings_unit_command(
        &mut self,
        command: Command,
        current: ClipboardUnit,
        layout: &LayoutSnapshot,
    ) {
        let Some((_, units)) = self
            .settings_ui
            .as_ref()
            .and_then(|draft| draft.unit_picker())
        else {
            return;
        };
        match command {
            Command::Cancel => {
                self.dismiss_settings_unit_picker();
            }
            Command::Activate | Command::Newline | Command::AcceptSetting => {
                self.choose_settings_unit(current, layout);
            }
            Command::Move(movement, _) if layout.overlay.is_some() => {
                let index = units.iter().position(|unit| *unit == current).unwrap();
                let next = match movement {
                    Movement::Up => index.saturating_sub(1),
                    Movement::Down => (index + 1).min(units.len() - 1),
                    Movement::Home | Movement::Start => 0,
                    Movement::End | Movement::Finish => units.len() - 1,
                    _ => return,
                };
                self.switch_settings(Page::UnitPicker(units[next]));
            }
            _ => {}
        }
    }

    /// Open the unit control on a quantity row, validating any in-progress numeric edit.
    pub(super) fn open_settings_unit_picker(&mut self, row: usize, layout: &LayoutSnapshot) {
        let Some(draft) = self.settings_ui.as_mut() else {
            return;
        };
        if self.config_location.user_directory().is_none()
            || !layout.contains(Control::SettingsUnitButton(row))
            || !(draft.page == Page::List || draft.inline_field().is_some())
        {
            return;
        }
        if draft.inline_field().is_some() {
            self.focus = Some(Control::SettingsField);
            self.dirty = true;
            if self.field_paste.is_some() {
                return;
            }
            if let Err(error) = draft.accept_field() {
                draft.feedback = Some(error);
                return;
            }
        }
        if let Some((_, _, unit)) = draft.clipboard_quantity(row) {
            draft.selected = row;
            draft.feedback = None;
            self.switch_settings(Page::UnitPicker(unit));
        }
    }

    /// Apply a visible dropdown option and return focus to its anchor.
    pub(super) fn choose_settings_unit(&mut self, unit: ClipboardUnit, layout: &LayoutSnapshot) {
        if let Some(draft) = self.settings_ui.as_mut()
            && draft
                .unit_picker()
                .is_some_and(|(_, units)| units.contains(&unit))
            && layout.contains(Control::SettingsUnit(unit))
        {
            draft.apply_clipboard_unit(unit);
            self.dismiss_settings_unit_picker();
        }
    }

    /// Close just the dropdown when input dismisses it.
    pub(super) fn dismiss_settings_unit_picker(&mut self) -> bool {
        if let Some((row, _)) = self
            .settings_ui
            .as_ref()
            .and_then(|draft| draft.unit_picker())
        {
            self.switch_settings(Page::List);
            self.focus = Some(Control::SettingsUnitButton(row));
            true
        } else {
            false
        }
    }

    /// Select a sidebar group without changing the working draft.
    ///
    /// A shortcut group shows its bindings; a Remote or SSH page shows its
    /// rows, leaving a page that was opened from it and has no field open.
    pub(super) fn settings_group(&mut self, group: Group) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        let Some(active) = draft.group() else {
            return;
        };
        if active.section() != group.section() {
            return;
        }
        let from_list = draft.has_back() || matches!(draft.page, Page::SshDelete(_));
        if draft.inline_field().is_some() {
            // Settle a number or domain field as changing sections does:
            // keep it open while a paste is arriving or its value is invalid.
            if self.field_paste.is_some() {
                self.focus = Some(Control::SettingsField);
                self.dirty = true;
                return;
            }
            if let Err(error) = draft.accept_field() {
                draft.feedback = Some(error);
                self.focus = Some(Control::SettingsField);
                self.dirty = true;
                return;
            }
            draft.feedback = None;
            self.switch_settings(Page::List);
        }
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        if active != group || from_list {
            draft.select(draft.group_start(group));
            draft.field.clear();
            if draft.page != Page::List {
                draft.feedback = None;
                self.switch_settings(Page::List);
            }
        }
        if let Some(draft) = self.settings_ui.as_deref_mut() {
            draft.generation = draft.generation.wrapping_add(1);
        }
        self.focus = Some(Control::SettingsGroup(group));
        self.capture = None;
        self.dirty = true;
    }

    /// Move through groups in the same order for arrow keys, wheels, and the compact buttons.
    pub(super) fn settings_group_adjacent(&mut self, step: isize) {
        if let Some(group) = self.settings_ui.as_ref().and_then(|draft| draft.group()) {
            let next = group.adjacent(step);
            // A step past either end goes nowhere; it must not leave a list.
            if next != group {
                self.settings_group(next);
            }
        }
    }

    /// Change sections after validating any pending inline scalar edit.
    pub(super) fn settings_section(&mut self, section: Section, layout: &LayoutSnapshot) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        // A scrolled compact header may hide the requested section's label.
        let header = layout.contains(Control::SettingsSection(section))
            || layout.contains(Control::SettingsSectionStep(false));
        if !header || !draft.show_sections() {
            return;
        }
        if draft.inline_field().is_some() {
            if self.field_paste.is_some() {
                self.focus = Some(Control::SettingsField);
                self.dirty = true;
                return;
            }
            if let Err(error) = draft.accept_field() {
                draft.feedback = Some(error);
                self.focus = Some(Control::SettingsField);
                self.dirty = true;
                return;
            }
            draft.feedback = None;
        }
        if section != draft.section() {
            draft.select(if section == Section::Keyboard {
                draft.group_rows(Context::Global)[0]
            } else {
                draft.section_rows(section).start
            });
        } else if draft.ssh_deep() {
            draft.select(draft.selected);
        }
        self.switch_settings(Page::List);
        self.focus = Some(Control::SettingsSection(section));
    }

    /// Select the previous or next section from a compact-header arrow.
    pub(super) fn settings_section_step(&mut self, next: bool, layout: &LayoutSnapshot) {
        if let Some(draft) = self.settings_ui.as_deref() {
            let section = draft.section().adjacent(if next { 1 } else { -1 });
            self.settings_section(section, layout);
        }
    }

    pub(super) fn settings_row(&mut self, row: usize, layout: &LayoutSnapshot) {
        if let Some(draft) = self.settings_ui.as_deref_mut()
            && layout.contains(Control::SettingsRow(row))
        {
            if let Some((selected, _)) = draft.inline_field() {
                if selected == row || self.field_paste.is_some() {
                    self.focus = Some(Control::SettingsField);
                    return;
                }
                if let Err(error) = draft.accept_field() {
                    draft.feedback = Some(error);
                    self.focus = Some(Control::SettingsField);
                    self.dirty = true;
                    return;
                }
                draft.page = Page::List;
            }
            if draft.page != Page::List {
                return;
            }
            draft.selected = row;
            draft.chord = 0;
            self.settings_button(Button::Edit, layout);
        }
    }

    /// Adjust the selected stepper in the working draft for either input route.
    pub(super) fn settings_step_find_rows(&mut self, increase: bool, layout: &LayoutSnapshot) {
        if !layout.contains(Control::SettingsRow(FIND_MATCH_ROWS))
            || self.config_location.user_directory().is_none()
        {
            return;
        }
        if let Some(draft) = self.settings_ui.as_deref_mut()
            && draft.page == Page::List
        {
            let scalar = Scalar::FindMatchRows;
            let current = draft.find_match_rows();
            let next = if increase {
                (current + 1).min(scalar.maximum())
            } else {
                (current - 1).max(1)
            };
            if next != current {
                let original = draft.original.values;
                let value = if next == original.get(scalar) {
                    original.override_value(scalar)
                } else {
                    Some(next)
                };
                draft.revision.values.set(scalar, value);
            }
            draft.selected = FIND_MATCH_ROWS;
            self.switch_settings(Page::List);
        }
    }

    fn settings_back(&mut self, layout: &LayoutSnapshot) {
        let Some(draft) = self.settings_ui.as_deref() else {
            return;
        };
        match draft.page {
            Page::List if draft.ssh_deep() => self.settings_up_level(),
            Page::List if !draft.dirty() => self.close_settings(),
            Page::List => self.settings_button(Button::Exit, layout),
            Page::Domains => self.switch_settings(Page::List),
            Page::DomainDelete(_) | Page::Edit(Operation::Domain(_)) => {
                if let Some(draft) = self.settings_ui.as_deref_mut() {
                    draft.field.clear();
                    draft.feedback = None;
                }
                self.switch_settings(Page::Domains)
            }
            Page::SshDelete(_) | Page::Edit(Operation::Ssh(_)) => {
                if let Some(draft) = self.settings_ui.as_deref_mut() {
                    draft.field.clear();
                    draft.feedback = None;
                }
                self.switch_settings(Page::List)
            }
            Page::Binding | Page::UnitPicker(_) => self.switch_settings(Page::List),
            Page::Edit(operation) if operation.inline() => self.switch_settings(Page::List),
            Page::Edit(_) => self.switch_settings(Page::Binding),
            Page::Capture(operation) | Page::Preview(operation, _) => {
                self.switch_settings(Page::Edit(operation))
            }
            Page::Confirm(_) => self.switch_settings(draft.return_page),
            Page::Writing { .. } => {
                self.settings.cancel_save();
            }
        }
    }

    /// Return from a page to the row that opened it.
    fn settings_up_level(&mut self) {
        if let Some(draft) = self.settings_ui.as_deref_mut()
            && (draft.domains_page() || draft.leave_ssh())
        {
            self.switch_settings(Page::List);
        }
    }

    /// Activate a control of the Allowed domains list.
    ///
    /// `[ + ]` opens the add field, `[ - ]` asks to delete its row, and a
    /// domain's text opens it for editing. Read-only sessions only move focus.
    pub(super) fn settings_domain(&mut self, control: Control, layout: &LayoutSnapshot) {
        let writable = self.config_location.user_directory().is_some();
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        if !layout.contains(control) {
            return;
        }
        if draft.page != Page::Domains {
            // Another row's field or confirmation is open: commit or cancel it first.
            if let Page::Edit(Operation::Domain(_)) = draft.page {
                self.focus = Some(Control::SettingsField);
                self.dirty = true;
            }
            return;
        }
        let page = match control {
            Control::SettingsDomainAdd => {
                draft.domain = 0;
                draft.field.clear();
                Page::Edit(Operation::Domain(DomainEdit::Add))
            }
            Control::SettingsDomainRemove(index) => {
                draft.domain = index + 1;
                draft.domain_text = false;
                Page::DomainDelete(index)
            }
            Control::SettingsDomainRow(index) => {
                draft.domain = index + 1;
                draft.domain_text = true;
                draft.field = draft.domains()[index].clone();
                Page::Edit(Operation::Domain(DomainEdit::Edit(index)))
            }
            _ => return,
        };
        if !writable {
            self.focus = Some(draft.focus());
            self.dirty = true;
            return;
        }
        draft.feedback = None;
        self.switch_settings(page);
    }

    pub(super) fn finish_settings_field(&mut self, layout: &LayoutSnapshot) {
        let button = self
            .settings_ui
            .as_mut()
            .and_then(|draft| draft.field_action.take())
            .unwrap_or(Button::Accept);
        self.settings_button(button, layout);
    }

    pub(super) fn settings_button(&mut self, button: Button, layout: &LayoutSnapshot) {
        use Button as B;
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        let writable = self.config_location.user_directory().is_some();
        let page = draft.page;
        let return_page = draft.return_page;
        let direct = match button {
            B::Edit => page == Page::List,
            B::Accept | B::RowAdd | B::RowSave => draft.inline_field().is_some(),
            B::Reload | B::Restore => matches!(page, Page::List | Page::Binding),
            _ => false,
        };
        if layout.overlay.is_none() || !layout.contains(Control::SettingsButton(button)) && !direct
        {
            return;
        }
        if !writable
            && matches!(
                button,
                B::Add
                    | B::Replace
                    | B::Remove
                    | B::Defaults
                    | B::Reload
                    | B::Restore
                    | B::Capture
                    | B::RowAdd
                    | B::RowSave
                    | B::RowDelete
            )
        {
            return;
        }
        if matches!(
            button,
            B::Accept | B::Save | B::Exit | B::RowAdd | B::RowSave
        ) && let Some(pending) = &mut self.field_paste
        {
            pending.submit = true;
            draft.field_action = Some(button);
            return;
        }
        match button {
            B::PreviousKey => self.settings_adjacent(-1),
            B::NextKey => self.settings_adjacent(1),
            B::Back | B::DiscardCapture => self.settings_back(layout),
            B::Edit if draft.ssh_shown() => {
                let control = draft.focus();
                self.settings_ssh(control, layout);
            }
            B::Edit => {
                let general = General::at(draft.selected);
                if general == Some(General::FindMatchRows) {
                    self.switch_settings(Page::List);
                } else if general == Some(General::DefaultLineEnding) {
                    if writable {
                        draft.toggle_default_line_ending();
                    }
                    self.switch_settings(Page::List);
                } else if general == Some(General::LineNumbers) {
                    if writable {
                        draft.toggle_line_numbers();
                    }
                    self.switch_settings(Page::List);
                } else if general == Some(General::LineNumberStyle) {
                    if writable {
                        draft.toggle_line_number_style();
                    }
                    self.switch_settings(Page::List);
                } else if general == Some(General::AddCaretClick) {
                    if writable {
                        draft.step_add_caret_click();
                    }
                    self.switch_settings(Page::List);
                } else if general == Some(General::OccurrenceHints) {
                    if writable {
                        draft.toggle_occurrence_hints();
                    }
                    self.switch_settings(Page::List);
                } else if general == Some(General::TmuxCopyAll) {
                    if writable {
                        draft.toggle_tmux_sharing();
                    }
                    self.switch_settings(Page::List);
                } else if let Some(flag) = general.and_then(General::flag) {
                    if writable {
                        draft.toggle_flag(flag);
                    }
                    self.switch_settings(Page::List);
                } else if general.and_then(General::domain_list).is_some() {
                    draft.domain = 0;
                    draft.domain_text = true;
                    draft.feedback = None;
                    self.switch_settings(Page::Domains);
                } else if let Some(scalar) = row_scalar(draft.selected) {
                    if writable {
                        draft.field = draft.revision.values.get(scalar).to_string();
                        draft.feedback = None;
                        self.switch_settings(Page::Edit(Operation::Scalar(scalar)));
                    } else {
                        draft.generation = draft.generation.wrapping_add(1);
                        self.focus = Some(draft.focus());
                        self.dirty = true;
                    }
                } else {
                    self.switch_settings(Page::Binding);
                }
            }
            B::Add | B::Replace => {
                let operation = if button == B::Add {
                    draft.field.clear();
                    Operation::Add
                } else {
                    draft.field =
                        draft.revision.map.rows[draft.index()].keys()[draft.chord].to_string();
                    Operation::Replace
                };
                draft.feedback = None;
                self.switch_settings(Page::Edit(operation));
            }
            B::Remove => {
                let _ = draft.update_keys(None);
                self.focus = Some(draft.focus());
                self.dirty = true;
            }
            B::Defaults => {
                let index = draft.index();
                draft.revision.map.rows[index].override_keys = None;
                draft.chord = 0;
                draft.revalidate();
                self.focus = Some(draft.focus());
                self.dirty = true;
            }
            B::Capture => {
                if let Page::Edit(operation) = page {
                    draft.feedback = None;
                    self.switch_settings(Page::Capture(operation));
                }
            }
            B::RowDelete if let Page::SshDelete(spot) = page => {
                draft.delete_ssh(spot);
                self.switch_settings(Page::List);
            }
            B::RowDelete => {
                if let Page::DomainDelete(index) = page
                    && index < draft.domains().len()
                {
                    draft.domains_mut().remove(index);
                    draft.domain = draft.domain.min(draft.domains().len());
                }
                self.switch_settings(Page::Domains);
            }
            B::RowCancel => self.settings_back(layout),
            B::Test | B::StopTest => self.settings_test(),
            B::Accept | B::RowAdd if draft.ssh_wants_value() => self.settings_ssh_cell(),
            B::Accept | B::RowAdd | B::RowSave => match draft.accept_field() {
                Ok(next) => self.switch_settings(next),
                Err(error) => {
                    draft.feedback = Some(error);
                    self.focus = Some(draft.focus());
                    self.dirty = true;
                }
            },
            B::Restore => {
                let mut revision = Revision::default();
                // Targets are the user's own list, not settings with a default.
                revision.ssh.targets = std::mem::take(&mut draft.revision.ssh.targets);
                draft.revision = revision;
                draft.chord = 0;
                draft.revalidate();
                draft.restored_ssh();
                self.switch_settings(Page::List);
            }
            B::Exit if !draft.dirty() => self.close_settings(),
            B::Discard if !draft.dirty() && !matches!(page, Page::Confirm(_)) => {
                draft.reset(&self.settings);
                self.switch_settings(Page::List);
            }
            B::Reload if !draft.dirty() => {
                self.settings.reload();
                self.switch_settings(Page::List);
            }
            B::KeepEditing => self.switch_settings(return_page),
            B::DiscardAndExit => self.close_settings(),
            B::Discard if matches!(page, Page::Confirm(_)) => {
                if page == Page::Confirm(Confirmation::Reload) {
                    self.settings.reload();
                }
                draft.reset(&self.settings);
                self.switch_settings(Page::List);
            }
            B::Exit | B::Discard | B::Reload => {
                draft.return_page = page;
                let confirmation = match button {
                    B::Exit => Confirmation::Exit,
                    B::Discard => Confirmation::Discard,
                    _ => Confirmation::Reload,
                };
                self.switch_settings(Page::Confirm(confirmation));
            }
            B::Save | B::SaveAndExit => self.save_settings(button == B::SaveAndExit),
            B::CancelSave => {
                self.settings.cancel_save();
            }
            B::Diagnostic if self.field_paste.is_none() => {
                let focus = self.focus.unwrap_or(Control::SettingsButton(B::Diagnostic));
                if let Some(text) = self.settings_feedback() {
                    self.open_settings_diagnostic(text.to_owned(), focus);
                }
            }
            B::Diagnostic => {
                self.focus = Some(draft.focus());
                self.dirty = true;
            }
        }
    }

    /// Include typed edits in one draft, while a captured chord still requires explicit acceptance.
    fn save_settings(&mut self, exit: bool) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        let page = if exit { draft.return_page } else { draft.page };
        draft.page = page;
        self.settings_saved = false;
        let mut error_page = page;
        let result = (|| {
            if self.config_location.user_directory().is_none() {
                return Err("Settings are read-only in this session".into());
            }
            match page {
                Page::Preview(..) | Page::Capture(_) => {
                    return Err("Accept or discard the captured shortcut first".into());
                }
                Page::Edit(_) => error_page = draft.accept_field()?,
                _ => {}
            }
            draft.revision.map.revalidate()?;
            draft.revision.values.validate_clipboard()?;
            let base = draft
                .base
                .clone()
                .ok_or("Reload a valid settings file before saving")?;
            let (location, ssh) = (&self.config_location, self.ssh.as_ref());
            self.settings
                .save(location, base, draft.revision.clone(), ssh)
        })();
        match result {
            Ok(()) => {
                draft.feedback = None;
                draft.ssh.refusal = None;
                self.switch_settings(Page::Writing { exit });
            }
            Err(error) => {
                draft.feedback = Some(error);
                self.switch_settings(error_page);
            }
        }
    }
}

/// The control that follows a section header: its page selector when that
/// selector is drawn, otherwise the shown page's own focus.
///
/// Domain lists draw no selector in compact or inline layouts, so this falls
/// back to the list rather than focusing a control the user cannot see.
fn drawn_group_focus(draft: &Draft, layout: &LayoutSnapshot) -> Control {
    draft
        .group()
        .map(Control::SettingsGroup)
        .filter(|control| layout.contains(*control))
        .unwrap_or_else(|| draft.focus())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    /// Sections, their labels, and their rows appear in the documented order,
    /// and Settings opens on the first Editor row.
    #[test]
    fn sections_and_general_rows_follow_the_documented_order() {
        assert_eq!(
            Section::ALL,
            [
                Section::Editor,
                Section::Highlighting,
                Section::Clipboard,
                Section::Recovery,
                Section::Remote,
                Section::Ssh,
                Section::Keyboard,
            ]
        );
        let labels: Vec<_> = Section::ALL
            .iter()
            .map(|section| (section.label(false), section.label(true)))
            .collect();
        assert_eq!(
            labels,
            [
                ("Editor", "Editor"),
                ("Highlighting", "Syntax"),
                ("Clipboard", "Clip"),
                ("Recovery", "Rec"),
                ("Remote", "Remote"),
                ("SSH", "SSH"),
                ("Keyboard Shortcuts", "Keys"),
            ]
        );

        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        assert_eq!(draft.section(), Section::Editor);
        assert!(
            draft
                .row_label(draft.selected)
                .starts_with("Show line numbers · On")
        );

        let expected = [
            (Section::Editor, "Show line numbers · On"),
            (Section::Editor, "Numbering · Absolute"),
            (Section::Editor, "Add-caret click · Ctrl"),
            (Section::Editor, "Highlight occurrences · On"),
            (Section::Editor, "Default line ending"),
            (Section::Editor, "Find match rows"),
            (Section::Highlighting, "Document limit"),
            (Section::Highlighting, "Line limit"),
            (Section::Highlighting, "Parse timeout"),
            (Section::Clipboard, "Remote copy limit"),
            (Section::Clipboard, "tmux clipboard timeout"),
            (Section::Clipboard, "Copy to all tmux clients"),
            (Section::Recovery, "Checkpoint interval"),
            (Section::Remote, "HTTP · On"),
            (Section::Remote, "HTTPS · On"),
            (Section::Remote, "Open remote files · Off"),
            (Section::Remote, "Follow redirects · On"),
            (Section::Remote, "Max redirects 5"),
            (Section::Remote, "Redirects may leave allowed domains · Off"),
            (Section::Remote, "Allow HTTPS-to-HTTP redirects · Off"),
            (Section::Remote, "Poll remote tabs · Off"),
            (Section::Remote, "Poll delay (s) 60"),
            (Section::Remote, "Allowed domains (0) ›"),
            (Section::Remote, "Skip SSL Verification · Off"),
            (Section::Remote, "Only for these domains (0) ›"),
            (Section::Ssh, "Targets"),
            (Section::Ssh, "Global Options"),
            (Section::Ssh, "Connection"),
        ];
        assert_eq!(GENERAL_ROWS, expected.len());
        for (row, (section, label)) in expected.into_iter().enumerate() {
            draft.selected = row;
            assert_eq!(draft.section(), section, "row {row}");
            assert!(
                draft.row_label(row).starts_with(label),
                "row {row}: {}",
                draft.row_label(row)
            );
            assert!(draft.section_rows(section).contains(&row), "row {row}");
        }
        draft.selected = GENERAL_ROWS;
        assert_eq!(draft.section(), Section::Keyboard);
    }

    /// A2/C3: the Editor section lists Add-caret click and Highlight
    /// occurrences under "Multiple carets". The click steps through its four
    /// choices; both rows store only non-default values and restore the
    /// applied state on return.
    #[test]
    fn multiple_caret_rows_step_with_minimal_overrides() {
        let click = General::AddCaretClick.index();
        let hints = General::OccurrenceHints.index();
        let mut draft = Draft::new(&settings::Service::default());
        draft.selected = click;
        let entries = draft.entries(20);
        let heading = |name| {
            entries
                .iter()
                .position(|entry| *entry == ListEntry::Heading(name))
                .unwrap_or_else(|| panic!("{name}: {entries:?}"))
        };
        assert!(heading("Line numbers") < heading("Multiple carets"));
        assert!(heading("Multiple carets") < heading("General"));
        assert_eq!(draft.row_label(click), "Add-caret click · Ctrl");
        let mut seen = Vec::new();
        for _ in 0..4 {
            draft.step_add_caret_click();
            seen.push((
                draft.row_label(click),
                draft.revision.values.add_caret_click,
            ));
        }
        assert_eq!(
            seen,
            [
                (
                    "Add-caret click · Ctrl+Alt".to_owned(),
                    Some(AddCaretClick::CtrlAlt)
                ),
                ("Add-caret click · Alt".to_owned(), Some(AddCaretClick::Alt)),
                ("Add-caret click · Off".to_owned(), Some(AddCaretClick::Off)),
                ("Add-caret click · Ctrl".to_owned(), None),
            ]
        );
        assert_eq!(draft.row_label(hints), "Highlight occurrences · On");
        draft.toggle_occurrence_hints();
        assert_eq!(draft.revision.values.occurrence_hints, Some(false));
        assert_eq!(draft.row_label(hints), "Highlight occurrences · Off");
        draft.toggle_occurrence_hints();
        assert_eq!(draft.revision.values.occurrence_hints, None);

        // Applied non-default values: returning to them restores the
        // override, and the defaults are stored as unset.
        let mut service = settings::Service::default();
        service.applied.values.add_caret_click = Some(AddCaretClick::Alt);
        service.applied.values.occurrence_hints = Some(false);
        let mut draft = Draft::new(&service);
        draft.step_add_caret_click();
        assert_eq!(
            draft.revision.values.add_caret_click,
            Some(AddCaretClick::Off)
        );
        draft.step_add_caret_click();
        assert_eq!(draft.revision.values.add_caret_click, None, "Ctrl");
        draft.step_add_caret_click();
        draft.step_add_caret_click();
        assert_eq!(
            draft.revision.values.add_caret_click,
            Some(AddCaretClick::Alt)
        );
        draft.toggle_occurrence_hints();
        assert_eq!(draft.revision.values.occurrence_hints, None);
        draft.toggle_occurrence_hints();
        assert_eq!(draft.revision.values.occurrence_hints, Some(false));
    }

    /// A5: the Editor section groups Show line numbers and Numbering under
    /// "Line numbers", then the older rows under "General". Toggling stores
    /// only non-default values and restores the applied state on return.
    #[test]
    fn line_number_rows_toggle_with_minimal_overrides() {
        let mut draft = Draft::new(&settings::Service::default());
        draft.selected = LINE_NUMBERS;
        let entries = draft.entries(20);
        assert_eq!(
            entries.first(),
            Some(&ListEntry::Heading("Line numbers")),
            "{entries:?}"
        );
        assert!(entries.contains(&ListEntry::Heading("General")));
        draft.toggle_line_numbers();
        assert_eq!(draft.revision.values.line_numbers, Some(false));
        assert_eq!(draft.row_label(LINE_NUMBERS), "Show line numbers · Off");
        draft.toggle_line_numbers();
        assert_eq!(draft.revision.values.line_numbers, None);
        draft.toggle_line_number_style();
        assert_eq!(
            draft.revision.values.line_number_style,
            Some(LineNumberStyle::Relative)
        );
        assert_eq!(draft.row_label(LINE_NUMBERS + 1), "Numbering · Relative");
        draft.toggle_line_number_style();
        assert_eq!(draft.revision.values.line_number_style, None);

        // An applied `line_numbers = false`: turning on stores unset.
        let mut service = settings::Service::default();
        service.applied.values.line_numbers = Some(false);
        let mut draft = Draft::new(&service);
        draft.toggle_line_numbers();
        assert_eq!(draft.revision.values.line_numbers, None);
        draft.toggle_line_numbers();
        assert_eq!(draft.revision.values.line_numbers, Some(false));
    }

    /// Review finding: a toggle's write that lands while Settings is open
    /// keeps the user's unsaved edits and rebases the draft, so a later
    /// Settings save still succeeds and keeps both changes.
    #[test]
    fn a_toggle_write_rebases_an_open_settings_draft() {
        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        app.settings.startup(&app.config_location);
        let settle = |app: &mut AppState| {
            let deadline = std::time::Instant::now() + crate::test_support::timeout();
            while app.settings.busy() || app.line_numbers_saving() {
                app.poll_settings(None);
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        settle(&mut app);
        // The toggle's save starts, then Settings opens and is edited.
        app.toggle_line_numbers();
        assert!(app.line_numbers_saving());
        app.open_settings();
        app.settings_ui
            .as_mut()
            .unwrap()
            .toggle_default_line_ending();
        settle(&mut app);
        let draft = app.settings_ui.as_ref().unwrap();
        assert!(draft.dirty(), "the unsaved edit survives");
        assert_eq!(draft.revision.values.default_line_ending(), Newline::CrLf);
        assert!(
            !draft.revision.values.line_numbers(),
            "follows the saved value"
        );
        let path = config.path().join("config.toml");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("line_numbers = false")
        );
        // Saving Settings now succeeds against the rebased base.
        app.save_settings(false);
        settle(&mut app);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("line_numbers = false"), "{saved}");
        assert!(saved.contains("default_line_ending = \"crlf\""), "{saved}");
    }

    /// Remote toggles edit the draft, and toggling back restores the applied
    /// override state.
    #[test]
    fn remote_rows_toggle_flags() {
        let mut draft = Draft::new(&settings::Service::default());
        draft.toggle_flag(Flag::RemoteEnabled);
        assert!(draft.revision.values.flag(Flag::RemoteEnabled));
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Add Allowed domains under HTTP before opening URLs")
        );
        draft.toggle_flag(Flag::RemoteEnabled);
        assert_eq!(
            draft.revision.values.flag_override(Flag::RemoteEnabled),
            None
        );
        draft.toggle_flag(Flag::Http);
        assert_eq!(draft.revision.values.flag_override(Flag::Http), Some(false));
        draft.toggle_flag(Flag::PollEnabled);
        assert!(draft.revision.values.flag(Flag::PollEnabled));
        draft.toggle_flag(Flag::PollEnabled);
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Saving turns polling off in every remote tab")
        );
        draft.toggle_flag(Flag::SkipVerification);
        assert!(draft.revision.values.flag(Flag::SkipVerification));
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Add domains under Only for these domains; an empty list skips nothing")
        );
        assert!(draft.revision.remote_policy().skip_verification);
        draft.toggle_flag(Flag::SkipVerification);
        assert_eq!(
            draft.revision.values.flag_override(Flag::SkipVerification),
            None
        );
        assert!(draft.changed());
        let policy = draft.revision.remote_policy();
        assert!(!policy.http && policy.https);
    }

    /// Adding puts a normalized domain directly below `[ + ]`; duplicates and
    /// invalid entries keep the field open; editing replaces in place.
    #[test]
    fn domain_fields_add_newest_first_and_refuse_duplicates() {
        let mut draft = Draft::new(&settings::Service::default());
        draft.selected = General::AllowedDomains.index();
        let add = Page::Edit(Operation::Domain(DomainEdit::Add));
        for (entry, expected) in [
            ("Example.com", vec!["example.com"]),
            (
                "*.Bücher.example",
                vec!["xn--bcher-kva.example", "example.com"],
            ),
        ] {
            draft.page = add;
            draft.field = entry.into();
            assert!(draft.dirty());
            assert_eq!(draft.accept_field(), Ok(Page::Domains));
            assert_eq!(draft.revision.domains, expected);
        }
        draft.page = add;
        draft.field = " ".into();
        assert!(!draft.dirty() || draft.changed());
        assert_eq!(
            draft.accept_field(),
            Ok(Page::Domains),
            "a blank add is a no-op"
        );
        assert_eq!(draft.revision.domains.len(), 2);
        for bad in ["EXAMPLE.com", "http://x.org", "a b"] {
            draft.page = add;
            draft.field = bad.into();
            assert!(draft.accept_field().is_err(), "{bad}");
            assert_eq!(draft.field, bad, "the typed text stays for correction");
        }
        draft.field = "example.com".into();
        assert_eq!(
            draft.accept_field(),
            Err("example.com is already listed".into())
        );

        draft.page = Page::Edit(Operation::Domain(DomainEdit::Edit(1)));
        draft.field = "example.com".into();
        assert!(
            !draft.dirty() || draft.changed(),
            "unchanged text is not an edit"
        );
        assert_eq!(
            draft.accept_field(),
            Ok(Page::Domains),
            "saving itself is fine"
        );
        draft.page = Page::Edit(Operation::Domain(DomainEdit::Edit(1)));
        draft.field = "xn--bcher-kva.example".into();
        assert!(draft.accept_field().is_err(), "another row's domain");
        draft.field = "other.org".into();
        assert_eq!(draft.accept_field(), Ok(Page::Domains));
        assert_eq!(
            draft.revision.domains,
            ["xn--bcher-kva.example", "other.org"]
        );
        assert_eq!(
            draft.row_label(General::AllowedDomains.index()),
            "Allowed domains (2) ›"
        );

        // Only for these domains is a separate list with the same rules.
        draft.selected = General::SkipDomains.index();
        assert_eq!(draft.domain_list(), DomainList::Skip);
        for entry in ["Other.org", "lab.test"] {
            draft.page = add;
            draft.field = entry.into();
            assert_eq!(draft.accept_field(), Ok(Page::Domains), "{entry}");
        }
        draft.page = add;
        draft.field = "LAB.test".into();
        assert_eq!(
            draft.accept_field(),
            Err("lab.test is already listed".into())
        );
        assert_eq!(draft.revision.skip_domains, ["lab.test", "other.org"]);
        assert_eq!(
            draft.revision.domains,
            ["xn--bcher-kva.example", "other.org"],
            "Allowed domains are untouched"
        );
        assert_eq!(
            draft.row_label(General::SkipDomains.index()),
            "Only for these domains (2) ›"
        );
        assert_eq!(
            draft.revision.remote_policy().skip_domains,
            ["lab.test", "other.org"]
        );
    }

    /// Settings with a writable config directory, open on the Remote section.
    fn remote_settings(area: Rect) -> (AppState, tempfile::TempDir) {
        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        app.open_settings();
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Remote, &layout);
        (app, config)
    }

    fn command(app: &mut AppState, area: Rect, command: Command) {
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.input(Input::Command(command), &layout);
    }

    fn type_text(app: &mut AppState, area: Rect, text: &str) {
        for ch in text.chars() {
            let layout = LayoutSnapshot::for_app(area, app, 1);
            app.input(
                Input::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                &layout,
            );
        }
    }

    fn down(app: &mut AppState, area: Rect, steps: usize) {
        for _ in 0..steps {
            command(app, area, Command::Move(Movement::Down, false));
        }
    }

    /// Headings of the page shown, in order.
    fn headings(app: &AppState) -> Vec<&'static str> {
        app.settings_ui
            .as_ref()
            .unwrap()
            .entries(30)
            .into_iter()
            .filter_map(|entry| match entry {
                ListEntry::Heading(heading) => Some(heading),
                ListEntry::Row(_) => None,
            })
            .collect()
    }

    /// Protocols and HTTP are listed under Remote in the sidebar and chosen
    /// there by click and keyboard; the domain lists open a level deeper
    /// and Esc returns one level; the title shows where the user is.
    #[test]
    fn remote_pages_sit_under_remote_in_the_sidebar() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        let title = |app: &AppState| {
            app.settings_ui
                .as_ref()
                .unwrap()
                .title(&app.settings, &app.config_location, 100)
        };
        let protocols = Control::SettingsGroup(Group::Remote(RemotePage::Protocols));
        let http = Control::SettingsGroup(Group::Remote(RemotePage::Http));

        // Selecting Remote opens Protocols, listed under Remote.
        assert!(
            title(&app).contains("Settings · Remote › Protocols ·"),
            "{}",
            title(&app)
        );
        assert_eq!(headings(&app), ["HTTP"]);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let remote = layout
            .target_area(Control::SettingsSection(Section::Remote))
            .unwrap();
        let keys = layout
            .target_area(Control::SettingsSection(Section::Keyboard))
            .unwrap();
        let first = layout.target_area(protocols).unwrap();
        let second = layout.target_area(http).unwrap();
        let ssh = layout
            .target_area(Control::SettingsSection(Section::Ssh))
            .unwrap();
        assert_eq!(
            (first.y, second.y, ssh.y, keys.y),
            (remote.y + 1, remote.y + 2, remote.y + 3, remote.y + 4)
        );
        assert!(first.x > remote.x, "pages are indented under Remote");

        // A click on HTTP shows its groups in the documented order.
        app.settings_group(Group::Remote(RemotePage::Http));
        assert!(title(&app).contains("Remote › HTTP ·"), "{}", title(&app));
        assert_eq!(
            headings(&app),
            ["General", "Redirects", "Polling", "Allowed Domains", "SSL"]
        );
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.selected, General::RemoteEnabled.index());
        assert_eq!(
            draft.page_rows(),
            General::RemoteEnabled.index()..General::SshTargets.index()
        );

        // Left from a row reaches the page; Up walks pages, then the section.
        app.focus = Some(Control::SettingsRow(General::RemoteEnabled.index()));
        command(&mut app, area, Command::Move(Movement::Left, false));
        assert_eq!(app.focus, Some(http));
        command(&mut app, area, Command::Move(Movement::Up, false));
        assert_eq!(app.focus, Some(protocols));
        assert_eq!(
            app.settings_ui.as_ref().unwrap().selected,
            General::RemoteHttp.index()
        );
        command(&mut app, area, Command::Move(Movement::Up, false));
        assert_eq!(app.focus, Some(Control::SettingsSection(Section::Remote)));
        command(&mut app, area, Command::Move(Movement::Down, false));
        assert_eq!(app.focus, Some(protocols));
        command(&mut app, area, Command::Move(Movement::Down, false));
        assert_eq!(app.focus, Some(http));
        command(&mut app, area, Command::Move(Movement::Right, false));
        assert_eq!(
            app.focus,
            Some(Control::SettingsRow(General::RemoteEnabled.index()))
        );

        // The SSL list opens a level deeper; Esc returns to its row.
        down(&mut app, area, 20);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().selected,
            General::SkipDomains.index(),
            "the cursor stops at the last row of the page"
        );
        command(&mut app, area, Command::Activate);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
        assert_eq!(app.focus, Some(Control::SettingsDomainAdd));
        assert!(
            title(&app).contains("Remote › HTTP › Only for these domains"),
            "{}",
            title(&app)
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(layout.contains(http), "the page stays listed");
        assert!(layout.contains(Control::SettingsButton(Button::Back)));
        let narrow =
            app.settings_ui
                .as_ref()
                .unwrap()
                .title(&app.settings, &app.config_location, 40);
        assert!(narrow.width() <= 38, "{narrow}");
        command(&mut app, area, Command::Cancel);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::List);
        assert_eq!(
            app.focus,
            Some(Control::SettingsRow(General::SkipDomains.index()))
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(
            !layout.contains(Control::SettingsButton(Button::Back)),
            "first-level pages have no Back"
        );

        // Choosing a page from a domain list leaves the list.
        command(&mut app, area, Command::Activate);
        app.settings_group(Group::Remote(RemotePage::Protocols));
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::List);
        assert_eq!(draft.selected, General::RemoteHttp.index());

        // Down from the last page moves on to the next section.
        app.focus = Some(http);
        app.settings_group(Group::Remote(RemotePage::Http));
        command(&mut app, area, Command::Move(Movement::Down, false));
        assert_eq!(app.settings_ui.as_ref().unwrap().section(), Section::Ssh);

        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Remote, &layout);
        command(&mut app, area, Command::Cancel);
        assert!(
            app.settings_ui.is_none(),
            "Esc on a first-level page closes Settings"
        );
    }

    /// Choosing a page while a number field is open commits a valid value
    /// and keeps an invalid one open with its error, as changing sections does.
    #[test]
    fn choosing_a_page_settles_an_open_number_field() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        app.settings_group(Group::Remote(RemotePage::Http));
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = General::MaxRedirects.index();
        app.focus = Some(Control::SettingsRow(General::MaxRedirects.index()));
        command(&mut app, area, Command::Activate);
        command(&mut app, area, Command::FieldBackspace);
        type_text(&mut app, area, "99");
        for change in [
            |app: &mut AppState| app.settings_group(Group::Remote(RemotePage::Protocols)),
            |app: &mut AppState| app.settings_group_adjacent(-1),
        ] {
            change(&mut app);
            let draft = app.settings_ui.as_ref().unwrap();
            assert_eq!(
                draft.page,
                Page::Edit(Operation::Scalar(Scalar::MaxRedirects))
            );
            assert_eq!(draft.selected, General::MaxRedirects.index());
            assert_eq!(draft.field, "99", "the typed text stays for correction");
            assert_eq!(app.focus, Some(Control::SettingsField));
            assert_eq!(
                app.settings_feedback(),
                Some("Enter a whole number from 1 to 20")
            );
        }
        command(&mut app, area, Command::FieldBackspace);
        app.settings_group(Group::Remote(RemotePage::Protocols));
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::List);
        assert_eq!(draft.selected, General::RemoteHttp.index());
        assert_eq!(draft.revision.values.get(Scalar::MaxRedirects), 9);
    }

    /// Down from a section reaches its inline group selector when the
    /// section is last (Keyboard Shortcuts), and the next section otherwise.
    #[test]
    fn down_from_a_section_reaches_its_inline_selector() {
        let area = Rect::new(0, 0, 76, 10);
        let (mut app, _config) = remote_settings(area);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Keyboard, &layout);
        app.focus = Some(Control::SettingsSection(Section::Keyboard));
        command(&mut app, area, Command::Move(Movement::Down, false));
        assert_eq!(
            app.focus,
            Some(Control::SettingsGroup(Group::Shortcuts(Context::Global)))
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Remote, &layout);
        app.focus = Some(Control::SettingsSection(Section::Remote));
        command(&mut app, area, Command::Move(Movement::Down, false));
        assert_eq!(app.settings_ui.as_ref().unwrap().section(), Section::Ssh);
    }

    /// A page step that goes nowhere keeps a domain list open, while
    /// choosing a page, even the current one, returns to its rows.
    #[test]
    fn clamped_page_steps_keep_a_domain_list_open() {
        let area = Rect::new(0, 0, 76, 10);
        let (mut app, _config) = remote_settings(area);
        app.settings_group(Group::Remote(RemotePage::Http));
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = General::SkipDomains.index();
        app.focus = Some(Control::SettingsRow(General::SkipDomains.index()));
        command(&mut app, area, Command::Activate);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
        app.settings_group_adjacent(1);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Domains, "HTTP is the last page");
        assert_eq!(draft.selected, General::SkipDomains.index());
        app.focus = Some(Control::SettingsGroup(Group::Remote(RemotePage::Http)));
        command(&mut app, area, Command::Move(Movement::End, false));
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
        app.settings_group(Group::Remote(RemotePage::Http));
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::List, "choosing the page shows its rows");
        assert_eq!(draft.selected, General::RemoteEnabled.index());
    }

    /// At the 40×8 minimum, Remote pages keep Reload and Restore Defaults,
    /// and a domain list keeps Back, as they did before pages had a selector.
    #[test]
    fn minimum_size_remote_pages_keep_their_utilities() {
        let area = Rect::new(0, 0, 40, 8);
        let (mut app, _config) = remote_settings(area);
        app.settings_group(Group::Remote(RemotePage::Http));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        for button in [Button::Reload, Button::Restore] {
            assert!(
                layout.contains(Control::SettingsButton(button)),
                "{button:?}"
            );
        }
        assert!(layout.contains(Control::SettingsGroup(Group::Remote(RemotePage::Http))));
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = General::SkipDomains.index();
        app.focus = Some(Control::SettingsRow(General::SkipDomains.index()));
        command(&mut app, area, Command::Activate);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(layout.contains(Control::SettingsButton(Button::Back)));
        assert!(layout.contains(Control::SettingsDomainAdd));
        assert!(
            !layout.contains(Control::SettingsGroup(Group::Remote(RemotePage::Http))),
            "the title names the page; the list keeps the rows"
        );
    }

    /// Moving from the Remote header into an open domain list focuses a
    /// control that is drawn: the list, since lists draw no page selector.
    #[test]
    fn header_to_domain_list_focuses_a_drawn_control() {
        for (width, height, keys) in [
            (
                40,
                8,
                [Command::Move(Movement::Down, false), Command::Activate],
            ),
            (
                50,
                16,
                [Command::Move(Movement::Down, false), Command::Activate],
            ),
            (
                64,
                10,
                [Command::Move(Movement::Right, false), Command::Activate],
            ),
            (
                76,
                11,
                [Command::Move(Movement::Right, false), Command::Activate],
            ),
            (
                76,
                12,
                [Command::Move(Movement::Right, false), Command::Activate],
            ),
            (
                100,
                30,
                [Command::Move(Movement::Right, false), Command::Activate],
            ),
        ] {
            for key in keys {
                let area = Rect::new(0, 0, width, height);
                let (mut app, _config) = remote_settings(area);
                open_skip_list(&mut app, area);
                app.focus = Some(Control::SettingsSection(Section::Remote));
                command(&mut app, area, key);
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                let focus = app.focus.expect("focus stays set");
                assert!(
                    layout.contains(focus),
                    "{width}x{height} {key:?}: {focus:?} is not drawn"
                );
                assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
            }
        }
    }

    /// Open the Only for these domains list from its row.
    fn open_skip_list(app: &mut AppState, area: Rect) {
        app.settings_group(Group::Remote(RemotePage::Http));
        app.settings_ui.as_mut().unwrap().selected = General::SkipDomains.index();
        app.focus = Some(Control::SettingsRow(General::SkipDomains.index()));
        command(app, area, Command::Activate);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
    }

    /// A reload from disk while the SSL list is open keeps the list open
    /// and clamps its cursor against that list, not Allowed domains.
    #[test]
    fn reload_on_the_ssl_list_clamps_against_that_list() {
        let area = Rect::new(0, 0, 100, 30);
        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        app.settings.applied.domains = vec!["only.example".into()];
        app.settings.applied.skip_domains = (0..5).map(|i| format!("s{i}.test")).collect();
        app.open_settings();
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Remote, &layout);
        open_skip_list(&mut app, area);
        down(&mut app, area, 5);
        assert_eq!(app.focus, Some(Control::SettingsDomainRow(4)));

        app.settings.applied.skip_domains.truncate(3);
        app.settings_updated(Update::ReadApplied);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Domains);
        assert_eq!(draft.domain_list(), DomainList::Skip);
        assert_eq!(draft.domain_cursor(), 3);
        assert_eq!(app.focus, Some(Control::SettingsDomainRow(2)));
    }

    /// Discard asked from the SSL list returns there on Keep Editing, and
    /// discarding leaves the list with the draft reset.
    #[test]
    fn confirmation_from_the_ssl_list_returns_to_it() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        open_skip_list(&mut app, area);
        command(&mut app, area, Command::Activate);
        type_text(&mut app, area, "lab.test");
        command(&mut app, area, Command::Activate);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().revision.skip_domains,
            ["lab.test"]
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_button(Button::Discard, &layout);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().page,
            Page::Confirm(Confirmation::Discard)
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_button(Button::KeepEditing, &layout);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Domains);
        assert_eq!(draft.domain_list(), DomainList::Skip);
        assert_eq!(draft.revision.skip_domains, ["lab.test"]);

        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_button(Button::Discard, &layout);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_button(Button::Discard, &layout);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::List);
        assert!(draft.revision.skip_domains.is_empty());
        assert!(draft.revision.domains.is_empty());
    }

    /// Without a writable config the SSL toggle is inert and the SSL list
    /// opens without `[ + ]`/`[ - ]` but keeps Back.
    #[test]
    fn read_only_ssl_settings_only_move_focus() {
        let area = Rect::new(0, 0, 100, 30);
        let mut app = AppState::new();
        app.settings.applied.skip_domains = vec!["lab.test".into()];
        assert!(app.config_location.user_directory().is_none());
        app.open_settings();
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_section(Section::Remote, &layout);
        app.settings_group(Group::Remote(RemotePage::Http));
        app.settings_ui.as_mut().unwrap().selected = General::SkipVerification.index();
        app.focus = Some(Control::SettingsRow(General::SkipVerification.index()));
        command(&mut app, area, Command::Activate);
        let draft = app.settings_ui.as_ref().unwrap();
        assert!(!draft.revision.values.flag(Flag::SkipVerification));
        assert!(!draft.changed());

        open_skip_list(&mut app, area);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(!layout.contains(Control::SettingsDomainAdd));
        assert!(!layout.contains(Control::SettingsDomainRemove(0)));
        assert!(layout.contains(Control::SettingsDomainRow(0)));
        assert!(layout.contains(Control::SettingsButton(Button::Back)));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_domain(Control::SettingsDomainRow(0), &layout);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Domains);
        command(&mut app, area, Command::Cancel);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::List);
    }

    /// Choosing a page or a section with a domain field open commits valid
    /// text and keeps invalid text open, the same way for both.
    #[test]
    fn page_and_section_changes_settle_a_domain_field_alike() {
        let area = Rect::new(0, 0, 100, 30);
        for by_section in [false, true] {
            let (mut app, _config) = remote_settings(area);
            open_skip_list(&mut app, area);
            command(&mut app, area, Command::Activate);
            type_text(&mut app, area, "bad host");
            let change = |app: &mut AppState| {
                if by_section {
                    let layout = LayoutSnapshot::for_app(area, app, 1);
                    app.settings_section(Section::Editor, &layout);
                } else {
                    app.settings_group(Group::Remote(RemotePage::Protocols));
                }
            };
            change(&mut app);
            let draft = app.settings_ui.as_ref().unwrap();
            assert_eq!(
                draft.page,
                Page::Edit(Operation::Domain(DomainEdit::Add)),
                "{by_section}"
            );
            assert_eq!(app.focus, Some(Control::SettingsField));
            assert!(app.settings_feedback().is_some(), "{by_section}");
            for _ in 0.."bad host".len() {
                command(&mut app, area, Command::FieldBackspace);
            }
            type_text(&mut app, area, "lab.test");
            change(&mut app);
            let draft = app.settings_ui.as_ref().unwrap();
            assert_eq!(draft.page, Page::List, "{by_section}");
            assert_eq!(draft.revision.skip_domains, ["lab.test"], "{by_section}");
            assert!(draft.revision.domains.is_empty(), "{by_section}");
        }
    }

    /// Keyboard edges around Remote's pages: Down from Remote focuses the
    /// active page, Home/End jump between pages, and in a compact pane Up
    /// from a list's `[ + ]` reaches the section header, since a list shows
    /// no page selector.
    #[test]
    fn remote_page_keyboard_edges() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        app.settings_group(Group::Remote(RemotePage::Http));
        app.focus = Some(Control::SettingsSection(Section::Remote));
        command(&mut app, area, Command::Move(Movement::Down, false));
        let http = Control::SettingsGroup(Group::Remote(RemotePage::Http));
        assert_eq!(app.focus, Some(http), "the active page, not the first");
        command(&mut app, area, Command::Move(Movement::Home, false));
        assert_eq!(
            app.settings_ui.as_ref().unwrap().group(),
            Some(Group::Remote(RemotePage::Protocols))
        );
        command(&mut app, area, Command::Move(Movement::End, false));
        assert_eq!(app.focus, Some(http));

        let area = Rect::new(0, 0, 50, 16);
        open_skip_list(&mut app, area);
        assert_eq!(app.focus, Some(Control::SettingsDomainAdd));
        command(&mut app, area, Command::Move(Movement::Up, false));
        assert_eq!(app.focus, Some(Control::SettingsSection(Section::Remote)));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(layout.contains(app.focus.unwrap()), "focus stays visible");
    }

    /// Narrow panes choose Remote pages with a `‹ page ›` selector.
    #[test]
    fn compact_remote_pages_use_an_inline_selector() {
        let area = Rect::new(0, 0, 50, 20);
        let (mut app, _config) = remote_settings(area);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let selector = layout
            .target_area(Control::SettingsGroup(Group::Remote(RemotePage::Protocols)))
            .unwrap();
        let next = layout
            .target_area(Control::SettingsGroupStep(true))
            .unwrap();
        assert_eq!(selector.y, next.y);
        let row = layout
            .target_area(Control::SettingsRow(General::RemoteHttp.index()))
            .unwrap();
        assert!(row.y > selector.y + 1, "a heading sits between");
        app.settings_group_adjacent(1);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.group(), Some(Group::Remote(RemotePage::Http)));
        assert_eq!(draft.selected, General::RemoteEnabled.index());
        // A short but wide pane also moves the pages into the body.
        assert!(crate::ui::settings_groups_inline(
            Rect::new(0, 0, 76, 11),
            Section::Remote
        ));
        assert!(!crate::ui::settings_groups_inline(
            Rect::new(0, 0, 76, 12),
            Section::Remote
        ));
    }

    /// Backspace in a settings field deletes a whole grapheme, as in the
    /// other fields (`app::tests::backspace_deletes_a_whole_grapheme_in_every_field`).
    #[test]
    fn backspace_deletes_a_whole_grapheme_in_a_settings_field() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = General::AllowedDomains.index();
        app.focus = Some(Control::SettingsRow(General::AllowedDomains.index()));
        command(&mut app, area, Command::Activate);
        command(&mut app, area, Command::Activate);
        assert_eq!(app.focus, Some(Control::SettingsField));
        let field = |app: &AppState| app.settings_ui.as_ref().unwrap().field.clone();
        type_text(&mut app, area, "ae\u{301}");
        assert_eq!(field(&app), "ae\u{301}");
        command(&mut app, area, Command::FieldBackspace);
        assert_eq!(field(&app), "a");
        type_text(&mut app, area, "👩\u{200d}👧");
        assert_eq!(field(&app), "a👩\u{200d}👧");
        command(&mut app, area, Command::FieldBackspace);
        assert_eq!(field(&app), "a");
        command(&mut app, area, Command::FieldBackspace);
        command(&mut app, area, Command::FieldBackspace);
        assert_eq!(field(&app), "");
    }

    /// Keyboard and mouse add, edit, and delete domains with in-row fields
    /// and confirmation, without moving text sideways.
    #[test]
    fn domain_list_adds_edits_and_deletes_in_place() {
        let area = Rect::new(0, 0, 100, 30);
        let (mut app, _config) = remote_settings(area);
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = General::AllowedDomains.index();
        app.focus = Some(Control::SettingsRow(General::AllowedDomains.index()));
        command(&mut app, area, Command::Activate);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let plus = layout.target_area(Control::SettingsDomainAdd).unwrap();

        // Add: the field replaces `[ + ]` without moving, with Add/Cancel at the right.
        for domain in ["b.example", "a.example"] {
            command(&mut app, area, Command::Activate);
            assert_eq!(app.focus, Some(Control::SettingsField));
            let layout = LayoutSnapshot::for_app(area, &app, 1);
            assert!(!layout.contains(Control::SettingsDomainAdd));
            let field = layout.target_area(Control::SettingsField).unwrap();
            assert_eq!((field.x, field.y), (plus.x + DOMAIN_INDENT, plus.y));
            let add = layout
                .target_area(Control::SettingsButton(Button::RowAdd))
                .unwrap();
            let cancel = layout
                .target_area(Control::SettingsButton(Button::RowCancel))
                .unwrap();
            assert!(field.right() < add.x && add.right() < cancel.x && cancel.y == plus.y);
            type_text(&mut app, area, domain);
            command(&mut app, area, Command::Activate);
        }
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.revision.domains, ["a.example", "b.example"]);
        assert_eq!(draft.page, Page::Domains);
        assert_eq!(app.focus, Some(Control::SettingsDomainAdd));

        // A duplicate keeps the field and its text; Esc then blanks the row.
        command(&mut app, area, Command::Activate);
        type_text(&mut app, area, "A.example");
        command(&mut app, area, Command::Activate);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Edit(Operation::Domain(DomainEdit::Add)));
        assert_eq!(draft.field, "A.example");
        assert_eq!(app.settings_feedback(), Some("a.example is already listed"));
        command(&mut app, area, Command::Cancel);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Domains);
        assert!(draft.field.is_empty());
        assert_eq!(draft.revision.domains.len(), 2);

        // Down moves to the first domain's text; Enter edits it in place.
        down(&mut app, area, 1);
        assert_eq!(app.focus, Some(Control::SettingsDomainRow(0)));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let text = layout.target_area(Control::SettingsDomainRow(0)).unwrap();
        let minus = layout
            .target_area(Control::SettingsDomainRemove(0))
            .unwrap();
        assert_eq!((minus.x, text.x), (plus.x, plus.x + DOMAIN_INDENT));
        command(&mut app, area, Command::Activate);
        assert_eq!(app.settings_ui.as_ref().unwrap().field, "a.example");
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(layout.contains(Control::SettingsButton(Button::RowSave)));
        command(&mut app, area, Command::FieldBackspace);
        type_text(&mut app, area, "org");
        command(&mut app, area, Command::Activate);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().revision.domains,
            ["a.examplorg", "b.example"]
        );

        // `[ - ]` hides itself in place and asks Delete/Cancel on its row.
        command(&mut app, area, Command::Move(Movement::Left, false));
        assert_eq!(app.focus, Some(Control::SettingsDomainRemove(0)));
        command(&mut app, area, Command::Activate);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().page,
            Page::DomainDelete(0)
        );
        assert!(!layout.contains(Control::SettingsDomainRemove(0)));
        assert_eq!(
            layout.target_area(Control::SettingsDomainRow(0)).unwrap().x,
            text.x
        );
        let delete = layout
            .target_area(Control::SettingsButton(Button::RowDelete))
            .unwrap();
        assert_eq!(delete.y, text.y);
        assert_eq!(app.focus, Some(Control::SettingsButton(Button::RowCancel)));
        command(&mut app, area, Command::Activate);
        assert_eq!(app.settings_ui.as_ref().unwrap().revision.domains.len(), 2);

        // The Delete key starts the same confirmation; the Delete button removes.
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(
            Input::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
            &layout,
        );
        assert_eq!(
            app.settings_ui.as_ref().unwrap().page,
            Page::DomainDelete(0)
        );
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_button(Button::RowDelete, &layout);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.revision.domains, ["b.example"]);
        assert_eq!(draft.page, Page::Domains);
    }

    /// The general-row table keeps the invariants its index arithmetic relies on.
    #[test]
    fn general_row_table_is_indexed_and_grouped_by_section() {
        for (index, row) in General::ALL.into_iter().enumerate() {
            assert_eq!(row.index(), index, "{row:?} is listed out of order");
        }
        let order: Vec<usize> = General::ALL
            .iter()
            .map(|row| row.section() as usize)
            .collect();
        assert!(
            order.is_sorted(),
            "sections must be contiguous and follow Section::ALL: {order:?}"
        );
        let mut shown: Vec<_> = General::ALL.iter().map(|row| row.section()).collect();
        shown.dedup();
        shown.push(Section::Keyboard);
        assert_eq!(shown, Section::ALL, "every section must have rows");
        let pages: Vec<_> = General::ALL
            .iter()
            .filter_map(|row| row.remote_page())
            .collect();
        assert!(
            pages
                .windows(2)
                .all(|pair| pair[0] as usize <= pair[1] as usize),
            "Remote pages must be contiguous: {pages:?}"
        );
        assert!(
            General::ALL
                .iter()
                .all(|row| (row.section() == Section::Remote) == row.remote_page().is_some())
        );
        let pages: Vec<_> = General::ALL.iter().map(|row| row.ssh_page()).collect();
        let ssh = pages.iter().flatten().copied();
        assert!(ssh.eq(SshPage::ALL), "each SSH page has one row: {pages:?}");
        assert!(
            General::ALL
                .iter()
                .all(|row| (row.section() == Section::Ssh) == row.ssh_page().is_some())
        );
        let mut numeric: Vec<_> = General::ALL.iter().filter_map(|row| row.scalar()).collect();
        // On the Connection page of SSH, which has rows of its own.
        numeric.push(Scalar::DropSilent);
        assert_eq!(numeric.len(), Scalar::ALL.len());
        assert!(Scalar::ALL.iter().all(|scalar| numeric.contains(scalar)));
    }

    #[test]
    fn capture_suppresses_normalized_case_deliveries() {
        let mut app = AppState::new();
        app.settings
            .applied
            .map
            .set_override(
                Context::Settings,
                "accept_setting",
                vec!["Ctrl+A".parse().unwrap()],
            )
            .unwrap();
        app.settings.applied.map.revalidate().unwrap();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = draft
            .revision
            .map
            .rows
            .iter()
            .position(|row| row.command == Command::Settings)
            .unwrap()
            + GENERAL_ROWS;
        draft.page = Page::Capture(Operation::Add);
        let area = Rect::new(0, 0, 40, 8);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(
            Input::Key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::CONTROL)),
            &layout,
        );
        assert!(matches!(
            app.settings_ui.as_ref().unwrap().page,
            Page::Preview(..)
        ));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(
            Input::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            &layout,
        );
        assert!(
            matches!(app.settings_ui.as_ref().unwrap().page, Page::Preview(..)),
            "the same captured chord must remain blocked"
        );
    }

    #[test]
    fn capture_treats_escape_as_data_and_suppresses_held_keys_until_release() {
        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = GENERAL_ROWS;
        draft.page = Page::Capture(Operation::Add);
        let area = Rect::new(0, 0, 40, 8);
        let escape = |kind| {
            Input::Key(KeyEvent::new_with_kind(
                KeyCode::Esc,
                KeyModifiers::NONE,
                kind,
            ))
        };
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(escape(KeyEventKind::Repeat), &layout);
        app.input(escape(KeyEventKind::Release), &layout);
        assert!(app.settings_ui.as_ref().unwrap().capturing());
        app.input(escape(KeyEventKind::Press), &layout);

        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(escape(KeyEventKind::Press), &layout);
        app.input(escape(KeyEventKind::Repeat), &layout);
        let draft = app.settings_ui.as_deref().unwrap();
        assert_eq!(
            draft.page,
            Page::Preview(Operation::Add, "Escape".parse().unwrap())
        );
        assert_eq!(
            app.focus,
            Some(Control::SettingsButton(Button::DiscardCapture))
        );
        assert!(!draft.changed());
        app.input(escape(KeyEventKind::Release), &layout);
        app.input(escape(KeyEventKind::Press), &layout);
        let draft = app.settings_ui.as_deref().unwrap();
        assert!(draft.editing());
        assert!(!draft.changed());
    }

    /// Shortcut edits on one command: add up to eight chords, replace the
    /// selected one, remove it, and step between chords within bounds.
    #[test]
    fn shortcut_edits_respect_limits_and_selection() {
        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = GENERAL_ROWS;
        draft.page = Page::Binding;
        let chord = |text: &str| -> Chord { text.parse().unwrap() };
        let keys = |draft: &Draft| draft.revision.map.rows[draft.index()].keys().to_vec();
        let start = keys(draft).len();
        assert!(start < 8);

        for n in 0..(8 - start) {
            draft
                .update_keys(Some((Operation::Add, chord(&format!("Ctrl+F{}", n + 1)))))
                .unwrap();
            assert_eq!(draft.chord, start + n, "a new chord becomes selected");
        }
        assert_eq!(keys(draft).len(), 8);
        assert_eq!(
            draft.update_keys(Some((Operation::Add, chord("Ctrl+F12")))),
            Err("At most eight shortcuts per command".into())
        );
        assert_eq!(keys(draft).len(), 8);
        assert!(draft.changed());

        draft.chord = 7;
        draft.adjacent(1);
        assert_eq!(draft.chord, 7, "stepping past the last chord clamps");
        draft.adjacent(-3);
        assert_eq!(draft.chord, 4);
        draft
            .update_keys(Some((Operation::Replace, chord("Alt+F9"))))
            .unwrap();
        assert_eq!(keys(draft)[4], chord("Alt+F9"));

        draft.chord = 7;
        draft.update_keys(None).unwrap();
        assert_eq!(keys(draft).len(), 7);
        assert_eq!(
            draft.chord, 6,
            "removing the last chord selects the new last one"
        );

        draft.chord = 99;
        assert_eq!(
            draft.update_keys(Some((Operation::Replace, chord("Alt+F8")))),
            Err("Select a shortcut first".into())
        );
        draft.update_keys(None).unwrap();
        assert_eq!(
            keys(draft).len(),
            7,
            "removing with no selection is a no-op"
        );
    }

    #[test]
    fn reload_does_not_discard_in_progress_field() {
        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.page = Page::Edit(Operation::Scalar(Scalar::Checkpoint));
        draft.field = "37".into();
        app.settings_updated(Update::ReadApplied);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.field, "37");
        assert!(draft.editing());
    }

    /// Dispatch the same key before and after restoring the Settings overlay.
    #[test]
    fn hidden_settings_cancel_preserves_the_inline_edit() {
        let mut app = AppState::new();
        app.open_settings();
        app.switch_settings(Page::Edit(Operation::Scalar(Scalar::Checkpoint)));
        app.settings_ui.as_mut().unwrap().field = "x".into();
        let escape = Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        let hidden = LayoutSnapshot::for_app(Rect::new(0, 0, 20, 4), &app, 1);
        app.input(escape.clone(), &hidden);
        let draft = app.settings_ui.as_deref().unwrap();
        assert_eq!(
            draft.page,
            Page::Edit(Operation::Scalar(Scalar::Checkpoint))
        );
        assert_eq!(draft.field, "x");
        assert_eq!(app.focus, Some(Control::SettingsField));

        let visible = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 2);
        app.input(escape, &visible);
        let draft = app.settings_ui.as_deref().unwrap();
        assert_eq!(draft.page, Page::List);
        assert!(!draft.dirty());
    }

    /// Hidden Settings confirmation actions preserve the draft and its focus.
    #[test]
    fn hidden_settings_confirmation_ignores_activation() {
        let mut app = AppState::new();
        app.open_settings();
        app.settings_ui
            .as_mut()
            .unwrap()
            .revision
            .values
            .set(Scalar::Checkpoint, Some(31));
        app.switch_settings(Page::Confirm(Confirmation::Exit));
        let hidden = LayoutSnapshot::for_app(Rect::new(0, 0, 20, 4), &app, 1);
        for code in [KeyCode::Tab, KeyCode::Enter] {
            app.input(Input::Key(KeyEvent::new(code, KeyModifiers::NONE)), &hidden);
        }
        let draft = app.settings_ui.as_deref().unwrap();
        assert_eq!(draft.page, Page::Confirm(Confirmation::Exit));
        assert_eq!(
            app.focus,
            Some(Control::SettingsButton(Button::KeepEditing))
        );
        assert_eq!(draft.revision.values.get(Scalar::Checkpoint), 31);
    }

    #[test]
    fn legacy_config_shortcut_opens_about_and_returns_to_the_draft() {
        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.revision.values.set(Scalar::Checkpoint, Some(17));
        let original_focus = app.focus;
        let area = Rect::new(0, 0, 40, 8);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.settings_command(Command::SettingsInfo, &layout);
        assert!(matches!(app.modal, Some(Modal::About { .. })));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.command(Command::Cancel, &layout);
        assert!(matches!(app.modal, Some(Modal::Settings)));
        assert_eq!(app.focus, original_focus);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::List);
        assert_eq!(draft.revision.values.get(Scalar::Checkpoint), 17);
    }

    /// Opening a diagnostic waits for an admitted field paste to settle.
    #[test]
    fn diagnostics_preserve_pending_settings_field_paste() {
        let mut app = AppState::new();
        app.open_settings();
        app.settings.diagnostic = Some("Long configuration diagnostic ".repeat(4));
        app.switch_settings(Page::Edit(Operation::Scalar(Scalar::Checkpoint)));
        app.field_paste = Some(super::super::FieldPaste {
            generation: 10,
            search_field: None,
            edits: Vec::new(),
            bytes: 0,
            submit: false,
        });
        let area = Rect::new(0, 0, 40, 8);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.focus = Some(Control::SettingsButton(Button::Diagnostic));
        app.settings_button(Button::Diagnostic, &layout);
        assert!(matches!(app.modal, Some(Modal::Settings)));
        assert_eq!(app.focus, Some(Control::SettingsField));
        app.event(super::super::Event::FieldPaste(10, Ok("17".into())));
        assert_eq!(app.settings_ui.as_ref().unwrap().field, "17");
    }

    /// Repeated legacy shortcuts cannot accept a discard while Keep Editing owns focus.
    #[test]
    fn remapped_discard_requires_focused_confirmation() {
        let mut app = AppState::new();
        app.settings
            .applied
            .map
            .set_override(
                Context::Settings,
                "discard_draft",
                vec!["F9".parse().unwrap()],
            )
            .unwrap();
        app.settings.applied.map.revalidate().unwrap();
        app.open_settings();
        app.settings_ui
            .as_mut()
            .unwrap()
            .revision
            .values
            .set(Scalar::Checkpoint, Some(31));
        let area = Rect::new(0, 0, 40, 8);
        let key = || Input::Key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(key(), &layout);
        assert_eq!(
            app.focus,
            Some(Control::SettingsButton(Button::KeepEditing))
        );
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.input(key(), &layout);
        assert_eq!(
            app.settings_ui.as_ref().unwrap().page,
            Page::Confirm(Confirmation::Discard)
        );
        assert_eq!(
            app.settings_ui
                .as_ref()
                .unwrap()
                .revision
                .values
                .get(Scalar::Checkpoint),
            31
        );
        app.input(Input::Command(Command::FocusPrevious), &layout);
        app.input(key(), &layout);
        assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::List);
        assert_eq!(
            app.settings_ui
                .as_ref()
                .unwrap()
                .revision
                .values
                .get(Scalar::Checkpoint),
            5
        );
    }

    /// Exit protects typed input while a later capture is awaiting a key.
    #[test]
    fn capture_protects_pending_typed_shortcut() {
        let mut app = AppState::new();
        app.open_settings();
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = GENERAL_ROWS;
        draft.page = Page::Capture(Operation::Add);
        draft.field = "F10".into();
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        app.settings_button(Button::Exit, &layout);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Confirm(Confirmation::Exit));
        assert_eq!(draft.field, "F10");
    }

    fn settings_layout(app: &mut AppState) -> LayoutSnapshot {
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 100, 30), app, 1);
        app.sync_layout(&layout);
        layout
    }

    /// What a Settings command or button changed, for comparing the two.
    fn fingerprint(app: &AppState) -> String {
        let draft = app.settings_ui.as_ref().unwrap();
        format!(
            "{:?} sel={} chord={} feedback={:?} editing={} field={:?} changed={} keys={:?} focus={:?}",
            draft.page,
            draft.selected,
            draft.chord,
            draft.feedback,
            draft.editing(),
            draft.field,
            draft.changed(),
            draft
                .revision
                .map
                .rows
                .get(draft.selected.saturating_sub(GENERAL_ROWS))
                .map(|row| row.keys().to_vec()),
            app.focus,
        )
    }

    /// A button or a row can bring up another page, with other buttons and rows
    /// in its place. The second click of a double-click changes nothing there,
    /// and neither do further quick clicks. A later click does.
    #[test]
    fn a_double_click_spares_what_comes_up_in_settings() {
        use crate::app::{clicks::tests::age_last_click, groups::tests::click_in};
        let chord: Chord = "Ctrl+F7".parse().unwrap();
        let keys = |draft: &mut Draft, page| {
            draft.selected = GENERAL_ROWS;
            draft.update_keys(Some((Operation::Add, chord))).unwrap();
            draft.return_page = Page::Binding;
            draft.page = page;
        };
        let typed = |draft: &mut Draft, page| {
            keys(draft, page);
            draft.field = "F10".into();
        };
        type Prepare<'a> = &'a dyn Fn(&mut Draft);
        let pages: [(&str, Prepare); 8] = [
            ("list", &|draft| draft.toggle_default_line_ending()),
            ("remote", &|draft| {
                draft.selected = General::MaxRedirects.index();
            }),
            ("binding", &|draft| keys(draft, Page::Binding)),
            ("add", &|draft| typed(draft, Page::Edit(Operation::Add))),
            ("capture", &|draft| {
                keys(draft, Page::Capture(Operation::Add));
            }),
            ("preview", &|draft| {
                keys(draft, Page::Preview(Operation::Add, "F10".parse().unwrap()));
            }),
            ("discard", &|draft| {
                keys(draft, Page::Confirm(Confirmation::Discard));
            }),
            ("exit", &|draft| {
                keys(draft, Page::Confirm(Confirmation::Exit));
            }),
        ];
        let state = |app: &AppState| match app.modal {
            Some(Modal::Settings) => fingerprint(app),
            _ => "closed".into(),
        };
        let shown_page = |app: &AppState| app.settings_ui.as_ref().map(|draft| draft.page);
        let mut hazards = std::collections::BTreeSet::new();
        for area in [Rect::new(0, 0, 80, 24), Rect::new(0, 0, 40, 8)] {
            for (page, prepare) in pages {
                let start = || {
                    let (mut app, config) = remote_settings(area);
                    prepare(app.settings_ui.as_mut().unwrap());
                    app.sync_layout(&LayoutSnapshot::for_app(area, &app, 1));
                    (app, config)
                };
                let shown = LayoutSnapshot::for_app(area, &start().0, 1);
                let cells = (0..area.height).flat_map(|y| (0..area.width).map(move |x| (x, y)));
                for (x, y) in cells {
                    // The first and last cells of each control.
                    let control = shown.hit(x, y);
                    let beside = [x.checked_sub(1), Some(x + 1)];
                    if control.is_none()
                        || beside.map(|x| x.and_then(|x| shown.hit(x, y))) == [control; 2]
                    {
                        continue;
                    }
                    let (mut app, _config) = start();
                    let before = shown_page(&app);
                    click_in(&mut app, area, x, y);
                    let first = state(&app);
                    let there = LayoutSnapshot::for_app(area, &app, 1).hit(x, y);
                    // The same button on another page answers something else.
                    let button = matches!(control, Some(Control::SettingsButton(_)));
                    if there == control && !(button && shown_page(&app) != before) {
                        continue;
                    }
                    for _ in 0..3 {
                        click_in(&mut app, area, x, y);
                        assert_eq!(state(&app), first, "{area} {page} {control:?} {there:?}");
                    }
                    age_last_click(&mut app, crate::input::CLICK_INTERVAL * 2);
                    click_in(&mut app, area, x, y);
                    if state(&app) != first {
                        hazards.insert(format!("{page} {control:?} {there:?}"));
                    }
                }
            }
        }
        assert!(hazards.len() > 30, "{hazards:#?}");
        for button in [Button::Discard, Button::Back] {
            let button = format!("{:?}", Control::SettingsButton(button));
            let twice = |hazard: &String| hazard.matches(&button).count() == 2;
            assert!(hazards.iter().any(twice), "{button}");
        }
    }

    /// The page of a command to which three keys were added.
    fn with_keys(area: Rect) -> AppState {
        let mut app = remote_settings(area).0;
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = GENERAL_ROWS;
        for chord in ["Ctrl+F7", "Ctrl+F8", "Ctrl+F9"] {
            let chord = chord.parse().unwrap();
            draft.update_keys(Some((Operation::Add, chord))).unwrap();
        }
        app.switch_settings(Page::Binding);
        app
    }

    /// **Remove** goes on to the next shortcut. The second click of a
    /// double-click does not remove that one too. A later click does.
    #[test]
    fn a_double_click_removes_one_shortcut() {
        use crate::app::{clicks::tests::age_last_click, groups::tests::click_in};
        let area = Rect::new(0, 0, 80, 24);
        let mut app = with_keys(area);
        let count = |app: &AppState| {
            let draft = app.settings_ui.as_ref().unwrap();
            draft.revision.map.rows[draft.index()].keys().len()
        };
        let keys = count(&app);
        for removed in 1..3 {
            for _ in 0..3 {
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                let remove = Control::SettingsButton(Button::Remove);
                let place = layout.target_area(remove).unwrap();
                click_in(&mut app, area, place.x + 1, place.y);
                assert_eq!(count(&app), keys - removed);
            }
            age_last_click(&mut app, crate::input::CLICK_INTERVAL * 2);
        }
    }

    /// **Prev** and **Next** choose the key that **Remove** is for. The second
    /// click of a double-click on them does not remove it, also when it is a cell
    /// off.
    #[test]
    fn a_double_click_on_a_step_to_a_shortcut_removes_none() {
        let area = Rect::new(0, 0, 40, 8);
        let start = || {
            let mut app = with_keys(area);
            app.settings_ui.as_mut().unwrap().chord = 1;
            app
        };
        let none = |_: &mut AppState, intent: Option<Intent>| assert!(intent.is_none());
        let spared = crate::app::clicks::tests::spared_buttons(area, start, none);
        for step in [Button::PreviousKey, Button::NextKey] {
            let pair = [step, Button::Remove].map(Control::SettingsButton);
            assert!(spared.contains(&pair.into()), "{step:?}");
        }
    }

    /// Every remappable Settings command does what its button does, in the
    /// state where that button is offered.
    #[test]
    fn remapped_settings_commands_match_their_buttons() {
        use Button as B;
        let chord: Chord = "Ctrl+F7".parse().unwrap();
        type Setup = Box<dyn Fn(&mut Draft)>;
        let setups: Vec<(Command, Button, Setup)> = vec![
            (
                Command::EditSetting,
                B::Edit,
                Box::new(|draft| draft.selected = 0),
            ),
            (
                Command::AddShortcut,
                B::Add,
                Box::new(|draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Binding;
                }),
            ),
            (
                Command::ReplaceShortcut,
                B::Replace,
                Box::new(|draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Binding;
                }),
            ),
            (
                Command::RemoveShortcut,
                B::Remove,
                Box::new(|draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Binding;
                }),
            ),
            (
                Command::UseDefaults,
                B::Defaults,
                Box::new(move |draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Binding;
                    draft.update_keys(Some((Operation::Add, chord))).unwrap();
                }),
            ),
            (
                Command::CaptureShortcut,
                B::Capture,
                Box::new(|draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Edit(Operation::Add);
                }),
            ),
            (
                Command::AcceptSetting,
                B::Accept,
                Box::new(move |draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Preview(Operation::Add, chord);
                }),
            ),
            (
                Command::DiscardCapture,
                B::DiscardCapture,
                Box::new(move |draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.page = Page::Preview(Operation::Add, chord);
                }),
            ),
            (
                Command::KeepEditing,
                B::KeepEditing,
                Box::new(move |draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.update_keys(Some((Operation::Add, chord))).unwrap();
                    draft.return_page = Page::Binding;
                    draft.page = Page::Confirm(Confirmation::Discard);
                }),
            ),
            (
                Command::ReloadSettings,
                B::Reload,
                Box::new(move |draft| {
                    draft.selected = GENERAL_ROWS;
                    draft.update_keys(Some((Operation::Add, chord))).unwrap();
                }),
            ),
            (
                Command::RestoreDefaults,
                B::Restore,
                Box::new(|draft| draft.toggle_default_line_ending()),
            ),
        ];
        let config = tempfile::tempdir().unwrap();
        let writable = || {
            let mut app = AppState::new();
            app.config_location = crate::settings::Location::isolated(config.path().to_owned());
            app.open_settings();
            app
        };
        for (command, button, setup) in setups {
            let mut by_command = writable();
            setup(by_command.settings_ui.as_mut().unwrap());
            by_command.focus = Some(by_command.settings_ui.as_ref().unwrap().focus());
            let mut by_button = writable();
            setup(by_button.settings_ui.as_mut().unwrap());
            by_button.focus = by_command.focus;
            let before = fingerprint(&by_command);
            let layout = settings_layout(&mut by_command);
            by_command.settings_command(command, &layout);
            let layout = settings_layout(&mut by_button);
            by_button.settings_button(button, &layout);
            let after = fingerprint(&by_command);
            assert_eq!(after, fingerprint(&by_button), "{command:?} vs {button:?}");
            assert_ne!(after, before, "{command:?} changed nothing");
        }
    }

    /// A save that is cancelled, or that fails with a diagnostic, returns
    /// from the Writing page to the list; Cancel Save asks the service to
    /// stop. Updates on other pages leave the page alone.
    #[test]
    fn cancelled_or_failed_settings_write_returns_to_list() {
        for (update, feedback) in [
            (Update::Cancelled, Some("Settings save cancelled")),
            (Update::Diagnostic, None),
        ] {
            let mut app = AppState::new();
            app.open_settings();
            app.switch_settings(Page::Writing { exit: false });
            app.settings_updated(update);
            let draft = app.settings_ui.as_ref().unwrap();
            assert_eq!(draft.page, Page::List, "{update:?}");
            assert_eq!(draft.feedback.as_deref(), feedback, "{update:?}");

            let mut app = AppState::new();
            app.open_settings();
            app.switch_settings(Page::Binding);
            app.settings_updated(update);
            assert_eq!(app.settings_ui.as_ref().unwrap().page, Page::Binding);
        }
        // Cancel Save on the Writing page, by command and by Escape, stays
        // on the page until the service answers.
        for command in [Command::CancelSave, Command::Cancel] {
            let mut app = AppState::new();
            app.open_settings();
            app.switch_settings(Page::Writing { exit: true });
            let layout = settings_layout(&mut app);
            assert!(app.settings_command(command, &layout).is_none());
            assert_eq!(
                app.settings_ui.as_ref().unwrap().page,
                Page::Writing { exit: true },
                "{command:?}"
            );
        }
    }

    /// Arrow, page and edge keys move within the shown page and within a
    /// shortcut group; Left and Right step between a row and its unit
    /// button. A capture reports a chord it cannot use, and Save refuses a
    /// shortcut that was captured but not accepted.
    #[test]
    fn settings_list_moves_within_pages_groups_and_unit_buttons() {
        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = crate::settings::Location::isolated(config.path().to_owned());
        app.open_settings();
        let rows = |app: &AppState| app.settings_ui.as_ref().unwrap().page_rows();
        let step = |app: &mut AppState, movement| {
            let layout = settings_layout(app);
            app.settings_command(Command::Move(movement, false), &layout);
            app.settings_ui.as_ref().unwrap().selected
        };
        app.settings_ui.as_mut().unwrap().selected = General::DocumentLimit.index();
        app.focus = Some(app.settings_ui.as_ref().unwrap().focus());
        let page = rows(&app);
        assert!(page.len() >= 3, "{page:?}");
        assert_eq!(step(&mut app, Movement::Down), page.start + 1);
        assert_eq!(step(&mut app, Movement::End), page.end - 1);
        assert_eq!(step(&mut app, Movement::Down), page.end - 1, "clamped");
        assert_eq!(step(&mut app, Movement::Home), page.start);
        assert_eq!(step(&mut app, Movement::Up), page.start, "clamped");
        assert_eq!(step(&mut app, Movement::PageDown), page.end - 1);
        assert_eq!(step(&mut app, Movement::PageUp), page.start);

        // A shortcut group: movement stays among that context's commands.
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = draft.shortcut_order[0];
        let context = draft.shortcut_group().unwrap();
        let group = draft.group_rows(context).to_vec();
        assert!(group.len() >= 2);
        app.focus = Some(app.settings_ui.as_ref().unwrap().focus());
        assert_eq!(step(&mut app, Movement::Down), group[1]);
        assert_eq!(step(&mut app, Movement::End), *group.last().unwrap());
        assert_eq!(step(&mut app, Movement::Home), group[0]);

        // A size row and its unit button.
        let row = General::RemoteCopyLimit.index();
        app.settings_ui.as_mut().unwrap().selected = row;
        app.focus = Some(Control::SettingsRow(row));
        let layout = settings_layout(&mut app);
        assert!(layout.contains(Control::SettingsUnitButton(row)));
        app.settings_command(Command::Move(Movement::Right, false), &layout);
        assert_eq!(app.focus, Some(Control::SettingsUnitButton(row)));
        app.settings_command(Command::Move(Movement::Left, false), &layout);
        assert_eq!(app.focus, Some(Control::SettingsRow(row)));

        // Capture: a plain letter is no shortcut; Ctrl+F7 is previewed.
        let draft = app.settings_ui.as_mut().unwrap();
        draft.selected = GENERAL_ROWS;
        app.switch_settings(Page::Capture(Operation::Add));
        let layout = settings_layout(&mut app);
        app.settings_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            None,
            &layout,
        );
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(draft.page, Page::Capture(Operation::Add));
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Unsupported chord. Try typing it instead.")
        );
        app.settings_key(
            KeyEvent::new(KeyCode::F(7), KeyModifiers::CONTROL),
            None,
            &layout,
        );
        let chord: Chord = "Ctrl+F7".parse().unwrap();
        assert_eq!(
            app.settings_ui.as_ref().unwrap().page,
            Page::Preview(Operation::Add, chord)
        );
        app.save_settings(false);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Accept or discard the captured shortcut first")
        );
        assert_eq!(draft.page, Page::Preview(Operation::Add, chord));
    }

    /// Without a writable configuration directory Save says why and stays.
    #[test]
    fn read_only_settings_refuse_to_save() {
        let mut app = AppState::new();
        app.open_settings();
        app.save_settings(true);
        let draft = app.settings_ui.as_ref().unwrap();
        assert_eq!(
            draft.feedback.as_deref(),
            Some("Settings are read-only in this session")
        );
        assert_eq!(draft.page, Page::List);
    }
}
