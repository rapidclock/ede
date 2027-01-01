//! Geometry and drawing of the group chooser and the rename dialog, and the
//! group colors.

use super::{
    ACCENT_BLUE, Control, HIGHLIGHT_STYLE, LayoutSnapshot, button, button_color, fit_cells,
    folder::render_field, list_start, render_button,
};
use crate::{
    app::{
        AppState,
        groups::{Chooser, Rename},
    },
    command::Command,
    recovery::catalog::groups::COLORS,
    settings::Context,
    text::{grouped, safe},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// The group colors: fixed shades of the 256-color cube that keep bold black
/// text readable on dark and light themes.
const GROUP_COLORS: [u8; COLORS as usize] = [69, 178, 71, 167, 175, 140, 80, 209];
/// The widest name field, without its brackets.
const FIELD_CELLS: u16 = 30;
/// Where the name field's bracket and the line under it start, from the
/// dialog's left border.
const FIELD_LEFT: u16 = 7;
const COLOR_LABEL: &str = "Gets a random color: ";
/// The rename dialog's size, borders included. The shortest window, 8 rows,
/// has room for all but its last blank row.
const RENAME_SIZE: (u16, u16) = (48, 7);
/// The cells of the rename dialog's name field, between its brackets.
const RENAME_CELLS: u16 = 29;
pub(super) const DIM: Style = Style::new().add_modifier(Modifier::DIM);

/// The shade of a group color, given by its index.
pub(super) fn group_color(color: u8) -> Color {
    Color::Indexed(GROUP_COLORS[usize::from(color) % GROUP_COLORS.len()])
}

/// `1 tab`, or `N tabs` with commas from 1,000.
pub(super) fn tab_count(tabs: usize) -> String {
    match tabs {
        1 => "1 tab".to_owned(),
        tabs => format!("{} tabs", grouped(tabs as u64)),
    }
}

/// A group's name on its color, as the chooser and the tab strip show it.
pub(super) fn chip_style(color: u8) -> Style {
    Style::new()
        .fg(Color::Indexed(16))
        .bg(group_color(color))
        .add_modifier(Modifier::BOLD)
}

/// The rows of the chooser below its top border, by their offset from it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rows {
    list: u16,
    list_rows: u16,
    name: u16,
    /// The color line, or the error in its place. In a very short window an
    /// error goes to the bottom border instead.
    color: Option<u16>,
    buttons: u16,
}

impl Rows {
    /// Lay out `count` list rows within `height` rows between the borders.
    ///
    /// The list gives up rows first, down to two; then the blank rows go, then
    /// the color line, and only then the list's second row.
    fn new(height: u16, count: u16) -> Self {
        // The name field and the buttons always have a row.
        let spare = height.saturating_sub(2);
        let least = count.min(2);
        let color = spare > least;
        let left = spare.saturating_sub(least + u16::from(color));
        // In the order they are given: above the name, above the buttons, at
        // the top, at the bottom.
        let blanks = left.min(4);
        let list = u16::from(blanks >= 3);
        let list_rows = (least.min(spare) + left - blanks).min(count);
        let name = list + list_rows + u16::from(blanks >= 1);
        Self {
            list,
            list_rows,
            name,
            color: color.then_some(name + 1),
            buttons: name + 1 + u16::from(color) + u16::from(blanks >= 2),
        }
    }

    /// The rows the dialog needs between its borders to show all of `count`.
    fn needed(count: u16) -> u16 {
        count.saturating_add(7)
    }
}

/// How many rows the chooser's list has, with **+ New Group**.
fn count(dialog: &Chooser) -> u16 {
    u16::try_from(dialog.rows.len() + 1).unwrap_or(u16::MAX)
}

impl LayoutSnapshot {
    /// 56 cells wide and as tall as the chooser's rows need, within the window.
    pub(super) fn group_chooser_rect(&self, dialog: &Chooser) -> Rect {
        // The window keeps two cells and one row around it.
        self.overlay_rect(60, Rows::needed(count(dialog)).saturating_add(4))
    }

    pub(super) fn add_group_chooser(&mut self, overlay: Rect, dialog: &Chooser) {
        let rows = Rows::new(overlay.height - 2, count(dialog));
        let top = overlay.y + 1;
        let list = Rect::new(
            overlay.x + 1,
            top + rows.list,
            overlay.width - 2,
            rows.list_rows,
        );
        self.list_rows = rows.list_rows;
        self.add(Control::GroupList, list);
        let groups = dialog.rows.iter().map(|id| Control::GroupRow(*id));
        for (line, control) in groups
            .chain([Control::GroupNew])
            .skip(list_start(dialog.highlight, rows.list_rows))
            .take(usize::from(rows.list_rows))
            .enumerate()
        {
            let y = list.y + line as u16;
            self.add(control, Rect::new(list.x, y, list.width, 1));
        }
        let cells = FIELD_CELLS.min(overlay.width.saturating_sub(FIELD_LEFT + 4));
        self.add(
            Control::GroupName,
            Rect::new(overlay.x + FIELD_LEFT, top + rows.name, cells + 2, 1),
        );
        self.add_cancel_and(Control::GroupAdd, top + rows.buttons, overlay);
    }

