//! The tab strip: the first row left of the header buttons, and the group
//! colors in the rule under it.
//!
//! The strip has two areas. Pinned tabs come first in an area that never
//! scrolls and ends with `║`. Everything else follows in the scrolling area:
//! each group's chip with its tabs, unless the group is collapsed, and then
//! the ungrouped tabs. The scrolling area moves by [`Unit`]s, and a counted
//! arrow on each side says how many tabs are out of view there.
//!
//! [`LayoutSnapshot::add_tab_strip`] places everything as pointer targets, and
//! [`render`] draws one target. Widths are terminal cells.

use super::{
    ACCENT_BLUE, Control, LayoutSnapshot, fit_cells,
    groups::{chip_style, group_color},
    tab_text,
};
use crate::{
    app::AppState,
    editor::{GroupSummary, Screen, TabId, TabSummary},
    recovery::{Id, catalog::Placement},
    text::safe,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    sync::Arc,
};
use unicode_width::UnicodeWidthStr;

/// Widest tab heading label, including its markers and trailing space.
const MAX_TAB_LABEL: u16 = 30;
/// Narrowest a heading label shrinks before tabs are hidden behind arrows.
const MIN_TAB_LABEL: u16 = 16;
/// Narrowest a chip's name shrinks before tabs are hidden behind arrows.
const MIN_CHIP_NAME: u16 = 8;
/// Widest and narrowest label of a pinned heading, without its `▪`.
const MAX_PIN_LABEL: u16 = 11;
const MIN_PIN_LABEL: u16 = 4;
/// Marks a pinned heading and the slot for the pinned tabs that do not fit.
const PIN: &str = "▪";
/// Cells reserved before the scrolling area while tabs are hidden: `‹`, three
/// digits and the first item's left divider. The slot is wider when the count
/// can have more digits. With at most 100 tabs the narrowest strips drop the
/// cell for the third digit.
const LEFT_ARROW_SLOT: u16 = 5;
/// Fewest heading cells (label and `×`) worth keeping arrows for.
const MIN_ARROWED_HEADING: u16 = 3;
/// Fewest cells of a chip beside its first heading: ` … ▸ ` and a divider.
const MIN_EXPANDED_CHIP: u16 = 6;
/// Cells between the strip and the header buttons: `│` and a blank.
const STRIP_DIVIDER: u16 = 2;

/// The scrolling area's visible window, kept for scrolling and arrow labels.
/// Positions count [`Unit`]s.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TabScroll {
    /// The whole strip's cells; the wheel scrolls it anywhere inside.
    pub(crate) area: Rect,
    /// Index of the first visible unit.
    pub(crate) start: usize,
    /// One past the last visible unit.
    pub(crate) end: usize,
    /// How many units there are.
    pub(crate) total: usize,
    /// The largest useful `start`: the one that just shows the last unit.
    pub(crate) last_start: usize,
    /// How many tabs are hidden on the left and on the right.
    pub(crate) hidden: (usize, usize),
    /// A chip and its first heading are too wide for the area together, so
    /// each is a unit of its own.
    split: bool,
}

/// A scroll unit, by what it begins with. It names the unit across changes to
/// the strip: a group's chip is the same one whether collapsed or not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StripAnchor {
    Tab(TabId),
    Group(Id),
}

/// Where the user left the scrolling area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StripStart {
    pub(crate) first: StripAnchor,
    /// Move on from `first` as far as it takes to show this.
    pub(crate) reveal: Option<StripAnchor>,
}

/// One thing in the scrolling area.
enum Item<'a> {
    Chip(Chip<'a>),
    Heading(&'a TabSummary),
}

/// A group's pseudo-tab.
struct Chip<'a> {
    group: &'a GroupSummary,
    /// The name without control characters.
    name: String,
    /// `!` and `*` for the tabs that a collapsed chip stands for.
    marks: String,
}

impl Chip<'_> {
    /// The chip in `cells`: ` Docs ▸ `, or ` Build 3 ▾ ` when collapsed. The
    /// name is cut first, down to one cell. In a very narrow strip the blanks
    /// around the chip go next, then its marks, its name, and its count.
    fn text(&self, cells: u16) -> String {
        let (before, after) = self.around();
        let around = (before.width() + after.width()) as u16;
        if cells > around {
            let name = fit_cells(&self.name, cells - around);
            return format!("{before}{name}{after}");
        }
        let name = fit_cells(&self.name, 1);
        let after = after.trim_end();
        let arrow = after.split(' ').next_back().unwrap_or_default();
        let shorter = [
            format!("{before}{name}{after}").trim().to_owned(),
            format!("{name}{after}"),
            after.trim().to_owned(),
            after.replace(' ', ""),
        ];
        let fits = |text: &String| text.width() <= usize::from(cells);
        shorter
            .into_iter()
            .find(fits)
            .unwrap_or_else(|| arrow.to_owned())
    }

    /// What stands before and after the name.
    fn around(&self) -> (String, String) {
        let before = if self.marks.is_empty() {
            " ".into()
        } else {
            format!(" {} ", self.marks)
        };
        let after = if self.group.collapsed {
            format!(" {} ▾ ", self.group.tabs)
        } else {
            " ▸ ".into()
        };
        (before, after)
    }
}

/// The widths of one item.
#[derive(Clone, Copy)]
struct Size {
    chip: bool,
    /// Label cells at full length.
    natural: u16,
    /// Label cells before anything is hidden.
    least: u16,
    /// Label cells when only one unit is shown and even that does not fit.
    floor: u16,
    /// Cells of the close target after the label.
    close: u16,
}

impl Item<'_> {
    fn size(&self) -> Size {
        match self {
            Self::Chip(chip) => {
                let (before, after) = chip.around();
                let around = (before.width() + after.width()) as u16;
                let name = chip.name.width() as u16;
                Size {
                    chip: true,
                    natural: around + name,
                    least: around + name.min(MIN_CHIP_NAME),
                    floor: around + name.min(1),
                    close: 0,
                }
            }
            Self::Heading(tab) => {
                let natural = tab_label_width(tab);
                Size {
                    chip: false,
                    natural,
                    least: natural.min(MIN_TAB_LABEL),
                    floor: natural.min(MIN_ARROWED_HEADING - 1),
                    close: 1,
                }
            }
        }
    }

    /// The group the item belongs to in the strip.
    fn group(&self) -> Option<Id> {
        match self {
            Self::Chip(chip) => Some(chip.group.id),
            Self::Heading(tab) => match tab.placement {
                Placement::Group(id) => Some(id),
                _ => None,
            },
        }
    }
}

/// How many tabs are hidden on each side of the units from `start` to `end`.
fn hidden(units: &[Unit], start: usize, end: usize) -> (usize, usize) {
    let shown = units[end - 1].before + units[end - 1].tabs;
    let total = units.last().map_or(0, |unit| unit.before + unit.tabs);
    (units[start].before, total - shown)
}

/// What scrolls as one: an expanded group's chip with its first heading (see
/// [`Scrolling::split`]), a collapsed chip, or any other heading.
#[derive(Clone, Copy, Debug)]
struct Unit {
    /// Its items, from the first to one past the last.
    first: usize,
    end: usize,
    /// How many tabs are hidden when it is.
    tabs: usize,
    /// How many tabs the units before it hide.
    before: usize,
}

/// Everything in the scrolling area, in display order.
struct Scrolling<'a> {
    items: Vec<Item<'a>>,
    /// The size of each item, worked out when it is first asked for: only
    /// those of the items near the ones shown are needed.
    sizes: Vec<OnceCell<Size>>,
    units: Vec<Unit>,
}

impl<'a> Scrolling<'a> {
    fn new(screen: &'a Screen) -> Self {
        let mut items = Vec::new();
        let mut units = Vec::new();
        let mut before = 0;
        for (placement, tabs) in runs(&screen.tabs) {
            let group = match placement {
                Placement::Pinned => continue,
                Placement::Ungrouped => None,
                Placement::Group(id) => screen.groups.iter().find(|group| group.id == id),
            };
            let mut first = items.len();
            if let Some(group) = group {
                items.push(Item::Chip(chip(group, tabs)));
                if group.collapsed {
                    units.push(Unit {
                        first,
                        end: first + 1,
                        tabs: group.tabs,
                        before,
                    });
                    before += group.tabs;
                    continue;
                }
            }
            for tab in tabs {
                items.push(Item::Heading(tab));
                units.push(Unit {
                    first,
                    end: items.len(),
                    tabs: 1,
                    before,
                });
                before += 1;
                first = items.len();
            }
        }
        Self {
            sizes: vec![OnceCell::new(); items.len()],
            items,
            units,
        }
    }

    fn size(&self, item: usize) -> Size {
        *self.sizes[item].get_or_init(|| self.items[item].size())
    }

    /// Make each expanded chip a unit of its own, for a strip that is too
    /// narrow to show it with its first heading. It then hides no tab itself.
    fn split(&mut self) {
        let split = |unit: &Unit| {
            let heading = unit.end - 1;
            let chip = (unit.first < heading).then_some(Unit {
                end: heading,
                tabs: 0,
                ..*unit
            });
            let rest = Unit {
                first: heading,
                ..*unit
            };
            chip.into_iter().chain([rest])
        };
        self.units = self.units.iter().flat_map(split).collect();
    }

    /// The unit that shows the tab, or its collapsed group's chip.
    fn unit_of(&self, anchor: StripAnchor, screen: &Screen) -> Option<usize> {
        let group = match anchor {
            StripAnchor::Tab(id) => {
                let shows = |unit: &Unit| {
                    self.items[unit.first..unit.end]
                        .iter()
                        .any(|item| matches!(item, Item::Heading(tab) if tab.id == id))
                };
                if let Some(unit) = self.units.iter().position(shows) {
                    return Some(unit);
                }
                match screen.tabs.iter().find(|tab| tab.id == id)?.placement {
                    Placement::Group(id) => id,
                    _ => return None,
                }
            }
            StripAnchor::Group(id) => id,
        };
        self.units.iter().position(
            |unit| matches!(&self.items[unit.first], Item::Chip(chip) if chip.group.id == group),
        )
    }

    fn anchor(&self, unit: usize) -> Option<StripAnchor> {
        Some(match &self.items[self.units.get(unit)?.first] {
            Item::Chip(chip) => StripAnchor::Group(chip.group.id),
            Item::Heading(tab) => StripAnchor::Tab(tab.id),
        })
    }
}

/// The tabs of each section, in display order: a section's tabs are side by
/// side.
fn runs(tabs: &[TabSummary]) -> impl Iterator<Item = (Placement, &[TabSummary])> {
    let runs = tabs.chunk_by(|a, b| a.placement == b.placement);
    runs.map(|run| (run[0].placement, run))
}

/// The tabs of the group `id`.
fn group_tabs(screen: &Screen, id: Id) -> &[TabSummary] {
    let mut runs = runs(&screen.tabs);
    let run = runs.find(|(placement, _)| *placement == Placement::Group(id));
    run.map_or(&[], |(_, tabs)| tabs)
}

/// The chip of `group`, which holds `tabs`.
fn chip<'a>(group: &'a GroupSummary, tabs: &[TabSummary]) -> Chip<'a> {
    let mut marks = String::new();
    if group.collapsed {
        if tabs.iter().any(|tab| tab.attention) {
            marks.push('!');
        }
        if tabs.iter().any(|tab| tab.modified) {
            marks.push('*');
        }
    }
    Chip {
        group,
        name: safe(&group.name),
        marks,
    }
}

/// The unit at `index` of `scroll`, to keep the strip there while it changes.
pub(crate) fn anchor_at(screen: &Screen, scroll: &TabScroll, index: usize) -> Option<StripAnchor> {
    let mut strip = Scrolling::new(screen);
    if scroll.split {
        strip.split();
    }
    strip.anchor(index)
}

/// Whether the strip still has a unit for `anchor`.
pub(crate) fn has_anchor(screen: &Screen, anchor: StripAnchor) -> bool {
    Scrolling::new(screen).unit_of(anchor, screen).is_some()
}

/// The first or last thing in the scrolling area, for the keyboard focus.
pub(crate) fn edge(screen: &Screen, last: bool) -> Option<Control> {
    let strip = Scrolling::new(screen);
    let item = if last {
        strip.items.last()
    } else {
        strip.items.first()
    };
    item.map(|item| match item {
        Item::Chip(chip) => Control::TabGroup(chip.group.id),
        Item::Heading(tab) => Control::Tab(tab.id),
    })
}

/// What moves the strip's targets besides the tabs and their labels: how many
/// tabs are pinned, and each group's chip.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Sections {
    pinned: usize,
    /// ID, collapsed or not, tabs, and the chip's width.
    groups: Vec<(Id, bool, usize, u16)>,
}

