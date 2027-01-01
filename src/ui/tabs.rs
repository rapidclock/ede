//! Geometry and drawing of the Tabs pane.
//!
//! From top to bottom, between the borders: the buttons that choose tabs with
//! the filter and the tab count beside them, the list, and **Back** with the
//! action buttons.
//! A pane of [`MIN_AIRY_HEIGHT`] rows or more has a blank row above and below
//! the list. The bottom border says what the action buttons act on.

use super::{
    ACCENT_BLUE, ACCENT_ORANGE, BUTTON_GAP, Control, FOCUS_STYLE, HIGHLIGHT_STYLE, LayoutSnapshot,
    button, dialog_buttons, fit_cells,
    groups::{DIM, chip_style, group_color, tab_count},
    render_button, render_text_field, tab_text,
};
use crate::{
    app::{
        AppState,
        tabs::{Button, List, Mark, Pane, Row},
    },
    command::Command,
    editor::Screen,
    recovery::catalog::Placement,
    settings::Context,
    text::{grouped, safe},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

/// The least height of the pane, borders included, in a window with room for
/// it.
const MIN_HEIGHT: u16 = 20;
/// The shortest pane, borders included, with blank rows around the list.
const MIN_AIRY_HEIGHT: u16 = 12;
/// The cells that **Back** and the longest row of short action buttons take,
/// which is that of an ungrouped tab. A narrower pane can need a second row.
const WIDEST_ACTIONS: u16 = 45;
/// Fewest blank cells between the filter and the tab count.
const COUNT_GAP: u16 = 2;
const FILTER_LABEL: &str = "Filter ";
/// The filter's brackets.
const BRACKETS: u16 = 2;
/// The cells of the filter's text: the fewest it gets when the short labels of
/// the buttons leave room for them, and the most.
const FILTER_CELLS: (u16, u16) = (12, 30);
/// The dim note after the active tab's name.
const ACTIVE: &str = " · active";

/// Everything that decides where the pane's targets are. A press is dropped
/// when this changes before its release.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Key {
    lines: Arc<[Option<Row>]>,
    /// How many tabs the session has. The filter leaves room for their count.
    tabs: usize,
    current: Option<Row>,
    buttons: Vec<String>,
}

impl Key {
    pub(super) fn new(screen: &Screen, pane: &Pane) -> Self {
        let buttons = pane.tools().into_iter().chain(pane.actions(screen));
        Self {
            // The blank lines follow from the rows.
            lines: pane.list(screen).lines(0).clone(),
            tabs: screen.tabs.len(),
            current: pane.current(),
            buttons: buttons.map(|button| label(button, pane)).collect(),
        }
    }
}

/// A button's text in a row with room for the full labels.
fn label(button: Button, pane: &Pane) -> String {
    match button {
        Button::MultiSelect => format!("Multi Select: {}", on_off(pane)),
        Button::SelectAll => "Select All".into(),
        Button::ClearSelection => "Clear Selection".into(),
        Button::Details => "Details".into(),
        Button::Pin => "Pin".into(),
        Button::Unpin => "Unpin".into(),
        Button::AddToGroup => "Add to Group".into(),
        Button::Ungroup => "Ungroup".into(),
        Button::Move => "Move to Session".into(),
        Button::Close if pane.multi_select() => {
            format!("Close {}", grouped(pane.checked_count() as u64))
        }
        Button::Close => "Close".into(),
        Button::RenameGroup => "Rename Group".into(),
        Button::UngroupAll => "Ungroup All".into(),
        Button::CloseGroup => "Close Group".into(),
        Button::UnpinAll => "Unpin All".into(),
        Button::ClosePinned => "Close Pinned".into(),
    }
}

/// A button's text in a row that is too narrow for the full labels.
fn short_label(button: Button, pane: &Pane) -> String {
    let short = match button {
        Button::MultiSelect => return format!("Multi: {}", on_off(pane)),
        Button::SelectAll => "All",
        Button::ClearSelection => "Clear",
        Button::AddToGroup => "Group",
        Button::Move => "Move",
        Button::RenameGroup => "Rename",
        Button::UngroupAll => "Ungroup",
        Button::UnpinAll => "Unpin",
        Button::CloseGroup | Button::ClosePinned => "Close",
        Button::Details | Button::Pin | Button::Unpin | Button::Ungroup | Button::Close => {
            return label(button, pane);
        }
    };
    short.into()
}

fn on_off(pane: &Pane) -> &'static str {
    if pane.multi_select() { "On" } else { "Off" }
}

fn color(button: Button, pane: &Pane) -> Option<Color> {
    match button {
        Button::MultiSelect if pane.multi_select() => Some(Color::Green),
        Button::Move => Some(ACCENT_ORANGE),
        Button::Close | Button::CloseGroup | Button::ClosePinned => Some(Color::Red),
        _ => None,
    }
}

/// The buttons with their widths: with full labels when they fit in `cells`,
/// and otherwise with short ones.
fn sized(buttons: &[Button], pane: &Pane, cells: u16) -> Vec<(Control, u16)> {
    let with = |label: fn(Button, &Pane) -> String| -> Vec<_> {
        let width = |button| label(button, pane).width() as u16 + 2;
        buttons
            .iter()
            .map(|&button| (Control::TabsButton(button), width(button)))
            .collect()
    };
    let full = with(label);
    if span(&full) <= cells {
        full
    } else {
        with(short_label)
    }
}

/// The cells that buttons take side by side.
fn span(buttons: &[(Control, u16)]) -> u16 {
    let widths = buttons.iter().map(|(_, width)| width + BUTTON_GAP);
    widths.sum::<u16>().saturating_sub(BUTTON_GAP)
}

/// The row above the list.
struct Top {
    tools: Vec<(Control, u16)>,
    label: bool,
    /// The cells of the filter's text.
    filter: u16,
    count: bool,
}

impl Top {
    /// What `cells` cells have room for. The tab count goes first, then the
    /// filter's label, and then the full labels of the buttons. Typing in the
    /// filter does not change this: there is room for the longest count.
    fn new(screen: &Screen, pane: &Pane, cells: u16) -> Self {
        let field = BUTTON_GAP + BRACKETS;
        let tools = sized(
            &pane.tools(),
            pane,
            cells.saturating_sub(field + FILTER_CELLS.0),
        );
        let room = cells.saturating_sub(span(&tools) + field);
        let label = FILTER_LABEL.width() as u16;
        let tabs = screen.tabs.len();
        let count = COUNT_GAP + shown_of(tabs, tabs).width() as u16;
        let fits = |beside: u16| room >= FILTER_CELLS.0 + beside;
        let (label, count) = match () {
            () if fits(label + count) => (label, count),
            () if fits(label) => (label, 0),
            () => (0, 0),
        };
        Self {
            tools,
            label: label > 0,
            filter: (room - label - count).min(FILTER_CELLS.1),
            count: count > 0,
        }
    }
}

