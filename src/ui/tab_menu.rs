//! Geometry and drawing of the context menu of tabs and groups.
//!
//! The menu is drawn over the surface it was opened on, the editor with its
//! tab strip or the Tabs pane. That surface has its own layout under the
//! menu's and takes no input.

use super::{Control, LayoutSnapshot, clear_box, fit_cells};
use crate::{
    app::{
        AppState,
        tab_menu::{Anchor, Item, Menu},
        tabs::{Button, Row},
    },
    command::Command,
    editor::{Screen, TabSummary},
    recovery::catalog::Placement,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// Cells between the start of a row in the pane and the menu below it.
const ROW_INDENT: u16 = 2;

/// Everything that decides where the menu's targets are, besides the surface
/// under it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Key {
    anchor: Anchor,
    items: Vec<(Item, String)>,
}

impl Key {
    pub(super) fn new(screen: &Screen, menu: &Menu) -> Self {
        let items = menu.items(screen).into_iter();
        Self {
            anchor: menu.anchor,
            items: items
                .map(|item| (item, label(item, menu, screen)))
                .collect(),
        }
    }
}

/// An item's text. The checked tabs are counted, and named as several unless
/// only one is checked.
fn label(item: Item, menu: &Menu, screen: &Screen) -> String {
    let checked = menu.row().is_none().then(|| menu.tabs(screen).len());
    let several = checked.is_some_and(|count| count > 1);
    let button = match item {
        Item::Toggle => {
            let mut groups = screen.groups.iter();
            let collapsed = groups
                .find(|group| menu.row() == Some(Row::Group(group.id)))
                .is_some_and(|group| group.collapsed);
            return if collapsed {
                "Expand Group"
            } else {
                "Collapse Group"
            }
            .into();
        }
        Item::CloseToLeft => return Command::CloseTabsToLeft.label().into(),
        Item::CloseToRight => return Command::CloseTabsToRight.label().into(),
        Item::Button(button) => button,
    };
    let grouped = |tab: &&TabSummary| matches!(tab.placement, Placement::Group(_));
    match (button, checked) {
        (Button::Pin, _) if several => "Pin Tabs",
        (Button::Pin, _) => "Pin Tab",
        (Button::Unpin, _) if several => "Unpin Tabs",
        (Button::Unpin, _) => "Unpin Tab",
        (Button::AddToGroup, None) if menu.tabs(screen).iter().any(grouped) => {
            "Add to Another Group…"
        }
        (Button::AddToGroup, _) => "Add to Group…",
        (Button::Ungroup, _) => "Remove from Group",
        (Button::Move, _) => "Move to Session…",
        (Button::Close, Some(1)) => "Close 1 Tab",
        (Button::Close, Some(count)) => {
            return format!("Close {} Tabs", crate::text::grouped(count as u64));
        }
        (Button::Close, None) => "Close Tab",
        (Button::RenameGroup, _) => "Rename Group…",
        (Button::UngroupAll, _) => "Ungroup All",
        (Button::CloseGroup, _) => "Close Group",
        (Button::UnpinAll, _) => "Unpin All",
        (Button::ClosePinned, _) => "Close Pinned",
        // Only the pane offers these.
        (Button::MultiSelect | Button::SelectAll | Button::ClearSelection | Button::Details, _) => {
            ""
        }
    }
    .into()
}

fn closes(item: Item) -> bool {
    match item {
        Item::Toggle => false,
        Item::CloseToLeft | Item::CloseToRight => true,
        Item::Button(button) => {
            matches!(
                button,
                Button::Close | Button::CloseGroup | Button::ClosePinned
            )
        }
    }
}

/// A box of `width` by `height` cells whose left side is at `x`, on the row
/// below `row` or, without room there, on the rows above it. It moves left as
/// far as it must to stay in `area`. When neither side has room, it ends with
/// the last row.
fn place(area: Rect, (x, row): (u16, u16), width: u16, height: u16) -> Rect {
    let (width, height) = (width.min(area.width), height.min(area.height));
    let row = row.clamp(area.y, area.bottom() - 1);
    let y = if row + 1 + height <= area.bottom() {
        row + 1
    } else if row >= area.y + height {
        row - height
    } else {
        area.bottom() - height
    };
    Rect::new(x.clamp(area.x, area.right() - width), y, width, height)
}

