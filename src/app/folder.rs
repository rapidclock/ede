//! The folder session side panel: per-window state, keyboard and pointer
//! handling, Folder Options, and saving the panel state back to the catalog.
//!
//! A window attached to a folder session owns one [`Panel`]. It starts from
//! the session's saved [`FolderPanel`] and from then on is this window's own:
//! another window on the same session keeps an independent panel. Changes
//! are written back debounced ([`SAVE_DELAY`]), when the window switches
//! session, and at Quit. The last write wins.
//!
//! Geometry lives in the layout ([`geometry`]); the panel only records what
//! the user chose (width, collapsed, options, expanded folders) and the
//! window-local selection and scroll position.

use super::{AppState, Intent, Modal};
use crate::{
    command::{Command, Movement},
    editor::{Action, shared::SessionRow},
    input::CLICK_INTERVAL,
    recovery::{
        Id,
        catalog::{FolderPanel, folder},
    },
    ui::{Control, LayoutSnapshot},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) mod tree;
use tree::{Kind, Lister, RowKind, Tree};

/// How long the panel state must stay unchanged before it is saved.
pub(crate) const SAVE_DELAY: Duration = Duration::from_secs(1);
/// The narrowest panel, in columns.
pub(crate) const MIN_WIDTH: u16 = 12;
/// The widest default panel, in columns.
pub(crate) const DEFAULT_WIDTH: u16 = 30;
/// Below this many document columns the panel is hidden for display.
pub(crate) const MIN_DOCUMENT: u16 = 20;
/// Columns Alt+Left and Alt+Right change the width by.
const WIDTH_STEP: u16 = 2;
/// Rows the mouse wheel scrolls the tree by.
const WHEEL_ROWS: usize = 3;
/// Message for folder commands outside a folder session.
pub(crate) const NOT_FOLDER: &str = "Not a folder session.";

/// The panel's place in a terminal `width` columns wide.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Geometry {
    /// The panel is `width` columns, followed by a one-column divider.
    Open(u16),
    /// The one-column `›` strip.
    Collapsed,
    /// The terminal is too narrow; the saved state is unchanged.
    Hidden,
}

/// Where the panel goes in a terminal `columns` wide.
///
/// The width starts at `min(30, columns / 4)`, is at least 12, and leaves the
/// document at least half the columns. If the document would still be
/// narrower than 20 columns the panel is hidden. (With ede's 40-column
/// minimum the half-width rule keeps the document at 20 or more, so the
/// hidden case only guards smaller geometry.)
pub(crate) fn geometry(columns: u16, width: u16, collapsed: bool) -> Geometry {
    if collapsed {
        return if columns > MIN_DOCUMENT {
            Geometry::Collapsed
        } else {
            Geometry::Hidden
        };
    }
    let chosen = if width == 0 {
        DEFAULT_WIDTH.min(columns / 4)
    } else {
        width
    };
    let widest = (columns - columns.div_ceil(2)).saturating_sub(1);
    let width = chosen.min(widest).max(MIN_WIDTH);
    if columns.saturating_sub(width + 1) < MIN_DOCUMENT {
        Geometry::Hidden
    } else {
        Geometry::Open(width)
    }
}

/// One window's side panel for the folder session it is attached to.
pub(crate) struct Panel {
    /// The folder session this panel belongs to.
    pub(crate) session: Id,
    /// The opened folder.
    pub(crate) root: PathBuf,
    /// The header label: the folder's name.
    pub(crate) name: String,
    pub(crate) tree: Tree,
    /// The chosen width, or 0 for the default.
    pub(crate) width: u16,
    pub(crate) collapsed: bool,
    pub(crate) show_buttons: bool,
    /// The selected row's entry path, kept across tree changes.
    selected: Option<PathBuf>,
    /// The selected row's index.
    pub(crate) cursor: usize,
    /// The first visible row.
    pub(crate) top: usize,
    /// Tree rows the last layout showed.
    rows_shown: usize,
    lister: Lister,
    /// The state changed since the last save was scheduled.
    changed: bool,
    /// When the last change was seen; the save is due [`SAVE_DELAY`] later.
    changed_at: Option<Duration>,
    /// The state differs from what was last saved.
    unsaved: bool,
    /// The last row press, for double-click: row, terminal row and time.
    click: Option<(usize, u16, Instant)>,
    /// A divider drag is in progress.
    pub(crate) dragging: bool,
}

impl Panel {
    /// A panel for `row` if it is a folder session, starting from its saved
    /// state, with the root listing requested.
    pub(crate) fn new(row: &SessionRow) -> Option<Self> {
        let root = row.folder.clone()?;
        let saved = row.panel.clone().unwrap_or_default();
        let mut panel = Self {
            session: row.id,
            name: folder::base_name(&root),
            tree: Tree::new(&saved.expanded, saved.show_hidden),
            lister: Lister::new(root.clone()),
            root,
            width: saved.width,
            collapsed: saved.collapsed,
            show_buttons: saved.show_buttons,
            selected: None,
            cursor: 0,
            top: 0,
            rows_shown: 0,
            changed: false,
            changed_at: None,
            unsaved: false,
            click: None,
            dragging: false,
        };
        panel.request_wanted();
        Some(panel)
    }

    /// The state to save.
    pub(crate) fn state(&self) -> FolderPanel {
        FolderPanel {
            width: self.width,
            collapsed: self.collapsed,
            show_hidden: self.tree.show_hidden(),
            show_buttons: self.show_buttons,
            expanded: self.tree.expanded(),
        }
    }

    /// Note a change to the saved state.
    fn touch(&mut self) {
        self.changed = true;
        self.unsaved = true;
    }

