//! Geometry and drawing of the folder session side panel and Folder Options.
//!
//! The panel takes columns from the left of the content rectangle, between
//! the two workspace rules: the panel itself, then a one-column divider. A
//! collapsed panel leaves a one-column `›` strip. [`FolderLayout::left`] is
//! the number of columns taken, so [`LayoutSnapshot::content`] and
//! everything derived from it (document size, caret, pointer hits, drag
//! autoscroll, Find placement) use the reduced rectangle.

use super::{Control, LayoutSnapshot, STATUS_BAR_STYLE, fit_cells};
use crate::{
    app::{
        AppState,
        folder::{Geometry, Panel, geometry, tree::Kind, tree::RowKind},
    },
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// Labels of the action row, in [`Control::FolderAction`] order.
pub(crate) const ACTION_LABELS: [&str; 4] = ["+File", "+Dir", "Ren", "Del"];
/// Header buttons, right-aligned: Folder Options, then collapse.
const HEADER_BUTTONS: [(Control, &str); 2] = [
    (Control::FolderOptions, "⚙"),
    (Control::FolderCollapse, "‹"),
];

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
            left: 1,
        }),
        Geometry::Open(width) => {
            let header = 1 + u16::from(panel.show_buttons);
            let tree_top = (top + header).min(bottom);
            Some(FolderLayout {
                panel: Rect::new(area.x, top, width, height),
                tree: Rect::new(area.x, tree_top, width, bottom - tree_top),
                divider: Some(Rect::new(area.x + width, top, 1, height)),
                collapsed: false,
                left: width + 1,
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
        if let Some(divider) = folder.divider {
            self.add(Control::FolderDivider, divider);
        }
    }

    /// The next panel control for Tab inside the panel: header buttons,
    /// action row, then the tree.
    pub(crate) fn next_folder(&self, current: Option<Control>, backwards: bool) -> Option<Control> {
        self.next_when(current, backwards, |control| {
            matches!(
                control,
                Control::FolderOptions
                    | Control::FolderCollapse
                    | Control::FolderAction(_)
                    | Control::FolderTree
            )
        })
        .or(Some(Control::FolderTree))
    }
}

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
        frame.render_widget(
            Paragraph::new("›").style(STATUS_BAR_STYLE.add_modifier(Modifier::BOLD)),
            Rect::new(folder.panel.x, folder.panel.y, 1, 1),
        );
        return;
    }
    if let Some(divider) = folder.divider {
        frame.render_widget(
            Block::new().borders(Borders::LEFT).style(STATUS_BAR_STYLE),
            divider,
        );
    }
    let area = folder.panel;
    // Header: the folder's name, then the right-aligned buttons.
    let buttons = HEADER_BUTTONS
        .iter()
        .filter_map(|(control, _)| layout.target_area(*control))
        .map(|rect| rect.x)
        .min()
        .unwrap_or(area.right());
    let name_cells = buttons.saturating_sub(area.x + 1);
    frame.render_widget(
        Paragraph::new(fit_cells(&safe(&panel.name), name_cells))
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
    // Disabled until stages 03 and 04: dim regardless of role.
    for (index, label) in ACTION_LABELS.iter().enumerate() {
        let control = Control::FolderAction(index as u8);
        if let Some(rect) = layout.target_area(control) {
            let focused = app.focus == Some(control);
            frame.render_widget(
                Paragraph::new(bracket(label, focused))
                    .style(focus_style(focused).add_modifier(Modifier::DIM)),
                rect,
            );
        }
    }
    let focused = app.focus == Some(Control::FolderTree);
    let rows = panel.tree.rows();
    for offset in 0..folder.tree.height {
        let index = panel.top + usize::from(offset);
        let Some(row) = rows.get(index) else {
            break;
        };
        let y = folder.tree.y + offset;
        let indent = (2 * row.depth).min(usize::from(area.width)) as u16;
        let x = area.x + indent;
        let cells = area.width - indent;
        let selected = index == panel.cursor;
        match &row.kind {
            RowKind::Entry { kind, expanded, .. } => {
                let (indicator, color, name) = match kind {
                    Kind::Folder => (
                        if *expanded { "v" } else { ">" },
                        Color::Yellow,
                        Style::default().fg(Color::Cyan),
                    ),
                    Kind::File | Kind::Special => ("-", Color::Magenta, Style::default()),
                };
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
                    frame.render_widget(
                        Paragraph::new(fit_cells(&row.label(), cells - 2)).style(name),
                        Rect::new(x + 2, y, cells - 2, 1),
                    );
                }
            }
            _ => {
                frame.render_widget(
                    Paragraph::new(fit_cells(&safe(&row.label()), cells))
                        .style(Style::default().add_modifier(Modifier::DIM)),
                    Rect::new(x, y, cells, 1),
                );
            }
        }
        if selected {
            let mut style = Style::default().add_modifier(Modifier::REVERSED);
            if !focused {
                style = style.add_modifier(Modifier::DIM);
            }
            frame
                .buffer_mut()
                .set_style(Rect::new(area.x, y, area.width, 1), style);
        }
    }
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

/// Neutral-role buttons: default foreground, bold and cyan when focused.
fn focus_style(focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}
