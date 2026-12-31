//! Geometry and drawing of the folder session side panel and Folder Options.
//!
//! The panel takes columns from the left of the content rectangle, between
//! the two workspace rules: the panel itself, then a one-column divider and
//! a blank column. A collapsed panel leaves a one-column strip and the blank
//! column. Either way a two-cell orange tab at the middle row collapses or
//! reopens the panel: open, a blank in the panel's last column then `‹` on
//! the divider; collapsed, a blank on the strip then `›` in the blank
//! column. [`FolderLayout::left`] is the number of columns taken, so
//! [`LayoutSnapshot::content`] and everything derived from it (document
//! size, caret, pointer hits, drag autoscroll, Find placement) use the
//! reduced rectangle.

use super::{
    ACCENT_BLUE, ACCENT_ORANGE, Control, FOCUS_STYLE, LayoutSnapshot, STATUS_BAR_STYLE, fit_cells,
};
use crate::{
    app::{
        AppState,
        folder::{
            Geometry, Menu, Panel, geometry,
            name::NameField,
            tree::{Kind, Mark, RowKind},
        },
    },
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// Context menu items, in [`Control::FolderMenuItem`] order.
pub(crate) const MENU_LABELS: [&str; 5] = ["New File", "New Folder", "Rename", "Delete", "Refresh"];
/// Labels of the action row, in [`Control::FolderAction`] order.
pub(crate) const ACTION_LABELS: [&str; 4] = ["+File", "+Dir", "Ren", "Del"];
/// Header buttons, right-aligned. Collapse is the divider's tab instead.
const HEADER_BUTTONS: [(Control, &str); 1] = [(Control::FolderOptions, "⚙")];

/// The reopen tab: two cells at the middle row of the collapsed `strip`,
/// the second in the blank column after it.
fn expand_rect(strip: Rect) -> Rect {
    Rect::new(strip.x, strip.y + strip.height / 2, 2, 1)
}

/// The collapse tab: two cells at the middle row of `divider`, the first in
/// the panel's last column, the second (the arrow) on the divider.
fn collapse_rect(divider: Rect) -> Rect {
    Rect::new(divider.x - 1, divider.y + divider.height / 2, 2, 1)
}

/// The tab's look: a bold arrow in orange cells, reverse video when focused.
fn tab_style(focused: bool) -> Style {
    let style = Style::default()
        .fg(Color::Indexed(16))
        .bg(ACCENT_ORANGE)
        .add_modifier(Modifier::BOLD);
    if focused {
        style.add_modifier(Modifier::REVERSED)
    } else {
        style
    }
}

/// The side panel's place in one frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FolderLayout {
    /// The panel's cells, or the collapsed strip.
    pub(crate) panel: Rect,
    /// The tree rows; empty when collapsed.
    pub(crate) tree: Rect,
    /// The divider column of an open panel.
    pub(crate) divider: Option<Rect>,
    /// Whether the panel is collapsed to its strip.
    pub(crate) collapsed: bool,
    /// Columns taken from the left of the content rectangle.
    pub(crate) left: u16,
}

/// Where the panel goes for the given workspace rows, or `None` when it is
/// hidden for display.
pub(crate) fn place(area: Rect, top: u16, bottom: u16, panel: &Panel) -> Option<FolderLayout> {
    let height = bottom.saturating_sub(top);
    if height == 0 {
        return None;
    }
    match geometry(area.width, panel.width, panel.collapsed) {
        Geometry::Hidden => None,
        Geometry::Collapsed => Some(FolderLayout {
            panel: Rect::new(area.x, top, 1, height),
            tree: Rect::new(area.x, top, 0, 0),
            divider: None,
            collapsed: true,
            // The strip, then a blank column before the document.
            left: 2,
        }),
        Geometry::Open(width) => {
            let header = 1 + u16::from(panel.show_buttons);
            let tree_top = (top + header).min(bottom);
            Some(FolderLayout {
                panel: Rect::new(area.x, top, width, height),
                tree: Rect::new(area.x, tree_top, width, bottom - tree_top),
                divider: Some(Rect::new(area.x + width, top, 1, height)),
                collapsed: false,
                left: width + crate::app::folder::GUTTER,
            })
        }
    }
}