    fn request_wanted(&mut self) {
        for folder in self.tree.wanted() {
            if let Err(folder) = self.lister.request(folder) {
                self.tree
                    .apply(folder, Err("Folder listing stopped".into()));
            }
        }
        self.reselect();
    }

    /// Apply finished listings. Returns whether the rows changed.
    pub(crate) fn poll(&mut self) -> bool {
        let revision = self.tree.revision();
        let mut listed = false;
        while let Some((folder, result)) = self.lister.poll() {
            let expanded = self.tree.expanded().len();
            self.tree.apply(folder, result);
            // A restored folder that vanished leaves the saved state.
            if self.tree.expanded().len() != expanded {
                self.touch();
            }
            listed = true;
        }
        if !listed {
            return false;
        }
        let changed = self.tree.revision() != revision;
        if changed {
            self.request_wanted();
        }
        changed
    }

    /// Keep the selection on its entry after the rows change, or on the
    /// same index when the entry is gone.
    fn reselect(&mut self) {
        let rows = self.tree.rows();
        if let Some(index) = self.selected.as_deref().and_then(|p| self.tree.index_of(p)) {
            self.cursor = index;
        } else {
            self.cursor = self.cursor.min(rows.len().saturating_sub(1));
            self.selected = rows
                .get(self.cursor)
                .and_then(|row| row.path().map(Path::to_path_buf));
        }
        self.keep_visible();
    }

    /// Select row `index` and scroll it into view.
    pub(crate) fn select(&mut self, index: usize) {
        let rows = self.tree.rows();
        let index = index.min(rows.len().saturating_sub(1));
        self.cursor = index;
        self.selected = rows
            .get(index)
            .and_then(|row| row.path().map(Path::to_path_buf));
        self.keep_visible();
    }

    fn keep_visible(&mut self) {
        let shown = self.rows_shown.max(1);
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + shown {
            self.top = self.cursor + 1 - shown;
        }
        self.clamp_top();
    }

    fn clamp_top(&mut self) {
        let last = self
            .tree
            .rows()
            .len()
            .saturating_sub(self.rows_shown.max(1));
        self.top = self.top.min(last);
    }

    /// Record how many tree rows the layout shows.
    pub(crate) fn set_rows_shown(&mut self, rows: usize) {
        if self.rows_shown != rows {
            self.rows_shown = rows;
            self.clamp_top();
        }
    }

    /// Scroll the tree without moving the selection.
    pub(crate) fn scroll(&mut self, down: bool, rows: usize) {
        self.top = if down {
            self.top.saturating_add(rows)
        } else {
            self.top.saturating_sub(rows)
        };
        self.clamp_top();
    }

    /// The selected row's entry, if it is an entry row.
    fn selected_entry(&self) -> Option<(PathBuf, Kind, bool)> {
        match &self.tree.rows().get(self.cursor)?.kind {
            RowKind::Entry {
                path,
                kind,
                expanded,
            } => Some((path.clone(), *kind, *expanded)),
            _ => None,
        }
    }

    /// Expand or collapse a folder and request what it needs listed.
    fn set_expanded(&mut self, folder: &Path, expand: bool) {
        if self.tree.set_expanded(folder, expand) {
            self.touch();
            self.request_wanted();
        }
    }

    /// Show or hide hidden names.
    pub(crate) fn set_show_hidden(&mut self, show: bool) {
        if self.tree.show_hidden() != show {
            self.tree.set_show_hidden(show);
            self.touch();
            self.request_wanted();
        }
    }

    pub(crate) fn set_show_buttons(&mut self, show: bool) {
        if self.show_buttons != show {
            self.show_buttons = show;
            self.touch();
        }
    }

    pub(crate) fn set_collapsed(&mut self, collapsed: bool) {
        if self.collapsed != collapsed {
            self.collapsed = collapsed;
            self.dragging = false;
            self.touch();
        }
    }

    /// Set the chosen width, clamped as the layout would for `columns`.
    pub(crate) fn set_width(&mut self, width: u16, columns: u16) {
        let Geometry::Open(effective) = geometry(columns, width.max(MIN_WIDTH), false) else {
            return;
        };
        if self.width != effective {
            self.width = effective;
            self.touch();
        }
    }

    /// The width the layout currently gives the panel, if it is open.
    pub(crate) fn effective_width(&self, columns: u16) -> Option<u16> {
        match geometry(columns, self.width, self.collapsed) {
            Geometry::Open(width) => Some(width),
            _ => None,
        }
    }

    /// The state to save once it has been unchanged for [`SAVE_DELAY`].
    fn due(&mut self, now: Duration) -> Option<FolderPanel> {
        if self.changed {
            self.changed = false;
            self.changed_at = Some(now);
        }
        let at = self.changed_at?;
        (now.saturating_sub(at) >= SAVE_DELAY).then(|| self.take())
    }

    /// The unsaved state, saved now regardless of the delay.
    fn flush(&mut self) -> Option<FolderPanel> {
        self.unsaved.then(|| self.take())
    }

    fn take(&mut self) -> FolderPanel {
        self.changed = false;
        self.changed_at = None;
        self.unsaved = false;
        self.state()
    }

    /// Whether `path` (absolute) is the file of row `index`.
    pub(crate) fn shows(&self, index: usize, path: &Path) -> bool {
        self.tree.rows()[index]
            .path()
            .is_some_and(|relative| self.root.join(relative) == path)
    }
}

