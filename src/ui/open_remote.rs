//! Geometry and drawing of Open Remote's first step: the list of servers and
//! the field for an address.

use super::{
    Control, LayoutSnapshot, PICKER_ERROR_STYLE, PICKER_RULED_HEIGHT, button, dialog_buttons,
    fit_cells, fit_rows, groups::DIM, render_text_field, wrapped_rows,
};
use crate::{
    app::{
        AppState,
        open_remote::{Dialog, is_http},
    },
    ssh::address::Kind,
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    widgets::{Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

const ADDRESS: &str = "Address ";
/// Blank cells between two columns of the list.
const GAP: u16 = 3;

/// What the first line says while there is nothing else to say.
const HELP: &str = "Pick an SSH server, or type an ssh:// or http(s):// address below";
const NO_SERVERS: &str = "No SSH servers yet. Add one in Settings > SSH, or type an address below.";
const READING: &str = "Reading ~/.ssh/config…";

/// The blank cells inside the left and right edges of a box. There are none in
/// a box that needs every cell for its buttons.
pub(super) fn padding(overlay: Rect) -> u16 {
    u16::from(overlay.width > 40)
}

/// The columns inside the edges and the padding.
pub(super) fn padded(overlay: Rect, y: u16) -> Rect {
    let edge = 1 + padding(overlay);
    Rect::new(overlay.x + edge, y, overlay.width - 2 * edge, 1)
}

/// The most rows for the message, which moves the list down.
const MESSAGE_ROWS: u16 = 3;

/// The rows of the message and of the list. `ssh` can have a lot to say about
/// a login, and the reason stands at the end.
fn rows(app: &AppState, overlay: Rect) -> (u16, u16) {
    // Rows: border, message, list, [rule], Address, buttons, border.
    let is_ruled = overlay.height >= PICKER_RULED_HEIGHT;
    let rows = overlay.height.saturating_sub(4 + u16::from(is_ruled));
    let error = app.field_error.as_ref().map_or(1, |error| {
        wrapped_rows(&safe(error), padded(overlay, 0).width) as u16
    });
    // One row at least is for the list.
    let message = error
        .clamp(1, MESSAGE_ROWS)
        .min(rows.saturating_sub(1).max(1));
    (message, rows.saturating_sub(message))
}

impl LayoutSnapshot {
    pub(super) fn add_open_remote(&mut self, app: &AppState, overlay: Rect, dialog: &Dialog) {
        let is_ruled = overlay.height >= PICKER_RULED_HEIGHT;
        let (message, rows) = rows(app, overlay);
        self.list_rows = rows;
        let list = Rect::new(
            overlay.x + 1,
            overlay.y + 1 + message,
            overlay.width - 2,
            rows,
        );
        let bottom = overlay.bottom() - 2;
        self.picker_rule = is_ruled.then_some(bottom - 2);
        if !dialog.rows.is_empty() {
            self.add(Control::ServerList, list);
        }
        let start = dialog.list_start(rows);
        for (line, row) in (start..dialog.rows.len())
            .take(usize::from(rows))
            .enumerate()
        {
            let y = list.y + line as u16;
            self.add(Control::ServerRow(row), Rect::new(list.x, y, list.width, 1));
        }
        let inner = padded(overlay, bottom - 1);
        let label = ADDRESS.width() as u16;
        self.add(
            Control::PathField,
            Rect::new(inner.x + label, inner.y, inner.width - label, 1),
        );
        let group = [button(Control::PickerOpen), button(Control::PathCancel)];
        let (buttons, _) = dialog_buttons(inner, bottom, None, &group);
        for (control, area) in buttons {
            self.add(control, area);
        }
    }
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    dialog: &Dialog,
    overlay: Rect,
) {
    let (message, _) = rows(app, overlay);
    let inner = padded(overlay, overlay.y + 1);
    let edges = Rect::new(overlay.x + 1, inner.y, overlay.width - 2, 1);
    let (text, style) = if let Some(error) = &app.field_error {
        (safe(error), PICKER_ERROR_STYLE)
    } else if let Some(name) = dialog.connecting() {
        (format!("Connecting to {}…", safe(name)), Style::new())
    } else {
        (HELP.into(), DIM)
    };
    render_message(frame, &text, style, inner, message);
    if dialog.rows.is_empty() {
        let text = if dialog.is_read { NO_SERVERS } else { READING };
        let row = Rect {
            y: inner.y + message,
            ..inner
        };
        frame.render_widget(Paragraph::new(fit_cells(text, inner.width)).style(DIM), row);
    }
    if let Some(rule) = layout.picker_rule {
        let line = "─".repeat(usize::from(edges.width));
        frame.render_widget(Paragraph::new(line), Rect { y: rule, ..edges });
    }
    if let Some(area) = layout.target_area(Control::PathField) {
        let label = Rect::new(inner.x, area.y, area.x - inner.x, 1);
        frame.render_widget(Paragraph::new(ADDRESS), label);
        let focused = app.focus == Some(Control::PathField);
        render_text_field(frame, &dialog.address, focused, area, |_, _| Style::new());
        if is_http(dialog.address.text.trim()) {
            let left = layout.target_area(Control::PickerOpen);
            let width = left.map_or(0, |button| button.x.saturating_sub(inner.x + 1));
            let below = Rect::new(inner.x, area.y + 1, width, 1);
            frame.render_widget(Paragraph::new("Opens read-only.").style(DIM), below);
        }
    }
}

/// Draw a message from the row `first` on, in at most `rows` rows.
pub(super) fn render_message(
    frame: &mut Frame<'_>,
    text: &str,
    style: Style,
    first: Rect,
    rows: u16,
) {
    let text = if rows > 1 {
        fit_rows(text, first.width, rows)
    } else {
        fit_cells(text, first.width)
    };
    let message = Paragraph::new(text).wrap(Wrap { trim: false });
    frame.render_widget(
        message.style(style),
        Rect {
            height: rows,
            ..first
        },
    );
}

/// One line of the list: the name, the address, and where the server is from.
pub(super) fn row_text(dialog: &Dialog, index: usize, area: Rect) -> Option<String> {
    let row = dialog.rows.get(index)?;
    let pad = padding(Rect {
        width: area.width + 2,
        ..area
    });
    // The marker and the padding on both sides.
    let width = area.width.saturating_sub(2 + 2 * pad);
    let kind = match row.kind {
        Kind::Target => "ede target",
        Kind::Host | Kind::Other => "ssh config",
    };
    let kind_width = kind.width() as u16;
    let names = dialog.rows.iter().map(|row| safe(&row.name).width() as u16);
    let name_width = names.max().unwrap_or(0).min(width / 3);
    let rest = width.saturating_sub(name_width + kind_width + 2 * GAP);
    let fill = |text: &str, cells: u16| {
        let text = fit_cells(&safe(text), cells);
        let blank = usize::from(cells).saturating_sub(text.width());
        text + &" ".repeat(blank)
    };
    let gap = " ".repeat(usize::from(GAP));
    let marker = if index == dialog.highlight { ">" } else { " " };
    Some(format!(
        "{}{marker} {}{gap}{}{gap}{kind}",
        " ".repeat(usize::from(pad)),
        fill(&row.name, name_width),
        fill(&row.address, rest),
    ))
}
