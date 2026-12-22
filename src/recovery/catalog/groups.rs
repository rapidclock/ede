//! Pinned tabs and tab groups: where a tab sits, what a group is, and the
//! rules for names, colors and display order that every window shares.
//!
//! These are plain values and functions. The transactions that change them are
//! in [`registry::placement`](super::registry), and the audit in
//! [`audit`](super::audit) holds every published catalog to their invariants.

use super::Id;
use std::{collections::HashMap, error, fmt, io};
use unicase::UniCase;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How many colors a group can have; a stored color index is below it.
pub(crate) const COLORS: u8 = 8;
/// The widest name a user can give a group, in terminal cells.
pub(crate) const NAME_CELLS: usize = 24;
/// The longest stored group name. Unlike the width, which depends on a
/// release's Unicode tables, the audit enforces it.
pub(crate) const NAME_BYTES: usize = 96;
/// The built-in section's name, which no group can take.
const RESERVED: &str = "Pinned";

/// Where a tab sits in its session. A tab is in exactly one place.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum Placement {
    #[default]
    Ungrouped,
    Pinned,
    /// In the group with this ID, which belongs to the tab's own session.
    Group(Id),
}

/// A named, colored set of tabs of one session. It exists only while it has
/// at least one tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Group {
    pub(crate) id: Id,
    pub(crate) session: Id,
    /// The catalog generation that created the group: groups are shown in
    /// creation order.
    pub(crate) created: u64,
    pub(crate) name: String,
    /// An index into the group colors, below [`COLORS`].
    pub(crate) color: u8,
    /// Whether a window attaching to the session starts with the group
    /// collapsed. Each window then keeps its own state.
    pub(crate) collapsed: bool,
}

/// Why a proposed group name was refused. The text is what the user reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NameError {
    Empty,
    TooLong,
    Control,
    Reserved,
    /// Another group of the session has the name, spelled like this.
    Taken(String),
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Name the group."),
            Self::TooLong => write!(f, "Use at most {NAME_CELLS} cells."),
            Self::Control => f.write_str("Use printable characters."),
            Self::Reserved => write!(f, "{RESERVED} is reserved."),
            Self::Taken(name) => write!(f, "A group named {name} already exists."),
        }
    }
}

impl error::Error for NameError {}

/// The two spellings name the same group: names differ by more than case.
fn same_name(a: &str, b: &str) -> bool {
    UniCase::new(a) == UniCase::new(b)
}

/// Check a name a user typed and return it trimmed.
///
/// `others` are the names of the session's other groups; when renaming, leave
/// out the group's own. Dialogs and the registry both use this function, so
/// they refuse a name for the same reason.
pub(crate) fn check_name<'a>(
    name: &str,
    others: impl IntoIterator<Item = &'a str>,
) -> Result<String, NameError> {
    let name = name.trim();
    if name.chars().any(char::is_control) {
        return Err(NameError::Control);
    }
    // Counted as drawn, one grapheme at a time.
    let cells: usize = name.graphemes(true).map(UnicodeWidthStr::width).sum();
    if cells == 0 {
        return Err(NameError::Empty);
    }
    if cells > NAME_CELLS || name.len() > NAME_BYTES {
        return Err(NameError::TooLong);
    }
    if same_name(name, RESERVED) {
        return Err(NameError::Reserved);
    }
    match others.into_iter().find(|other| same_name(name, other)) {
        Some(other) => Err(NameError::Taken(other.to_owned())),
        None => Ok(name.to_owned()),
    }
}

/// Whether a stored name is valid on its own; the audit checks uniqueness.
///
/// The width is not checked, so a later release with other width tables can
/// still read the profile.
pub(super) fn valid_stored_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.len() <= NAME_BYTES
        && !name.chars().any(char::is_control)
        && !same_name(name, RESERVED)
}

/// Choose a color for a new group, given the colors of the session's groups.
///
/// The choice is uniform among the colors no group has or, when all are
/// taken, among those the fewest groups have. `random` supplies the chance, so
/// a test can fix the result; elsewhere use [`random`].
pub(crate) fn pick_color(used: impl IntoIterator<Item = u8>, random: u64) -> u8 {
    let mut counts = [0usize; COLORS as usize];
    for color in used {
        if let Some(count) = counts.get_mut(usize::from(color)) {
            *count += 1;
        }
    }
    let fewest = counts.iter().min().copied().unwrap_or_default();
    let free: Vec<u8> = (0..COLORS)
        .filter(|color| counts[usize::from(*color)] == fewest)
        .collect();
    free[(random % free.len() as u64) as usize]
}

/// A random value for [`pick_color`], from the source of fresh IDs.
pub(crate) fn random() -> io::Result<u64> {
    Ok(Id::fresh()?.0 as u64)
}

/// A sort key that puts a session's tabs in display order: pinned tabs, then
/// each group in creation order with its tabs, then the ungrouped tabs. Within
/// a section, tabs are sorted by their catalog order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct DisplayKey {
    rank: Rank,
    order: u64,
}

/// The sections of a session in display order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Rank {
    Pinned,
    Group(u64, Id),
    Ungrouped,
}

