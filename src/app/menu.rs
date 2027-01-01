//! Category and command navigation for the Actions pane.

use super::{Command, Movement};

/// Categories are ordered for both keyboard navigation and rendering.
pub(crate) const GROUPS: &[(&str, &[Command])] = &[
    (
        "File",
        &[
            Command::New,
            Command::Open,
            Command::OpenUrl,
            Command::Save,
            Command::SaveAs,
            Command::SaveAll,
            Command::SaveCopy,
            Command::Recovery,
            Command::RetryRefresh,
            Command::Quit,
        ],
    ),
    (
        "Edit",
        &[
            Command::Undo,
            Command::Redo,
            Command::Cut,
            Command::Copy,
            Command::Paste,
            Command::SelectAll,
            Command::SelectNextOccurrence,
            Command::SkipOccurrence,
            Command::SelectAllOccurrences,
            Command::GoTo,
        ],
    ),
    ("Search", &[Command::Find, Command::Replace]),
    (
        "Tabs",
        &[
            Command::Tabs,
            Command::CloseTab,
            Command::TabDetails,
            Command::TogglePinTab,
            Command::AddTabToGroup,
            Command::RemoveTabFromGroup,
            Command::CollapseTabGroup,
            Command::CloseTabsToLeft,
            Command::CloseTabsToRight,
            Command::TabContextMenu,
        ],
    ),
    (
        "Highlighting",
        &[
            Command::Language,
            Command::SyntaxTheme,
            Command::ReloadHighlighting,
            Command::RetryHighlighting,
        ],
    ),
    (
        "Streams",
        &[
            Command::FollowFile,
            Command::FollowRemoteFile,
            Command::ToggleFollow,
            Command::TogglePoll,
            Command::RefreshRemote,
            Command::RetryFinish,
            Command::ExportRetained,
        ],
    ),
    (
        "Settings",
        &[
            Command::Settings,
            Command::ReloadSettings,
            Command::ToggleLineNumbers,
            Command::MouseCapture,
        ],
    ),
    (
        "Sessions",
        &[
            Command::Sessions,
            Command::DisconnectServer,
            Command::ReconnectServer,
        ],
    ),
    (
        "Folder",
        &[
            Command::ToggleFolderPanel,
            Command::FocusFolderPanel,
            Command::FolderOptions,
            Command::WidenFolderPanel,
            Command::NarrowFolderPanel,
            Command::FolderContextMenu,
            Command::NewFolderFile,
            Command::NewFolderDirectory,
            Command::RenameFolderEntry,
            Command::DeleteFolderEntry,
            Command::RefreshFolderPanel,
        ],
    ),
    ("Help", &[Command::Help, Command::About, Command::Suspend]),
];

/// Selection and focus are independent so the current category stays visible.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Menu {
    pub category: usize,
    pub row: usize,
    pub commands_focused: bool,
}

impl Menu {
    pub(crate) fn commands(self) -> &'static [Command] {
        GROUPS[self.category].1
    }

    /// Select a new category and start at its first command.
    pub(crate) fn select(&mut self, category: usize) {
        if self.category != category {
            self.category = category;
            self.row = 0;
        }
    }

    /// Move and focus within the requested column, keeping selections in bounds.
    pub(crate) fn move_in(&mut self, commands: bool, movement: Movement, rows: u16) {
        self.commands_focused = commands;
        let (selected, count) = if commands {
            (self.row, self.commands().len())
        } else {
            (self.category, GROUPS.len())
        };
        let next = match movement {
            Movement::Up => selected.saturating_sub(1),
            Movement::Down => selected + 1,
            Movement::PageUp => selected.saturating_sub(usize::from(rows)),
            Movement::PageDown => selected + usize::from(rows),
            Movement::Home | Movement::Start => 0,
            Movement::End | Movement::Finish => count - 1,
            Movement::Left | Movement::Right => selected,
        }
        .min(count - 1);
        if commands {
            self.row = next;
        } else {
            self.select(next);
        }
    }

    /// Encode the selected targets in the layout signature for pointer capture.
    pub(crate) fn layout_key(self) -> u64 {
        ((self.category as u64) << 32) | self.row as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(category: usize, row: usize) -> Menu {
        Menu {
            category,
            row,
            commands_focused: false,
        }
    }

    /// Every movement keeps the selection within its column, and moving
    /// categories starts the new one at its first command.
    #[test]
    fn move_in_clamps_every_movement() {
        let last = GROUPS.len() - 1;
        for (movement, from, rows, to) in [
            (Movement::Up, 0, 5, 0),
            (Movement::Up, 2, 5, 1),
            (Movement::Down, last, 5, last),
            (Movement::Down, 0, 5, 1),
            (Movement::PageUp, 1, 5, 0),
            (Movement::PageDown, 0, 50, last),
            (Movement::Home, last, 5, 0),
            (Movement::Start, last, 5, 0),
            (Movement::End, 0, 5, last),
            (Movement::Finish, 0, 5, last),
            (Movement::Left, 1, 5, 1),
            (Movement::Right, 1, 5, 1),
        ] {
            let mut categories = menu(from, 3);
            categories.move_in(false, movement, rows);
            assert_eq!(
                categories.category, to,
                "categories {movement:?} from {from}"
            );
            assert!(!categories.commands_focused);
            if to != from {
                assert_eq!(categories.row, 0, "a new category starts at its top");
            } else {
                assert_eq!(categories.row, 3);
            }
        }
        for (category, (_, commands)) in GROUPS.iter().enumerate() {
            let count = commands.len();
            for (movement, from, rows, to) in [
                (Movement::Up, 0, 3, 0),
                (Movement::Down, count - 1, 3, count - 1),
                (Movement::PageDown, 0, 3, 3.min(count - 1)),
                (
                    Movement::PageUp,
                    count - 1,
                    3,
                    (count - 1).saturating_sub(3),
                ),
                (Movement::PageDown, 0, u16::MAX, count - 1),
                (Movement::Home, count - 1, 3, 0),
                (Movement::End, 0, 3, count - 1),
            ] {
                let mut commands = menu(category, from);
                commands.move_in(true, movement, rows);
                assert_eq!(commands.row, to, "{category} {movement:?} from {from}");
                assert_eq!(commands.category, category);
                assert!(commands.commands_focused);
            }
        }
    }

    /// Every menu group offers at least one command, so `count - 1` is safe.
    #[test]
    fn every_group_has_commands() {
        assert!(GROUPS.iter().all(|(_, commands)| !commands.is_empty()));
    }
}