    /// **Cancel** at the left end of the row at `y`, and `submit` two cells
    /// before its right end.
    fn add_cancel_and(&mut self, submit: Control, y: u16, overlay: Rect) {
        let (_, width) = button(Control::PathCancel);
        self.add(Control::PathCancel, Rect::new(overlay.x + 1, y, width, 1));
        let (_, width) = button(submit);
        self.add(submit, Rect::new(overlay.right() - 3 - width, y, width, 1));
    }

    pub(super) fn group_rename_rect(&self) -> Rect {
        // The window keeps two cells and one row around it.
        let (width, height) = RENAME_SIZE;
        self.overlay_rect(width + 4, height + 2)
    }

    /// The name field on the second row, the error's row under it, and then
    /// the buttons.
    pub(super) fn add_group_rename(&mut self, overlay: Rect) {
        let cells = RENAME_CELLS.min(overlay.width.saturating_sub(FIELD_LEFT + 4));
        self.add(
            Control::PathField,
            Rect::new(overlay.x + FIELD_LEFT + 1, overlay.y + 2, cells, 1),
        );
        self.add_cancel_and(Control::PathSubmit, overlay.y + 4, overlay);
    }
}

/// Draw the chooser over a cleared `overlay`.
pub(super) fn render(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    overlay: Rect,
    dialog: &Chooser,
) {
    let rows = Rows::new(overlay.height - 2, count(dialog));
    let error = app.field_error.as_deref().map(safe);
    let mut block = Block::default()
        .title(title(app, dialog, overlay.width - 2))
        .borders(Borders::ALL)
        .border_style(Style::new().fg(ACCENT_BLUE));
    block = match &error {
        Some(error) if rows.color.is_none() => block.title_bottom(Line::styled(
            format!(" {} ", fit_cells(error, overlay.width - 4)),
            Style::new().fg(Color::Red),
        )),
        _ => {
            let map = &app.settings.applied.map;
            let hint = |command| {
                let key = map.portable_hint(Context::Dialog, command);
                key.replace("Escape", "Esc")
            };
            block.title_bottom(format!(
                " {} to add · {} to cancel ",
                hint(Command::Activate),
                hint(Command::Cancel)
            ))
        }
    };
    frame.render_widget(block, overlay);

    let highlighted = |row: usize| row == dialog.highlight;
    for (row, &id) in dialog.rows.iter().enumerate() {
        if let Some(area) = layout.target_area(Control::GroupRow(id)) {
            render_group(frame, app, id, highlighted(row), area);
        }
    }
    if let Some(area) = layout.target_area(Control::GroupNew) {
        let (marker, style) = if highlighted(dialog.rows.len()) {
            (">", HIGHLIGHT_STYLE)
        } else {
            (" ", Style::new().fg(Color::Green))
        };
        let label = format!(" {marker} + New Group");
        frame.render_widget(Paragraph::new(label).style(style), area);
    }

    let active = app.group_name_focused();
    if let Some(area) = layout.target_area(Control::GroupName) {
        frame.render_widget("Name", Rect::new(overlay.x + 2, area.y, 4, 1));
        render_name(frame, &dialog.name, active, area);
    }
    if let Some(line) = rows.color {
        let y = overlay.y + 1 + line;
        match &error {
            Some(error) => render_error(frame, error, y, overlay),
            None => render_color(frame, dialog, active, y, overlay),
        }
    }
    render_buttons(frame, app, layout, [Control::PathCancel, Control::GroupAdd]);
}

fn render_buttons(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    buttons: [Control; 2],
) {
    for control in buttons {
        if let Some(area) = layout.target_area(control) {
            render_button(
                frame,
                control.label(),
                button_color(app, control),
                app.focus == Some(control),
                area,
            );
        }
    }
}