/// The display order of a session's sections, taken from its groups.
#[derive(Debug, Default)]
pub(crate) struct DisplayOrder(HashMap<Id, u64>);

impl DisplayOrder {
    pub(crate) fn new<'a>(groups: impl IntoIterator<Item = &'a Group>) -> Self {
        Self(
            groups
                .into_iter()
                .map(|group| (group.id, group.created))
                .collect(),
        )
    }

    /// The key of a tab with this placement and catalog order. A group that
    /// is not known sorts after the others.
    pub(crate) fn key(&self, placement: Placement, order: u64) -> DisplayKey {
        let rank = match placement {
            Placement::Pinned => Rank::Pinned,
            Placement::Group(id) => Rank::Group(self.0.get(&id).copied().unwrap_or(u64::MAX), id),
            Placement::Ungrouped => Rank::Ungrouped,
        };
        DisplayKey { rank, order }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// C5: every rule reports its own message, and a valid name is trimmed.
    #[test]
    fn names_are_checked_with_their_messages() {
        let others = ["Docs", "Straße"];
        let check = |name: &str| check_name(name, others).map_err(|error| error.to_string());
        for (name, message) in [
            ("", "Name the group."),
            (" \t ", "Name the group."),
            // Nothing would be drawn for a zero-width space alone.
            ("\u{200b}", "Name the group."),
            ("a\u{7}b", "Use printable characters."),
            ("a\nb", "Use printable characters."),
            ("Pinned", "Pinned is reserved."),
            (" pINNED ", "Pinned is reserved."),
            ("Docs", "A group named Docs already exists."),
            ("dOCS", "A group named Docs already exists."),
            ("STRASSE", "A group named Straße already exists."),
        ] {
            assert_eq!(check(name), Err(message.to_owned()), "{name:?}");
        }
        assert_eq!(check("  Pinned tabs "), Ok("Pinned tabs".to_owned()));
    }

    /// C5: 24 cells and 96 bytes are allowed and one more of either is not,
    /// counting wide characters twice and combining marks not at all.
    #[test]
    fn names_are_limited_in_cells_and_bytes() {
        let too_long = Err(NameError::TooLong);
        let check = |name: &str| check_name(name, []).map(|_| ());
        assert_eq!(check(&"a".repeat(24)), Ok(()));
        assert_eq!(check(&"a".repeat(25)), too_long);
        assert_eq!(check(&"\u{6f22}".repeat(12)), Ok(()));
        assert_eq!(check(&"\u{6f22}".repeat(13)), too_long);
        assert_eq!(check(&format!("{}a", "\u{6f22}".repeat(12))), too_long);
        // One cell and two bytes a mark: 24 cells with 36 marks is 96 bytes.
        let marked = |marks: usize| format!("{}{}", "a".repeat(24), "\u{301}".repeat(marks));
        assert_eq!(marked(36).len(), NAME_BYTES);
        assert_eq!(check(&marked(36)), Ok(()));
        assert_eq!(check(&marked(37)), too_long);
        assert_eq!(NameError::TooLong.to_string(), "Use at most 24 cells.");
    }

    /// C6: a new group never repeats a color while one is free, every free
    /// color can be drawn, and full sessions stay balanced.
    #[test]
    fn colors_are_drawn_from_the_least_used() {
        let mut used = Vec::new();
        for round in 0..3 {
            for taken in 0..usize::from(COLORS) {
                let start = usize::from(COLORS) * round;
                let free: Vec<u8> = (0..COLORS)
                    .filter(|color| !used[start..].contains(color))
                    .collect();
                assert_eq!(free.len(), usize::from(COLORS) - taken);
                let mut drawn: Vec<u8> = (0..free.len() as u64)
                    .map(|random| pick_color(used.iter().copied(), random))
                    .collect();
                drawn.sort_unstable();
                assert_eq!(drawn, free);
                used.push(pick_color(used.iter().copied(), 0x9e37_79b9_7f4a_7c15));
            }
        }
        // A color this release does not know is not counted.
        assert_eq!(pick_color([200, 1, 2, 3, 4, 5, 6, 7], u64::MAX), 0);
    }

    /// Pinned tabs come first, then groups by creation and ID, then the rest,
    /// each by catalog order.
    #[test]
    fn display_order_is_pinned_groups_ungrouped() {
        let group = |id, created| Group {
            id: Id(id),
            session: Id(1),
            created,
            name: format!("G{id}"),
            color: 0,
            collapsed: false,
        };
        let order = DisplayOrder::new(&[group(9, 4), group(8, 5), group(7, 5)]);
        let mut tabs = [
            (Placement::Ungrouped, 0),
            (Placement::Group(Id(6)), 1),
            (Placement::Group(Id(8)), 2),
            (Placement::Group(Id(7)), 4),
            (Placement::Group(Id(7)), 3),
            (Placement::Group(Id(9)), 5),
            (Placement::Pinned, 7),
            (Placement::Pinned, 6),
            (Placement::Ungrouped, 8),
        ];
        tabs.sort_by_key(|(placement, at)| order.key(*placement, *at));
        assert_eq!(
            tabs.map(|(_, order)| order),
            [6, 7, 5, 3, 4, 2, 1, 0, 8],
            "{tabs:?}"
        );
    }
}