impl AppState {
    /// Follow the window's session: build a panel when a folder session is
    /// attached, and save the previous panel's unsaved state when it is
    /// left. Also apply finished listings and save debounced changes.
    pub(crate) fn folder_tick(&mut self, now: Duration) -> Option<Intent> {
        let session = self.screen.session.as_ref();
        let current = self.folder.as_ref().map(|panel| panel.session);
        let mut saves = Vec::new();
        if session.map(|row| row.id) != current {
            if let Some(mut old) = self.folder.take()
                && let Some(state) = old.flush()
            {
                saves.push(Intent::Editor(Action::SaveFolderPanel(old.session, state)));
            }
            self.folder = session.and_then(Panel::new);
            if matches!(self.modal, Some(Modal::FolderOptions)) {
                self.modal = None;
                self.focus = Some(Control::Content);
            }
            self.dirty = true;
        }
        if let Some(panel) = &mut self.folder {
            if panel.poll() {
                self.dirty = true;
            }
            if let Some(state) = panel.due(now) {
                saves.push(Intent::Editor(Action::SaveFolderPanel(
                    panel.session,
                    state,
                )));
            }
        }
        match saves.len() {
            0 => None,
            1 => saves.pop(),
            _ => Some(Intent::Sequence(saves)),
        }
    }

    /// The panel's unsaved state, for Quit.
    pub(crate) fn folder_flush(&mut self) -> Option<Action> {
        let panel = self.folder.as_mut()?;
        let state = panel.flush()?;
        Some(Action::SaveFolderPanel(panel.session, state))
    }

    /// A save was refused; keep the state unsaved so it is tried again.
    pub(crate) fn folder_retry(&mut self) {
        if let Some(panel) = &mut self.folder {
            panel.touch();
        }
    }

    /// Whether `control` belongs to the side panel.
    pub(crate) fn folder_control(control: Control) -> bool {
        matches!(
            control,
            Control::FolderOptions
                | Control::FolderCollapse
                | Control::FolderExpand
                | Control::FolderAction(_)
                | Control::FolderTree
                | Control::FolderRow(_)
                | Control::FolderDivider
        )
    }

    /// Whether keyboard focus is in the panel.
    pub(crate) fn folder_focused(&self) -> bool {
        self.modal.is_none()
            && !self.help
            && self
                .focus
                .is_some_and(|focus| Self::folder_control(focus) && focus != Control::FolderExpand)
    }

