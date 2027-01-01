//! The page of a session on a server that is not connected, in place of a text.

use super::{Control, LayoutSnapshot, button, wrapped_rows};
use crate::{editor::Unconnected, text::safe};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    widgets::{Paragraph, Wrap},
};

/// A part of the page, from the top down.
enum Part {
    Text(String, Style),
    Button,
    Blank,
}

fn parts(page: &Unconnected) -> Vec<Part> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let server = safe(&page.server);
    let mut parts = Vec::new();
    if page.connects {
        let text = format!("Connecting to {server}…");
        parts.push(Part::Text(text, Style::new()));
    } else {
        let text = format!("Not connected to {server}.");
        parts.push(Part::Text(text, Style::new()));
        parts.extend([Part::Blank, Part::Button]);
        let failure = page.failure.iter().filter(|line| !line.trim().is_empty());
        for (at, line) in failure.enumerate() {
            if at == 0 {
                parts.push(Part::Blank);
            }
            let style = Style::new().fg(Color::Red);
            parts.push(Part::Text(safe(line.trim()), style));
        }
    }
    parts.push(Part::Blank);
    parts.push(Part::Text(contents(page), Style::new()));
    if page.has_kept {
        let text = "This Tab has kept edits. Save Copy to This Computer (File menu) writes them \
                    to a file here.";
        parts.extend([Part::Blank, Part::Text(text.into(), dim)]);
    }
    parts
}

/// What waits in the session: `12 Tabs · 2 with kept edits · folder /site`.
fn contents(page: &Unconnected) -> String {
    let mut text = match page.tabs {
        1 => "1 Tab".to_owned(),
        tabs => format!("{tabs} Tabs"),
    };
    if page.kept != 0 {
        text += &format!(" · {} with kept edits", page.kept);
    }
    if let Some(folder) = &page.folder {
        text += &format!(" · folder {}", safe(&folder.to_string_lossy()));
    }
    text
}

/// Where the parts of the page go. When there is no room for all of them, the
/// blanks go first, and then what stands last.
fn places(page: &Unconnected, area: Rect) -> Vec<(Part, Rect)> {
    let mut parts = parts(page);
    let rows = |part: &Part| match part {
        Part::Text(text, _) => wrapped_rows(text, area.width),
        Part::Button | Part::Blank => 1,
    };
    let height = usize::from(area.height);
    let needed = |parts: &[Part]| parts.iter().map(rows).sum::<usize>();
    if needed(&parts) > height {
        parts.retain(|part| !matches!(part, Part::Blank));
    }
    let above = height.saturating_sub(needed(&parts)) / 2;
    let mut y = area.y + above as u16;
    let mut places = Vec::new();
    for part in parts {
        let left = area.bottom().saturating_sub(y);
        let rows = (rows(&part) as u16).min(left);
        if rows == 0 {
            break;
        }
        places.push((part, Rect::new(area.x, y, area.width, rows)));
        y += rows;
    }
    places
}

impl LayoutSnapshot {
    pub(super) fn add_unconnected(&mut self, page: &Unconnected) {
        for (part, area) in places(page, self.content()) {
            if matches!(part, Part::Button) {
                let (control, width) = button(Control::Reconnect);
                let width = width.min(area.width);
                let x = area.x + (area.width - width) / 2;
                self.add(control, Rect::new(x, area.y, width, 1));
            }
        }
    }
}

/// Draw the page. The button is among the targets of the layout.
pub(super) fn render(frame: &mut Frame<'_>, page: &Unconnected, area: Rect) {
    for (part, area) in places(page, area) {
        if let Part::Text(text, style) = part {
            let text = Paragraph::new(text).style(style);
            let text = text.alignment(Alignment::Center).wrap(Wrap { trim: true });
            frame.render_widget(text, area);
        }
    }
}