impl Sections {
    pub(super) fn new(screen: &Screen) -> Self {
        let runs: HashMap<_, _> = runs(&screen.tabs).collect();
        let tabs = |placement| runs.get(&placement).copied().unwrap_or_default();
        let width = |group: &GroupSummary| {
            let tabs = tabs(Placement::Group(group.id));
            Item::Chip(chip(group, tabs)).size().natural
        };
        let groups = screen.groups.iter();
        Self {
            pinned: tabs(Placement::Pinned).len(),
            groups: groups
                .map(|group| (group.id, group.collapsed, group.tabs, width(group)))
                .collect(),
        }
    }

    /// Whether at most the chips' widths differ, as when a tab in a collapsed
    /// group is modified.
    pub(super) fn only_widths_differ(&self, other: &Self) -> bool {
        let parts = |sections: &Self| {
            let groups = sections.groups.iter();
            let groups: Vec<_> = groups
                .map(|(id, open, tabs, _)| (*id, *open, *tabs))
                .collect();
            (sections.pinned, groups)
        };
        parts(self) == parts(other)
    }
}

/// Cells of the rule under the strip that show a group's color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct GroupRule {
    pub(super) area: Rect,
    /// An index into the group colors.
    pub(super) color: u8,
}

fn strip_label(tab: &TabSummary) -> String {
    format!("{} ", tab_text(tab))
}

/// A heading label's natural width: markers, name and trailing space, capped
/// at [`MAX_TAB_LABEL`] cells.
pub(super) fn tab_label_width(tab: &TabSummary) -> u16 {
    strip_label(tab).width().min(usize::from(MAX_TAB_LABEL)) as u16
}

/// What the layout depends on of the tabs and groups that the editor sends.
/// It is worked out once for each list: the terminal loop asks for it many
/// times a second.
#[derive(Default)]
pub(crate) struct StripKeys(RefCell<Known>);

/// The lists that `keys` describes. They are kept, so that no other ones can
/// come to be at their addresses.
#[derive(Default)]
struct Known {
    tabs: Arc<[TabSummary]>,
    groups: Arc<[GroupSummary]>,
    keys: StripKey,
}

#[derive(Clone, Default)]
pub(super) struct StripKey {
    /// Each tab with [`tab_label_width`].
    pub(super) widths: Arc<[(TabId, u16)]>,
    /// Each tab without its width, for when the strip has no targets.
    pub(super) tabs: Arc<[(TabId, u16)]>,
    pub(super) sections: Arc<Sections>,
}

impl StripKeys {
    pub(super) fn of(&self, screen: &Screen) -> StripKey {
        let mut known = self.0.borrow_mut();
        if !Arc::ptr_eq(&known.tabs, &screen.tabs) || !Arc::ptr_eq(&known.groups, &screen.groups) {
            let tabs = screen.tabs.iter();
            *known = Known {
                tabs: screen.tabs.clone(),
                groups: screen.groups.clone(),
                keys: StripKey {
                    widths: tabs
                        .clone()
                        .map(|tab| (tab.id, tab_label_width(tab)))
                        .collect(),
                    tabs: tabs.map(|tab| (tab.id, 0)).collect(),
                    sections: Sections::new(screen).into(),
                },
            };
        }
        known.keys.clone()
    }
}

/// A heading label fitted to `cells`: truncated with `…` and still followed
/// by the space before its `×`.
fn strip_text(tab: &TabSummary, cells: u16) -> String {
    let label = strip_label(tab);
    if label.width() <= usize::from(cells) {
        return label;
    }
    format!(
        "{} ",
        fit_cells(label.trim_end(), cells.saturating_sub(1).max(1))
    )
}

/// Hand out up to `free` cells one at a time, first label first, round after
/// round, to every label below its limit. Returns the cells left over.
fn grow(labels: &mut [u16], limit: impl Fn(usize) -> u16, mut free: u16) -> u16 {
    loop {
        let mut grew = false;
        for (index, label) in labels.iter_mut().enumerate() {
            if free > 0 && *label < limit(index) {
                *label += 1;
                free -= 1;
                grew = true;
            }
        }
        if !grew {
            return free;
        }
    }
}

/// The pinned area's contents.
#[derive(Debug, Default, Eq, PartialEq)]
struct Pinned {
    /// The headings shown, by their position among the pinned tabs, each with
    /// its label's cells.
    shown: Vec<(usize, u16)>,
    /// The slot for the tabs that are not shown.
    slot: Option<String>,
    /// Whether the area starts with a divider, as it does unless the slot
    /// alone would then take more than half of the strip.
    divider: bool,
}

impl Pinned {
    /// Fit headings with these `natural` label widths in `room` cells, the
    /// dividers on both ends included. The `active` tab is shown whenever any
    /// heading is.
    fn fit(natural: &[u16], active: Option<usize>, room: u16) -> Self {
        let total = natural.len();
        let least = |index: usize| natural[index].min(MIN_PIN_LABEL);
        for count in (1..=total).rev() {
            let mut shown: Vec<usize> = (0..count).collect();
            if let Some(active) = active.filter(|active| *active >= count) {
                shown[count - 1] = active;
            }
            let slot = (count < total).then(|| format!("{PIN}+{}", total - count));
            // The dividers, and each heading's `▪` and label.
            let slot_cells = slot.as_ref().map_or(0, |slot| slot.width() + 1);
            let cells = 1 + shown
                .iter()
                .map(|&i| 2 + usize::from(least(i)))
                .sum::<usize>();
            let Some(free) = usize::from(room).checked_sub(cells + slot_cells) else {
                continue;
            };
            let mut labels: Vec<u16> = shown.iter().map(|&index| least(index)).collect();
            grow(&mut labels, |index| natural[shown[index]], free as u16);
            return Self {
                shown: shown.into_iter().zip(labels).collect(),
                slot,
                divider: true,
            };
        }
        let slot = format!("{PIN}{total}");
        Self {
            shown: Vec::new(),
            divider: slot.width() + 2 <= usize::from(room),
            slot: Some(slot),
        }
    }
}

/// How the scrolling area marks hidden tabs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Arrows {
    /// Every tab fits, or is measured as if it might: arrows only for
    /// hidden sides, no slot.
    Plain,
    /// Tabs are hidden and the arrows fit at any count: a fixed left slot of
    /// this many cells, normally [`LEFT_ARROW_SLOT`] up to three digits.
    Slot(u16),
    /// Tabs are hidden but the strip is too narrow for arrows.
    None,
}

/// Cells a counted arrow uses.
fn arrow_width(hidden: usize) -> u16 {
    if hidden == 0 {
        0
    } else {
        hidden.ilog10() as u16 + 2
    }
}

/// The cells of the scrolling area, and what has to fit in them.
///
/// The area is followed by the header divider. Items start after a left
/// divider: at the left edge, or with [`Arrows::Slot`] after the fixed slot
/// that holds the left arrow whether or not it is shown, so the items keep
/// their column while scrolling. After pinned tabs `║` is that left divider.
/// Each item ends with a right divider; the last one may fall on the header
/// divider. The right arrow sits directly before the header divider.
struct Fitting<'a> {
    width: u16,
    strip: &'a Scrolling<'a>,
    arrows: Arrows,
    /// Cells of the left divider when there is no slot.
    edge: u16,
}

/// The items shown from one start.
#[derive(Debug)]
struct Shown {
    /// The items, from the first to one past the last.
    items: std::ops::Range<usize>,
    /// Label cells of each of them.
    labels: Vec<u16>,
    /// Column of the first item, after the left arrow or its slot.
    left: u16,
    /// Width of the `‹N` arrow, or 0 when there is none. It is a bare `‹` when
    /// only a chip, and none of its tabs, is out of view.
    prev: u16,
    /// Width of the `N›` arrow, or 0 when there is none.
    next: u16,
}

impl<'a> Fitting<'a> {
    /// Measure the units, with arrows if they overflow and there is room for a
    /// short heading beside two arrows of `widest` cells.
    fn new(width: u16, strip: &'a Scrolling<'a>, edge: u16, widest: u16) -> Self {
        let mut fitting = Self {
            width,
            strip,
            arrows: Arrows::Plain,
            edge,
        };
        if fitting.end(0) < strip.units.len() {
            let room = width.saturating_sub(1 + widest + MIN_ARROWED_HEADING);
            fitting.arrows = if room > widest {
                Arrows::Slot(room.min(LEFT_ARROW_SLOT.max(widest + 1)))
            } else {
                Arrows::None
            };
        }
        fitting
    }

    /// The cells before the first item, and of the arrows for these units.
    fn around(&self, start: usize, end: usize) -> (u16, u16, u16) {
        let (prev, next) = if self.arrows == Arrows::None {
            (0, 0)
        } else {
            let (before, after) = hidden(&self.strip.units, start, end);
            // A chip on its own hides no tab, but the arrow still leads to it.
            let least = u16::from(start > 0);
            (arrow_width(before).max(least), arrow_width(after))
        };
        let left = match self.arrows {
            Arrows::Slot(cells) => cells,
            Arrows::Plain | Arrows::None => self.edge,
        };
        (left, prev, next)
    }

    /// One past the last unit shown from `start`: as many units as fit with
    /// their labels at their least, and at least one.
    ///
    /// The last end that fits wins: showing the last unit drops the right
    /// arrow, so it can fit where the unit before it does not.
    fn end(&self, start: usize) -> usize {
        let mut end = start + 1;
        let mut cells = 0u16;
        for next in start + 1..=self.strip.units.len() {
            let unit = self.strip.units[next - 1];
            // With each item's right divider.
            cells += (unit.first..unit.end)
                .map(|item| self.strip.size(item))
                .map(|size| size.least + size.close + 1)
                .sum::<u16>();
            let (left, _, arrow) = self.around(start, next);
            // The last divider can share the header divider.
            let shared = u16::from(arrow == 0);
            if left + cells + arrow - shared > self.width {
                if cells - 1 > self.width {
                    break;
                }
                continue;
            }
            end = next;
        }
        end
    }

    /// The first start in `from..=unit` whose window reaches `unit`, or `unit`.
    /// Every unit takes a cell at least, so one that is further away than the
    /// strip is wide does not need to be tried.
    fn first_showing(&self, from: usize, unit: usize) -> usize {
        let nearest = unit.saturating_sub(usize::from(self.width) + 1);
        (from.max(nearest)..=unit)
            .find(|&start| self.end(start) > unit)
            .unwrap_or(unit)
    }

    /// Whether a chip has room beside its first heading, and beside the arrows
    /// at their `widest`, wherever the window starts.
    fn chip_fits(&self, widest: u16) -> bool {
        let pair = MIN_EXPANDED_CHIP + MIN_ARROWED_HEADING;
        let around = match self.arrows {
            // The divider after the heading, and the right arrow.
            Arrows::Slot(cells) => cells + 1 + widest,
            Arrows::Plain | Arrows::None => self.edge,
        };
        around + pair <= self.width
    }

    /// Lay out the units from `start` to `end`.
    fn show(&self, start: usize, end: usize) -> Shown {
        let (left, prev, next) = self.around(start, end);
        let units = &self.strip.units;
        let items = units[start].first..units[end - 1].end;
        let sizes: Vec<Size> = items.clone().map(|item| self.strip.size(item)).collect();
        let close: u16 = sizes.iter().map(|size| size.close).sum();
        let dividers = sizes.len() as u16 - u16::from(next == 0);
        let mut free = self.width.saturating_sub(left + next + close + dividers);
        let mut labels = Vec::with_capacity(sizes.len());
        for size in &sizes {
            let label = size.floor.min(free);
            free -= label;
            labels.push(label);
        }
        // Headings shrink before chips do, so chips get their cells back first.
        free = grow(&mut labels, |index| sizes[index].least, free);
        let of = |chip: bool| {
            let sizes = &sizes;
            move |index: usize| {
                let size = sizes[index];
                if size.chip == chip { size.natural } else { 0 }
            }
        };
        free = grow(&mut labels, of(true), free);
        grow(&mut labels, of(false), free);
        Shown {
            items,
            labels,
            left,
            prev,
            next,
        }
    }
}