impl LayoutSnapshot {
    /// Add the panel's targets. Later targets are on top, so rows and
    /// buttons win over the tree area behind them.
    pub(super) fn add_folder_targets(&mut self, panel: &Panel) {
        let Some(folder) = self.folder else {
            return;
        };
        if folder.collapsed {
            self.add(Control::FolderExpand, folder.panel);
            self.add(Control::FolderExpand, expand_rect(folder.panel));
            return;
        }
        let area = folder.panel;
        // Right-aligned, but added left to right so Tab visits them in order.
        let mut right = area.right();
        let mut header = Vec::new();
        for (control, label) in HEADER_BUTTONS.iter().rev() {
            let width = label.width() as u16 + 2;
            if right < area.x + width {
                break;
            }
            right -= width;
            header.push((*control, Rect::new(right, area.y, width, 1)));
            right = right.saturating_sub(1);
        }
        for (control, rect) in header.into_iter().rev() {
            self.add(control, rect);
        }
        if panel.show_buttons && area.height > 1 {
            let mut x = area.x;
            for (index, label) in ACTION_LABELS.iter().enumerate() {
                let width = label.width() as u16 + 2;
                if x + width > area.right() {
                    break;
                }
                self.add(
                    Control::FolderAction(index as u8),
                    Rect::new(x, area.y + 1, width, 1),
                );
                x += width + 1;
            }
        }
        self.add(Control::FolderTree, folder.tree);
        if panel.root_message().is_some() {
            // The missing-folder message replaces the rows; Retry is below it.
            let retry = Rect::new(folder.tree.x, folder.tree.y + 1, 7, 1);
            if folder.tree.height > 1 && folder.tree.width >= retry.width {
                self.add(Control::FolderRetry, retry);
            }
            self.add_divider(folder.divider);
            return;
        }
        let rows = panel.tree.rows().len();
        for offset in 0..folder.tree.height {
            let index = panel.top + usize::from(offset);
            if index >= rows {
                break;
            }
            self.add(
                Control::FolderRow(index),
                Rect::new(folder.tree.x, folder.tree.y + offset, folder.tree.width, 1),
            );
        }
        if let Some(rect) = name_field(panel, folder.tree) {
            self.add(Control::FolderName, rect);
        }
        self.add_divider(folder.divider);
    }

    /// The divider's resize targets above and below its tab, then the tab,
    /// added last so it is on top of the tree row it overlaps. The tab's
    /// cells are click-only.
    fn add_divider(&mut self, divider: Option<Rect>) {
        let Some(divider) = divider else {
            return;
        };
        let tab = collapse_rect(divider);
        let above = Rect::new(divider.x, divider.y, 1, tab.y - divider.y);
        let below = Rect::new(divider.x, tab.y + 1, 1, divider.bottom() - tab.y - 1);
        for part in [above, below] {
            if part.height > 0 {
                self.add(Control::FolderDivider, part);
            }
        }
        self.add(Control::FolderCollapse, tab);
    }

    /// The next panel control for Tab inside the panel: Folder Options,
    /// the collapse tab, the action row, Retry, then the tree. The order is
    /// fixed here because the collapse tab is added last, to be on top.
    pub(crate) fn next_folder(&self, current: Option<Control>, backwards: bool) -> Option<Control> {
        let order: Vec<Control> = [Control::FolderOptions, Control::FolderCollapse]
            .into_iter()
            .chain((0..ACTION_LABELS.len() as u8).map(Control::FolderAction))
            .chain([Control::FolderRetry, Control::FolderTree])
            .filter(|control| self.contains(*control))
            .collect();
        let count = order.len();
        if count == 0 {
            return Some(Control::FolderTree);
        }
        let next = match order.iter().position(|control| Some(*control) == current) {
            None if backwards => count - 1,
            None => 0,
            Some(index) if backwards => (index + count - 1) % count,
            Some(index) => (index + 1) % count,
        };
        Some(order[next])
    }
}

/// Columns of the context menu: the longest label, a space either side,
/// and the border.
const MENU_WIDTH: u16 = 14;
/// Rows of the context menu: five items and the border.
const MENU_HEIGHT: u16 = MENU_LABELS.len() as u16 + 2;

/// Where the context menu goes: its corner at the anchor, shifted left or up
/// so it fits inside `area`.
pub(crate) fn menu_rect(area: Rect, menu: &Menu) -> Rect {
    let width = MENU_WIDTH.min(area.width);
    let height = MENU_HEIGHT.min(area.height);
    let (x, y) = menu.anchor;
    let x = x.clamp(area.x, area.right() - width);
    // The window can have become shorter since the menu opened.
    let y = y.clamp(area.y, area.bottom() - 1);
    let y = if y + height > area.bottom() {
        // Open upward from the anchor when there is no room below.
        y.saturating_sub(height).max(area.y)
    } else {
        y
    };
    Rect::new(x, y, width, height)
}

