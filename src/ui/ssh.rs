//! Geometry and drawing of the SSH pages of Settings.
//!
//! What the pages list is in `crate::app::settings_ui`. A page is a column of
//! lines, one for each [`Row`]; the ones that take keys and clicks are hit
//! targets, and drawing uses the areas of those.

use super::{
    Control, FOCUS_STYLE, LayoutSnapshot, button_style, fit_cells, groups::DIM, tail_cells,
};
use crate::{
    app::settings_ui::{Button, Cell, DOMAIN_INDENT, Draft, Row, RowState, Spot, WIDE},
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

/// The cells that a `[ + ]` or `[ - ]` takes.
const SIGN: u16 = 5;
/// The cells that are kept for a value beside a long name.
const VALUE: u16 = 14;
/// What the row with the Forget button is about.
const REMEMBERED: &str = "Remembered until ede closes: password";

/// The lines of the page that fit into `rows`, from the one that the page is
/// scrolled to.
fn lines(rows: Rect, draft: &Draft) -> impl Iterator<Item = (Rect, Row)> {
    let page = draft.ssh_rows(rows.width);
    let start = draft.ssh_start(&page, rows.height);
    let places = (rows.y..rows.bottom()).map(move |y| Rect::new(rows.x, y, rows.width, 1));
    places.zip(page.into_iter().skip(start))
}

/// The part of `area` from `left` cells on, `width` cells or what there is.
fn part(area: Rect, left: u16, width: u16) -> Rect {
    let left = left.min(area.width);
    Rect::new(area.x + left, area.y, width.min(area.width - left), 1)
}

/// The two columns of a line, `label` being the text of the left one.
fn columns(line: Rect, spot: Spot, label: &str, draft: &Draft) -> (Rect, Rect) {
    let mut column = draft.ssh_column();
    let left = if spot.is_indented() {
        DOMAIN_INDENT
    } else {
        // The marker of the row with the focus.
        1
    };
    let room = line.width.saturating_sub(left);
    if room < WIDE - DOMAIN_INDENT {
        column = column.min(room * 3 / 5);
    }
    // A name of its own length is not cut before the value is.
    let label = label.width() as u16 + 2;
    if !spot.is_indented() && label > column {
        column = label.min(room.saturating_sub(VALUE)).max(column);
    }
    (
        part(line, left, column.saturating_sub(1)),
        part(line, left + column, room),
    )
}

/// Place `buttons` at the right end of a line. Returns what is left of it.
fn place_buttons(line: Rect, buttons: [Button; 2]) -> (Rect, [(Control, Rect); 2]) {
    let mut right = line.right();
    let [first, last] = buttons.map(|button| (button, button.label().width() as u16 + 2));
    let mut place = |(button, width): (Button, u16)| {
        right = right.saturating_sub(width).max(line.x);
        let area = Rect::new(right, line.y, width, 1);
        right = right.saturating_sub(1).max(line.x);
        (Control::SettingsButton(button), area)
    };
    let last = place(last);
    let first = place(first);
    let rest = Rect::new(line.x, line.y, right - line.x, 1);
    (rest, [first, last])
}

impl LayoutSnapshot {
    /// Lay out the page that `draft` shows in `rows`.
    pub(super) fn add_ssh_page(&mut self, rows: Rect, draft: &Draft) {
        let mut buttons = None;
        for (line, row) in lines(rows, draft) {
            match row {
                Row::Spot(spot) => match draft.ssh_row_state(spot) {
                    RowState::Idle => self.add_ssh_row(line, spot, draft),
                    RowState::Confirm => {
                        let ask = [Button::RowDelete, Button::RowCancel];
                        let (rest, placed) = place_buttons(line, ask);
                        let text = part(rest, DOMAIN_INDENT, rest.width);
                        self.add(Control::SettingsSsh(spot), text);
                        self.add_placed(placed);
                    }
                    RowState::Field(edit, commit) => {
                        let (rest, placed) = place_buttons(line, [commit, Button::RowCancel]);
                        let inline = line.width >= WIDE;
                        let rest = if inline { rest } else { line };
                        self.add_ssh_fields(line, rest, spot, edit.cell(), draft);
                        if inline {
                            self.add_placed(placed);
                        } else {
                            buttons = Some([commit, Button::RowCancel]);
                        }
                    }
                },
                Row::Buttons => {
                    if let Some(buttons) = buttons.take() {
                        self.add_placed(place_buttons(line, buttons).1);
                    }
                }
                Row::Heading(_)
                | Row::Note(_)
                | Row::Problem(_)
                | Row::Error(_)
                | Row::Report(_) => {}
            }
        }
    }

    fn add_placed(&mut self, buttons: [(Control, Rect); 2]) {
        for (control, area) in buttons {
            self.add(control, area);
        }
    }

    /// A row without a field or a question.
    fn add_ssh_row(&mut self, line: Rect, spot: Spot, draft: &Draft) {
        if spot.adds() {
            self.add(Control::SettingsSsh(spot), part(line, 0, SIGN));
            return;
        }
        if spot.removes() && draft.ssh_writable() {
            self.add(Control::SettingsSshRemove(spot), part(line, 0, SIGN));
        }
        let area = if spot.is_indented() {
            part(line, DOMAIN_INDENT, line.width)
        } else if spot == Spot::Adopt {
            part(line, 1, draft.ssh_cells(spot).label.width() as u16 + 2)
        } else if spot == Spot::Forget {
            let button = draft.ssh_cells(spot).label.width() as u16 + 2;
            let text = 1 + REMEMBERED.width() as u16 + 2;
            part(line, text.min(line.width.saturating_sub(button)), button)
        } else {
            line
        };
        self.add(Control::SettingsSsh(spot), area);
    }

    /// The field or the two fields of a row. `rest` is the line without its
    /// buttons.
    fn add_ssh_fields(
        &mut self,
        line: Rect,
        rest: Rect,
        spot: Spot,
        cell: Option<Cell>,
        draft: &Draft,
    ) {
        if spot == Spot::AddTarget {
            self.add(
                Control::SettingsField,
                part(rest, DOMAIN_INDENT, rest.width),
            );
            return;
        }
        let (key, value) = columns(line, spot, &draft.ssh_cells(spot).label, draft);
        let value = value.intersection(rest);
        match cell {
            None => self.add(Control::SettingsField, value),
            Some(cell) => {
                for (area, own) in [(key, Cell::Key), (value, Cell::Value)] {
                    let control = if own == cell {
                        Control::SettingsField
                    } else {
                        Control::SettingsSshCell
                    };
                    self.add(control, area);
                }
            }
        }
    }
}

/// Draw the page of `draft` in `rows`, but for its fields and buttons that other
/// pages have too.
pub(super) fn render(
    frame: &mut Frame<'_>,
    focus: Option<Control>,
    draft: &Draft,
    layout: &LayoutSnapshot,
    rows: Rect,
) {
    for (line, row) in lines(rows, draft) {
        let (text, style) = match row {
            Row::Heading(text) => (
                fit_cells(&text, line.width),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Row::Note(text) => (format!(" {text}"), DIM),
            Row::Problem(text) | Row::Error(text) => {
                (format!(" {text}"), Style::new().fg(Color::Red))
            }
            Row::Spot(spot) => {
                draw_spot(frame, focus, line, spot, draft, layout);
                continue;
            }
            Row::Report(text) => (format!(" {text}"), test_style(draft)),
            Row::Buttons => continue,
        };
        frame.render_widget(Paragraph::new(text).style(style), line);
    }
}

/// How the text of a test looks: red when it did not get in.
fn test_style(draft: &Draft) -> Style {
    if draft.ssh_test_failed() {
        Style::new().fg(Color::Red)
    } else {
        Style::new()
    }
}

fn draw_spot(
    frame: &mut Frame<'_>,
    focus: Option<Control>,
    line: Rect,
    spot: Spot,
    draft: &Draft,
    layout: &LayoutSnapshot,
) {
    let cells = draft.ssh_cells(spot);
    let state = draft.ssh_row_state(spot);
    if let RowState::Field(edit, _) = state {
        let cell = edit.cell();
        if cell.is_none() && spot != Spot::AddTarget {
            let (label, _) = columns(line, spot, &cells.label, draft);
            let text = format!(">{}", fit_cells(&cells.label, label.width));
            frame.render_widget(Paragraph::new(text), part(line, 0, label.width + 1));
        }
        let Some(cell) = cell else {
            return;
        };
        let (own, other) = match cell {
            Cell::Key => ("Key", "Value"),
            Cell::Value => ("Value", "Key"),
        };
        // An empty field shows what belongs there.
        if draft.field.is_empty()
            && let Some(area) = layout.target_area(Control::SettingsField)
        {
            frame.render_widget(Paragraph::new(Span::styled(own, DIM)), area);
        }
        if let Some(area) = layout.target_area(Control::SettingsSshCell) {
            let style = Style::new().add_modifier(Modifier::UNDERLINED);
            let text = match draft.ssh_other_cell() {
                "" => Span::styled(other, DIM),
                text => Span::raw(tail_cells(&safe(text), area.width)),
            };
            frame.render_widget(Paragraph::new(text).style(style), area);
        }
        return;
    }
    let focused = |control| focus == Some(control);
    let sign = |sign: char, color, focused| {
        let (open, close) = if focused { ('>', '<') } else { ('[', ']') };
        Paragraph::new(format!("{open} {sign} {close}")).style(button_style(Some(color), focused))
    };
    let remove = Control::SettingsSshRemove(spot);
    if let Some(area) = layout.target_area(remove) {
        frame.render_widget(sign('-', Color::Red, focused(remove)), area);
    }
    let control = Control::SettingsSsh(spot);
    let Some(area) = layout.target_area(control) else {
        return;
    };
    let focused = focused(control);
    let style = if focused {
        FOCUS_STYLE
    } else {
        Style::default()
    };
    if spot.adds() {
        frame.render_widget(sign('+', Color::Green, focused), area);
        return;
    }
    if spot == Spot::Test {
        let first = draft.ssh_test_lines(area.width).into_iter().next();
        let marker = if focused { '>' } else { ' ' };
        let text = format!("{marker}{}", first.unwrap_or_default());
        let style = if focused { style } else { test_style(draft) };
        frame.render_widget(Paragraph::new(text).style(style), area);
        return;
    }
    if spot == Spot::Forget {
        let text = part(line, 1, (area.x - line.x).saturating_sub(2));
        frame.render_widget(Paragraph::new(fit_cells(REMEMBERED, text.width)), text);
    }
    if matches!(spot, Spot::Adopt | Spot::Forget) {
        let (open, close) = if focused { ('>', '<') } else { ('[', ']') };
        let text = format!("{open}{}{close}", cells.label);
        frame.render_widget(Paragraph::new(text).style(style), area);
        return;
    }
    let marker = match (spot.is_indented(), focused) {
        (true, _) => "",
        (false, true) => ">",
        (false, false) => " ",
    };
    if cells.value.is_empty() && !spot.is_indented() {
        let text = format!("{marker}{}", fit_cells(&cells.label, area.width));
        frame.render_widget(Paragraph::new(text).style(style), area);
        return;
    }
    let (label, value) = columns(line, spot, &cells.label, draft);
    // The sign of a row that leads to a page of its own.
    let opens = spot.opens() && state == RowState::Idle;
    let room = area
        .right()
        .saturating_sub(value.x + if opens { 2 } else { 0 });
    let name = fit_cells(&cells.label, label.width);
    let gap = usize::from(value.x - label.x).saturating_sub(name.width());
    let mut text = fit_cells(&cells.value, room);
    if !cells.hint.is_empty() && text.width() + 3 + cells.hint.width() <= usize::from(room) {
        text = format!("{text}   {}", cells.hint);
    }
    let value_style = if cells.dim { DIM } else { Style::new() };
    let content = Line::from(vec![
        Span::raw(format!("{marker}{name}{:gap$}", "")),
        Span::styled(text, value_style),
    ]);
    frame.render_widget(Paragraph::new(content).style(style), area);
    if opens {
        let end = Rect::new(area.right() - 1, area.y, 1, 1);
        frame.render_widget(Paragraph::new("›").style(style), end);
    }
}
