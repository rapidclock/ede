//! Geometry and drawing of the dialogs for the questions of `ssh`.
//!
//! A dialog is drawn over everything else (see [`crate::app::question`]). It
//! has a text, which scrolls when it is longer than the window, and below it
//! the parts that take the answer, which are always on the screen.

use super::{Control, LayoutSnapshot, button_style, clear_box, fit_cells, groups::DIM};
use crate::{
    app::{
        AppState,
        question::{About, Answer, Dialog, Spot},
    },
    ssh::{
        ask::Class,
        connect::{Question, Remember},
        outcome::ChangedKey,
    },
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Paragraph},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The box is this wide where the window has the room, with its border.
const WIDTH: u16 = 72;
/// Cells between two buttons, and between a label and its field.
const GAP: u16 = 2;
/// The cells of `[x] `.
const TICK: u16 = 4;
/// So many lines of the text are worth more than the notes below it.
const ENOUGH_LINES: usize = 3;

/// What the layout of a dialog has besides its targets.
#[derive(Clone, Debug)]
pub(super) struct Place {
    /// Where the text is.
    text: Rect,
    /// How far it scrolls.
    limit: usize,
    /// What stands below it and takes no input.
    notes: Vec<(Rect, String)>,
}

/// A line below the text.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Part {
    Blank,
    Field,
    Tick,
    /// Text that belongs to the parts above it.
    Note(String),
    Buttons,
}

/// Break one line of text into lines of at most `width` cells, between words
/// where possible. Blanks inside a line stay as they are.
fn wrap(line: &str, width: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = line.trim_end();
    while rest.width() > width {
        let mut used = 0;
        let mut end = 0;
        for (at, part) in rest.grapheme_indices(true) {
            used += part.width();
            if used > width && at > 0 {
                break;
            }
            end = at + part.len();
        }
        // A blank right after the last cell is a place to break too.
        let next = rest[end..].chars().next();
        let head = &rest[..end];
        let place = if next.is_some_and(char::is_whitespace) {
            Some(end)
        } else {
            head.rfind(char::is_whitespace)
        };
        let place = place.filter(|place| !rest[..*place].trim().is_empty());
        let (line, more) = rest.split_at(place.unwrap_or(end));
        lines.push(line.trim_end());
        rest = more.trim_start();
    }
    lines.push(rest);
    lines
}

/// The text of a dialog as lines of at most `width` cells.
struct Text {
    lines: Vec<String>,
    width: usize,
}

impl Text {
    /// Add a paragraph, after a blank line. Its own line breaks stay.
    fn paragraph(&mut self, text: &str) {
        self.gap();
        self.lines(text, "");
    }

    fn gap(&mut self) {
        if self.lines.last().is_some_and(|line| !line.is_empty()) {
            self.lines.push(String::new());
        }
    }

    fn lines(&mut self, text: &str, indent: &str) {
        for line in text.trim_end().split('\n') {
            let width = self.width.saturating_sub(indent.len()).max(2);
            let wrapped = wrap(line, width);
            self.lines
                .extend(wrapped.iter().map(|line| format!("{indent}{line}")));
        }
    }

    fn of(about: &About, width: u16) -> Vec<String> {
        let mut text = Self {
            lines: Vec::new(),
            width: usize::from(width),
        };
        match about {
            About::Question(question) => text.question(question),
            About::KeyChanged { changed, .. } => text.key_changed(changed),
        }
        text.lines
    }

    fn question(&mut self, question: &Question) {
        for line in &question.before {
            self.lines(line, "  ");
        }
        if question.again {
            self.lines("ede: that passphrase did not open the key.", "");
        }
        if question.class != Class::NewServer {
            self.paragraph(&question.text);
            return;
        }
        self.paragraph("ssh does not know this server yet. It says:");
        // The last line is the question itself, which the buttons ask.
        let text = question.text.trim_end();
        self.paragraph(text.rsplit_once('\n').map_or(text, |(text, _)| text));
        self.paragraph(
            "Compare the fingerprint with the one the server's administrator gave you. If you \
             accept, ssh saves the key and refuses to connect if it ever changes.",
        );
    }

    fn key_changed(&mut self, changed: &ChangedKey) {
        self.paragraph(&format!(
            "The key that identifies {} is not the one ssh saved earlier, so ssh refused to \
             connect. ede will not try again by itself.",
            changed.host
        ));
        let explanation = "This happens when a server is reinstalled. It also happens when \
                           someone is in between you and the server. Ask the server's \
                           administrator which it is.";
        match &changed.command {
            Some(command) => {
                self.paragraph(&format!(
                    "{explanation} If the new key is right, remove the old one in a terminal and \
                     connect again:"
                ));
                self.gap();
                self.lines(command, "  ");
            }
            None => self.paragraph(&format!(
                "{explanation} If the new key is right, remove the old one from the file in \
                 which ssh keeps the keys of servers, and connect again."
            )),
        }
        if let Some(line) = &changed.offending {
            self.paragraph(&format!("ssh: {line}"));
        }
    }
}