/// The cells of the inline name field, when its row is visible.
fn name_field(panel: &Panel, tree: Rect) -> Option<Rect> {
    panel.edit.as_ref()?;
    let index = panel.tree.draft_index()?;
    let offset = index.checked_sub(panel.top)?;
    if offset >= usize::from(tree.height) {
        return None;
    }
    let depth = panel.tree.rows()[index].depth;
    let indent = (usize::from(crate::app::folder::row_indent(depth, tree.width)) + 2)
        .min(usize::from(tree.width)) as u16;
    (tree.width > indent).then(|| {
        Rect::new(
            tree.x + indent,
            tree.y + offset as u16,
            tree.width - indent,
            1,
        )
    })
}

/// Draw the context menu items inside its bordered overlay.
pub(super) fn render_menu(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    menu: &Menu,
) {
    for (index, label) in MENU_LABELS.iter().enumerate() {
        let control = Control::FolderMenuItem(index as u8);
        let Some(rect) = layout.target_area(control) else {
            continue;
        };
        let mut style = Style::default().fg(MENU_COLORS[index]);
        if !menu.enabled(index as u8) {
            style = Style::default().add_modifier(Modifier::DIM);
        } else if app.focus == Some(control) {
            style = style.add_modifier(Modifier::REVERSED);
        }
        frame.render_widget(
            Paragraph::new(fit_cells(&format!(" {label}"), rect.width)).style(style),
            rect,
        );
    }
}

/// The selected row while the panel does not have focus: white (231) on
/// dark grey (240), about 7:1, whatever the terminal's palette.
pub(crate) const UNFOCUSED_SELECTION: Style =
    Style::new().fg(Color::Indexed(231)).bg(Color::Indexed(240));

/// Role colors of the context menu items and action buttons: create, create,
/// change, destroy, neutral.
const MENU_COLORS: [Color; 5] = [
    Color::Green,
    Color::Green,
    ACCENT_ORANGE,
    Color::Red,
    Color::Reset,
];

/// Draw the panel, its divider or the collapsed strip.
pub(super) fn render(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot) {
    let (Some(folder), Some(panel)) = (layout.folder, app.folder.as_ref()) else {
        return;
    };
    if folder.collapsed {
        frame.render_widget(
            Block::new().borders(Borders::LEFT).style(STATUS_BAR_STYLE),
            folder.panel,
        );
        // The whole strip reopens the panel; the tab shows where. The arrow
        // is in the outer cell: iTerm2 paints the left margin in column 0's
        // background, so an arrow on the strip would look off-centre there.
        frame.render_widget(
            Paragraph::new(" ›").style(tab_style(app.focus == Some(Control::FolderExpand))),
            expand_rect(folder.panel),
        );
        return;
    }
    render_open(frame, app, layout, folder, panel);
    // The collapse tab last, over the end of any tree row under it.
    if let Some(divider) = folder.divider {
        frame.render_widget(
            Paragraph::new(" ‹").style(tab_style(app.focus == Some(Control::FolderCollapse))),
            collapse_rect(divider),
        );
    }
}

/// What stands above the tree, in `cells` cells. A long name gives way to the
/// word that says how the connection stands.
fn heading(app: &AppState, panel: &Panel, cells: u16) -> String {
    let session = app.screen.session.as_ref();
    match session.filter(|_| panel.is_on_server()) {
        Some(session) => super::session_standing(app, session, cells, cells),
        None => fit_cells(&safe(&panel.name), cells),
    }
}