/// Draw the rename dialog over a cleared `overlay`.
pub(super) fn render_rename(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    overlay: Rect,
    dialog: &Rename,
) {
    let block = Block::default()
        .title(" Rename group ")
        .borders(Borders::ALL)
        .border_style(Style::new().fg(ACCENT_BLUE));
    frame.render_widget(block, overlay);
    if let Some(area) = layout.target_area(Control::PathField) {
        frame.render_widget("Name [", Rect::new(overlay.x + 2, area.y, 6, 1));
        let filler = "_".repeat(usize::from(area.width));
        frame.render_widget(
            format!("{filler}]"),
            Rect {
                width: area.width + 1,
                ..area
            },
        );
        render_field(frame, &dialog.field, app.rename_field_focused(), area);
        if let Some(error) = &app.field_error {
            render_error(frame, &safe(error), area.y + 1, overlay);
        }
    }
    render_buttons(
        frame,
        app,
        layout,
        [Control::PathCancel, Control::PathSubmit],
    );
}

/// ` Add NAME to a group `, the name clipped to fit in `cells`.
fn title(app: &AppState, dialog: &Chooser, cells: u16) -> String {
    let label = match dialog.tabs[..] {
        [id] => app.screen.tabs.iter().find(|tab| tab.id == id),
        _ => None,
    };
    match label {
        Some(tab) => {
            let around = " Add  to a group ".width() as u16;
            let name = fit_cells(&safe(&tab.label), cells.saturating_sub(around));
            format!(" Add {name} to a group ")
        }
        None => format!(" Add {} to a group ", tab_count(dialog.tabs.len())),
    }
}

/// One group: its chip, and at the right end how many tabs it has.
fn render_group(
    frame: &mut Frame<'_>,
    app: &AppState,
    id: crate::recovery::Id,
    highlighted: bool,
    area: Rect,
) {
    let Some(group) = app.screen.groups.iter().find(|group| group.id == id) else {
        return;
    };
    let (marker, bar, dim) = if highlighted {
        (">", HIGHLIGHT_STYLE, HIGHLIGHT_STYLE)
    } else {
        (" ", Style::new(), DIM)
    };
    frame.render_widget(Paragraph::new(format!(" {marker}")).style(bar), area);
    let count = tab_count(group.tabs);
    let width = count.width() as u16;
    let x = area.right().saturating_sub(width + 2);
    frame.render_widget(
        Paragraph::new(count).style(dim),
        Rect::new(x, area.y, width, 1),
    );
    let left = area.x + 3;
    let cells = x.saturating_sub(left + 1);
    render_chip(
        frame,
        &group.name,
        chip_style(group.color),
        left,
        area.y,
        cells,
    );
}

/// A name with a blank on each side, in at most `cells` cells.
fn render_chip(frame: &mut Frame<'_>, name: &str, style: Style, x: u16, y: u16, cells: u16) {
    let label = format!(" {} ", fit_cells(&safe(name), cells.saturating_sub(2)));
    let area = Rect::new(x, y, (label.width() as u16).min(cells), 1);
    frame.render_widget(Paragraph::new(label).style(style), area);
}

/// The bracketed name field, showing the end of a name that does not fit.
fn render_name(frame: &mut Frame<'_>, name: &str, active: bool, area: Rect) {
    let name = safe(name);
    let cells = area.width - 2;
    let width = name.width();
    // The caret needs a cell after the name.
    let hidden = width.saturating_sub(usize::from(cells) - 1);
    let shown = (width - hidden) as u16;
    let style = if active { Style::new() } else { DIM };
    let blank = "_".repeat(usize::from(cells));
    frame.render_widget(Paragraph::new(format!("[{blank}]")).style(style), area);
    frame.render_widget(
        Paragraph::new(name).style(style).scroll((0, hidden as u16)),
        Rect::new(area.x + 1, area.y, shown, 1),
    );
    if active {
        frame.set_cursor_position((area.x + 1 + shown, area.y));
    }
}

/// Which color a new group gets, on the name it will have.
fn render_color(frame: &mut Frame<'_>, dialog: &Chooser, active: bool, y: u16, overlay: Rect) {
    let dim = if active { Style::new() } else { DIM };
    let x = overlay.x + FIELD_LEFT;
    let width = COLOR_LABEL.width() as u16;
    frame.render_widget(
        Paragraph::new(COLOR_LABEL).style(dim),
        Rect::new(x, y, width, 1),
    );
    let name = match dialog.name.trim() {
        "" => "New Group",
        name => name,
    };
    let left = x + width;
    let cells = (overlay.right() - 2).saturating_sub(left);
    let style = chip_style(dialog.color).patch(dim);
    render_chip(frame, name, style, left, y, cells);
}

/// An error under the field, starting further left when it needs the room.
fn render_error(frame: &mut Frame<'_>, error: &str, y: u16, overlay: Rect) {
    let error = fit_cells(error, overlay.width - 2);
    let width = error.width() as u16;
    let x = (overlay.x + FIELD_LEFT).min(overlay.right() - 1 - width);
    frame.render_widget(
        Paragraph::new(error).style(Style::new().fg(Color::Red)),
        Rect::new(x, y, width, 1),
    );
}