/// The lines below the text.
fn parts(about: &About, width: u16) -> Vec<Part> {
    let mut parts = Vec::new();
    if about.field_label().is_some() {
        parts.extend([Part::Blank, Part::Field]);
    }
    if about.tick_label().is_some() {
        parts.extend([Part::Blank, Part::Tick]);
    }
    let note = match about {
        About::Question(question) => match (question.class, question.remember) {
            (Class::Password, Remember::Offered) => {
                Some(("    ", "Kept in memory only. Never written to disk."))
            }
            (Class::Password, Remember::UnknownServer) => Some((
                "",
                "Not remembered: this target does not check the server's identity \
                 (UserKnownHostsFile=/dev/null).",
            )),
            (Class::Password, Remember::NoLockedMemory) => Some((
                "",
                "Not remembered: this system does not allow locked memory.",
            )),
            (Class::Passphrase, _) => Some((
                "",
                "Tip: ssh-add in a terminal gives the key to ssh-agent, and nothing asks again.",
            )),
            _ => None,
        },
        About::KeyChanged { .. } => None,
    };
    if let Some((indent, note)) = note {
        // The one under the box belongs to it.
        parts.extend(indent.is_empty().then_some(Part::Blank));
        let width = usize::from(width) - indent.len();
        let lines = wrap(note, width).into_iter();
        parts.extend(lines.map(|line| Part::Note(format!("{indent}{line}"))));
    }
    parts.extend([Part::Blank, Part::Buttons]);
    parts
}

fn kind(about: &About) -> (&str, &'static str) {
    match about {
        About::KeyChanged { name, .. } => (name, "Server key changed"),
        About::Question(question) => {
            let kind = match question.class {
                Class::Password => "Password",
                Class::Passphrase => "Key passphrase",
                Class::NewServer => "New server",
                Class::Notice | Class::Confirm | Class::Other => "Question",
            };
            (&question.name, kind)
        }
    }
}

impl LayoutSnapshot {
    /// How many lines the text of the dialog has on the screen, and how far it
    /// scrolls.
    pub(crate) fn question_text(&self) -> (usize, usize) {
        let place = self.question.as_ref();
        place.map_or((0, 0), |place| (place.text.height.into(), place.limit))
    }

    /// Put the dialog over this layout, whose targets are only drawn from now
    /// on.
    pub(super) fn add_question(&mut self, dialog: &Dialog) {
        let under = self.clone();
        self.targets.clear();
        self.under = Some(Box::new(under));
        let widest = self.overlay_rect(WIDTH + 4, u16::MAX);
        // The border, and a blank cell inside it.
        let width = widest.width - 4;
        let lines = Text::of(&dialog.about, width).len();
        let room = usize::from(widest.height) - 2;
        let mut below = parts(&dialog.about, width);
        let mut is_spaced = true;
        if 1 + lines + below.len() > room {
            is_spaced = false;
            below.retain(|part| *part != Part::Blank);
            if below.len() + lines.min(ENOUGH_LINES) > room {
                below.retain(|part| !matches!(part, Part::Note(_)));
            }
        }
        let shown = lines.min(room - below.len());
        let height = u16::from(is_spaced) + (shown + below.len()) as u16 + 2;
        let overlay = Rect {
            y: self.area.y + (self.area.height - height) / 2,
            height,
            ..widest
        };
        self.overlay = Some(overlay);
        let text = Rect::new(
            overlay.x + 2,
            overlay.y + 1 + u16::from(is_spaced),
            width,
            shown as u16,
        );
        let mut notes = Vec::new();
        for (y, part) in (text.bottom()..).zip(below) {
            let line = Rect::new(text.x, y, width, 1);
            match part {
                Part::Blank => {}
                Part::Note(note) => notes.push((line, note)),
                Part::Field => {
                    let label = dialog.about.field_label().unwrap_or_default();
                    let left = label.width() as u16 + GAP;
                    let field = Rect::new(line.x + left, y, width - left, 1);
                    self.add(Control::Question(Spot::Field), field);
                }
                Part::Tick => {
                    let label = dialog.about.tick_label().unwrap_or_default();
                    let cells = (TICK + label.width() as u16).min(width);
                    self.add(
                        Control::Question(Spot::Tick),
                        Rect::new(line.x, y, cells, 1),
                    );
                }
                Part::Buttons => {
                    let mut x = line.x;
                    for answer in dialog.about.buttons().0 {
                        let cells = answer.label().width() as u16 + 2;
                        let control = Control::Question(Spot::Button(*answer));
                        self.add(control, Rect::new(x, y, cells, 1));
                        x += cells + GAP;
                    }
                }
            }
        }
        self.question = Some(Place {
            text,
            limit: lines - shown,
            notes,
        });
    }
}