/// The tab count beside a filter with text.
fn shown_of(shown: usize, tabs: usize) -> String {
    format!("{} of {}", grouped(shown as u64), tab_count(tabs))
}

impl LayoutSnapshot {
    /// Up to 72 cells wide, and as tall as the whole list needs: at least
    /// [`MIN_HEIGHT`] rows, and at most the window less a row above and below.
    ///
    /// Only the session's tabs and the window decide this. A click on a row or
    /// a box, which brings other buttons, leaves the pane as it is, so a pane
    /// that can need a second row of action buttons always has room for it.
    /// So does a filter that leaves few rows.
    pub(super) fn tabs_rect(&self, screen: &Screen, pane: &Pane) -> Rect {
        let inner = self.overlay_rect(76, MIN_HEIGHT).width - 2;
        let actions = if inner < WIDEST_ACTIONS { 2 } else { 1 };
        let list = pane.list(screen).unfiltered.min(usize::from(u16::MAX / 2)) as u16;
        // The borders, the buttons above the list and two blank rows.
        let height = (list + actions + 5).max(MIN_HEIGHT);
        self.overlay_rect(76, height + 2)
    }

    pub(super) fn add_tabs_pane(&mut self, overlay: Rect, app: &AppState, pane: &Pane) {
        let inner = Rect::new(
            overlay.x + 1,
            overlay.y + 1,
            overlay.width - 2,
            overlay.height - 2,
        );
        let top = Top::new(&app.screen, pane, inner.width);
        let mut x = inner.x;
        for (control, width) in top.tools {
            self.add(control, Rect::new(x, inner.y, width, 1));
            x += width + BUTTON_GAP;
        }
        if top.label {
            x += FILTER_LABEL.width() as u16;
        }
        self.add(
            Control::TabsFilter,
            Rect::new(x + 1, inner.y, top.filter, 1),
        );
        let back = button(Control::TabListBack);
        let beside = inner.width - back.1 - BUTTON_GAP;
        let actions = sized(&pane.actions(&app.screen), pane, beside);
        let (buttons, button_rows) =
            dialog_buttons(inner, inner.bottom() - 1, Some(back), &actions);
        let air = u16::from(overlay.height >= MIN_AIRY_HEIGHT);
        let list = Rect::new(
            inner.x,
            inner.y + 1 + air,
            inner.width,
            inner.height.saturating_sub(1 + button_rows + 2 * air),
        );
        self.list_rows = list.height;
        self.add(Control::TabList, list);
        let listed = pane.list(&app.screen);
        let start = pane.start(&listed, list.height);
        let lines = listed.lines(list.height).iter().skip(start);
        let shown = lines.take(usize::from(list.height));
        for (y, row) in (list.y..).zip(shown) {
            if let Some(row) = *row {
                self.add(Control::TabsRow(row), Rect::new(list.x, y, list.width, 1));
            }
        }
        for (control, area) in buttons {
            self.add(control, area);
        }
        self.dialog_button_rows = button_rows;
    }
}

/// Draw the pane over a cleared `overlay`.
pub(super) fn render(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    overlay: Rect,
    pane: &Pane,
) {
    let block = Block::default()
        .title(title(app, pane, overlay.width - 2))
        .title_bottom(format!(
            " {} ",
            target_line(&app.screen, pane, overlay.width - 4)
        ))
        .borders(Borders::ALL)
        .border_style(Style::new().fg(ACCENT_BLUE));
    frame.render_widget(block, overlay);

    let list = pane.list(&app.screen);
    for target in &layout.targets {
        let focused = app.focus == Some(target.control);
        match target.control {
            Control::TabsRow(row) => render_row(frame, &app.screen, pane, &list, row, target.area),
            Control::TabsFilter => {
                let label = Top::new(&app.screen, pane, overlay.width - 2).label;
                render_filter(frame, pane, label, focused, target.area);
            }
            Control::TabList if list.is_empty() => render_no_match(frame, pane, target.area),
            Control::TabsButton(button) => {
                let mut text = label(button, pane);
                if text.width() + 2 > usize::from(target.area.width) {
                    text = short_label(button, pane);
                }
                render_button(frame, &text, color(button, pane), focused, target.area);
            }
            Control::TabListBack => {
                render_button(frame, target.control.label(), None, focused, target.area);
            }
            _ => {}
        }
    }
    if Top::new(&app.screen, pane, overlay.width - 2).count {
        let tabs = app.screen.tabs.len();
        let count = if pane.filter().text.is_empty() {
            tab_count(tabs)
        } else {
            shown_of(list.matching, tabs)
        };
        let width = count.width() as u16;
        let area = Rect::new(overlay.right() - 1 - width, overlay.y + 1, width, 1);
        frame.render_widget(Paragraph::new(count).style(DIM), area);
    }
}

/// Draw the filter with its text in `area`. In a row without room for its
/// label, an empty filter says what it is.
fn render_filter(frame: &mut Frame<'_>, pane: &Pane, label: bool, focused: bool, area: Rect) {
    let before = if label { FILTER_LABEL } else { "" };
    let around = Rect {
        x: area.x - 1 - before.width() as u16,
        width: before.width() as u16 + area.width + BRACKETS,
        ..area
    };
    let field = pane.filter();
    let filler = "_".repeat(usize::from(area.width));
    frame.render_widget(format!("{before}[{filler}]"), around);
    if !label && field.text.is_empty() {
        frame.render_widget(Paragraph::new(FILTER_LABEL.trim_end()).style(DIM), area);
    }
    render_text_field(frame, field, focused, area, |_, _| Style::new());
}

/// Say in the empty list that the filter matches nothing. A long text is cut.
fn render_no_match(frame: &mut Frame<'_>, pane: &Pane, area: Rect) {
    let text = safe(&pane.filter().text);
    if !text.is_empty() {
        let around = "No tab matches \"\"".width() as u16;
        let text = fit_cells(&text, area.width.saturating_sub(around));
        let line = Paragraph::new(format!("No tab matches \"{text}\"")).style(DIM);
        frame.render_widget(line, Rect { height: 1, ..area });
    }
}