/// Draw an open panel: divider, header, action row and tree.
fn render_open(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    folder: FolderLayout,
    panel: &Panel,
) {
    if let Some(divider) = folder.divider {
        frame.render_widget(
            Block::new().borders(Borders::LEFT).style(STATUS_BAR_STYLE),
            divider,
        );
    }
    let area = folder.panel;
    // Header: the folder's name or, for one of a server, the session's name
    // with how the connection stands. Then the right-aligned buttons.
    let buttons = HEADER_BUTTONS
        .iter()
        .filter_map(|(control, _)| layout.target_area(*control))
        .map(|rect| rect.x)
        .min()
        .unwrap_or(area.right());
    let name_cells = buttons.saturating_sub(area.x + 1);
    frame.render_widget(
        Paragraph::new(heading(app, panel, name_cells))
            .style(Style::default().add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, name_cells, 1),
    );
    for (control, label) in HEADER_BUTTONS {
        if let Some(rect) = layout.target_area(control) {
            frame.render_widget(
                Paragraph::new(bracket(label, app.focus == Some(control)))
                    .style(focus_style(app.focus == Some(control))),
                rect,
            );
        }
    }
    // Role colors: create, create, change, destroy.
    for (index, label) in ACTION_LABELS.iter().enumerate() {
        let control = Control::FolderAction(index as u8);
        if let Some(rect) = layout.target_area(control) {
            let focused = app.focus == Some(control);
            let style = if focused {
                FOCUS_STYLE
            } else {
                Style::default().fg(MENU_COLORS[index])
            };
            frame.render_widget(Paragraph::new(bracket(label, focused)).style(style), rect);
        }
    }
    if let Some(message) = panel.root_message() {
        let tree = folder.tree;
        if tree.height > 0 {
            frame.render_widget(
                Paragraph::new(fit_cells(&message, tree.width))
                    .style(Style::default().fg(Color::Red)),
                Rect::new(tree.x, tree.y, tree.width, 1),
            );
        }
        if let Some(rect) = layout.target_area(Control::FolderRetry) {
            let focused = app.focus == Some(Control::FolderRetry);
            frame.render_widget(
                Paragraph::new(bracket("Retry", focused)).style(focus_style(focused)),
                rect,
            );
        }
        return;
    }
    let focused = app.focus == Some(Control::FolderTree);
    let rows = panel.tree.rows();
    for offset in 0..folder.tree.height {
        let index = panel.top + usize::from(offset);
        let Some(row) = rows.get(index) else {
            break;
        };
        let y = folder.tree.y + offset;
        let indent = crate::app::folder::row_indent(row.depth, area.width);
        let x = area.x + indent;
        let cells = area.width - indent;
        let selected = index == panel.cursor;
        match &row.kind {
            RowKind::Entry {
                kind,
                expanded,
                mark,
                ..
            } => {
                let (indicator, mut color, mut name) = match kind {
                    Kind::Folder => (
                        if *expanded { "v" } else { ">" },
                        ACCENT_ORANGE,
                        Style::default().fg(ACCENT_BLUE),
                    ),
                    Kind::File | Kind::Special => ("-", Color::Magenta, Style::default()),
                };
                if let Mark::Problem(_) = mark {
                    color = Color::Red;
                }
                if *mark != Mark::Plain {
                    name = name.add_modifier(Modifier::ITALIC);
                }
                let active = app
                    .screen
                    .path
                    .as_deref()
                    .is_some_and(|path| panel.shows(index, path));
                let name = if active {
                    name.add_modifier(Modifier::BOLD)
                } else {
                    name
                };
                if cells > 0 {
                    frame.render_widget(
                        Paragraph::new(indicator).style(Style::default().fg(color)),
                        Rect::new(x, y, 1, 1),
                    );
                }
                if cells > 2 {
                    // A link's name is followed by a dim ` →`, and a loop by
                    // ` → loop`; the marker carries the meaning where italics
                    // are not rendered, so it is kept when the name is cut.
                    let suffix = match mark {
                        Mark::Plain => "",
                        Mark::Loop => " → loop",
                        Mark::Link | Mark::Problem(_) => " →",
                    };
                    let available = usize::from(cells - 2);
                    let suffix_cells = suffix.width().min(available);
                    let label = if available > suffix_cells {
                        fit_cells(&row.label(), (available - suffix_cells) as u16)
                    } else {
                        String::new()
                    };
                    let label_cells = label.width() as u16;
                    frame.render_widget(
                        Paragraph::new(label).style(name),
                        Rect::new(x + 2, y, label_cells, 1),
                    );
                    if suffix_cells > 0 {
                        frame.render_widget(
                            Paragraph::new(fit_cells(suffix, suffix_cells as u16))
                                .style(Style::default().add_modifier(Modifier::DIM)),
                            Rect::new(x + 2 + label_cells, y, suffix_cells as u16, 1),
                        );
                    }
                }
            }
            RowKind::Draft(kind) => {
                let (indicator, color) = match kind {
                    Kind::Folder => (">", ACCENT_ORANGE),
                    _ => ("-", Color::Magenta),
                };
                if cells > 0 {
                    frame.render_widget(
                        Paragraph::new(indicator).style(Style::default().fg(color)),
                        Rect::new(x, y, 1, 1),
                    );
                }
            }
            RowKind::DraftError(message) => {
                frame.render_widget(
                    Paragraph::new(fit_cells(&safe(message), cells))
                        .style(Style::default().fg(Color::Red)),
                    Rect::new(x, y, cells, 1),
                );
            }
            _ => {
                frame.render_widget(
                    Paragraph::new(fit_cells(&safe(&row.label()), cells))
                        .style(Style::default().add_modifier(Modifier::DIM)),
                    Rect::new(x, y, cells, 1),
                );
            }
        }
        if selected && panel.edit.is_none() {
            // Focused: reverse video. Unfocused: white on a fixed dark grey,
            // which reads on light and dark profiles alike (dim reverse
            // video did not on some).
            let style = if focused {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                UNFOCUSED_SELECTION
            };
            frame
                .buffer_mut()
                .set_style(Rect::new(area.x, y, area.width, 1), style);
        }
    }
    render_name_field(frame, app, layout, panel);
}