impl LayoutSnapshot {
    /// Put the menu over this layout, whose targets are only drawn from now on.
    pub(super) fn add_tab_menu(&mut self, app: &AppState, menu: &Menu) {
        let under = self.clone();
        self.targets.clear();
        let at = match menu.anchor {
            Anchor::Pointer(x, y) => (x, y),
            Anchor::Control(control) => {
                // A pinned tab without a heading is behind the slot.
                let area = under.target_area(control);
                let area = area.or_else(|| under.target_area(Control::TabPins));
                let area = area.unwrap_or(Rect::new(self.area.x, self.area.y, 1, 1));
                let indent = match control {
                    Control::TabsRow(_) => ROW_INDENT,
                    _ => 0,
                };
                (area.x + indent, area.y)
            }
        };
        self.under = Some(Box::new(under));
        let items = Key::new(&app.screen, menu).items;
        let widest = items.iter().map(|(_, label)| label.width()).max();
        // A space on either side of the label, and the border.
        let width = widest.unwrap_or_default() as u16 + 4;
        let overlay = place(self.area, at, width, items.len() as u16 + 2);
        self.overlay = Some(overlay);
        for (y, (item, _)) in (overlay.y + 1..overlay.bottom() - 1).zip(items) {
            let row = Rect::new(overlay.x + 1, y, overlay.width - 2, 1);
            self.add(Control::TabMenuItem(item), row);
        }
    }
}

/// Draw the menu over the surface that is already drawn.
pub(super) fn render(frame: &mut Frame<'_>, app: &AppState, layout: &LayoutSnapshot, menu: &Menu) {
    let Some(overlay) = layout.overlay else {
        return;
    };
    clear_box(frame, overlay);
    frame.render_widget(Block::default().borders(Borders::ALL), overlay);
    for target in &layout.targets {
        let Control::TabMenuItem(item) = target.control else {
            continue;
        };
        let mut style = Style::new();
        if closes(item) {
            style = style.fg(Color::Red);
        }
        if app.focus == Some(target.control) {
            style = style.add_modifier(Modifier::REVERSED);
        }
        let text = format!(" {}", label(item, menu, &app.screen));
        frame.render_widget(
            Paragraph::new(fit_cells(&text, target.area.width)).style(style),
            target.area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stage 07, C3: the box is beside its row and on the screen.
    #[test]
    fn the_box_is_below_its_row_or_above_it() {
        let area = Rect::new(0, 0, 60, 20);
        for (at, expected) in [
            ((10, 0), (10, 1)),
            // The last place at the right, and one too far.
            ((40, 5), (40, 6)),
            ((41, 5), (40, 6)),
            ((59, 5), (40, 6)),
            // The last place below, and then above.
            ((10, 13), (10, 14)),
            ((10, 14), (10, 8)),
            ((10, 19), (10, 13)),
        ] {
            let placed = place(area, at, 20, 6);
            assert_eq!((placed.x, placed.y), expected, "{at:?}");
            assert_eq!((placed.width, placed.height), (20, 6));
        }
        // Without room on either side, it ends with the last row.
        let low = Rect::new(0, 0, 40, 8);
        assert_eq!(place(low, (0, 3), 20, 6), Rect::new(0, 2, 20, 6));
        assert_eq!(place(low, (0, 1), 20, 6), Rect::new(0, 2, 20, 6));
        // A window too small for it, and a place outside the window.
        let tiny = Rect::new(0, 0, 10, 4);
        assert_eq!(place(tiny, (3, 1), 20, 6), tiny);
        assert_eq!(place(area, (70, 30), 20, 6), Rect::new(40, 13, 20, 6));
    }
}