/// What the keys and the mouse do in the list, when it fits in `cells`.
fn title(app: &AppState, pane: &Pane, cells: u16) -> String {
    let title = if pane.multi_select() {
        " Tabs — Space or click checks a tab ".to_owned()
    } else {
        let map = &app.settings.applied.map;
        let enter = map.portable_hint(Context::Dialog, Command::Activate);
        let or = if enter.is_empty() { "" } else { " or " };
        format!(" Tabs — {enter}{or}double-click switches ")
    };
    if title.width() <= usize::from(cells) {
        title
    } else {
        " Tabs ".to_owned()
    }
}

/// What the action buttons act on, in at most `cells` cells. A long name is
/// cut before the tab count after it.
fn target_line(screen: &Screen, pane: &Pane, cells: u16) -> String {
    let named = |before: &str, name: &str, after: &str| {
        let around = (before.width() + after.width()) as u16;
        let name = fit_cells(&safe(name), cells.saturating_sub(around).max(1));
        format!("{before}{name}{after}")
    };
    let list = pane.list(screen);
    let place = pane
        .highlighted()
        .and_then(|row| Some((row, list.place(row)?)));
    let line = match (place, pane.checked_count()) {
        _ if screen.tabs.is_empty() => "No tabs".into(),
        (Some((Row::Tab(_), place)), _) => {
            named("Selected: ", &screen.tabs[place.tabs.start].label, "")
        }
        (Some((Row::Group(_), place)), _) => {
            let group = place.group.map(|at| &screen.groups[at]);
            let count = format!(" · {}", tab_count(place.tabs.len()));
            named(
                "Selected: group ",
                group.map_or("", |group| &group.name),
                &count,
            )
        }
        (Some((Row::Pinned, place)), _) => {
            format!("Selected: Pinned · {}", tab_count(place.tabs.len()))
        }
        (None, 0) => "Nothing selected".into(),
        (None, checked) => {
            let hidden = match list.hidden {
                0 => String::new(),
                hidden => format!(" · {} not shown", grouped(hidden as u64)),
            };
            format!("Selected: {}{hidden}", tab_count(checked))
        }
    };
    fit_cells(&line, cells)
}