    /// Handle folder commands and keys while the panel or Folder Options has
    /// focus. `None` leaves the command to the ordinary handlers.
    pub(super) fn folder_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        if matches!(self.modal, Some(Modal::FolderOptions)) {
            return Some(self.folder_options_command(command));
        }
        let workspace = self.modal.is_none() && !self.help;
        let global = matches!(
            command,
            Command::ToggleFolderPanel
                | Command::FocusFolderPanel
                | Command::FolderOptions
                | Command::WidenFolderPanel
                | Command::NarrowFolderPanel
        );
        if global {
            if !workspace {
                return Some(None);
            }
            let focused = self.folder_focused();
            let Some(panel) = &mut self.folder else {
                self.message(NOT_FOLDER);
                self.dirty = true;
                return Some(None);
            };
            let columns = layout.area.width;
            match command {
                Command::ToggleFolderPanel => {
                    let collapse = !panel.collapsed;
                    panel.set_collapsed(collapse);
                    if collapse && focused {
                        self.focus = Some(Control::Content);
                    }
                }
                Command::FocusFolderPanel => {
                    if focused {
                        self.focus = Some(Control::Content);
                    } else {
                        panel.set_collapsed(false);
                        self.focus = Some(Control::FolderTree);
                    }
                }
                Command::FolderOptions => self.open_folder_options(),
                Command::WidenFolderPanel | Command::NarrowFolderPanel => {
                    if let Some(width) = panel.effective_width(columns) {
                        let width = if command == Command::WidenFolderPanel {
                            width.saturating_add(WIDTH_STEP)
                        } else {
                            width.saturating_sub(WIDTH_STEP)
                        };
                        panel.set_width(width, columns);
                    }
                }
                _ => unreachable!("folder commands"),
            }
            self.dirty = true;
            return Some(None);
        }
        if !self.folder_focused() || self.folder.is_none() {
            return None;
        }
        self.dirty = true;
        match command {
            Command::Cancel => {
                self.focus = Some(Control::Content);
                Some(None)
            }
            Command::FocusNext | Command::FocusPrevious | Command::Tab => {
                self.focus = layout.next_folder(self.focus, command == Command::FocusPrevious);
                Some(None)
            }
            Command::Activate | Command::Newline => Some(match self.focus {
                Some(Control::FolderTree | Control::FolderRow(_)) => self.folder_activate(),
                Some(Control::FolderOptions) => {
                    self.open_folder_options();
                    None
                }
                Some(Control::FolderCollapse) => {
                    if let Some(panel) = &mut self.folder {
                        panel.set_collapsed(true);
                    }
                    self.focus = Some(Control::Content);
                    None
                }
                // The action buttons are disabled until stages 03 and 04.
                _ => None,
            }),
            Command::Move(movement, _)
                if matches!(
                    self.focus,
                    Some(Control::FolderTree | Control::FolderRow(_))
                ) =>
            {
                self.focus = Some(Control::FolderTree);
                self.folder_move(movement);
                Some(None)
            }
            // Movement on a panel button does nothing; it never reaches
            // the document behind the panel.
            Command::Move(..) => Some(None),
            // Global commands (Save, Quit, Find, …) work as anywhere else.
            _ => None,
        }
    }

    /// Move the selection, or expand and collapse with Right and Left.
    fn folder_move(&mut self, movement: Movement) {
        let Some(panel) = &mut self.folder else {
            return;
        };
        let page = panel.rows_shown.max(1);
        let last = panel.tree.rows().len().saturating_sub(1);
        let index = match movement {
            Movement::Up => panel.cursor.saturating_sub(1),
            Movement::Down => panel.cursor + 1,
            Movement::PageUp => panel.cursor.saturating_sub(page),
            Movement::PageDown => panel.cursor + page,
            Movement::Home | Movement::Start => 0,
            Movement::End | Movement::Finish => last,
            Movement::Right => {
                match panel.selected_entry() {
                    Some((path, Kind::Folder, false)) => panel.set_expanded(&path, true),
                    Some((_, Kind::Folder, true)) => {
                        let depth = panel.tree.rows()[panel.cursor].depth;
                        if panel
                            .tree
                            .rows()
                            .get(panel.cursor + 1)
                            .is_some_and(|row| row.depth > depth)
                        {
                            panel.select(panel.cursor + 1);
                        }
                    }
                    _ => {}
                }
                return;
            }
            Movement::Left => {
                match panel.selected_entry() {
                    Some((path, Kind::Folder, true)) => panel.set_expanded(&path, false),
                    _ => {
                        let depth = panel.tree.rows().get(panel.cursor).map_or(0, |r| r.depth);
                        if depth > 0
                            && let Some(parent) = panel.tree.rows()[..panel.cursor]
                                .iter()
                                .rposition(|row| row.depth < depth)
                        {
                            panel.select(parent);
                        }
                    }
                }
                return;
            }
        };
        panel.select(index.min(last));
    }

    /// Enter or double-click: toggle a folder or open a file.
    fn folder_activate(&mut self) -> Option<Intent> {
        let panel = self.folder.as_mut()?;
        let (path, kind, expanded) = panel.selected_entry()?;
        match kind {
            Kind::Folder => {
                panel.set_expanded(&path, !expanded);
                None
            }
            Kind::File => Some(Intent::Editor(Action::Open(panel.root.join(path)))),
            Kind::Special => {
                let name = tree::display_name(path.file_name().unwrap_or_default());
                self.message(&format!("{name} is not a regular file."));
                None
            }
        }
    }

    fn open_folder_options(&mut self) {
        if self.folder.is_none() {
            self.message(NOT_FOLDER);
            return;
        }
        self.opener = self.focus;
        self.modal = Some(Modal::FolderOptions);
        self.focus = Some(Control::FolderOptionHidden);
        self.dirty = true;
    }

    /// Keys in Folder Options: move between its controls, toggle, close.
    fn folder_options_command(&mut self, command: Command) -> Option<Intent> {
        const ORDER: [Control; 3] = [
            Control::FolderOptionHidden,
            Control::FolderOptionButtons,
            Control::FolderOptionsClose,
        ];
        self.dirty = true;
        let position = ORDER
            .iter()
            .position(|control| Some(*control) == self.focus)
            .unwrap_or(0);
        let step = |forward: bool| {
            let next = if forward {
                (position + 1) % ORDER.len()
            } else {
                (position + ORDER.len() - 1) % ORDER.len()
            };
            Some(ORDER[next])
        };
        match command {
            Command::Move(Movement::Up | Movement::Left, _) | Command::FocusPrevious => {
                self.focus = step(false);
            }
            Command::Move(Movement::Down | Movement::Right, _)
            | Command::FocusNext
            | Command::Tab => {
                self.focus = step(true);
            }
            Command::Activate | Command::Newline => match ORDER[position] {
                Control::FolderOptionHidden => {
                    if let Some(panel) = &mut self.folder {
                        let show = !panel.tree.show_hidden();
                        panel.set_show_hidden(show);
                    }
                }
                Control::FolderOptionButtons => {
                    if let Some(panel) = &mut self.folder {
                        let show = !panel.show_buttons;
                        panel.set_show_buttons(show);
                    }
                }
                _ => self.close_folder_options(),
            },
            Command::Cancel => self.close_folder_options(),
            _ => {}
        }
        None
    }

    pub(super) fn close_folder_options(&mut self) {
        self.modal = None;
        self.focus = self.opener.take().or(Some(Control::Content));
        self.capture = None;
        self.dirty = true;
    }

    /// Pointer input over the panel: rows, the divider and the wheel.
    /// `None` leaves the event to the ordinary handlers (the panel's
    /// buttons use them).
    pub(super) fn folder_pointer(
        &mut self,
        mouse: MouseEvent,
        hit: Option<Control>,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        let geometry = layout.folder.as_ref()?;
        // A press that started elsewhere (a document selection drag, a
        // button) ends through the ordinary handlers wherever it is released.
        if self
            .capture
            .is_some_and(|capture| !Self::folder_control(capture.control))
            && matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            return None;
        }
        let guarded = self.guard_request.is_some();
        let panel = self.folder.as_mut()?;
        let point = (mouse.column, mouse.row).into();
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) if panel.dragging => {
                let width = mouse.column.saturating_sub(layout.area.x);
                panel.set_width(width, layout.area.width);
                self.dirty = true;
                return Some(None);
            }
            MouseEventKind::Up(MouseButton::Left) if panel.dragging => {
                panel.dragging = false;
                self.dirty = true;
                return Some(None);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if geometry.panel.contains(point)
                    && !layout
                        .search_bounds()
                        .is_some_and(|window| window.contains(point)) =>
            {
                panel.scroll(mouse.kind == MouseEventKind::ScrollDown, WHEEL_ROWS);
                self.dirty = true;
                return Some(None);
            }
            // While a save or quit confirmation is pending, the panel
            // neither opens files nor changes the tree.
            MouseEventKind::Down(MouseButton::Left)
                if guarded
                    && matches!(
                        hit,
                        Some(Control::FolderRow(_) | Control::FolderTree | Control::FolderDivider)
                    ) =>
            {
                return Some(None);
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            MouseEventKind::Up(MouseButton::Left)
                if matches!(
                    hit,
                    Some(Control::FolderRow(_) | Control::FolderTree | Control::FolderDivider)
                ) =>
            {
                return Some(None);
            }
            _ => return None,
        }
        match hit {
            Some(Control::FolderDivider) => {
                panel.dragging = true;
                self.capture = None;
                self.dirty = true;
                Some(None)
            }
            Some(Control::FolderTree) => {
                panel.click = None;
                self.capture = None;
                self.focus = Some(Control::FolderTree);
                self.dirty = true;
                Some(None)
            }
            Some(Control::FolderRow(index)) => {
                self.capture = None;
                self.focus = Some(Control::FolderTree);
                self.dirty = true;
                let row = panel.tree.rows().get(index)?.clone();
                panel.select(index);
                let indicator = geometry.tree.x + 2 * row.depth as u16;
                if let RowKind::Entry {
                    path,
                    kind: Kind::Folder,
                    expanded,
                } = &row.kind
                    && mouse.column == indicator
                {
                    panel.click = None;
                    panel.set_expanded(path, !expanded);
                    return Some(None);
                }
                let now = Instant::now();
                let double = panel.click.is_some_and(|(previous, y, at)| {
                    previous == index && y == mouse.row && now.duration_since(at) <= CLICK_INTERVAL
                });
                if double {
                    panel.click = None;
                    return Some(self.folder_activate());
                }
                panel.click = Some((index, mouse.row, now));
                Some(None)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editor::{TabId, TabSummary},
        input::Input,
        settings::Context,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};
    use std::fs;

    /// `src/` (`main.rs`, `lib/`), `docs/`, `.env`, `README.md`, `b.txt`.
    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/lib")).unwrap();
        fs::create_dir(root.path().join("docs")).unwrap();
        for file in [
            "src/main.rs",
            "src/lib/mod.rs",
            ".env",
            "README.md",
            "b.txt",
        ] {
            fs::write(root.path().join(file), "x").unwrap();
        }
        root
    }

    fn row(root: &Path, panel: Option<FolderPanel>) -> SessionRow {
        SessionRow {
            id: Id::fresh().unwrap(),
            membership: 1,
            label: "project".into(),
            name: Some("project".into()),
            default: false,
            folder: Some(root.to_path_buf()),
            folder_error: None,
            panel: Some(panel.unwrap_or_default()),
        }
    }

    /// A window attached to a folder session for `root`, with one open tab,
    /// its listings finished.
    fn folder_app(root: &Path, panel: Option<FolderPanel>) -> AppState {
        let mut app = AppState::new();
        app.screen.session = Some(row(root, panel));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "README.md")].into();
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some(root.join("README.md"));
        app.screen.loading = false;
        settle(&mut app);
        app
    }

    /// Run the panel until no listing is outstanding.
    fn settle(app: &mut AppState) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.folder_tick(Duration::ZERO);
            let loading = app.folder.as_ref().is_some_and(|panel| {
                panel
                    .tree
                    .rows()
                    .iter()
                    .any(|row| row.kind == RowKind::Loading)
            });
            if !loading {
                return;
            }
            assert!(Instant::now() < deadline, "listing did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn frame(app: &mut AppState, width: u16, height: u16) -> (LayoutSnapshot, Buffer) {
        let area = Rect::new(0, 0, width, height);
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        (layout, terminal.backend().buffer().clone())
    }

    fn line(buffer: &Buffer, y: u16, width: u16) -> String {
        (0..width).map(|x| buffer[(x, y)].symbol()).collect()
    }

    fn labels(app: &AppState) -> Vec<String> {
        app.folder
            .as_ref()
            .unwrap()
            .tree
            .rows()
            .iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.label()))
            .collect()
    }

    fn key(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<Intent> {
        app.input(Input::Key(KeyEvent::new(code, modifiers)), layout)
    }

    fn mouse(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        kind: MouseEventKind,
        column: u16,
        row: u16,
    ) -> Option<Intent> {
        app.input(
            Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            layout,
        )
    }

    fn press(app: &mut AppState, layout: &LayoutSnapshot, column: u16, row: u16) -> Option<Intent> {
        let down = mouse(
            app,
            layout,
            MouseEventKind::Down(MouseButton::Left),
            column,
            row,
        );
        let up = mouse(
            app,
            layout,
            MouseEventKind::Up(MouseButton::Left),
            column,
            row,
        );
        down.or(up)
    }

    fn row_y(layout: &LayoutSnapshot, index: usize) -> u16 {
        layout
            .target_area(Control::FolderRow(index))
            .expect("visible row")
            .y
    }

    fn selected(app: &AppState) -> String {
        let panel = app.folder.as_ref().unwrap();
        panel.tree.rows()[panel.cursor].label()
    }

    /// P1. The panel takes the left columns; the document, its pointer
    /// target, Find and the welcome actions use what is left.
    #[test]
    fn layout_reserves_the_panel_columns_at_each_size() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        for (width, height, panel) in [(40, 8, 12), (80, 24, 20), (200, 50, 30)] {
            let (layout, buffer) = frame(&mut app, width, height);
            let folder = layout.folder.expect("panel shown");
            assert_eq!(folder.panel.width, panel, "{width}x{height}");
            assert_eq!(folder.panel.y, 2);
            assert_eq!(folder.panel.bottom(), height - 2);
            let content = layout.content();
            assert_eq!((content.x, content.width), (panel + 1, width - panel - 1));
            assert_eq!(layout.target_area(Control::Content), Some(content));
            assert_eq!(buffer[(panel, 3)].symbol(), "│", "divider");
            if width >= 80 {
                let name = folder::base_name(root.path());
                let header = line(&buffer, 2, width);
                assert!(header.starts_with(&name), "{header}");
                assert!(header.contains("[⚙] [‹]│"), "{header}");
            }
            assert!(
                line(&buffer, 3, width).starts_with("[+File] "),
                "{}",
                line(&buffer, 3, width)
            );
            assert!(
                line(&buffer, 4, width).starts_with("> docs"),
                "{}",
                line(&buffer, 4, width)
            );
            assert!(content.width >= width / 2 && content.width >= MIN_DOCUMENT);
        }
        // Find stays right of the panel when the document has room for it.
        app.search.open = true;
        let (layout, _) = frame(&mut app, 120, 30);
        let window = layout.search_bounds().unwrap();
        assert!(window.x >= layout.content().x);
        app.search.open = false;
        // The welcome actions start inside the document.
        app.screen.tab = None;
        app.screen.tabs = Vec::new().into();
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(
            layout.target_area(Control::WelcomeOpen).unwrap().x,
            layout.content().x + 2
        );
        // Collapsed: a one-column strip with `›` on the first content row.
        app.folder.as_mut().unwrap().set_collapsed(true);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert_eq!(layout.content().x, 1);
        assert_eq!(buffer[(0, 2)].symbol(), "›");
        assert_eq!(layout.hit(0, 10), Some(Control::FolderExpand));
        // Sessions without a folder are unchanged.
        let mut plain = AppState::new();
        plain.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        plain.folder_tick(Duration::ZERO);
        let (layout, _) = frame(&mut plain, 80, 24);
        assert!(layout.folder.is_none());
        assert_eq!(layout.content().x, 0);
    }

    /// P1. A press in the panel never reaches the document; the editor
    /// gets a hit only inside the reduced rectangle.
    #[test]
    fn pointer_presses_in_the_panel_never_move_the_caret() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        for x in [0, 5, 19] {
            assert!(press(&mut app, &layout, x, 12).is_none());
        }
        assert_eq!(layout.hit(21, 12), Some(Control::Content));
        assert_eq!(layout.hit(20, 12), Some(Control::FolderDivider));
    }

    /// P2. Order, hidden-file toggling through Folder Options, and the
    /// action buttons option.
    #[test]
    fn tree_order_and_folder_options() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        assert_eq!(labels(&app), ["docs", "src", ".env", "b.txt", "README.md"]);
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        assert!(app.command(Command::FolderOptions, &layout).is_none());
        assert!(matches!(app.modal, Some(Modal::FolderOptions)));
        let (layout, buffer) = frame(&mut app, 80, 24);
        let overlay = layout.overlay.unwrap();
        assert!(
            line(&buffer, overlay.y + 1, 80).contains(">[x] Show hidden files")
                || line(&buffer, overlay.y + 1, 80).contains("[x] Show hidden files")
        );
        // Space toggles the focused checkbox; changes apply immediately.
        app.input(Input::Text(" ".into()), &layout);
        assert_eq!(labels(&app), ["docs", "src", "b.txt", "README.md"]);
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.folder.as_ref().unwrap().show_buttons);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(line(&buffer, overlay.y + 2, 80).contains("[ ] Show action buttons"));
        // Escape closes and returns focus to the panel.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::FolderTree));
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(layout.target_area(Control::FolderAction(0)).is_none());
        assert!(line(&buffer, 3, 80).starts_with("> docs"));
        // An outside click closes Folder Options too.
        app.command(Command::FolderOptions, &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 0, 1);
        assert!(app.modal.is_none());
    }

    /// P3. Select, toggle by indicator and by double-click, open by
    /// double-click, wheel and divider drag.
    #[test]
    fn mouse_selects_toggles_opens_scrolls_and_resizes() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        // Single click on a row selects it and focuses the panel.
        assert!(press(&mut app, &layout, 4, row_y(&layout, 3)).is_none());
        assert_eq!(selected(&app), "b.txt");
        assert_eq!(app.focus, Some(Control::FolderTree));
        // A click on a folder's indicator toggles it.
        press(&mut app, &layout, 0, row_y(&layout, 1));
        settle(&mut app);
        assert_eq!(labels(&app)[1..4], ["src", "  lib", "  main.rs"]);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert_eq!(line(&buffer, row_y(&layout, 1), 8), "v src   ");
        // A double-click on a folder's name toggles it.
        let y = row_y(&layout, 1);
        press(&mut app, &layout, 4, y);
        press(&mut app, &layout, 4, y);
        assert_eq!(labels(&app)[1..3], ["src", ".env"]);
        // A double-click on a file opens it (or switches to its open tab).
        let (layout, _) = frame(&mut app, 80, 24);
        let y = row_y(&layout, 4);
        assert!(press(&mut app, &layout, 4, y).is_none());
        let intent = press(&mut app, &layout, 4, y);
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::Open(path))) if *path == root.path().join("README.md")),
            "{intent:?}"
        );
        // Two presses on different rows are not a double-click.
        press(&mut app, &layout, 4, row_y(&layout, 3));
        assert!(press(&mut app, &layout, 4, row_y(&layout, 4)).is_none());
        // The wheel scrolls the tree, not the document.
        let panel = app.folder.as_mut().unwrap();
        for index in 0..40 {
            panel.tree.apply(
                PathBuf::new(),
                Ok((0..40)
                    .map(|n| tree::Entry {
                        name: format!("f{n:02}").into(),
                        kind: Kind::File,
                    })
                    .collect()),
            );
            let _ = index;
        }
        panel.reselect();
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(mouse(&mut app, &layout, MouseEventKind::ScrollDown, 3, 10).is_none());
        assert_eq!(app.folder.as_ref().unwrap().top, WHEEL_ROWS);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(line(&buffer, layout.folder.unwrap().tree.y, 8).starts_with("- f03"));
        // Dragging the divider resizes within the limits, without a caret
        // move or a text selection.
        let mut intents = Vec::new();
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Left),
            20,
            10,
        ));
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            30,
            10,
        ));
        assert_eq!(app.folder.as_ref().unwrap().width, 30);
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            70,
            10,
        ));
        assert_eq!(
            app.folder.as_ref().unwrap().width,
            39,
            "the document keeps half"
        );
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            2,
            10,
        ));
        assert_eq!(app.folder.as_ref().unwrap().width, MIN_WIDTH);
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            2,
            10,
        ));
        assert!(intents.iter().all(Option::is_none), "{intents:?}");
        assert!(app.capture.is_none());
        assert!(!app.folder.as_ref().unwrap().dragging);
        // The header buttons collapse and the strip reopens.
        let (layout, _) = frame(&mut app, 80, 24);
        let collapse = layout.target_area(Control::FolderCollapse).unwrap();
        press(&mut app, &layout, collapse.x, collapse.y);
        assert!(app.folder.as_ref().unwrap().collapsed);
        let (layout, _) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 0, 5);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        let (layout, _) = frame(&mut app, 80, 24);
        let options = layout.target_area(Control::FolderOptions).unwrap();
        press(&mut app, &layout, options.x, options.y);
        assert!(matches!(app.modal, Some(Modal::FolderOptions)));
    }

    /// P3. Presses that start outside the panel end wherever they are
    /// released, and a pending guard keeps the panel from opening files.
    #[test]
    fn panel_respects_outside_drags_guards_and_find() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        // A document selection drag released over a tree row ends.
        app.capture = Some(super::super::Capture {
            control: Control::Content,
            generation: layout.generation,
            press: 1,
            x: 30,
            y: 10,
            click: false,
        });
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            5,
            row_y(&layout, 0),
        );
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            5,
            row_y(&layout, 0),
        );
        assert!(app.capture.is_none());
        assert!(app.tick(Duration::from_secs(5), &layout).is_none());
        // While a guard is pending, a double-click opens nothing.
        app.guard_request = Some(7);
        let y = row_y(&layout, 4);
        assert!(press(&mut app, &layout, 4, y).is_none());
        assert!(press(&mut app, &layout, 4, y).is_none());
        app.guard_request = None;
        // At 44 columns Find extends over the panel; the wheel there scrolls
        // Find, not the tree.
        app.search.open = true;
        let (layout, _) = frame(&mut app, 44, 20);
        let window = layout.search_bounds().unwrap();
        let folder = layout.folder.unwrap();
        assert!(window.x < folder.panel.right(), "{window:?}");
        let top = app.folder.as_ref().unwrap().top;
        mouse(
            &mut app,
            &layout,
            MouseEventKind::ScrollDown,
            window.x,
            window.y + 1,
        );
        assert_eq!(app.folder.as_ref().unwrap().top, top);
        // A refused save stays pending.
        app.folder.as_mut().unwrap().set_collapsed(true);
        assert!(app.folder_flush().is_some());
        assert!(app.folder_flush().is_none());
        app.folder_retry();
        assert!(app.folder_flush().is_some());
    }

    /// P4. Every panel key, focus moves, and the commands outside a folder
    /// session.
    #[test]
    fn keyboard_moves_expands_opens_and_returns_focus() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.focus = Some(Control::Content);
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(app.key_context(), Context::Editor);
        key(&mut app, &layout, KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::FolderTree));
        assert_eq!(app.key_context(), Context::Folder);
        // Letters never reach the document.
        assert!(app.input(Input::Text("x".into()), &layout).is_none());
        let step = |app: &mut AppState, code| {
            let (layout, _) = frame(app, 80, 24);
            let intent = key(app, &layout, code, KeyModifiers::NONE);
            settle(app);
            intent
        };
        assert_eq!(selected(&app), "docs");
        step(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "src");
        step(&mut app, KeyCode::Right);
        assert_eq!(labels(&app)[2], "  lib");
        step(&mut app, KeyCode::Right);
        assert_eq!(selected(&app), "lib");
        step(&mut app, KeyCode::Right);
        step(&mut app, KeyCode::Right);
        assert_eq!(selected(&app), "mod.rs");
        step(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "lib");
        step(&mut app, KeyCode::Left);
        assert_eq!(labels(&app)[3], "  main.rs", "lib collapsed");
        step(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "src");
        step(&mut app, KeyCode::Enter);
        assert_eq!(labels(&app)[2], ".env", "Enter toggles a folder");
        step(&mut app, KeyCode::End);
        assert_eq!(selected(&app), "README.md");
        let intent = step(&mut app, KeyCode::Enter);
        assert!(matches!(intent, Some(Intent::Editor(Action::Open(_)))));
        step(&mut app, KeyCode::Home);
        assert_eq!(selected(&app), "docs");
        step(&mut app, KeyCode::PageDown);
        assert_eq!(selected(&app), "README.md");
        step(&mut app, KeyCode::PageUp);
        assert_eq!(selected(&app), "docs");
        // Alt+Right / Alt+Left resize by two columns.
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 22);
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::ALT);
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 18);
        // Tab moves among the header buttons, the action row and the tree.
        // At 18 columns **Del** is clipped.
        let mut visited = Vec::new();
        for _ in 0..6 {
            key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
            visited.push(app.focus.unwrap());
        }
        assert_eq!(
            visited,
            [
                Control::FolderOptions,
                Control::FolderCollapse,
                Control::FolderAction(0),
                Control::FolderAction(1),
                Control::FolderAction(2),
                Control::FolderTree
            ]
        );
        // Global commands still work with the panel focused.
        app.focus = Some(Control::FolderTree);
        assert!(matches!(
            key(&mut app, &layout, KeyCode::Char('q'), KeyModifiers::CONTROL),
            Some(Intent::Editor(Action::Guard(crate::editor::After::Quit)))
        ));
        app.focus = Some(Control::FolderTree);
        // Escape and Ctrl+E return to the document.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::Content));
        key(&mut app, &layout, KeyCode::Char('e'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::Content));
        // Ctrl+B collapses; focusing the panel expands it.
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);
        key(&mut app, &layout, KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        assert_eq!(app.focus, Some(Control::FolderTree));
        // Ctrl+B in the panel collapses it and returns focus.
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::Content));
    }

    #[test]
    fn folder_commands_are_rebindable_listed_and_refused_outside_folder_sessions() {
        assert!(
            super::super::menu::GROUPS
                .iter()
                .any(|(name, commands)| *name == "Folder"
                    && commands.contains(&Command::ToggleFolderPanel)
                    && commands.contains(&Command::FolderOptions))
        );
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let map = &mut app.settings.applied.map;
        map.set_override(
            Context::Global,
            "toggle_folder_panel",
            vec!["Ctrl+K".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        key(&mut app, &layout, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);

        let mut plain = AppState::new();
        plain.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        plain.folder_tick(Duration::ZERO);
        let (layout, _) = frame(&mut plain, 80, 24);
        for command in [
            Command::ToggleFolderPanel,
            Command::FocusFolderPanel,
            Command::FolderOptions,
            Command::WidenFolderPanel,
            Command::NarrowFolderPanel,
        ] {
            plain.status = crate::status::StatusMessage::new(crate::status::Severity::Info, "");
            assert!(plain.command(command, &layout).is_none());
            assert_eq!(plain.status.text(), NOT_FOLDER, "{command:?}");
            assert!(plain.modal.is_none());
        }
    }

    /// P5. The panel starts from the saved state, saves changes debounced,
    /// at session switch and at Quit, and is independent per window.
    #[test]
    fn state_restores_saves_debounced_and_is_per_window() {
        let root = fixture();
        let saved = FolderPanel {
            width: 26,
            collapsed: false,
            show_hidden: false,
            show_buttons: false,
            expanded: vec!["src".into(), "src/lib".into(), "gone".into()],
        };
        let mut app = folder_app(root.path(), Some(saved.clone()));
        assert_eq!(
            labels(&app),
            [
                "docs",
                "src",
                "  lib",
                "    mod.rs",
                "  main.rs",
                "b.txt",
                "README.md"
            ]
        );
        // The vanished folder is dropped, which is itself a change to save.
        let session = app.folder.as_ref().unwrap().session;
        let expected = FolderPanel {
            expanded: vec!["src".into(), "src/lib".into()],
            ..saved.clone()
        };
        let save = app.folder_tick(Duration::from_secs(11));
        assert!(
            matches!(&save, Some(Intent::Editor(Action::SaveFolderPanel(id, state))) if *id == session && *state == expected),
            "{save:?}"
        );
        assert!(
            app.folder_tick(Duration::from_secs(20)).is_none(),
            "saved once"
        );

        // A second window on the same session keeps its own panel.
        let mut other = AppState::new();
        other.screen.session = app.screen.session.clone();
        settle(&mut other);
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(app.folder.as_ref().unwrap().collapsed);
        assert!(!other.folder.as_ref().unwrap().collapsed);

        // Each change restarts the delay.
        assert!(app.folder_tick(Duration::from_secs(30)).is_none());
        app.command(Command::ToggleFolderPanel, &layout);
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(app.folder_tick(Duration::from_millis(30_500)).is_none());
        assert!(app.folder_tick(Duration::from_millis(31_400)).is_none());
        assert!(app.folder_tick(Duration::from_millis(31_500)).is_some());

        // Quit saves what is pending without waiting.
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(matches!(
            app.folder_flush(),
            Some(Action::SaveFolderPanel(id, FolderPanel { collapsed: false, .. })) if id == session
        ));
        assert!(app.folder_flush().is_none());

        // Leaving the session saves its pending state and builds no panel
        // for an ordinary session.
        app.command(Command::ToggleFolderPanel, &layout);
        app.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        let save = app.folder_tick(Duration::from_secs(40));
        assert!(
            matches!(&save, Some(Intent::Editor(Action::SaveFolderPanel(id, FolderPanel { collapsed: true, .. }))) if *id == session),
            "{save:?}"
        );
        assert!(app.folder.is_none());
    }

    #[test]
    fn width_rules_follow_the_terminal() {
        // Default: min(30, columns / 4), at least 12.
        assert_eq!(geometry(80, 0, false), Geometry::Open(20));
        assert_eq!(geometry(200, 0, false), Geometry::Open(30));
        assert_eq!(geometry(40, 0, false), Geometry::Open(12));
        // The document keeps at least half.
        assert_eq!(geometry(80, 70, false), Geometry::Open(39));
        assert_eq!(geometry(40, 30, false), Geometry::Open(19));
        assert_eq!(geometry(200, 5, false), Geometry::Open(12));
        // Too narrow for a 20-column document beside the minimum panel.
        assert_eq!(geometry(32, 0, false), Geometry::Hidden);
        assert_eq!(geometry(80, 30, true), Geometry::Collapsed);
        assert_eq!(geometry(20, 30, true), Geometry::Hidden);
    }
}