impl LayoutSnapshot {
    /// Lay out the first-row tab strip left of the header buttons.
    ///
    /// Pinned headings come first, in at most half of the strip. In the
    /// scrolling area headings get their label (at most [`MAX_TAB_LABEL`]
    /// cells), a `×` close target and, between tabs, a divider. When not
    /// everything fits, labels shrink toward [`MIN_TAB_LABEL`] cells first and
    /// chip names toward [`MIN_CHIP_NAME`]; then a window of units is shown
    /// with a counted arrow (`‹N`, `N›`) on each side that hides tabs. The
    /// window starts at [`AppState::strip_first`] when the strip was scrolled
    /// or a chip was used, and otherwise ends with the active tab. Spare cells
    /// go back to shrunk labels evenly.
    pub(super) fn add_tab_strip(&mut self, app: &AppState) {
        let screen = &app.screen;
        let strip_right = self
            .target_area(Control::Sessions)
            .or_else(|| self.target_area(Control::Tabs))
            .expect("workspace button geometry")
            .x;
        if screen.tabs.is_empty() {
            return;
        }
        // A divider and a blank cell separate the strip from the header
        // buttons. The last heading's right divider may share the divider.
        let area = Rect::new(
            self.area.x,
            self.area.y,
            (strip_right - self.area.x).saturating_sub(STRIP_DIVIDER),
            1,
        );
        self.add(Control::TabDivider, Rect::new(area.right(), area.y, 1, 1));
        let pinned = self.add_pinned(app, area);
        let rest = Rect::new(
            pinned.unwrap_or(area.x),
            area.y,
            area.right() - pinned.unwrap_or(area.x),
            1,
        );
        self.tab_scroll = Some(self.add_scrolling(app, rest, pinned.is_some()));
        if let Some(scroll) = &mut self.tab_scroll {
            scroll.area = area;
        }
    }

    /// Lay out the pinned tabs from the start of `strip`. Returns where the
    /// scrolling area starts, or `None` when nothing is pinned.
    fn add_pinned(&mut self, app: &AppState, strip: Rect) -> Option<u16> {
        let tabs = app.screen.tabs.iter();
        let tabs: Vec<_> = tabs
            .filter(|tab| tab.placement == Placement::Pinned)
            .collect();
        if tabs.is_empty() {
            return None;
        }
        let natural = |tab: &&TabSummary| tab_text(tab).width().min(usize::from(MAX_PIN_LABEL));
        let natural: Vec<u16> = tabs.iter().map(|tab| natural(tab) as u16).collect();
        let active = tabs.iter().position(|t| Some(t.id) == app.screen.tab);
        let pinned = Pinned::fit(&natural, active, strip.width / 2);
        let headings = pinned.shown.iter();
        let mut targets: Vec<_> = headings
            .map(|&(index, label)| (Control::Tab(tabs[index].id), label + 1))
            .collect();
        let slot = pinned.slot.iter();
        targets.extend(slot.map(|slot| (Control::TabPins, slot.width() as u16)));
        let mut x = strip.x;
        if pinned.divider {
            self.add(Control::TabDivider, Rect::new(x, strip.y, 1, 1));
            x += 1;
        }
        let last = targets.len() - 1;
        for (index, (control, width)) in targets.into_iter().enumerate() {
            self.add(control, Rect::new(x, strip.y, width, 1));
            x += width;
            let divider = if index == last {
                Control::PinDivider
            } else {
                Control::TabDivider
            };
            self.add(divider, Rect::new(x, strip.y, 1, 1));
            x += 1;
        }
        Some(x)
    }

    /// Lay out the chips and the headings that are not pinned in `area`.
    fn add_scrolling(&mut self, app: &AppState, area: Rect, pinned: bool) -> TabScroll {
        let screen = &app.screen;
        let mut strip = Scrolling::new(screen);
        let Some(last) = strip.units.last() else {
            return TabScroll {
                area,
                start: 0,
                end: 0,
                total: 0,
                last_start: 0,
                hidden: (0, 0),
                split: false,
            };
        };
        // Whether the arrows fit is decided once, for the widest count this
        // many tabs can reach (at least two digits), so the headings never jump
        // as a count gains a digit.
        let widest = arrow_width(last.before + last.tabs - 1).max(3);
        let edge = u16::from(!pinned);
        let mut fitting = Fitting::new(area.width, &strip, edge, widest);
        let split = !fitting.chip_fits(widest);
        if split {
            strip.split();
            fitting = Fitting::new(area.width, &strip, edge, widest);
        }
        let total = strip.units.len();
        let last_start = fitting.first_showing(0, total - 1);
        // Pinned or absent, the active tab needs nothing from this area.
        let active = screen
            .tab
            .and_then(|id| strip.unit_of(StripAnchor::Tab(id), screen));
        let position = app.strip_first().and_then(|position| {
            let first = strip.unit_of(position.first, screen)?.min(last_start);
            let reveal = position.reveal;
            Some((first, reveal.and_then(|it| strip.unit_of(it, screen))))
        });
        let start = match (position, active) {
            (Some((first, Some(unit))), _) => fitting.first_showing(first.min(unit), unit),
            (Some((first, None)), _) => first,
            (None, Some(active)) => fitting.first_showing(0, active),
            (None, None) => 0,
        };
        let end = fitting.end(start);
        let shown = fitting.show(start, end);
        if shown.prev > 0 {
            // Without pinned tabs the arrow keeps to the strip's edge.
            let gap = if pinned {
                shown.left - 1 - shown.prev
            } else {
                0
            };
            self.add(
                Control::TabStripPrev,
                Rect::new(area.x + gap, area.y, shown.prev, 1),
            );
        }
        // The first item's left divider ends the arrow slot.
        let mut x = area.x + shown.left;
        if !pinned || matches!(fitting.arrows, Arrows::Slot(_)) {
            self.add(Control::TabDivider, Rect::new(x - 1, area.y, 1, 1));
        }
        for (item, label) in strip.items[shown.items].iter().zip(shown.labels) {
            let from = x;
            match item {
                Item::Chip(chip) => {
                    let control = Control::TabGroup(chip.group.id);
                    self.add(control, Rect::new(x, area.y, label, 1));
                    x += label;
                }
                Item::Heading(tab) => {
                    self.add(Control::Tab(tab.id), Rect::new(x, area.y, label, 1));
                    x += label;
                    self.add(Control::TabClose(tab.id), Rect::new(x, area.y, 1, 1));
                    x += 1;
                }
            }
            // A right divider beside or on the header divider would double it.
            if x + 1 < area.right() {
                self.add(Control::TabDivider, Rect::new(x, area.y, 1, 1));
            }
            x += 1;
            let group = item.group();
            let group = screen.groups.iter().find(|entry| Some(entry.id) == group);
            if let Some(group) = group {
                self.group_rules.push(GroupRule {
                    area: Rect::new(from, area.y + 1, x - from, 1),
                    color: group.color,
                });
            }
        }
        if shown.next > 0 {
            let x = area.right() - shown.next;
            self.add(Control::TabStripNext, Rect::new(x, area.y, shown.next, 1));
        }
        TabScroll {
            area,
            start,
            end,
            total,
            last_start,
            hidden: hidden(&strip.units, start, end),
            split,
        }
    }
}

/// Draw the rule under the strip in each group's color, over the plain rule.
pub(super) fn render_rules(frame: &mut Frame<'_>, layout: &LayoutSnapshot) {
    for rule in &layout.group_rules {
        let line = "━".repeat(usize::from(rule.area.width));
        let style = Style::new().fg(group_color(rule.color));
        frame.render_widget(Paragraph::new(line).style(style), rule.area);
    }
}

/// Draw one of the strip's targets. Returns whether `control` is one.
pub(super) fn render(
    frame: &mut Frame<'_>,
    app: &AppState,
    layout: &LayoutSnapshot,
    control: Control,
    area: Rect,
) -> bool {
    let screen = &app.screen;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let active = bold.add_modifier(Modifier::REVERSED);
    let (line, style) = match control {
        Control::TabDivider => ("│".into(), Style::new()),
        Control::PinDivider => ("║".into(), Style::new()),
        Control::TabStripPrev | Control::TabStripNext => {
            let Some(TabScroll { hidden, .. }) = layout.tab_scroll else {
                return true;
            };
            let label = match (control, hidden) {
                (Control::TabStripNext, (_, after)) => format!("{after}›"),
                (_, (0, _)) => "‹".into(),
                (_, (before, _)) => format!("‹{before}"),
            };
            (Line::from(label), bold)
        }
        Control::TabPins => {
            let mut pinned = screen
                .tabs
                .iter()
                .filter(|tab| tab.placement == Placement::Pinned);
            let count = pinned.clone().count();
            let shown = |tab: &&TabSummary| layout.contains(Control::Tab(tab.id));
            let hidden = count - pinned.clone().filter(shown).count();
            if hidden < count {
                (pin_line(&format!("+{hidden}"), false), Style::new())
            } else {
                // The slot stands for the active tab too.
                let active_pin = pinned.any(|tab| Some(tab.id) == screen.tab);
                let style = if active_pin { active } else { Style::new() };
                (pin_line(&count.to_string(), active_pin), style)
            }
        }
        Control::TabGroup(id) => {
            let Some(group) = screen.groups.iter().find(|group| group.id == id) else {
                return true;
            };
            let text = chip(group, group_tabs(screen, group.id)).text(area.width);
            (Line::from(text), chip_style(group.color))
        }
        Control::Tab(id) | Control::TabClose(id) => {
            let Some(tab) = screen.tabs.iter().find(|tab| tab.id == id) else {
                return true;
            };
            let shown = screen.tab == Some(id);
            let line = if control == Control::TabClose(id) {
                "×".into()
            } else if tab.placement == Placement::Pinned {
                pin_line(&fit_cells(&tab_text(tab), area.width - 1), shown)
            } else {
                strip_text(tab, area.width).into()
            };
            let style = if shown { active } else { Style::new() };
            // Nothing in it can be used until its session is connected.
            let style = match app.waits() {
                true => style.add_modifier(Modifier::DIM),
                false => style,
            };
            (line, style)
        }
        _ => return false,
    };
    let style = if app.focus == Some(control)
        && !matches!(control, Control::TabDivider | Control::PinDivider)
    {
        style.add_modifier(Modifier::UNDERLINED)
    } else {
        style
    };
    frame.render_widget(Paragraph::new(line).style(style), area);
    true
}