/// One row: its box with Multi Select on, the tree line that joins it to its
/// section, its name, and dim notes. Only the name is cut when it is too long.
fn render_row(
    frame: &mut Frame<'_>,
    screen: &Screen,
    pane: &Pane,
    list: &List,
    row: Row,
    area: Rect,
) {
    let Some(place) = list.place(row) else {
        return;
    };
    let group = place.group.map(|at| &screen.groups[at]);
    let highlighted = pane.highlighted() == Some(row);
    let (bar, dim) = if highlighted {
        (HIGHLIGHT_STYLE, HIGHLIGHT_STYLE)
    } else {
        (Style::new(), DIM)
    };
    let styled = |style: Style| if highlighted { bar } else { style };
    let mut spans = Vec::new();
    if pane.multi_select() {
        let (mark, style) = match pane.mark(row, screen) {
            Mark::None => ("[ ]", DIM),
            Mark::Some => ("[-]", Style::new().add_modifier(Modifier::BOLD)),
            Mark::All => ("[x]", Style::new().add_modifier(Modifier::BOLD)),
        };
        let style = if pane.current() == Some(row) {
            FOCUS_STYLE
        } else {
            style
        };
        spans.extend([Span::styled(mark, style), Span::raw(" ")]);
    }
    let count = || format!(" · {}", tab_count(place.tabs.len()));
    let (name, style, note) = match row {
        Row::Pinned => {
            let style = Style::new().fg(ACCENT_BLUE).add_modifier(Modifier::BOLD);
            (" ▪ Pinned".to_owned(), styled(style), count())
        }
        Row::Group(_) => {
            let Some(group) = group else {
                return;
            };
            let collapsed = if group.collapsed { " · collapsed" } else { "" };
            spans.push(Span::styled(" ", bar));
            (
                format!(" {} ", safe(&group.name)),
                chip_style(group.color),
                count() + collapsed,
            )
        }
        Row::Tab(id) => {
            let tab = &screen.tabs[place.tabs.start];
            if tab.placement != Placement::Ungrouped {
                let glyph = if place.last { "   └─" } else { "   ├─" };
                let color = group.map(|group| group_color(group.color));
                spans.push(Span::styled(
                    glyph,
                    styled(color.map_or(Style::new(), |color| Style::new().fg(color))),
                ));
            }
            let active = screen.tab == Some(id);
            let note = if active { ACTIVE } else { "" };
            let waits = screen.session.as_ref().is_some_and(|session| session.waits);
            let style = if waits && !highlighted { DIM } else { bar };
            (format!(" {}", tab_text(tab)), style, note.to_owned())
        }
    };
    let before: usize = spans.iter().map(Span::width).sum();
    let cells = usize::from(area.width).saturating_sub(before + note.width());
    spans.push(Span::styled(fit_cells(&name, cells as u16), style));
    spans.push(Span::styled(note, dim));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        groups::tests::{dialog_rows, draw, follow, id, key, layout, session, update},
        tabs::tests::{check, open_at, pane, row},
    };
    use crossterm::event::KeyCode;

    /// The tabs of the spec's pictures.
    const TABS: &str = "*main.rs *lib.rs Docs:README.md Docs:notes.txt app.rs ui.rs";
    /// A window whose pane is as wide as it gets and `height` rows tall.
    fn window(height: u16) -> Rect {
        Rect::new(0, 0, 76, height + 2)
    }

    fn check_tabs(app: &mut AppState, names: &str) {
        let tabs: Vec<_> = names.split_whitespace().map(|name| id(app, name)).collect();
        check(app, &tabs);
    }

    fn collapse(app: &mut AppState, name: &str) {
        let mut groups = app.screen.groups.to_vec();
        let mut found = groups.iter_mut();
        found.find(|group| &*group.name == name).unwrap().collapsed = true;
        app.screen.groups = groups.into();
    }

    /// C1, C2, C5, C8: the spec's pictures, in windows that just fit them.
    #[test]
    fn the_pane_looks_as_specified() {
        let mut app = session(TABS, "main.rs");
        open_at(&mut app, "app.rs");
        assert_eq!(
            dialog_rows(&mut app, window(16)),
            [
                "┌ Tabs — Enter or double-click switches ───────────────────────────────┐",
                "│[Multi Select: Off] Filter [____________________________]       6 tabs│",
                "│                                                                      │",
                "│ ▪ Pinned · 2 tabs                                                    │",
                "│   ├─ main.rs · active                                                │",
                "│   └─ lib.rs                                                          │",
                "│                                                                      │",
                "│  Docs  · 2 tabs                                                      │",
                "│   ├─ README.md                                                       │",
                "│   └─ notes.txt                                                       │",
                "│                                                                      │",
                "│ app.rs                                                               │",
                "│ ui.rs                                                                │",
                "│                                                                      │",
                "│[Back]        [Details] [Pin] [Add to Group] [Move to Session] [Close]│",
                "└ Selected: app.rs ────────────────────────────────────────────────────┘",
            ]
        );
        check_tabs(&mut app, "README.md app.rs");
        assert_eq!(
            dialog_rows(&mut app, window(16)),
            [
                "┌ Tabs — Space or click checks a tab ──────────────────────────────────┐",
                "│[Multi Select: On] [Select All] [Clear Selection] [Filter____________]│",
                "│                                                                      │",
                "│[ ]  ▪ Pinned · 2 tabs                                                │",
                "│[ ]    ├─ main.rs · active                                            │",
                "│[ ]    └─ lib.rs                                                      │",
                "│                                                                      │",
                "│[-]   Docs  · 2 tabs                                                  │",
                "│[x]    ├─ README.md                                                   │",
                "│[ ]    └─ notes.txt                                                   │",
                "│                                                                      │",
                "│[x]  app.rs                                                           │",
                "│[ ]  ui.rs                                                            │",
                "│                                                                      │",
                "│[Back]                      [Add to Group] [Move to Session] [Close 2]│",
                "└ Selected: 2 tabs ────────────────────────────────────────────────────┘",
            ]
        );
        let mut app = session("Docs:README.md Docs:notes.txt a b c d", "a");
        open_at(&mut app, "notes.txt");
        check_tabs(&mut app, "README.md notes.txt");
        assert_eq!(
            dialog_rows(&mut app, Rect::new(0, 0, 40, 8)),
            [
                "┌ Tabs ────────────────────────────┐",
                "│[Multi: On] [All] [Clear] [Filter]│",
                "│[x]    ├─ README.md               │",
                "│[x]    └─ notes.txt               │",
                "│[Back] [Group] [Ungroup] [Close 2]│",
                "└ Selected: 2 tabs ────────────────┘",
            ]
        );
    }

    /// C1: the pane is as tall as its list needs, at least 20 rows and at most
    /// what the window allows. Blank rows separate the list from the buttons
    /// in a pane of 12 rows or more.
    #[test]
    fn the_frame_follows_the_list() {
        for (tabs, width, height, expected) in [
            (0, 80, 40, 20),
            (14, 80, 40, 20),
            (15, 80, 40, 21),
            (31, 80, 40, 37),
            (32, 80, 40, 38),
            (33, 80, 40, 38),
            (150, 200, 60, 58),
            (150, 80, 24, 22),
            (16, 80, 24, 22),
            (3, 80, 24, 20),
            (3, 80, 22, 20),
            (3, 80, 21, 19),
            (3, 76, 14, 12),
            (3, 76, 13, 11),
            (3, 60, 8, 6),
        ] {
            let names: Vec<_> = (0..tabs).map(|n| format!("t{n}")).collect();
            let mut app = session(&names.join(" "), "t0");
            app.open_tabs();
            let layout = layout(&mut app, Rect::new(0, 0, width, height));
            let overlay = layout.overlay.unwrap();
            assert_eq!(overlay.width, width.min(76) - 4);
            assert_eq!(overlay.height, expected, "{tabs} in {height} rows");
            assert_eq!(overlay.y, (height - expected) / 2);
            let list = layout.target_area(Control::TabList).unwrap();
            let above = list.y - (overlay.y + 1);
            let below = layout.target_area(Control::TabListBack).unwrap().y - list.bottom();
            let airy = overlay.height >= 12;
            assert_eq!((above, below), if airy { (2, 1) } else { (1, 0) });
            assert_eq!(
                layout.list_rows(),
                overlay.height - if airy { 6 } else { 4 }
            );
        }
    }

    /// C1: headings and blank lines count, and the pane follows the session.
    /// Whatever is highlighted or checked, it keeps its size, and every row is
    /// in view when the window has room, also in a pane whose buttons need a
    /// second row.
    #[test]
    fn choosing_keeps_the_size() {
        let mut tabs = "*p *q Docs:a Docs:b Text:c Text:d ~v".to_owned();
        for n in 0..9 {
            tabs += &format!(" t{n}");
        }
        for (width, expected) in [(80, 28), (51, 28), (50, 29), (40, 29)] {
            let area = Rect::new(0, 0, width, 40);
            let mut app = session(&tabs, "t0");
            app.open_tabs();
            let rows = pane(&app).list(&app.screen).lines(20).clone();
            assert_eq!((rows.len(), rows.iter().flatten().count()), (22, 19));
            let mut wrapped = false;
            let mut look = |app: &mut AppState| {
                let layout = layout(app, area);
                assert_eq!(layout.overlay.unwrap().height, expected, "{width}");
                for row in rows.iter().flatten() {
                    assert!(layout.contains(Control::TabsRow(*row)), "{width}: {row:?}");
                }
                wrapped |= layout.dialog_button_rows > 1;
            };
            for row in rows.iter().flatten() {
                crate::app::tabs::tests::highlight(&mut app, *row);
                look(&mut app);
            }
            let every = "p q a b c d v t0 t1 t2 t3 t4 t5 t6 t7 t8";
            for names in ["", "p q", "a c", "t0", "a t0", "v t0", every] {
                check_tabs(&mut app, names);
                look(&mut app);
            }
            assert_eq!(wrapped, width < 51, "{width}");
            // Another window closes tabs.
            update(&mut app, "*p *q Docs:a Docs:b Text:c t0 t1");
            assert_eq!(layout(&mut app, area).overlay.unwrap().height, 20);
        }
    }

    /// C1: the title says how to choose a tab, with the key that the user
    /// chose for it, when it fits.
    #[test]
    fn the_title_tells_how_to_choose() {
        let mut app = session("a b", "a");
        app.open_tabs();
        let title = |app: &mut AppState, width: u16| {
            let title = dialog_rows(app, Rect::new(0, 0, width + 4, 24)).remove(0);
            title.trim_matches(['┌', '─', '┐']).trim().to_owned()
        };
        let off = "Tabs — Enter or double-click switches";
        assert_eq!(title(&mut app, 41), off);
        assert_eq!(title(&mut app, 40), "Tabs");
        check(&mut app, &[]);
        assert_eq!(title(&mut app, 38), "Tabs — Space or click checks a tab");
        assert_eq!(title(&mut app, 37), "Tabs");
        app.open_tabs();
        for (keys, expected) in [
            (
                vec!["F9".parse().unwrap()],
                "Tabs — F9 or double-click switches",
            ),
            (vec![], "Tabs — double-click switches"),
        ] {
            let map = &mut app.settings.applied.map;
            map.set_override(Context::Dialog, Command::Activate.id(), keys)
                .unwrap();
            assert_eq!(title(&mut app, 60), expected);
        }
    }

    fn type_filter(app: &mut AppState, text: &str) {
        app.focus = Some(Control::TabsFilter);
        for ch in text.chars() {
            assert!(key(app, KeyCode::Char(ch)).is_none());
        }
    }

    /// Stage 04, C10: the spec's picture, and what the pane shows of tabs that
    /// the filter hides. The pane keeps its height, and the filter its place.
    #[test]
    fn the_filter_looks_as_specified() {
        let mut tabs =
            "Build:build.rs Build:main.rs Build:lib.rs rebuild.sh build-plan.md".to_owned();
        for n in 0..1_995 {
            tabs += &format!(" t{n}");
        }
        let mut app = session(&tabs, "t7");
        collapse(&mut app, "Build");
        app.open_tabs();
        // A tab matches, and not its group.
        let mut groups = app.screen.groups.to_vec();
        groups[0].name = "Server".into();
        app.screen.groups = groups.into();
        let before = dialog_rows(&mut app, window(16));
        assert_eq!(
            before[1],
            "│[Multi Select: Off] Filter [____________________]           2,000 tabs│"
        );
        type_filter(&mut app, "build");
        assert_eq!(
            dialog_rows(&mut app, window(16)),
            [
                "┌ Tabs — Enter or double-click switches ───────────────────────────────┐",
                "│[Multi Select: Off] Filter [build_______________]      3 of 2,000 tabs│",
                "│                                                                      │",
                "│  Server  · 3 tabs · collapsed                                        │",
                "│   └─ build.rs                                                        │",
                "│                                                                      │",
                "│ rebuild.sh                                                           │",
                "│ build-plan.md                                                        │",
                "│                                                                      │",
                "│                                                                      │",
                "│                                                                      │",
                "│                                                                      │",
                "│                                                                      │",
                "│                                                                      │",
                "│[Back]                      [Details] [Add to Group] [Ungroup] [Close]│",
                "└ Selected: build.rs ──────────────────────────────────────────────────┘",
            ]
        );
        // The caret is behind the text.
        let (buffer, layout, caret) = draw(&mut app, window(16));
        let field = layout.target_area(Control::TabsFilter).unwrap();
        assert_eq!(caret, (field.x + 5, field.y));
        assert_eq!(buffer[(field.x, field.y)].symbol(), "b");
        // Nothing matches.
        type_filter(&mut app, " zz");
        let rows = dialog_rows(&mut app, window(16));
        assert!(rows[1].contains("[build zz____") && rows[1].ends_with(" 0 of 2,000 tabs│"));
        let line = "│No tab matches \"build zz\"";
        assert!(rows[3].starts_with(line), "{}", rows[3]);
        assert!(rows[4].trim_matches('│').trim().is_empty());
        assert_eq!(rows[14].trim_matches('│').trim(), "[Back]");
        assert!(rows[15].starts_with("└ Nothing selected ─"));
        // A long text is cut, and its end is in the field.
        type_filter(&mut app, &"x".repeat(90));
        let rows = dialog_rows(&mut app, window(16));
        assert!(rows[1].contains(&format!("[{}_]", "x".repeat(19))));
        assert!(rows[3].ends_with("xxx…\"│"), "{}", rows[3]);
    }

    /// Stage 04, C10: with a filter the pane is as tall as without one, and the
    /// bottom border tells how many checked tabs are not shown.
    #[test]
    fn a_filter_hides_rows_and_keeps_the_size() {
        let area = Rect::new(0, 0, 80, 40);
        let names: Vec<_> = (0..24).map(|n| format!("t{n}")).collect();
        let mut app = session(&format!("*p Docs:a {}", names.join(" ")), "t3");
        app.open_tabs();
        let before = layout(&mut app, area);
        assert_eq!(before.overlay.unwrap().height, 36);
        check_tabs(&mut app, "p a t1 t11");
        let bottom = |app: &mut AppState| dialog_rows(app, area).pop().unwrap();
        assert!(bottom(&mut app).starts_with("└ Selected: 4 tabs ─"));
        type_filter(&mut app, "t1");
        let after = layout(&mut app, area);
        assert_eq!(after.overlay, before.overlay);
        assert_eq!(after.list_rows(), before.list_rows());
        assert!(bottom(&mut app).starts_with("└ Selected: 4 tabs · 2 not shown ─"));
        type_filter(&mut app, "1");
        assert!(bottom(&mut app).starts_with("└ Selected: 4 tabs · 3 not shown ─"));
        type_filter(&mut app, "x");
        let bottom = bottom(&mut app);
        assert!(bottom.starts_with("└ Selected: 4 tabs · 4 not shown ─"));
        assert_eq!(layout(&mut app, area).overlay, before.overlay);
    }

    /// Stage 04, C10: a row that is too narrow for the buttons, 12 cells of
    /// the filter and the longest tab count loses the count first, then the
    /// filter's label, and then the full labels of the buttons.
    #[test]
    fn the_filter_takes_the_room_beside_the_buttons() {
        let mut app = session("a", "a");
        app.open_tabs();
        let top = |app: &mut AppState, inner: u16| {
            let row = dialog_rows(app, Rect::new(0, 0, inner + 6, 24)).remove(1);
            row.trim_matches('│').to_owned()
        };
        let cells = |count| "_".repeat(count);
        let off = "[Multi Select: Off]";
        for (inner, expected) in [
            (70, format!("{off} Filter [{}]       1 tab", cells(29))),
            // The count could be `1 of 1 tab`.
            (53, format!("{off} Filter [{}]       1 tab", cells(12))),
            (52, format!("{off} Filter [{}]", cells(23))),
            (41, format!("{off} Filter [{}]", cells(12))),
            (40, format!("{off} [Filter{}]", cells(12))),
            (34, format!("{off} [Filter{}]", cells(6))),
        ] {
            assert_eq!(top(&mut app, inner), expected, "{inner}");
        }
        let (buffer, layout, _) = draw(&mut app, window(20));
        let overlay = layout.overlay.unwrap();
        assert_eq!(
            buffer[(overlay.right() - 2, overlay.y + 1)].modifier,
            Modifier::DIM
        );
        check_tabs(&mut app, "a");
        let long = "[Multi Select: On] [Select All] [Clear Selection]";
        let short = "[Multi: On] [All] [Clear]";
        for (inner, expected) in [
            (70, format!("{long} [Filter{}]", cells(12))),
            (64, format!("{long} [Filter{}]", cells(6))),
            (63, format!("{short} Filter [{}]       1 tab", cells(16))),
            (58, format!("{short} Filter [{}]", cells(23))),
            (40, format!("{short} [Filter{}]", cells(6))),
            // The smallest window.
            (34, format!("{short} [Filter]")),
        ] {
            assert_eq!(top(&mut app, inner), expected, "{inner}");
        }
    }

    /// C1: without tabs there is only the way back.
    #[test]
    fn a_session_without_tabs_has_an_empty_pane() {
        let mut app = session("", "");
        app.open_tabs();
        for on in [false, true] {
            if on {
                check(&mut app, &[]);
            }
            let (_, layout, _) = draw(&mut app, window(14));
            assert_eq!(app.focus, Some(Control::TabList));
            let mut stops = vec![Control::TabList];
            loop {
                let next = layout.next(stops.last().copied(), false).unwrap();
                if next == stops[0] {
                    break;
                }
                stops.push(next);
            }
            let multi_select = Control::TabsButton(Button::MultiSelect);
            let select_all = Control::TabsButton(Button::SelectAll);
            let mut expected = vec![Control::TabList, Control::TabListBack, multi_select];
            expected.extend(on.then_some(select_all));
            expected.push(Control::TabsFilter);
            assert_eq!(stops, expected);
            let rows = dialog_rows(&mut app, window(14));
            assert!(rows[1].ends_with(" 0 tabs│"), "{}", rows[1]);
            for row in &rows[2..12] {
                assert!(row.trim_matches('│').trim().is_empty(), "{row}");
            }
            assert_eq!(rows[12].trim_matches('│').trim(), "[Back]");
            assert!(rows[13].starts_with("└ No tabs ─"), "{}", rows[13]);
        }
    }

    /// The list as text, without the borders and the blank cells at the end.
    fn list(app: &mut AppState, area: Rect) -> Vec<String> {
        let height = usize::from(layout(app, area).list_rows());
        let first = if area.height >= 14 { 3 } else { 2 };
        let rows = dialog_rows(app, area).into_iter().skip(first).take(height);
        rows.map(|row| row.trim_matches('│').trim_end().to_owned())
            .collect()
    }

    /// C2: the rows for sessions with and without pins and groups.
    #[test]
    fn rows_show_pins_and_groups() {
        for (tabs, expected) in [
            ("a b", vec![" a · active", " b"]),
            (
                "*p a",
                vec![" ▪ Pinned · 1 tab", "   └─ p", "", " a · active"],
            ),
            (
                "Docs:a Docs:b Docs:c",
                vec!["  Docs  · 3 tabs", "   ├─ a · active", "   ├─ b", "   └─ c"],
            ),
            (
                "*p Docs:b Text:c Text:d a",
                vec![
                    " ▪ Pinned · 1 tab",
                    "   └─ p",
                    "",
                    "  Docs  · 1 tab",
                    "   └─ b",
                    "",
                    "  Text  · 2 tabs · collapsed",
                    "   ├─ c",
                    "   └─ d",
                    "",
                    " a · active",
                ],
            ),
        ] {
            let mut app = session(tabs, "a");
            if tabs.contains("Text") {
                collapse(&mut app, "Text");
            }
            app.open_tabs();
            let height = expected.len() as u16;
            // A list of fewer than six rows has no blank ones.
            let area = window(6 + height.max(6));
            let mut rows = list(&mut app, area);
            rows.truncate(expected.len());
            assert_eq!(rows, expected, "{tabs}");
        }
        let mut app = session("*p a", "a");
        app.open_tabs();
        assert_eq!(
            list(&mut app, window(9)),
            [" ▪ Pinned · 1 tab", "   └─ p", " a · active", "", ""]
        );
    }

    /// C2: a tab shows the markers it has in the tab strip.
    #[test]
    fn rows_show_the_tabs_markers() {
        let mut app = session("Docs:a b", "a");
        let mut tabs = app.screen.tabs.to_vec();
        tabs[0].modified = true;
        tabs[0].attention = true;
        tabs[1].scratch = true;
        app.screen.tabs = tabs.into();
        app.open_tabs();
        let rows = list(&mut app, window(12));
        assert_eq!(rows[1], "   └─ *! a · active");
        assert_eq!(rows[3], " ~b");
    }

    /// C2: colors tell the sections apart, and the notes are dim.
    #[test]
    fn rows_use_the_groups_colors() {
        let mut app = session("*p Docs:a Text:b x", "a");
        open_at(&mut app, "x");
        let (buffer, layout, _) = draw(&mut app, window(20));
        let style = |name: &str, x: u16| {
            let control = Control::TabsRow(row(&app, name));
            let area = layout.target_area(control).unwrap();
            let cell = &buffer[(area.x + x, area.y)];
            (cell.fg, cell.bg, cell.modifier)
        };
        let plain = (Color::Reset, Color::Reset, Modifier::empty());
        let dim = (Color::Reset, Color::Reset, Modifier::DIM);
        assert_eq!(
            style("Pinned", 1),
            (ACCENT_BLUE, Color::Reset, Modifier::BOLD)
        );
        assert_eq!(style("Pinned", 9), dim);
        assert_eq!((style("p", 3), style("p", 6)), (plain, plain));
        for (group, tab) in [("Docs", "a"), ("Text", "b")] {
            let color = app.screen.groups.iter().find(|entry| &*entry.name == group);
            let color = group_color(color.unwrap().color);
            let chip = (Color::Indexed(16), color, Modifier::BOLD);
            assert_eq!(style(group, 0), plain);
            assert_eq!((style(group, 1), style(group, 6)), (chip, chip), "{group}");
            assert_eq!(style(group, 7), dim);
            let glyph = (color, Color::Reset, Modifier::empty());
            assert_eq!((style(tab, 3), style(tab, 4)), (glyph, glyph));
            assert_eq!(style(tab, 6), plain);
        }
        assert_eq!(style("a", 8), dim, "the active tab's note");
        // The bar covers its row to both ends.
        let bar = (Color::Indexed(16), Color::Cyan, Modifier::BOLD);
        assert_eq!(
            (style("x", 0), style("x", 1), style("x", 69)),
            (bar, bar, bar)
        );
        // On a group it leaves the chip as it is.
        open_at(&mut app, "Docs");
        let (buffer, layout, _) = draw(&mut app, window(20));
        let area = layout
            .target_area(Control::TabsRow(row(&app, "Docs")))
            .unwrap();
        let color = |x: u16| buffer[(area.x + x, area.y)].bg;
        let chip = group_color(app.screen.groups[0].color);
        assert_eq!(
            [0, 1, 6, 7, 69].map(color),
            [Color::Cyan, chip, chip, Color::Cyan, Color::Cyan]
        );
    }

    /// C2: only the name is cut in a narrow pane, never the notes after it.
    #[test]
    fn a_long_name_is_cut_before_its_notes() {
        let long = "a-name-that-is-much-longer-than-the-pane-is-wide.txt";
        let mut app = session(&format!("Docs:{long} b"), long);
        app.open_tabs();
        let area = Rect::new(0, 0, 40, 24);
        let rows = list(&mut app, area);
        assert_eq!(rows[1], "   └─ a-name-that-is-muc… · active");
        check(&mut app, &[]);
        let rows = list(&mut app, area);
        assert_eq!(rows[1], "[ ]    └─ a-name-that-is… · active");
        let wide = "文書".repeat(20);
        let mut app = session(&wide, &wide);
        app.open_tabs();
        assert_eq!(
            list(&mut app, area)[0],
            format!(" {}… · active", "文 書 ".repeat(5) + "文 ")
        );
    }

    /// C2: 150 tabs in ten groups: every row is there, and the list scrolls to
    /// it.
    #[test]
    fn a_large_session_scrolls() {
        let tabs: Vec<_> = (0..150)
            .map(|n| match n / 14 {
                group @ 0..10 => format!("G{group}:t{n:03}"),
                _ => format!("t{n:03}"),
            })
            .collect();
        let mut app = session(&tabs.join(" "), "t000");
        for (name, first, last) in [
            ("G0", "  G0  · 14 tabs", "   ├─ t000 · active"),
            ("t149", " t148", " t149"),
        ] {
            open_at_unseen(&mut app, name);
            let rows = list(&mut app, window(24));
            assert_eq!(rows.len(), 18);
            let at = rows.iter().position(|row| row == first).unwrap();
            assert_eq!(rows[at + 1], last);
        }
        let pane = pane(&app);
        let list = pane.list(&app.screen);
        let all = list.lines(18);
        assert_eq!(all.iter().flatten().count(), 160);
        assert_eq!(all.iter().filter(|line| line.is_none()).count(), 10);
        assert_eq!(pane.start(&list, 18), 170 - 18);
    }

    /// Highlight a row that may be outside the list's window.
    fn open_at_unseen(app: &mut AppState, name: &str) {
        app.open_tabs();
        crate::app::tabs::tests::highlight(app, row(app, name));
    }

    /// C13: the bottom border says what the buttons act on.
    #[test]
    fn the_border_names_the_target() {
        let mut app = session("*p *q Docs:a Docs:b Text:c x", "x");
        let border = |app: &mut AppState, width: u16| {
            let row = dialog_rows(app, Rect::new(0, 0, width + 4, 24))
                .pop()
                .unwrap();
            row.trim_matches(['└', '─', '┘']).trim().to_owned()
        };
        for (name, expected) in [
            ("x", "Selected: x"),
            ("p", "Selected: p"),
            ("a", "Selected: a"),
            ("Docs", "Selected: group Docs · 2 tabs"),
            ("Text", "Selected: group Text · 1 tab"),
            ("Pinned", "Selected: Pinned · 2 tabs"),
        ] {
            open_at(&mut app, name);
            assert_eq!(border(&mut app, 72), expected);
        }
        for (names, expected) in [
            ("", "Nothing selected"),
            ("a", "Selected: 1 tab"),
            ("a p x", "Selected: 3 tabs"),
        ] {
            check_tabs(&mut app, names);
            assert_eq!(border(&mut app, 72), expected);
        }
        let long = "a-name-that-is-much-longer-than-the-pane-is-wide.txt";
        let mut app = session(&format!("A-group-name-of-22-cell:a {long}"), long);
        app.open_tabs();
        assert_eq!(border(&mut app, 36), "Selected: a-name-that-is-much-l…");
        open_at(&mut app, "A-group-name-of-22-cell");
        assert_eq!(border(&mut app, 36), "Selected: group A-group… · 1 tab");
    }

    /// C16: a row that does not fit takes its short labels, and wraps when
    /// those do not fit either. Each row decides for itself.
    #[test]
    fn narrow_panes_use_short_labels() {
        const MIXED: &str = "*p Docs:a Text:b x y";
        let rows = |app: &mut AppState, width: u16| {
            let rows = dialog_rows(app, Rect::new(0, 0, width + 4, 24));
            let end = rows.len() - 1;
            let inner = |row: &String| row.trim_matches('│').to_owned();
            let bottom = inner(&rows[end - 2]) + "/" + &inner(&rows[end - 1]);
            let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
            let words = |text: &str| words(&text.replace('_', ""));
            (words(&inner(&rows[1])), words(&bottom))
        };
        for (width, name, checked, top, bottom) in [
            (
                60,
                "x",
                None,
                "[Multi Select: Off] Filter [] 5 tabs",
                "/[Back] [Details] [Pin] [Group] [Move] [Close]",
            ),
            (
                44,
                "x",
                None,
                "[Multi Select: Off] Filter []",
                "[Details] [Pin] [Group] [Move] [Close]/[Back]",
            ),
            (
                36,
                "x",
                None,
                "[Multi Select: Off] [Filter]",
                "[Details] [Pin]/[Back] [Group] [Move] [Close]",
            ),
            (
                60,
                "Docs",
                None,
                "[Multi Select: Off] Filter [] 5 tabs",
                "/[Back] [Rename] [Ungroup] [Move] [Close]",
            ),
            (
                44,
                "Docs",
                None,
                "[Multi Select: Off] Filter []",
                "/[Back] [Rename] [Ungroup] [Move] [Close]",
            ),
            (
                36,
                "Docs",
                None,
                "[Multi Select: Off] [Filter]",
                "[Rename] [Ungroup] [Move] [Close]/[Back]",
            ),
            (
                36,
                "Pinned",
                None,
                "[Multi Select: Off] [Filter]",
                "/[Back] [Unpin All] [Close Pinned]",
            ),
            (
                60,
                "x",
                Some("x y"),
                "[Multi: On] [All] [Clear] Filter []",
                "/[Back] [Pin] [Add to Group] [Move to Session] [Close 2]",
            ),
            (
                44,
                "x",
                Some("x y"),
                "[Multi: On] [All] [Clear] [Filter]",
                "/[Back] [Pin] [Group] [Move] [Close 2]",
            ),
            (
                36,
                "x",
                Some("x y"),
                "[Multi: On] [All] [Clear] [Filter]",
                "[Pin] [Group] [Move] [Close 2]/[Back]",
            ),
            (
                36,
                "x",
                Some("a b"),
                "[Multi: On] [All] [Clear] [Filter]",
                "/[Back] [Group] [Ungroup] [Close 2]",
            ),
        ] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            if let Some(names) = checked {
                check_tabs(&mut app, names);
            }
            let expected = (top.to_owned(), bottom.to_owned());
            assert_eq!(
                rows(&mut app, width),
                expected,
                "{width} {name} {checked:?}"
            );
        }
    }

    /// C16: the smallest window keeps a list row for every target.
    #[test]
    fn the_smallest_window_shows_the_row() {
        let area = Rect::new(0, 0, 40, 8);
        for name in ["Pinned", "p", "Docs", "b", "x", "v"] {
            for on in [false, true] {
                let mut app = session("*p Docs:a Docs:b x ~v", "x");
                open_at_unseen(&mut app, name);
                if on {
                    check_tabs(&mut app, "x");
                }
                let layout = layout(&mut app, area);
                assert!(layout.list_rows() >= 1);
                let control = Control::TabsRow(row(&app, name));
                assert!(layout.contains(control), "{name} {on}");
                assert!(layout.contains(Control::TabListBack));
            }
        }
    }

    /// The buttons' colors, and the order in which Tab visits the pane.
    #[test]
    fn buttons_have_role_colors_and_a_focus_order() {
        let mut app = session("*p Docs:a x y", "x");
        app.open_tabs();
        let colors = |app: &mut AppState, buttons: &[(Button, Color)]| {
            app.focus = Some(Control::TabList);
            let (buffer, layout, _) = draw(app, window(20));
            for (button, color) in buttons {
                let area = layout.target_area(Control::TabsButton(*button)).unwrap();
                assert_eq!(buffer[(area.x + 1, area.y)].fg, *color, "{button:?}");
            }
            let overlay = layout.overlay.unwrap();
            assert_eq!(buffer[(overlay.x, overlay.y)].fg, ACCENT_BLUE);
        };
        let plain = Color::Reset;
        let actions = [
            (Button::Details, plain),
            (Button::Pin, plain),
            (Button::AddToGroup, plain),
            (Button::Move, ACCENT_ORANGE),
            (Button::Close, Color::Red),
        ];
        colors(&mut app, &[(Button::MultiSelect, plain)]);
        colors(&mut app, &actions);
        open_at(&mut app, "Docs");
        colors(
            &mut app,
            &[
                (Button::RenameGroup, plain),
                (Button::UngroupAll, plain),
                (Button::Move, ACCENT_ORANGE),
                (Button::CloseGroup, Color::Red),
            ],
        );
        open_at(&mut app, "Pinned");
        colors(
            &mut app,
            &[(Button::UnpinAll, plain), (Button::ClosePinned, Color::Red)],
        );
        open_at(&mut app, "x");
        check_tabs(&mut app, "x y");
        colors(
            &mut app,
            &[
                (Button::MultiSelect, Color::Green),
                (Button::SelectAll, plain),
                (Button::ClearSelection, plain),
            ],
        );
        let order = [
            Control::TabsButton(Button::MultiSelect),
            Control::TabsButton(Button::SelectAll),
            Control::TabsButton(Button::ClearSelection),
            Control::TabsFilter,
            Control::TabList,
            Control::TabListBack,
            Control::TabsButton(Button::Pin),
            Control::TabsButton(Button::AddToGroup),
            Control::TabsButton(Button::Move),
            Control::TabsButton(Button::Close),
        ];
        for area in [window(20), Rect::new(0, 0, 40, 8)] {
            let layout = layout(&mut app, area);
            let mut focus = order[0];
            for next in order[1..].iter().chain(&order[..1]) {
                let from = Some(focus);
                focus = layout.next(from, false).unwrap();
                assert_eq!(focus, *next);
                assert_eq!(layout.next(Some(focus), true), from);
            }
        }
    }

    /// A press on a button is dropped when the buttons or the rows change
    /// before the release, and kept when only a tab's state does.
    #[test]
    fn a_new_target_drops_a_press() {
        let mut app = session("*p Docs:a x y", "x");
        app.open_tabs();
        let before = LayoutSnapshot::signature(&app);
        let mut screen = follow(&app, "*p Docs:a x y");
        let mut tabs = screen.tabs.to_vec();
        tabs[2].modified = true;
        screen.tabs = tabs.into();
        app.update(screen, false);
        assert!(LayoutSnapshot::signature(&app) == before);
        for tabs in ["*p *x Docs:a y", "*p Docs:a y"] {
            let mut app = session("*p Docs:a x y", "x");
            app.open_tabs();
            let before = LayoutSnapshot::signature(&app);
            update(&mut app, tabs);
            assert!(LayoutSnapshot::signature(&app) != before, "{tabs}");
        }
        let before = LayoutSnapshot::signature(&app);
        check(&mut app, &[]);
        assert!(LayoutSnapshot::signature(&app) != before);
    }
}