/// Draw the dialog over what is already drawn.
pub(super) fn render(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    place: &Place,
) {
    let (Some(dialog), Some(overlay)) = (app.question(), layout.overlay) else {
        return;
    };
    clear_box(frame, overlay);
    let (name, kind) = kind(&dialog.about);
    // The name is cut before the kind is.
    let room = overlay
        .width
        .saturating_sub(format!("  SSH:  · {kind} ").width() as u16 + 1);
    let title = format!(" SSH: {} · {kind} ", fit_cells(&safe(name), room));
    frame.render_widget(
        Block::default().borders(Borders::ALL).title(title),
        overlay,
    );
    render_text(frame, dialog, place);
    for (area, note) in &place.notes {
        let note = fit_cells(note, area.width);
        frame.render_widget(Paragraph::new(note).style(DIM), *area);
    }
    for target in &layout.targets {
        let Control::Question(spot) = target.control else {
            continue;
        };
        let is_focused = dialog.focus == spot;
        match spot {
            Spot::Field => render_field(frame, dialog, target.area, is_focused),
            Spot::Tick => {
                let mark = if dialog.is_ticked { "[x]" } else { "[ ]" };
                let label = dialog.about.tick_label().unwrap_or_default();
                let text = fit_cells(&format!("{mark} {label}"), target.area.width);
                let style = if is_focused {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                };
                frame.render_widget(Paragraph::new(text).style(style), target.area);
            }
            Spot::Button(answer) => {
                let label = answer.label();
                let text = if is_focused {
                    format!(">{label}<")
                } else {
                    format!("[{label}]")
                };
                let color = (answer == Answer::Accept).then_some(Color::Green);
                let style = button_style(color, is_focused);
                frame.render_widget(Paragraph::new(text).style(style), target.area);
            }
        }
    }
}

/// Draw the lines of the text that are scrolled to, with a mark where there are
/// more.
fn render_text(frame: &mut Frame<'_>, dialog: &Dialog, place: &Place) {
    let area = place.text;
    let lines = Text::of(&dialog.about, area.width);
    let start = dialog.scroll.min(place.limit);
    let rows = (area.y..area.bottom()).zip(lines.iter().skip(start));
    for (y, line) in rows {
        frame
            .buffer_mut()
            .set_string(area.x, y, safe(line), Style::new());
    }
    // In the blank cell inside the border.
    let mut mark = |sign, y| {
        frame.buffer_mut().set_string(area.right(), y, sign, DIM);
    };
    match (start > 0, start < place.limit) {
        (true, true) if area.height == 1 => mark("↕", area.y),
        (above, below) => {
            if above {
                mark("↑", area.y);
            }
            if below {
                mark("↓", area.bottom() - 1);
            }
        }
    }
}

/// Draw the field: what was typed, or a `*` for each character of it.
fn render_field(frame: &mut Frame<'_>, dialog: &Dialog, area: Rect, is_focused: bool) {
    let label = dialog.about.field_label().unwrap_or_default();
    let left = area.x - GAP - label.width() as u16;
    frame
        .buffer_mut()
        .set_string(left, area.y, label, Style::new());
    let Some(field) = dialog.field() else {
        return;
    };
    // The last cell is for the cursor.
    let room = usize::from(area.width) - 1;
    let used = if dialog.is_shown() {
        // Drawn from where it is, without a copy.
        field.read(|text| {
            let mut cells = 0;
            let end = text.grapheme_indices(true).rev().take_while(|(_, part)| {
                cells += part.width();
                cells <= room
            });
            let start = end.last().map_or(text.len(), |(at, _)| at);
            let buffer = frame.buffer_mut();
            let (end, _) = buffer.set_stringn(area.x, area.y, &text[start..], room, Style::new());
            end - area.x
        })
    } else {
        let shown = field.characters().min(room);
        frame
            .buffer_mut()
            .set_string(area.x, area.y, "*".repeat(shown), Style::new());
        shown as u16
    };
    if is_focused {
        frame.set_cursor_position((area.x + used, area.y));
    }
}