/// Draw the inline name field: its text scrolled to keep the caret in
/// view, the selection in reverse video, and the terminal cursor at the
/// caret while it has focus. The field first clears its cells, so nothing
/// of the entry's old name shows past a shorter one. Only the empty cells
/// after the text are underlined, marking the field's extent without
/// hiding an underscore in the name. The field is dim while its request
/// runs.
fn render_name_field(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    panel: &Panel,
) {
    let (Some(edit), Some(rect)) = (&panel.edit, layout.target_area(Control::FolderName)) else {
        return;
    };
    let active = app.folder_naming();
    let mut base = Style::default();
    if !active {
        base = base.add_modifier(Modifier::DIM);
    }
    frame.render_widget(ratatui::widgets::Clear, rect);
    let shown = render_field(frame, &edit.field, active, rect);
    if shown < rect.width {
        frame.buffer_mut().set_style(
            Rect::new(rect.x + shown, rect.y, rect.width - shown, 1),
            base.add_modifier(Modifier::UNDERLINED),
        );
    }
}

/// Draw a field's text over `rect`: dim, or with its selection in reverse
/// video and the caret while it is `active`. Returns the cells it takes; the
/// rest keep what they had.
pub(super) fn render_field(
    frame: &mut Frame<'_>,
    field: &NameField,
    active: bool,
    rect: Rect,
) -> u16 {
    let width = usize::from(rect.width);
    let start = field.scroll(width);
    let selection = field.selection();
    let mut base = Style::default();
    if !active {
        base = base.add_modifier(Modifier::DIM);
    }
    let part = |range: std::ops::Range<usize>| safe(&field.text[range]);
    let spans = vec![
        Span::styled(part(start..selection.start.max(start)), base),
        Span::styled(
            part(selection.start.max(start)..selection.end.max(start)),
            base.add_modifier(Modifier::REVERSED),
        ),
        Span::styled(part(selection.end.max(start)..field.text.len()), base),
    ];
    let shown = part(start..field.text.len()).width().min(width) as u16;
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect {
            width: shown,
            ..rect
        },
    );
    if active {
        let column = part(start..field.caret.max(start)).width() as u16;
        if column < rect.width {
            frame.set_cursor_position((rect.x + column, rect.y));
        }
    }
    shown
}

/// Folder Options: two checkboxes and Close, inside `overlay`.
pub(super) fn render_options(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot) {
    let Some(panel) = app.folder.as_ref() else {
        return;
    };
    for (control, checked, label) in [
        (
            Control::FolderOptionHidden,
            panel.tree.show_hidden(),
            "Show hidden files",
        ),
        (
            Control::FolderOptionButtons,
            panel.show_buttons,
            "Show action buttons",
        ),
    ] {
        if let Some(rect) = layout.target_area(control) {
            let focused = app.focus == Some(control);
            let mark = if checked { "[x]" } else { "[ ]" };
            frame.render_widget(
                Paragraph::new(fit_cells(&format!("{mark} {label}"), rect.width))
                    .style(focus_style(focused)),
                rect,
            );
        }
    }
    if let Some(rect) = layout.target_area(Control::FolderOptionsRefresh) {
        let focused = app.focus == Some(Control::FolderOptionsRefresh);
        frame.render_widget(
            Paragraph::new(bracket("Refresh", focused)).style(focus_style(focused)),
            rect,
        );
    }
    if let Some(rect) = layout.target_area(Control::FolderOptionsClose) {
        let focused = app.focus == Some(Control::FolderOptionsClose);
        frame.render_widget(
            Paragraph::new(bracket("Close", focused)).style(focus_style(focused)),
            rect,
        );
    }
}

/// The `[Label]` or focused `>Label<` button form.
fn bracket(label: &str, focused: bool) -> String {
    if focused {
        format!(">{label}<")
    } else {
        format!("[{label}]")
    }
}

/// Neutral-role buttons: default colors, [`FOCUS_STYLE`] when focused.
fn focus_style(focused: bool) -> Style {
    if focused {
        FOCUS_STYLE
    } else {
        Style::default()
    }
}