/// `▪` and `text`. The mark is blue unless the heading is the active one.
fn pin_line(text: &str, active: bool) -> Line<'static> {
    let mark = if active {
        Span::raw(PIN)
    } else {
        Span::styled(PIN, Style::new().fg(ACCENT_BLUE))
    };
    Line::from(vec![mark, Span::raw(text.to_owned())])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{Intent, Modal},
        command::Command,
        editor::{Action, After, shared::SessionRow},
        input::Input,
    };
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};

    /// The tabs of the specification's examples.
    const EXAMPLE: &str = "*main.rs *lib.rs Docs:README.md Docs:notes.txt \
        Build:Cargo.toml Build:build.rs Build:ci.yml app.rs ui.rs config.toml todo.md";

    /// Widths that were worked out for one list never describe another one.
    #[test]
    fn label_widths_follow_the_list() {
        let mut app = session("One", "a.rs b.rs", "a.rs");
        let widths = |app: &AppState| -> Vec<u16> {
            let keys = app.strip_keys.of(&app.screen);
            keys.widths.iter().map(|(_, width)| *width).collect()
        };
        assert_eq!(widths(&app), [5, 5]);
        assert_eq!(widths(&app), [5, 5]);
        let mut tabs = app.screen.tabs.to_vec();
        tabs[1].label = "longer.rs".into();
        app.screen.tabs = tabs.into();
        assert_eq!(widths(&app), [5, 10]);
        app.screen.tabs = Arc::from([]);
        assert!(widths(&app).is_empty());
    }

    fn first_chip(app: &AppState) -> Chip<'_> {
        let group = &app.screen.groups[0];
        chip(group, group_tabs(&app.screen, group.id))
    }

    /// A session called `name` with `tabs`: `*a` is pinned, `Docs:b` is in the
    /// group Docs, a name after `!` has a modified tab, `d` is ungrouped, and
    /// `Docs-:b` is in a collapsed group. IDs count from 1, groups' colors
    /// from 0, and `active` is the label of the active tab.
    fn session(name: &str, tabs: &str, active: &str) -> AppState {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.session = Some(SessionRow {
            id: Id::fresh().unwrap(),
            membership: 1,
            label: name.into(),
            name: Some(name.into()),
            default: false,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        });
        let mut groups: Vec<GroupSummary> = Vec::new();
        let mut summaries = Vec::new();
        for item in tabs.split_whitespace() {
            let (group, label) = item.split_once(':').unwrap_or(("", item));
            let label = label.trim_start_matches('*');
            let placement = if item.starts_with('*') {
                Placement::Pinned
            } else if group.is_empty() {
                Placement::Ungrouped
            } else {
                let name = group.trim_end_matches('-');
                if groups.last().is_none_or(|last| &*last.name != name) {
                    groups.push(GroupSummary {
                        id: Id::fresh().unwrap(),
                        name: name.into(),
                        color: groups.len() as u8 % 8,
                        tabs: 0,
                        collapsed: group != name,
                    });
                }
                let last = groups.last_mut().unwrap();
                last.tabs += 1;
                Placement::Group(last.id)
            };
            let id = TabId(summaries.len() as u64 + 1);
            summaries.push(TabSummary {
                placement,
                ..TabSummary::sample(id, label)
            });
        }
        app.screen.tab = summaries
            .iter()
            .find(|tab| &*tab.label == active)
            .map(|tab| tab.id);
        app.screen.tabs = summaries.into();
        app.screen.groups = groups.into();
        app
    }

    fn draw(app: &mut AppState, width: u16) -> (LayoutSnapshot, Buffer) {
        let area = Rect::new(0, 0, width, 12);
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| super::super::render(frame, app, &layout))
            .unwrap();
        (layout, terminal.backend().buffer().clone())
    }

    /// One screen row as text. A wide character's trailing cell is skipped.
    fn line(buffer: &Buffer, y: u16) -> String {
        let mut text = String::new();
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            text.push_str(symbol);
            x += (symbol.width() as u16).max(1);
        }
        text
    }

    /// The strip and the rule under it, up to the session button.
    fn rows(app: &mut AppState, width: u16) -> [String; 2] {
        let (layout, buffer) = draw(app, width);
        let cells = usize::from(layout.target_area(Control::Sessions).unwrap().x - 1);
        [0, 1].map(|y| {
            let text = line(&buffer, y);
            // The rule has a character per cell; the strip's end is its divider.
            match y {
                0 => {
                    // With no tab shown the button has the focus, as `>…<`.
                    let end = text.find("│ [").or_else(|| text.find("│ >"));
                    text[..end.unwrap() + "│".len()].into()
                }
                _ => text.chars().take(cells).collect(),
            }
        })
    }

    fn mouse(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        kind: MouseEventKind,
        x: u16,
        y: u16,
    ) -> Option<Intent> {
        let event = MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        app.input(Input::Pointer(event), layout)
    }

    fn click(app: &mut AppState, layout: &LayoutSnapshot, x: u16, y: u16) -> Option<Intent> {
        let left = MouseButton::Left;
        assert!(mouse(app, layout, MouseEventKind::Down(left), x, y).is_none());
        mouse(app, layout, MouseEventKind::Up(left), x, y)
    }

    fn click_on(app: &mut AppState, layout: &LayoutSnapshot, control: Control) -> Option<Intent> {
        let area = layout.target_area(control).expect("a shown control");
        click(app, layout, area.x, area.y)
    }

    /// Turn the wheel one notch over the strip, `later` or back.
    fn wheel(app: &mut AppState, width: u16, later: bool) {
        let (layout, _) = draw(app, width);
        let kind = if later {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        assert!(mouse(app, &layout, kind, 1, 0).is_none());
    }

    fn group(app: &AppState, name: &str) -> GroupSummary {
        let mut groups = app.screen.groups.iter();
        groups.find(|group| &*group.name == name).unwrap().clone()
    }

    fn tab(app: &AppState, label: &str) -> TabId {
        let mut tabs = app.screen.tabs.iter();
        tabs.find(|tab| &*tab.label == label).unwrap().id
    }

    fn edit(app: &mut AppState, label: &str, change: impl FnOnce(&mut TabSummary)) {
        let mut tabs = app.screen.tabs.to_vec();
        change(tabs.iter_mut().find(|tab| &*tab.label == label).unwrap());
        app.screen.tabs = tabs.into();
    }

    const EIGHT_PINS: &str = "*main.rs *lib.rs *app.rs *ui.rs *config.toml *todo.md \
        *a.rs *b.rs Docs-:x Docs-:y NOTES.md";

    /// Twelve groups of two tabs.
    fn twelve_groups() -> String {
        (1..=12)
            .map(|n| format!("Group{n}:t{n}.rs Group{n}:u{n}.rs "))
            .collect()
    }

    /// 150 tabs: 10 pinned, 50 in five groups.
    fn full_session() -> String {
        (1..=150)
            .map(|n| match n {
                1..=10 => format!("*pin{n}.rs "),
                11..=60 => format!("G{}:file{n}.rs ", (n - 1) / 10),
                _ => format!("file{n}.rs "),
            })
            .collect()
    }

    /// C1, C6: the specification's example rows, cell for cell.
    #[test]
    fn the_specified_rows_are_drawn() {
        let mut app = session("Session 1", EXAMPLE, "main.rs");
        assert_eq!(
            rows(&mut app, 120),
            [
                "│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│     6›│",
                "───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━────────",
            ]
        );
        for _ in 0..3 {
            wheel(&mut app, 120, true);
        }
        let scrolled = [
            "│▪main.rs│▪lib.rs║  ‹3│build.rs ×│ci.yml ×│app.rs ×│ui.rs ×│config.toml ×│todo.md ×│  │",
            "───────────────────────━━━━━━━━━━━━━━━━━━━━────────────────────────────────────────────",
        ];
        assert_eq!(rows(&mut app, 120), scrolled);
        wheel(&mut app, 120, true);
        assert_eq!(rows(&mut app, 120), scrolled, "nothing more to show");

        let collapsed = EXAMPLE.replace("Build:", "Build-:");
        let mut app = session("Session 1", &collapsed, "main.rs");
        assert_eq!(
            rows(&mut app, 120),
            [
                "│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build 3 ▾ │app.rs ×│       3›│",
                "───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━───────────────────",
            ]
        );
        let mut app = session("Session 1", EIGHT_PINS, "main.rs");
        assert_eq!(
            rows(&mut app, 120),
            [
                "│▪main…│▪lib.…│▪app…│▪ui.…│▪con…│▪tod…│▪+2║ Docs 2 ▾ │NOTES.md ×│                     │",
                "───────────────────────────────────────────━━━━━━━━━━━─────────────────────────────────",
            ]
        );
        // C11: no tab is shown when every tab is in a collapsed group.
        let mut app = session("Session 1", "Build-:a Build-:b Build-:c", "");
        assert_eq!(
            rows(&mut app, 120),
            [
                "│ Build 3 ▾ │                                                                         │",
                "─━━━━━━━━━━━━──────────────────────────────────────────────────────────────────────────",
            ]
        );
        let (layout, buffer) = draw(&mut app, 120);
        assert!(line(&buffer, 2).starts_with("  Open File (Ctrl+O)"));
        assert!(line(&buffer, 3).starts_with("  New Scratch (Ctrl+N)"));
        assert!(layout.contains(Control::WelcomeOpen) && layout.contains(Control::WelcomeNew));
    }

    /// C1: the other fixtures at each width, and in the narrowest strip.
    #[test]
    fn strips_at_each_width() {
        let twelve = twelve_groups();
        let full = full_session();
        let long = "a-very-long-session-name";
        let fixtures: [(&str, &str, &str, u16, &str); 36] = [
            (
                "Session 1",
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                120,
                "│notes.md ×│todo.txt ×│Cargo.toml ×│                                                  │",
            ),
            (
                "Session 1",
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                100,
                "│notes.md ×│todo.txt ×│Cargo.toml ×│                              │",
            ),
            (
                "Session 1",
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                80,
                "│notes.md ×│todo.txt ×│Cargo.toml ×│          │",
            ),
            (
                "Session 1",
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                60,
                "‹1  │todo.txt ×│        1›│",
            ),
            (
                "Session 1",
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                40,
                "│todo.t… ×│",
            ),
            (
                long,
                "notes.md todo.txt Cargo.toml",
                "todo.txt",
                40,
                "│todo.t… ×│",
            ),
            (
                "Session 1",
                EXAMPLE,
                "notes.txt",
                120,
                "│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│     6›│",
            ),
            (
                "Session 1",
                EXAMPLE,
                "notes.txt",
                100,
                "│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│        7›│",
            ),
            (
                "Session 1",
                EXAMPLE,
                "notes.txt",
                80,
                "│▪main.rs│▪lib.rs║  ‹1│notes.txt ×│         7›│",
            ),
            (
                "Session 1",
                EXAMPLE,
                "notes.txt",
                60,
                "│▪mai…│▪lib…║  ‹1│no… ×│7›│",
            ),
            ("Session 1", EXAMPLE, "notes.txt", 40, "│▪2║not… ×│"),
            (long, EXAMPLE, "notes.txt", 40, "│▪2║not… ×│"),
            (
                "Session 1",
                EIGHT_PINS,
                "b.rs",
                120,
                "│▪main…│▪lib.…│▪app…│▪ui.…│▪con…│▪b.rs│▪+2║ Docs 2 ▾ │NOTES.md ×│                     │",
            ),
            (
                "Session 1",
                EIGHT_PINS,
                "b.rs",
                100,
                "│▪main.…│▪lib.…│▪app.…│▪b.rs│▪+4║ Docs 2 ▾ │NOTES.md ×│           │",
            ),
            (
                "Session 1",
                EIGHT_PINS,
                "b.rs",
                80,
                "│▪mai…│▪lib…│▪b.rs│▪+5║ Docs 2 ▾ │NOTES.md ×│ │",
            ),
            (
                "Session 1",
                EIGHT_PINS,
                "b.rs",
                60,
                "│▪b.rs│▪+7║    │ … 2 ▾ │1›│",
            ),
            ("Session 1", EIGHT_PINS, "b.rs", 40, "│▪8║… 2 ▾ │"),
            (long, EIGHT_PINS, "b.rs", 40, "│▪8║… 2 ▾ │"),
            (
                "Session 1",
                &twelve,
                "u6.rs",
                120,
                "‹7  │u4.rs ×│ Group5 ▸ │t5.rs ×│u5.rs ×│ Group6 ▸ │t6.rs ×│u6.rs ×│                12›│",
            ),
            (
                "Session 1",
                &twelve,
                "u6.rs",
                100,
                "‹8  │ Group5 ▸ │t5.rs ×│u5.rs ×│ Group6 ▸ │t6.rs ×│u6.rs ×│    12›│",
            ),
            (
                "Session 1",
                &twelve,
                "u6.rs",
                80,
                "‹9  │u5.rs ×│ Group6 ▸ │t6.rs ×│u6.rs ×│   12›│",
            ),
            (
                "Session 1",
                &twelve,
                "u6.rs",
                60,
                "‹11 │u6.rs ×│          12›│",
            ),
            ("Session 1", &twelve, "u6.rs", 40, "│u6.rs ×│ │"),
            (long, &twelve, "u6.rs", 40, "│u6.rs ×│ │"),
            (
                "Session 1",
                &full,
                "file100.rs",
                120,
                "│▪pin1…│▪pin2…│▪pin…│▪pin…│▪pin…│▪pin…│▪+4║ ‹88│file99.rs ×│file100.rs ×│          50›│",
            ),
            (
                "Session 1",
                &full,
                "file100.rs",
                100,
                "│▪pin1…│▪pin2…│▪pin3…│▪pin4…│▪+6║ ‹88│file99.rs ×│file100.rs ×│50›│",
            ),
            (
                "Session 1",
                &full,
                "file100.rs",
                80,
                "│▪pin…│▪pin…│▪pin…│▪+7║ ‹89│file100.rs ×│  50›│",
            ),
            (
                "Session 1",
                &full,
                "file100.rs",
                60,
                "│▪pin1.…│▪+9║ ‹89│f… ×│50›│",
            ),
            ("Session 1", &full, "file100.rs", 40, "│▪10║fi… ×│"),
            (long, &full, "file100.rs", 40, "│▪10║fi… ×│"),
            (
                "Session 1",
                &full,
                "pin10.rs",
                120,
                "│▪pin1…│▪pin2…│▪pin…│▪pin…│▪pin…│▪pin…│▪+4║    │ G1 ▸ │file11.rs ×│file12.rs ×│   138›│",
            ),
            (
                "Session 1",
                &full,
                "pin10.rs",
                100,
                "│▪pin1…│▪pin2…│▪pin3…│▪pin1…│▪+6║    │ G1 ▸ │file11.rs ×│     139›│",
            ),
            (
                "Session 1",
                &full,
                "pin10.rs",
                80,
                "│▪pin…│▪pin…│▪pin…│▪+7║    │ G1 ▸ │fil… ×│139›│",
            ),
            (
                "Session 1",
                &full,
                "pin10.rs",
                60,
                "│▪pin10…│▪+9║    │… ▸│140›│",
            ),
            ("Session 1", &full, "pin10.rs", 40, "│▪10║ … ▸ │"),
            (long, &full, "pin10.rs", 40, "│▪10║ … ▸ │"),
        ];
        for (name, tabs, active, width, strip) in fixtures {
            let mut app = session(name, tabs, active);
            assert_eq!(rows(&mut app, width)[0], strip, "{active} at {width}");
        }
    }

    /// The rules of the strip, checked on what was laid out and drawn.
    fn check(app: &AppState, layout: &LayoutSnapshot, buffer: &Buffer) {
        let screen = &app.screen;
        let scroll = layout.tab_scroll.unwrap();
        let header = line(buffer, 0);
        let context = format!("{} cells: {header}", scroll.area.width);
        for double in ["││", "│║", "║│"] {
            assert!(!header.contains(double), "{context}");
        }
        // Targets stand side by side, in display order.
        let targets = layout.targets.iter().filter(|target| target.area.y == 0);
        let mut areas: Vec<Rect> = targets.map(|target| target.area).collect();
        areas.sort_by_key(|area| area.x);
        let apart = areas.windows(2).all(|pair| pair[0].right() <= pair[1].x);
        assert!(apart, "{context}");
        let shown = |tab: &TabSummary| layout.contains(Control::Tab(tab.id));
        let pinned = |tab: &&TabSummary| tab.placement == Placement::Pinned;

        // C2: the pinned area.
        let pins: Vec<_> = screen.tabs.iter().filter(pinned).collect();
        let end = layout.target_area(Control::PinDivider);
        assert_eq!(end.is_some(), !pins.is_empty());
        let end = end.map_or(0, |divider| divider.right());
        assert!(end <= scroll.area.width / 2, "{context}");
        let shown_pins = pins.iter().filter(|tab| shown(tab)).count();
        let slot = layout.target_area(Control::TabPins);
        assert_eq!(slot.is_some(), shown_pins < pins.len(), "{context}");
        if let Some(slot) = slot {
            let cells = slot.x..slot.right();
            let text: String = cells.map(|x| buffer[(x, 0)].symbol()).collect();
            let expected = match shown_pins {
                0 => format!("▪{}", pins.len()),
                shown => format!("▪+{}", pins.len() - shown),
            };
            assert_eq!(text, expected, "{context}");
        }
        for tab in &pins {
            if let Some(area) = layout.target_area(Control::Tab(tab.id)) {
                assert!((2..=12).contains(&area.width), "{context}");
                assert!(!layout.contains(Control::TabClose(tab.id)));
                assert!(area.right() < end);
            }
            let active = Some(tab.id) == screen.tab;
            assert!(!active || shown_pins == 0 || shown(tab), "{context}");
        }

        // C5: the arrows count the tabs that are neither shown nor behind a
        // shown chip of a collapsed group.
        let arrows =
            layout.contains(Control::TabStripPrev) || layout.contains(Control::TabStripNext);
        let hidden = screen.tabs.iter().filter(|tab| !pinned(tab) && !shown(tab));
        let hidden = hidden.filter(|tab| {
            !screen.groups.iter().any(|group| {
                group.collapsed
                    && tab.placement == Placement::Group(group.id)
                    && layout.contains(Control::TabGroup(group.id))
            })
        });
        let hidden = hidden.count();
        if hidden > 0 {
            // As without groups: two arrows, a heading of three cells and its
            // dividers fit.
            let unpinned = screen.tabs.iter().filter(|tab| !pinned(tab)).count();
            let arrow = arrow_width(unpinned - 1).max(3);
            let cells = scroll.area.right() - end;
            assert_eq!(arrows, cells >= 2 * arrow + 5, "{context}");
        }
        if arrows {
            assert_eq!(scroll.hidden.0 + scroll.hidden.1, hidden, "{context}");
            // On the left it may also stand for a chip whose tabs are all shown.
            let bare = u16::from(scroll.start > 0);
            for (control, cells) in [
                (
                    Control::TabStripPrev,
                    arrow_width(scroll.hidden.0).max(bare),
                ),
                (Control::TabStripNext, arrow_width(scroll.hidden.1)),
            ] {
                let width = layout.target_area(control).map_or(0, |area| area.width);
                assert_eq!(width, cells, "{context}");
            }
            // An expanded chip never stands apart from its first heading, unless
            // they are too wide for the area together.
            let expanded = screen.groups.iter().filter(|group| !group.collapsed);
            for group in expanded.filter(|_| !scroll.split) {
                let inside = |tab: &&TabSummary| tab.placement == Placement::Group(group.id);
                let first = screen.tabs.iter().find(inside).unwrap();
                let chip = layout.contains(Control::TabGroup(group.id));
                assert_eq!(chip, shown(first), "{context}");
            }
        }

        // C6: the rule has the group's color under its chip and headings,
        // through the divider after each, and nowhere else.
        let mut colors = vec![None; usize::from(buffer.area.width)];
        for target in &layout.targets {
            let of = |id: Id| screen.groups.iter().find(|group| group.id == id);
            let group = match target.control {
                Control::TabGroup(id) => of(id),
                Control::Tab(id) | Control::TabClose(id) => {
                    let tab = screen.tabs.iter().find(|tab| tab.id == id).unwrap();
                    match tab.placement {
                        Placement::Group(id) => of(id),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(group) = group {
                let cells = usize::from(target.area.x)..=usize::from(target.area.right());
                colors[cells].fill(Some(group_color(group.color)));
            }
        }
        for (x, color) in colors.into_iter().enumerate() {
            let cell = &buffer[(x as u16, 1)];
            let rule = (cell.symbol() == "━").then_some(cell.fg);
            assert_eq!(rule, color, "column {x}, {context}");
        }
    }

    /// C1, C2, C5, C6: the strip's rules hold at every width and position.
    #[test]
    fn every_strip_follows_the_rules() {
        let twelve = twelve_groups();
        let full = full_session();
        let mixed = "*中文文件名.rs *b.rs 文档-:x.rs 文档-:y.rs A:中文文件名中文文件名中文文件名.rs \
            Twenty-four-cells-wide-g:a.rs B-:b.rs c.rs a-name-of-more-than-thirty-cells.rs";
        let scenes = [
            (EXAMPLE, ["main.rs", "build.rs", "todo.md"]),
            (EIGHT_PINS, ["b.rs", "NOTES.md", ""]),
            (mixed, ["b.rs", "a.rs", "c.rs"]),
            (&twelve, ["t1.rs", "u6.rs", "u12.rs"]),
            (&full, ["pin10.rs", "file35.rs", "file150.rs"]),
            ("*a.rs *b.rs", ["b.rs", "a.rs", ""]),
        ];
        for (tabs, active) in scenes {
            for name in ["Session 1", "a-very-long-session-name"] {
                for active in active {
                    for width in (40..=160).step_by(if tabs.len() > 500 { 19 } else { 5 }) {
                        let mut app = session(name, tabs, active);
                        let (layout, buffer) = draw(&mut app, width);
                        check(&app, &layout, &buffer);
                        // The active tab is in view, unless it is pinned and
                        // only the slot fits.
                        if let Some(tab) = app.screen.tab {
                            let slot = layout.contains(Control::TabPins);
                            assert!(layout.contains(Control::Tab(tab)) || slot);
                        }
                        // Each notch moves one unit, and the column stays.
                        for later in [false, false, true, true, true] {
                            let before = layout_scroll(&mut app, width);
                            wheel(&mut app, width, later);
                            let (layout, buffer) = draw(&mut app, width);
                            check(&app, &layout, &buffer);
                            let after = layout.tab_scroll.unwrap();
                            let expected = if later {
                                (before.start + 1).min(before.last_start)
                            } else {
                                before.start.saturating_sub(1)
                            };
                            assert_eq!(after.start, expected);
                        }
                    }
                }
            }
        }
    }

    /// Stage 08: the number of groups has no limit of its own. The strip's
    /// rules hold for 150 tabs with a group for each of them, from one end
    /// to the other.
    #[test]
    fn a_group_for_every_tab_follows_the_rules() {
        let tabs = |n| match n {
            75 => format!("Group{n}:t{n}.rs "),
            _ => format!("Group{n}-:t{n}.rs "),
        };
        let tabs: String = (1..=150).map(tabs).collect();
        for width in [40, 160] {
            let mut app = session("Session 1", &tabs, "t75.rs");
            let (layout, buffer) = draw(&mut app, width);
            check(&app, &layout, &buffer);
            assert!(layout.contains(Control::Tab(app.screen.tab.unwrap())));
            for later in [false, true] {
                let mut start = None;
                loop {
                    wheel(&mut app, width, later);
                    let (layout, buffer) = draw(&mut app, width);
                    check(&app, &layout, &buffer);
                    let scroll = layout.tab_scroll.unwrap();
                    if start.replace(scroll.start) == Some(scroll.start) {
                        let (before, after) = scroll.hidden;
                        assert_eq!(if later { after } else { before }, 0);
                        break;
                    }
                }
            }
        }
    }

    /// Stage 04, C9: up to 999 tabs the strip is the one for 150, digit for
    /// digit. From 1,001 each arrow has a cell more, wherever the window is
    /// scrolled to, and a strip of 15 cells is the narrowest with arrows.
    #[test]
    fn arrows_have_room_for_thousands() {
        let many = |count: usize| {
            let tabs: String = (1..=count).map(|n| format!("tab{n}.rs ")).collect();
            session("Session 1", &tabs, "tab1.rs")
        };
        let text = |buffer: &Buffer, width: u16| -> String {
            (0..width).map(|x| buffer[(x, 0)].symbol()).collect()
        };
        for width in 40..=120 {
            let row = |count| {
                let mut app = many(count);
                let (layout, buffer) = draw(&mut app, width);
                let after = format!("{}›", layout.tab_scroll.unwrap().hidden.1);
                text(&buffer, width).replace(&after, "N›")
            };
            assert_eq!(row(150), row(999), "{width}");
        }
        let mut narrowest = u16::MAX;
        for (count, slot, least) in [(999, 5, 13), (2_000, 6, 15), (10_002, 7, 17)] {
            let mut app = many(count);
            let hidden = count - 1;
            for width in (40..=66).chain([80, 160]) {
                let (layout, buffer) = draw(&mut app, width);
                check(&app, &layout, &buffer);
                let area = layout.tab_scroll.unwrap().area;
                narrowest = narrowest.min(area.width);
                let arrows = area.width >= least;
                let first = text(&buffer, width);
                // All but the tabs in view are hidden on the right.
                let after = layout.tab_scroll.unwrap().hidden.1;
                assert_eq!(first.contains(&format!("{after}›")), arrows, "{first}");
                if !arrows {
                    continue;
                }
                let column = |layout: &LayoutSnapshot| {
                    let tabs = layout.targets.iter();
                    let tabs = tabs.filter(|target| matches!(target.control, Control::Tab(_)));
                    tabs.map(|target| target.area.x).min().unwrap() - area.x
                };
                let left = column(&layout);
                // The last tab, with all the others hidden on the left.
                app.screen.tab = app.screen.tabs.last().map(|tab| tab.id);
                let (layout, buffer) = draw(&mut app, width);
                check(&app, &layout, &buffer);
                let before = layout.tab_scroll.unwrap().hidden.0;
                let last = text(&buffer, width);
                assert!(last.contains(&format!("‹{before}")), "{last}");
                assert_eq!(column(&layout), left);
                if area.width == least {
                    assert_eq!((before, after), (hidden, hidden));
                } else if width == 80 {
                    assert_eq!(left, slot);
                }
                app.screen.tab = app.screen.tabs.first().map(|tab| tab.id);
            }
        }
        assert!(narrowest < 13, "{narrowest}");
    }

    fn layout_scroll(app: &mut AppState, width: u16) -> TabScroll {
        draw(app, width).0.tab_scroll.unwrap()
    }

    /// The window from every start is the longest one whose shrunk labels,
    /// dividers and arrows fit the strip.
    #[test]
    fn a_window_shows_as_many_units_as_fit() {
        for total in [1, 2, 9, 11, 40, 101, 150] {
            for chips in [false, true] {
                // With chips, every third unit is a chip and its heading, and
                // every fifth a chip that stands for four tabs.
                let mut sizes = Vec::new();
                let mut units: Vec<Unit> = Vec::new();
                for n in 0..total {
                    let first = sizes.len();
                    let natural = 3 + (n * 7 % 28) as u16;
                    let collapsed = chips && n % 5 == 0;
                    if collapsed || chips && n % 3 == 0 {
                        sizes.push(Size {
                            chip: true,
                            natural: natural + 4,
                            least: natural.min(MIN_CHIP_NAME) + 4,
                            floor: 5,
                            close: 0,
                        });
                    }
                    if !collapsed {
                        sizes.push(Size {
                            chip: false,
                            natural,
                            least: natural.min(MIN_TAB_LABEL),
                            floor: 1,
                            close: 1,
                        });
                    }
                    units.push(Unit {
                        first,
                        end: sizes.len(),
                        tabs: if collapsed { 4 } else { 1 },
                        before: units.last().map_or(0, |unit| unit.before + unit.tabs),
                    });
                }
                let strip = Scrolling {
                    items: Vec::new(),
                    sizes: sizes.iter().map(|size| OnceCell::from(*size)).collect(),
                    units: units.clone(),
                };
                for width in (10..=200).step_by(9) {
                    for arrows in [Arrows::Plain, Arrows::Slot(5), Arrows::None] {
                        for edge in [0, 1] {
                            let fitting = Fitting {
                                width,
                                strip: &strip,
                                arrows,
                                edge,
                            };
                            for start in (0..total).step_by(1 + total / 12) {
                                let fits = |end: usize| {
                                    let after = units[end..].iter().map(|unit| unit.tabs).sum();
                                    let next = match arrows {
                                        Arrows::None => 0,
                                        _ => arrow_width(after),
                                    };
                                    let left = match arrows {
                                        Arrows::Slot(cells) => cells,
                                        _ => edge,
                                    };
                                    let items = &sizes[units[start].first..units[end - 1].end];
                                    let cells = items.iter().map(|size| size.least + size.close);
                                    let dividers = items.len() as u16 - u16::from(next == 0);
                                    left + cells.sum::<u16>() + dividers + next <= width
                                };
                                let end = (start + 1..=total).rev().find(|&end| fits(end));
                                assert_eq!(
                                    fitting.end(start),
                                    end.unwrap_or(start + 1),
                                    "{total} units, {width} cells, from {start}, {arrows:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// C2, C3: pinned labels shrink evenly to four cells, keep their markers,
    /// and never split a wide character.
    #[test]
    fn pinned_headings_shrink_and_keep_their_markers() {
        let fit = |natural: &[u16], active, room| Pinned::fit(natural, active, room);
        let labels = |pinned: Pinned| pinned.shown.iter().map(|shown| shown.1).collect::<Vec<_>>();
        // `│▪` and a label, for each; then `║`.
        assert_eq!(labels(fit(&[11, 3, 8], None, 29)), [11, 3, 8]);
        assert_eq!(labels(fit(&[11, 3, 8], None, 28)), [10, 3, 8]);
        assert_eq!(labels(fit(&[11, 3, 8], None, 24)), [7, 3, 7]);
        assert_eq!(labels(fit(&[11, 3, 8], None, 18)), [4, 3, 4]);
        let slot = |pinned: &Pinned| pinned.slot.clone();
        let two = fit(&[11, 3, 8], None, 16);
        assert_eq!(slot(&two).as_deref(), Some("▪+1"));
        assert_eq!(labels(two), [4, 3]);
        // The active tab takes the last heading's place, and never the slot's.
        let active = fit(&[11, 11, 11], Some(2), 18);
        assert_eq!(active.shown, [(0, 5), (2, 4)]);
        let first = fit(&[11, 11, 11], Some(0), 18);
        assert_eq!(first.shown, [(0, 5), (1, 4)]);
        let one = fit(&[11, 11, 11], Some(1), 11);
        assert_eq!(one.shown, [(1, 4)]);
        assert_eq!(slot(&one).as_deref(), Some("▪+2"));
        let alone = fit(&[11, 11, 11], Some(1), 10);
        assert_eq!(slot(&alone).as_deref(), Some("▪3"));
        assert!(alone.shown.is_empty() && alone.divider);
        // A hundred pinned tabs in the narrowest strip leave no cell for the
        // leading divider.
        assert!(!fit(&[4; 100], None, 5).divider);

        let mut app = session("Session 1", "*abcdefghijkl.rs *中文文件名字.rs c", "c");
        edit(&mut app, "abcdefghijkl.rs", |tab| {
            tab.modified = true;
            tab.attention = true;
        });
        assert_eq!(
            rows(&mut app, 120)[0].split('║').next().unwrap(),
            "│▪*! abcdefg…│▪中文文件名…"
        );
        let narrow = rows(&mut app, 60)[0].clone();
        assert!(narrow.starts_with("│▪*! …│▪中… ║"), "{narrow}");
    }

    /// C2: the active pinned heading, and a slot that stands for it, are bold
    /// reverse video; the mark is blue on the others.
    #[test]
    fn the_active_pin_is_reversed() {
        let reversed = |cell: &ratatui::buffer::Cell| {
            let both = Modifier::BOLD | Modifier::REVERSED;
            cell.modifier.contains(both)
        };
        let mut app = session("Session 1", "*a.rs *b.rs c", "b.rs");
        let (layout, buffer) = draw(&mut app, 120);
        let [a, b] = ["a.rs", "b.rs"].map(|label| {
            let control = Control::Tab(tab(&app, label));
            layout.target_area(control).unwrap()
        });
        assert!((b.x..b.right()).all(|x| reversed(&buffer[(x, 0)])));
        assert!((a.x..a.right()).all(|x| !reversed(&buffer[(x, 0)])));
        assert_eq!(
            (buffer[(a.x, 0)].symbol(), buffer[(a.x, 0)].fg),
            ("▪", ACCENT_BLUE)
        );

        for (active, expected) in [("b.rs", true), ("NOTES.md", false)] {
            let mut app = session("Session 1", EIGHT_PINS, active);
            let (layout, buffer) = draw(&mut app, 40);
            let slot = layout.target_area(Control::TabPins).unwrap();
            assert!((slot.x..slot.right()).all(|x| reversed(&buffer[(x, 0)]) == expected));
            // Beside headings the slot never stands for the active tab.
            let (layout, buffer) = draw(&mut app, 120);
            let slot = layout.target_area(Control::TabPins).unwrap();
            assert!(!reversed(&buffer[(slot.x, 0)]));
        }
    }

    /// C4: a chip's forms, its marks when collapsed, how its name shrinks, and
    /// the color of each group.
    #[test]
    fn chips_show_name_count_marks_and_color() {
        let mut app = session("Session 1", "Docs:a Docs:b Build-:c Build-:d e", "e");
        for label in ["a", "c"] {
            edit(&mut app, label, |tab| tab.modified = true);
        }
        let strip = rows(&mut app, 120)[0].clone();
        assert!(
            strip.starts_with("│ Docs ▸ │* a ×│b ×│ * Build 2 ▾ │e ×│"),
            "{strip}"
        );
        edit(&mut app, "d", |tab| tab.attention = true);
        let strip = rows(&mut app, 120)[0].clone();
        assert!(strip.contains("│ !* Build 2 ▾ │"), "{strip}");
        edit(&mut app, "c", |tab| tab.modified = false);
        let strip = rows(&mut app, 120)[0].clone();
        assert!(strip.contains("│ ! Build 2 ▾ │"), "{strip}");

        // Names shrink to eight cells once the headings have shrunk to 16.
        let name = "abcdefghijklmnop";
        let tabs = format!("{name}:quarterly-planning.rs {name}2-:b c");
        let mut app = session("Session 1", &tabs, "c");
        let strip = |app: &mut AppState, width| rows(app, width)[0].clone();
        assert!(strip(&mut app, 120).starts_with(
            "│ abcdefghijklmnop ▸ │quarterly-planning.rs ×│ abcdefghijklmnop2 1 ▾ │c ×│"
        ));
        assert!(
            strip(&mut app, 101).starts_with(
                "│ abcdefghijklmnop ▸ │quarterly-plan… ×│ abcdefghijklmnop2 1 ▾ │c ×│"
            )
        );
        assert_eq!(
            strip(&mut app, 95),
            "│ abcdefghijklm… ▸ │quarterly-plan… ×│ abcdefghijkl… 1 ▾ │c ×│"
        );

        let tabs: String = (0..8).map(|n| format!("{n}-:t{n} ")).collect();
        let mut app = session("Session 1", &tabs, "");
        let (layout, buffer) = draw(&mut app, 120);
        let colors = [69, 178, 71, 167, 175, 140, 80, 209];
        for (group, color) in app.screen.groups.iter().zip(colors) {
            let area = layout.target_area(Control::TabGroup(group.id)).unwrap();
            for x in area.x..area.right() {
                let cell = &buffer[(x, 0)];
                assert_eq!(cell.bg, Color::Indexed(color));
                assert_eq!(cell.fg, Color::Indexed(16));
                assert!(cell.modifier.contains(Modifier::BOLD));
                assert_eq!(buffer[(x, 1)].fg, Color::Indexed(color));
            }
        }
        let narrow = |text: &str, cells: u16| {
            let app = session("Session 1", text, "");
            first_chip(&app).text(cells)
        };
        assert_eq!(narrow("Docs-:a", 9), " Do… 1 ▾ ");
        assert_eq!(narrow("Docs-:a", 7), " … 1 ▾ ");
        assert_eq!(narrow("Docs-:a", 5), "… 1 ▾");
        assert_eq!(narrow("Docs-:a", 4), "1 ▾");
        assert_eq!(narrow("Docs-:a", 2), "1▾");
        assert_eq!(narrow("Docs-:a", 1), "▾");
        assert_eq!(narrow("文档:a", 4), "… ▸");
        assert_eq!(narrow("文档:a", 2), "▸");
        let mut app = session("Session 1", "Docs-:a", "");
        edit(&mut app, "a", |tab| tab.modified = true);
        let marked = |cells| first_chip(&app).text(cells);
        assert_eq!(marked(7), "* … 1 ▾");
        assert_eq!(marked(6), "… 1 ▾");
    }

    /// A strip that cannot hold a chip and its first heading beside the arrows
    /// shows them in turn, and the left arrow leads back to the chip even when
    /// no tab is hidden there.
    #[test]
    fn a_narrow_strip_shows_a_chip_and_its_heading_in_turn() {
        let mut app = session("Session 1", EXAMPLE, "README.md");
        let expected = "│▪mai…│▪lib…║   ‹│RE… ×│8›│";
        assert_eq!(rows(&mut app, 60)[0], expected);
        let (layout, _) = draw(&mut app, 60);
        assert!(click_on(&mut app, &layout, Control::TabStripPrev).is_none());
        assert_eq!(rows(&mut app, 60)[0], "│▪mai…│▪lib…║    │ … ▸ │9›│");
        for _ in 0..3 {
            wheel(&mut app, 60, true);
        }
        assert_eq!(rows(&mut app, 60)[0], "│▪mai…│▪lib…║  ‹2│ … ▸ │7›│");
        wheel(&mut app, 60, true);
        assert_eq!(rows(&mut app, 60)[0], "│▪mai…│▪lib…║  ‹2│Ca… ×│6›│");
        // Without arrows there is room for both again.
        let mut app = session("Session 1", EXAMPLE, "README.md");
        assert_eq!(rows(&mut app, 47)[0], "│▪2║ … ▸ │… ×│");
    }

    /// C5: switching tabs brings the active heading into view, with its chip
    /// when it is the group's first; an arrow click moves one unit.
    #[test]
    fn the_strip_follows_the_active_tab() {
        let tabs = twelve_groups();
        let mut app = session("Session 1", &tabs, "t1.rs");
        for (active, chip) in [("t9.rs", true), ("u12.rs", false), ("t3.rs", true)] {
            app.screen.tab = Some(tab(&app, active));
            let (layout, _) = draw(&mut app, 80);
            assert!(layout.contains(Control::Tab(tab(&app, active))));
            let name = format!("Group{}", &active[1..active.len() - 3]);
            let shown = layout.contains(Control::TabGroup(group(&app, &name).id));
            assert!(shown || !chip, "{active}");
        }
        let start = layout_scroll(&mut app, 80).start;
        let (layout, _) = draw(&mut app, 80);
        assert!(click_on(&mut app, &layout, Control::TabStripNext).is_none());
        assert_eq!(layout_scroll(&mut app, 80).start, start + 1);
        let (layout, _) = draw(&mut app, 80);
        assert!(click_on(&mut app, &layout, Control::TabStripPrev).is_none());
        assert_eq!(layout_scroll(&mut app, 80).start, start);
        assert_eq!(app.screen.tab, Some(tab(&app, "t3.rs")));
        // A focused arrow that goes away leaves the focus on the chip there.
        app.focus = Some(Control::TabStripPrev);
        for _ in 0..start {
            let (layout, _) = draw(&mut app, 80);
            app.input(Input::Command(Command::Activate), &layout);
        }
        assert_eq!(layout_scroll(&mut app, 80).start, 0);
        assert_eq!(app.focus, Some(Control::TabGroup(group(&app, "Group1").id)));
    }

    /// C13: each target answers a click at every width, and the dividers and
    /// the rule do not.
    #[test]
    fn every_target_can_be_clicked() {
        for width in [120, 100, 80, 60, 40] {
            for (tabs, active) in [
                (EXAMPLE, "main.rs"),
                (EXAMPLE, "todo.md"),
                (EIGHT_PINS, "b.rs"),
            ] {
                let mut fresh = session("Session 1", tabs, active);
                let (layout, _) = draw(&mut fresh, width);
                let strip = layout.tab_scroll.unwrap().area;
                for x in strip.x..=strip.right() {
                    let mut app = session("Session 1", tabs, active);
                    let (layout, buffer) = draw(&mut app, width);
                    let focus = app.focus;
                    let control = layout.hit(x, 0);
                    let intent = click(&mut app, &layout, x, 0);
                    let context = format!("{width}, {x}: {control:?} {intent:?}");
                    match control {
                        Some(Control::Tab(tab)) => assert!(
                            matches!(intent, Some(Intent::Editor(Action::Switch(to))) if to == tab),
                            "{context}"
                        ),
                        Some(Control::TabClose(tab)) => assert!(
                            matches!(intent, Some(Intent::Editor(Action::Guard(After::Close(it)))) if it == tab),
                            "{context}"
                        ),
                        Some(Control::TabGroup(group)) => {
                            let mut groups = app.screen.groups.iter();
                            let was = groups.find(|entry| entry.id == group).unwrap().collapsed;
                            assert!(
                                matches!(intent, Some(Intent::Editor(Action::CollapseGroup { id, collapsed, .. }))
                                    if id == group && collapsed != was),
                                "{context}"
                            );
                        }
                        Some(Control::TabPins) => {
                            assert!(intent.is_none(), "{context}");
                            assert!(matches!(app.modal, Some(Modal::Tabs(_))), "{context}");
                        }
                        Some(Control::TabStripPrev | Control::TabStripNext) => {
                            assert!(intent.is_none(), "{context}");
                            assert!(app.strip_first().is_some(), "{context}");
                        }
                        Some(Control::TabDivider | Control::PinDivider) | None => {
                            assert!(intent.is_none(), "{context}");
                            assert!(app.modal.is_none() && app.strip_first().is_none());
                            assert_eq!(app.focus, focus);
                            let symbol = buffer[(x, 0)].symbol();
                            assert!(["│", "║", " "].contains(&symbol), "{context}");
                        }
                        control => panic!("{control:?} in the strip"),
                    }
                    let mut app = session("Session 1", tabs, active);
                    let (layout, _) = draw(&mut app, width);
                    assert!(click(&mut app, &layout, x, 1).is_none());
                    assert!(app.modal.is_none());
                }
                // A press on one target released on another does nothing.
                let targets = layout.targets.iter().filter(|target| target.area.y == 0);
                let mut targets = targets.filter(|target| {
                    target.area.x < strip.right()
                        && !matches!(target.control, Control::TabDivider | Control::PinDivider)
                });
                let (from, to) = (
                    targets.next().unwrap().area,
                    targets.next_back().unwrap().area,
                );
                let left = MouseButton::Left;
                mouse(&mut fresh, &layout, MouseEventKind::Down(left), from.x, 0);
                assert!(mouse(&mut fresh, &layout, MouseEventKind::Up(left), to.x, 0).is_none());
                assert!(fresh.modal.is_none());
            }
        }
    }

    /// With many tabs their labels change for seconds while they load. A click
    /// in the strip counts all the same, as long as the tabs stay the same and
    /// its target keeps its cells.
    #[test]
    fn a_click_survives_changes_to_other_labels() {
        type Change = fn(&mut AppState);
        let loaded: Change = |app| edit(app, "last", |tab| tab.loading = false);
        let hidden: Change = |app| edit(app, "t", |tab| tab.modified = true);
        let moved: Change = |app| edit(app, "a", |tab| tab.modified = true);
        let closed: Change = |app| {
            let tabs = app.screen.tabs.iter();
            app.screen.tabs = tabs.filter(|tab| &*tab.label != "last").cloned().collect();
        };
        for (name, change, counting) in [
            (
                "no change",
                (|_| ()) as Change,
                ["chapter", "×", "Docs", "›"].as_slice(),
            ),
            ("another tab loaded", loaded, &["chapter", "×", "Docs", "›"]),
            (
                "a chip's mark appeared",
                hidden,
                &["chapter", "×", "Docs", "›"],
            ),
            ("a label before it grew", moved, &["Docs", "›"]),
            ("another tab closed", closed, &[]),
        ] {
            for target in ["chapter", "×", "Docs", "›"] {
                let tabs = "Docs:a Docs:chapter Text-:t d e f g h i j k l m last";
                let mut app = session("Session 1", tabs, "a");
                edit(&mut app, "last", |tab| tab.loading = true);
                let (layout, _) = draw(&mut app, 80);
                let control = match target {
                    "chapter" => Control::Tab(tab(&app, "chapter")),
                    "×" => Control::TabClose(tab(&app, "chapter")),
                    "Docs" => Control::TabGroup(group(&app, "Docs").id),
                    _ => Control::TabStripNext,
                };
                // Its last cell, which a heading that moves a little still has.
                let at = layout.target_area(control).unwrap();
                let at = (at.right() - 1, at.y);
                let first = app.strip_first();
                let (down, up) = (
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                );
                assert!(mouse(&mut app, &layout, down, at.0, at.1).is_none());
                change(&mut app);
                let next = LayoutSnapshot::for_app(layout.area, &app, 2);
                app.preserve_unchanged_press(&layout, &next);
                app.sync_layout(&next);
                let intent = mouse(&mut app, &next, up, at.0, at.1);
                assert_eq!(
                    intent.is_some() || app.strip_first() != first,
                    counting.contains(&target),
                    "{name}: {target} {intent:?}"
                );
            }
        }
    }

    /// Quick clicks go on with the arrow or chip that they began on. They do
    /// nothing to what the strip moves there, such as the `×` of a tab, but a
    /// later click does. On a `×` they close one tab after another.
    #[test]
    fn quick_clicks_spare_what_the_strip_moves_there() {
        let later = crate::input::CLICK_INTERVAL * 2;
        let layout = |app: &mut AppState, width| {
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, width, 12), app, 1);
            app.sync_layout(&layout);
            layout
        };
        for (target, tabs) in [
            ("›", "Docs:a Docs:b Docs:c d e f g h i j k l m n"),
            ("Docs", "a b c Docs:d Docs:e Docs:f g h i j k l m n"),
        ] {
            let (mut switching, mut closing) = (0, 0);
            for (width, cell) in (60..=90).flat_map(|width| (0..8).map(move |cell| (width, cell))) {
                let mut app = session("Session 1", tabs, "k");
                // The strip has all the way to go, or it can move back to what
                // is hidden before the chip.
                let (control, hidden) = match target {
                    "›" => (Control::TabStripNext, 0),
                    _ => (Control::TabGroup(group(&app, "Docs").id), 3),
                };
                let mut shown = layout(&mut app, width);
                let back = std::iter::repeat_n(MouseEventKind::ScrollUp, 12);
                for wheel in back.chain(vec![MouseEventKind::ScrollDown; hidden]) {
                    mouse(&mut app, &shown, wheel, 1, 0);
                    shown = layout(&mut app, width);
                }
                let place = shown.target_area(control).unwrap();
                let x = place.x + cell;
                for _ in 0..20 {
                    if shown.hit(x, 0) != Some(control) {
                        break;
                    }
                    let first = app.strip_first();
                    let intent = click(&mut app, &shown, x, 0);
                    if let Some(Intent::Editor(Action::CollapseGroup { collapsed, .. })) = intent {
                        let mut groups = app.screen.groups.to_vec();
                        groups[0].collapsed = collapsed;
                        app.screen.groups = groups.into();
                    } else {
                        assert!(intent.is_none());
                        assert_ne!(app.strip_first(), first);
                    }
                    shown = layout(&mut app, width);
                }
                let hit = shown.hit(x, 0).filter(|_| cell < place.width);
                let Some(Control::Tab(tab) | Control::TabClose(tab)) = hit else {
                    continue;
                };
                let first = app.strip_first();
                for _ in 0..3 {
                    let intent = click(&mut app, &shown, x, 0);
                    assert!(intent.is_none(), "{width} {target} {intent:?}");
                    assert_eq!(app.strip_first(), first);
                }
                crate::app::clicks::tests::age_last_click(&mut app, later);
                match click(&mut app, &shown, x, 0) {
                    Some(Intent::Editor(Action::Switch(to))) if to == tab => switching += 1,
                    Some(Intent::Editor(Action::Guard(After::Close(it)))) if it == tab => {
                        closing += 1;
                    }
                    intent => panic!("{width} {target} {intent:?}"),
                }
            }
            assert!(switching > 0 && closing > 0, "{target}");
        }
        let mut app = session("Session 1", "a.txt b.txt c.txt d.txt", "d.txt");
        let close = Control::TabClose(tab(&app, "a.txt"));
        let x = layout(&mut app, 80).target_area(close).unwrap().x;
        for closed in ["a.txt", "b.txt", "c.txt"] {
            let closed = tab(&app, closed);
            let shown = layout(&mut app, 80);
            let intent = click(&mut app, &shown, x, 0);
            assert!(
                matches!(intent, Some(Intent::Editor(Action::Guard(After::Close(it)))) if it == closed)
            );
            let tabs = app.screen.tabs.iter();
            app.screen.tabs = tabs.filter(|tab| tab.id != closed).cloned().collect();
        }
        // The next `×` can come up in the cell beside.
        let mut app = session("Session 1", "aa bbb cc", "cc");
        for name in ["aa", "bbb"] {
            let closed = tab(&app, name);
            let shown = layout(&mut app, 80);
            let x = shown.target_area(Control::TabClose(closed)).unwrap().x;
            assert_eq!(usize::from(x), 2 + name.len());
            let intent = click(&mut app, &shown, x, 0);
            assert!(
                matches!(intent, Some(Intent::Editor(Action::Guard(After::Close(it)))) if it == closed)
            );
            let tabs = app.screen.tabs.iter();
            app.screen.tabs = tabs.filter(|tab| tab.id != closed).cloned().collect();
        }
        // The name of a wider tab comes up there. Only a later click shows it.
        let mut app = session("Session 1", "a.txt a-long-name.txt c.txt", "c.txt");
        let [first, wide] = ["a.txt", "a-long-name.txt"].map(|name| tab(&app, name));
        let shown = layout(&mut app, 80);
        let x = shown.target_area(Control::TabClose(first)).unwrap().x;
        assert!(click(&mut app, &shown, x, 0).is_some());
        let tabs = app.screen.tabs.iter();
        app.screen.tabs = tabs.filter(|tab| tab.id != first).cloned().collect();
        let shown = layout(&mut app, 80);
        assert_eq!(shown.hit(x, 0), Some(Control::Tab(wide)));
        for _ in 0..2 {
            assert!(click(&mut app, &shown, x, 0).is_none());
        }
        crate::app::clicks::tests::age_last_click(&mut app, later);
        assert!(matches!(
            click(&mut app, &shown, x, 0),
            Some(Intent::Editor(Action::Switch(to))) if to == wide
        ));
    }

    /// A click on a heading shows its tab. The strip moves when that makes the
    /// pinned area narrower. The second click of a double-click does nothing to
    /// what is there then, such as a `×`, but a later click does.
    #[test]
    fn a_double_click_on_a_heading_closes_nothing() {
        let layout = |app: &mut AppState, width| {
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, width, 12), app, 1);
            app.sync_layout(&layout);
            layout
        };
        let active = "a-pinned-tab-with-a-long-name.rs";
        let tabs = format!("*main *notes *all-the-things-to-do-today.txt *{active} *b.rs c d e");
        let (mut moved, mut closing, mut closes) = (0, 0, 0);
        let widths = (60..=90).step_by(3);
        for (width, x) in widths.flat_map(|width: u16| (0..width).map(move |x| (width, x))) {
            // The second click can be a cell off.
            for second in x.saturating_sub(1)..=x + 1 {
                let mut app = session("Session 1", &tabs, active);
                let shown = layout(&mut app, width);
                let Some(Control::Tab(tab)) = shown.hit(x, 0) else {
                    continue;
                };
                let was = shown.hit(second, 0);
                let intent = click(&mut app, &shown, x, 0);
                assert!(matches!(intent, Some(Intent::Editor(Action::Switch(to))) if to == tab));
                app.screen.tab = Some(tab);
                let shown = layout(&mut app, width);
                let is = shown.hit(second, 0);
                if is == was {
                    continue;
                }
                moved += 1;
                let close = |control| matches!(control, Some(Control::TabClose(_)));
                closes += usize::from(close(was) && close(is));
                for _ in 0..3 {
                    let intent = click(&mut app, &shown, second, 0);
                    assert!(intent.is_none(), "{width} {x} {second} {intent:?}");
                }
                let later = crate::input::CLICK_INTERVAL * 2;
                crate::app::clicks::tests::age_last_click(&mut app, later);
                if let Some(Intent::Editor(Action::Guard(_))) = click(&mut app, &shown, second, 0) {
                    closing += 1;
                }
            }
        }
        assert!(
            moved > closing && closing > 0 && closes > 0,
            "{moved} {closing} {closes}"
        );
    }

    /// Chips and the slot take the keyboard focus, dividers do not, and Enter
    /// and Space activate them.
    #[test]
    fn chips_and_the_slot_work_from_the_keyboard() {
        let mut app = session("Session 1", EIGHT_PINS, "NOTES.md");
        let (layout, _) = draw(&mut app, 120);
        let docs = Control::TabGroup(group(&app, "Docs").id);
        let mut focus = Some(Control::Tab(tab(&app, "todo.md")));
        for expected in [Control::TabPins, docs, Control::Tab(tab(&app, "NOTES.md"))] {
            focus = layout.next(focus, false);
            assert_eq!(focus, Some(expected));
        }
        for input in [Input::Command(Command::Activate), Input::Text(" ".into())] {
            app.modal = None;
            app.focus = Some(docs);
            let intent = app.input(input.clone(), &layout);
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::CollapseGroup {
                    collapsed: false,
                    ..
                }))
            ));
            assert_eq!(app.focus, Some(docs), "the chip can be used again");
            app.focus = Some(Control::TabPins);
            assert!(app.input(input, &layout).is_none());
            assert!(matches!(app.modal, Some(Modal::Tabs(_))));
        }
    }

    /// A chip expanded from the keyboard keeps the focus when that shows the
    /// first tab of a window that showed none. A tab that appears for another
    /// reason takes the focus, even when a chip has it.
    #[test]
    fn a_chip_keeps_the_focus_when_it_shows_a_tab() {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let new = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        for (groups, keys, keeps) in [
            ("Docs-:a Docs-:b", vec![enter], true),
            ("Docs-:a Docs-:b", vec![enter, new], false),
            // Collapsing it, after which another window opens a tab.
            ("Docs:a Docs:b", vec![enter], false),
        ] {
            let mut app = session("Session 1", groups, "");
            let docs = Control::TabGroup(group(&app, "Docs").id);
            for key in keys {
                let (layout, _) = draw(&mut app, 100);
                app.focus = Some(docs);
                assert!(app.input(Input::Key(key), &layout).is_some());
            }
            app.focus = Some(docs);
            let mut screen = app.screen.clone();
            collapse(&mut screen, 2..=2);
            screen.tab = Some(tab(&app, "a"));
            app.update(screen, false);
            let expected = if keeps { docs } else { Control::Content };
            assert_eq!(app.focus, Some(expected), "{groups}");
        }
    }

    /// Collapsing or expanding a group from its chip leaves a scrolled strip
    /// where it is, unless what comes up would be out of view.
    #[test]
    fn a_chip_keeps_the_strip_in_place() {
        let tabs = twelve_groups();
        let mut app = session("Session 1", &tabs, "t1.rs");
        for _ in 0..6 {
            wheel(&mut app, 100, true);
        }
        let (layout, _) = draw(&mut app, 100);
        let start = layout.tab_scroll.unwrap().start;
        assert_eq!(start, 6, "Group4 is first");
        let fifth = group(&app, "Group5");
        let chip = Control::TabGroup(fifth.id);
        assert!(click_on(&mut app, &layout, chip).is_some());
        app.tab_switch_submitted(5);
        // Not handled yet: another screen leaves everything as it was.
        let mut screen = app.screen.clone();
        screen.acknowledged = 4;
        app.update(screen.clone(), false);
        assert_eq!(layout_scroll(&mut app, 100).start, start);
        // The editor collapsed the group; the active tab stays out of view
        // no longer, since the strip shows it again.
        let mut groups = screen.groups.to_vec();
        groups[4].collapsed = true;
        screen.groups = groups.into();
        screen.acknowledged = 5;
        screen.tab = Some(tab(&app, "t4.rs"));
        app.update(screen.clone(), false);
        let (layout, _) = draw(&mut app, 100);
        assert_eq!(layout.tab_scroll.unwrap().start, start);
        assert!(layout.contains(chip));

        // Expanding leaves that tab active, still from the same start.
        assert!(click_on(&mut app, &layout, chip).is_some());
        app.tab_switch_submitted(6);
        let mut groups = screen.groups.to_vec();
        groups[4].collapsed = false;
        screen.groups = groups.into();
        screen.acknowledged = 6;
        app.update(screen.clone(), false);
        assert_eq!(layout_scroll(&mut app, 100).start, start);
        // A switch made elsewhere forgets the position.
        app.tab_switch_submitted(7);
        assert!(app.strip_first().is_none());
    }

    /// The groups with their numbers in `numbers` collapsed, the others not.
    fn collapse(screen: &mut Screen, numbers: std::ops::RangeInclusive<usize>) {
        let mut groups = screen.groups.to_vec();
        for (index, group) in groups.iter_mut().enumerate() {
            group.collapsed = numbers.contains(&(index + 1));
        }
        screen.groups = groups.into();
    }

    /// A chip that leaves the active tab as it is moves nothing, even when
    /// that tab is out of view.
    #[test]
    fn a_chip_does_not_bring_an_unchanged_active_tab_into_view() {
        let mut app = session("Session 1", &twelve_groups(), "t1.rs");
        for _ in 0..6 {
            wheel(&mut app, 100, true);
        }
        let (layout, _) = draw(&mut app, 100);
        let start = layout.tab_scroll.unwrap().start;
        let first = Control::Tab(tab(&app, "t1.rs"));
        assert!(start > 0 && !layout.contains(first));
        let chip = Control::TabGroup(group(&app, "Group5").id);
        assert!(click_on(&mut app, &layout, chip).is_some());
        app.tab_switch_submitted(5);
        let mut screen = app.screen.clone();
        collapse(&mut screen, 5..=5);
        screen.acknowledged = 5;
        app.update(screen, false);
        let (layout, _) = draw(&mut app, 100);
        assert_eq!(layout.tab_scroll.unwrap().start, start);
        assert!(layout.contains(chip) && !layout.contains(first));
    }

    /// A chip that hides the active tab brings the tab shown instead into view,
    /// however far away it is, and a resize keeps it there.
    #[test]
    fn a_chip_brings_the_tab_shown_instead_into_view() {
        let mut app = session("Session 1", &twelve_groups(), "u5.rs");
        collapse(&mut app.screen, 6..=11);
        let chip = Control::TabGroup(group(&app, "Group5").id);
        wheel(&mut app, 60, false);
        let (layout, _) = draw(&mut app, 60);
        assert!(click_on(&mut app, &layout, chip).is_some());
        app.tab_switch_submitted(5);
        let mut screen = app.screen.clone();
        collapse(&mut screen, 5..=11);
        screen.acknowledged = 5;
        screen.tab = Some(tab(&app, "t12.rs"));
        app.update(screen, false);
        let shown = Control::Tab(tab(&app, "t12.rs"));
        for width in [60, 50, 90, 60] {
            let (layout, _) = draw(&mut app, width);
            assert!(layout.contains(shown), "{width} columns");
        }
    }

    /// Use the chip of the group `name` and let the editor answer, after which
    /// the tab `active` is shown. The window is also drawn before the answer.
    fn toggle(app: &mut AppState, width: u16, name: &str, active: &str) {
        let chip = Control::TabGroup(group(app, name).id);
        let (layout, _) = draw(app, width);
        assert!(click_on(app, &layout, chip).is_some());
        let sequence = app.screen.acknowledged + 1;
        app.tab_switch_submitted(sequence);
        draw(app, width);
        let mut screen = app.screen.clone();
        let mut groups = screen.groups.to_vec();
        let used = groups.iter_mut().find(|group| &*group.name == name);
        let used = used.unwrap();
        used.collapsed = !used.collapsed;
        screen.groups = groups.into();
        screen.acknowledged = sequence;
        screen.tab = Some(tab(app, active));
        app.update(screen, false);
    }

    /// C5, C8: a group expands beside its chip, also when its tabs are the
    /// first that do not fit and push the active one out of view. That comes
    /// back when the group is collapsed again, or a switch is made.
    #[test]
    fn a_group_expands_beside_its_chip() {
        let tabs = "a.rs b.rs Docs-:t1.rs Docs-:t2.rs Docs-:t3.rs Docs-:t4.rs Docs-:t5.rs x.rs";
        for collapse_again in [true, false] {
            let mut app = session("Session 1", tabs, "x.rs");
            let chip = Control::TabGroup(group(&app, "Docs").id);
            let [first, active] = ["t1.rs", "x.rs"].map(|label| Control::Tab(tab(&app, label)));
            let (layout, _) = draw(&mut app, 90);
            assert_eq!(layout.tab_scroll.unwrap().last_start, 0);
            assert!(layout.contains(chip) && layout.contains(active));

            toggle(&mut app, 90, "Docs", "x.rs");
            let (layout, _) = draw(&mut app, 90);
            assert_eq!(layout.tab_scroll.unwrap().start, 0);
            assert!(layout.contains(chip) && layout.contains(first));
            assert!(!layout.contains(active));

            if collapse_again {
                toggle(&mut app, 90, "Docs", "x.rs");
                let (layout, _) = draw(&mut app, 90);
                assert!(layout.contains(chip) && layout.contains(active));
            } else {
                app.tab_switch_submitted(9);
                assert!(draw(&mut app, 90).0.contains(active));
            }
        }
    }

    /// C5, C8: a chip at the end of the strip moves only as far as its first
    /// heading needs. A pinned tab stays active, or none was shown and the
    /// group's first tab is.
    #[test]
    fn an_expanded_group_comes_into_view() {
        let tabs = format!("*pin.rs {}", twelve_groups());
        for (width, active) in (60..=110).flat_map(|width| [(width, "pin.rs"), (width, "")]) {
            let mut app = session("Session 1", &tabs, active);
            collapse(&mut app.screen, 1..=12);
            wheel(&mut app, width, true);
            let before = layout_scroll(&mut app, width);
            assert!(before.start == 1 && before.end < before.total);
            // The last chip in view, and the group's first tab.
            let name = format!("Group{}", before.end);
            let first = format!("t{}.rs", before.end);
            let shown = if active.is_empty() { &first } else { active };
            toggle(&mut app, width, &name, shown);
            let chip = Control::TabGroup(group(&app, &name).id);
            let first = Control::Tab(tab(&app, &first));
            let (layout, _) = draw(&mut app, width);
            let scroll = layout.tab_scroll.unwrap();
            if scroll.split {
                // There is only room for one of them at a time.
                let one = if active.is_empty() { first } else { chip };
                assert!(layout.contains(one), "{width}");
                continue;
            }
            assert!(layout.contains(chip) && layout.contains(first), "{width}");
            if scroll.start > before.start {
                wheel(&mut app, width, false);
                let (layout, _) = draw(&mut app, width);
                assert!(!layout.contains(first), "{width}: moved too far");
            }
        }
    }

    /// C5: when a pinned tab is shown instead of one in the collapsed group, the
    /// chip stays in view, also in a window that becomes narrower.
    #[test]
    fn a_chip_stays_in_view_beside_a_pinned_tab() {
        let tabs = format!("*pin.rs {}", twelve_groups());
        let mut app = session("Session 1", &tabs, "t4.rs");
        collapse(&mut app.screen, 1..=12);
        let mut groups = app.screen.groups.to_vec();
        groups[3].collapsed = false;
        app.screen.groups = groups.into();
        let chip = Control::TabGroup(group(&app, "Group4").id);
        assert!(draw(&mut app, 150).0.contains(chip));
        toggle(&mut app, 150, "Group4", "pin.rs");
        for width in (60..=150).rev() {
            assert!(draw(&mut app, width).0.contains(chip), "{width}");
        }
    }

    /// C5: a position kept for a group that fits is forgotten, so a narrower
    /// window follows the active tab.
    #[test]
    fn a_group_that_fits_holds_nothing() {
        let mut app = session("Session 1", "Docs-:a.rs Docs-:b.rs x.rs y.rs z.rs", "z.rs");
        toggle(&mut app, 120, "Docs", "z.rs");
        let (layout, _) = draw(&mut app, 120);
        assert_eq!(layout.tab_scroll.unwrap().last_start, 0);
        assert!(app.strip_first().is_none());
        let last = Control::Tab(tab(&app, "z.rs"));
        assert!(draw(&mut app, 60).0.contains(last));
    }

    /// A chip whose marks change keeps a press on Find's buttons, and any
    /// other change of the groups does not.
    #[test]
    fn sections_tell_width_changes_from_others() {
        let mut app = session("Session 1", "*p Docs-:a Docs-:b c", "c");
        let before = Sections::new(&app.screen);
        edit(&mut app, "a", |tab| tab.modified = true);
        let marked = Sections::new(&app.screen);
        assert!(marked != before && marked.only_widths_differ(&before));
        let mut groups = app.screen.groups.to_vec();
        groups[0].collapsed = false;
        app.screen.groups = groups.into();
        assert!(!Sections::new(&app.screen).only_widths_differ(&before));
        edit(&mut app, "p", |tab| tab.placement = Placement::Ungrouped);
        assert!(!Sections::new(&app.screen).only_widths_differ(&marked));
    }
}
