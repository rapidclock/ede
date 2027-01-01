//! The Tabs pane: the session's tabs with their pins and groups, and the
//! actions on them.
//!
//! [`Pane`] is the pane's state. Its action buttons only ever act on what the
//! bottom border names: the one highlighted row or, with **Multi Select** on,
//! the checked tabs. The two never mix, because the checks exist only while
//! Multi Select is on. Its filter only decides which rows the list shows.
//! `ui::tabs` places and draws the pane.

mod list;

pub(crate) use list::List;

use super::*;
use crate::{
    editor::GroupSummary,
    recovery::{
        Id,
        catalog::registry::{PlaceTo, Section, blocked_move},
    },
};
use picker::{Field, FieldEdit as Edit};
use std::{cell::RefCell, collections::HashSet};

/// The most characters the filter holds.
const FILTER_CHARS: usize = 256;

/// A row of the list, by what it stands for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Row {
    /// **Pinned**, above the pinned tabs.
    Pinned,
    /// A group, above its tabs.
    Group(Id),
    Tab(TabId),
}

impl Row {
    /// The row above the tabs with this placement. Ungrouped tabs have none.
    fn heading(placement: Placement) -> Option<Self> {
        match placement {
            Placement::Ungrouped => None,
            Placement::Pinned => Some(Self::Pinned),
            Placement::Group(id) => Some(Self::Group(id)),
        }
    }

    /// The placement of the tabs below a heading; `None` for a tab.
    pub(super) fn section(self) -> Option<Placement> {
        match self {
            Self::Pinned => Some(Placement::Pinned),
            Self::Group(id) => Some(Placement::Group(id)),
            Self::Tab(_) => None,
        }
    }

    /// The row is the tab's own, or the heading above it.
    fn has(self, tab: &TabSummary) -> bool {
        match self.section() {
            Some(section) => tab.placement == section,
            None => self == Self::Tab(tab.id),
        }
    }

    /// The tabs the row stands for, in display order.
    pub(crate) fn tabs(self, screen: &Screen) -> impl Iterator<Item = &TabSummary> {
        screen.tabs.iter().filter(move |tab| self.has(tab))
    }
}

/// A button of the pane, other than **Back**.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Button {
    /// Turns Multi Select on or off.
    MultiSelect,
    SelectAll,
    ClearSelection,
    Details,
    Pin,
    Unpin,
    AddToGroup,
    Ungroup,
    Move,
    Close,
    RenameGroup,
    UngroupAll,
    CloseGroup,
    UnpinAll,
    ClosePinned,
}

impl Button {
    /// It changes the placement of tabs, which another window can refuse.
    pub(crate) fn places(self) -> bool {
        use Button as B;
        matches!(
            self,
            B::Pin | B::Unpin | B::Ungroup | B::UngroupAll | B::UnpinAll
        )
    }
}

/// What the pane's action buttons, or a context menu, act on.
#[derive(Clone, Copy, Debug)]
pub(super) enum Target<'a> {
    /// The tab of a row, or all the tabs below a heading.
    Row(Row),
    /// The tabs checked with Multi Select on.
    Checked(&'a HashSet<TabId>),
}

impl Target<'_> {
    fn has(self, tab: &TabSummary) -> bool {
        match self {
            Self::Row(row) => row.has(tab),
            Self::Checked(checked) => checked.contains(&tab.id),
        }
    }

    /// The tabs of the target, in display order.
    pub(super) fn tabs(self, screen: &Screen) -> impl Iterator<Item = &TabSummary> {
        screen.tabs.iter().filter(move |tab| self.has(tab))
    }

    /// Exactly the actions that apply, in the order they are shown.
    pub(super) fn actions(self, screen: &Screen) -> Vec<Button> {
        let targets: Vec<_> = self.tabs(screen).collect();
        self.offers(&targets, screen)
    }

    /// The actions that apply to `targets`, the tabs of this target. Those of
    /// a heading depend only on whether there are any.
    fn offers(self, targets: &[&TabSummary], screen: &Screen) -> Vec<Button> {
        let session = screen.session.is_some();
        // A tab without a row in the catalog, such as a comparison, can only
        // be looked at and closed.
        let placeable = |tab: &TabSummary| session && tab.shared;
        if targets.is_empty() {
            return Vec::new();
        }
        match self {
            Self::Row(Row::Pinned) => return vec![Button::UnpinAll, Button::ClosePinned],
            Self::Row(Row::Group(_)) => {
                let mut buttons = vec![Button::RenameGroup, Button::UngroupAll];
                buttons.extend(session.then_some(Button::Move));
                buttons.push(Button::CloseGroup);
                return buttons;
            }
            Self::Row(Row::Tab(_)) | Self::Checked(_) => {}
        }
        let ungrouped = |tab: &TabSummary| placeable(tab) && tab.placement == Placement::Ungrouped;
        let pinned = |tab: &TabSummary| tab.placement == Placement::Pinned;
        let grouped = |tab: &TabSummary| matches!(tab.placement, Placement::Group(_));
        let every = |applies: &dyn Fn(&TabSummary) -> bool| targets.iter().all(|tab| applies(tab));
        let offered = [
            (Button::Details, matches!(self, Self::Row(_))),
            (Button::Pin, every(&ungrouped)),
            (Button::Unpin, every(&pinned)),
            (
                Button::AddToGroup,
                every(&|tab| placeable(tab) && !pinned(tab)),
            ),
            (Button::Ungroup, every(&grouped)),
            (Button::Move, targets.iter().any(|tab| ungrouped(tab))),
            (Button::Close, true),
        ];
        let offered = offered.into_iter().filter(|(_, applies)| *applies);
        offered.map(|(button, _)| button).collect()
    }
}

/// How many of a row's tabs are checked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mark {
    None,
    Some,
    All,
}

/// The state of the open pane, kept while a dialog opened from it is shown.
#[derive(Clone, Debug)]
pub(crate) struct Pane {
    /// The highlighted row or, with Multi Select on, the keyboard's row.
    /// `None` only while the session has no tabs.
    current: Option<Row>,
    /// The checked tabs, while Multi Select is on. Change them with
    /// [`Pane::check`].
    checked: Option<HashSet<TabId>>,
    /// The filter's text decides which rows the list shows. It is empty each
    /// time the pane opens.
    filter: Field,
    /// The first line shown. The list moves only as far as it must to show
    /// the current row, so a click does not scroll it.
    top: usize,
    /// The list that the pane followed last, to find the row nearest to one
    /// that went.
    followed: Arc<List>,
    known: RefCell<Option<Known>>,
    click: Option<Click>,
}

/// The list for these tabs and groups, the filter and the checks. The tabs and
/// groups are kept, so that no other ones can come to be at their addresses.
#[derive(Clone, Debug)]
struct Known {
    tabs: Arc<[TabSummary]>,
    groups: Arc<[GroupSummary]>,
    session: bool,
    list: Arc<List>,
}

/// The last click on a row, to recognize a double-click.
#[derive(Clone, Copy, Debug)]
struct Click {
    row: Row,
    /// The line of the screen that it was on.
    y: u16,
    at: Instant,
}

impl Pane {
    /// The pane as it opens: Multi Select off, the active tab highlighted.
    pub(crate) fn new(screen: &Screen) -> Self {
        let mut pane = Self {
            current: None,
            checked: None,
            filter: Field::empty(FILTER_CHARS),
            top: 0,
            followed: Arc::default(),
            known: RefCell::default(),
            click: None,
        };
        pane.followed = pane.list(screen);
        pane.current = screen.tab.map(Row::Tab).or(pane.followed.rows().next());
        pane
    }

    /// What the pane lists. It is worked out once for each state of the
    /// session, the filter and the checks.
    pub(crate) fn list(&self, screen: &Screen) -> Arc<List> {
        let mut known = self.known.borrow_mut();
        let current = known.as_ref().filter(|known| {
            Arc::ptr_eq(&known.tabs, &screen.tabs)
                && Arc::ptr_eq(&known.groups, &screen.groups)
                && known.session == screen.session.is_some()
        });
        if let Some(current) = current {
            return current.list.clone();
        }
        let list = Arc::new(List::new(screen, &self.filter.text, self.checked.as_ref()));
        *known = Some(Known {
            tabs: screen.tabs.clone(),
            groups: screen.groups.clone(),
            session: screen.session.is_some(),
            list: list.clone(),
        });
        list
    }

    /// Change what is checked.
    fn check(&mut self, change: impl FnOnce(&mut Option<HashSet<TabId>>)) {
        change(&mut self.checked);
        self.known.take();
    }

    pub(crate) fn filter(&self) -> &Field {
        &self.filter
    }

    /// Whether the list shows only the tabs that match the filter.
    pub(super) fn is_filtered(&self) -> bool {
        !self.filter.text.is_empty()
    }

    /// Edit the filter. When it hides the current row, the first tab that it
    /// shows becomes current. Returns why an edit was refused.
    fn edit_filter(&mut self, edit: Edit, screen: &Screen) -> Result<(), &'static str> {
        if self.filter.edit(edit)? {
            self.known.take();
            self.followed = self.list(screen);
            let shown = |row: &Row| self.followed.place(*row).is_some();
            self.current = self.current.filter(shown).or_else(|| self.followed.first());
            self.click = None;
        }
        Ok(())
    }

    pub(crate) fn current(&self) -> Option<Row> {
        self.current
    }

    /// Make `row` the highlighted one.
    pub(super) fn highlight(&mut self, row: Row) {
        self.current = Some(row);
    }

    pub(crate) fn multi_select(&self) -> bool {
        self.checked.is_some()
    }

    /// How many tabs are checked; none while Multi Select is off.
    pub(crate) fn checked_count(&self) -> usize {
        self.checked.as_ref().map_or(0, HashSet::len)
    }

    pub(super) fn is_checked(&self, tab: TabId) -> bool {
        self.checked
            .as_ref()
            .is_some_and(|checked| checked.contains(&tab))
    }

    /// The state of a row's checkbox.
    pub(crate) fn mark(&self, row: Row, screen: &Screen) -> Mark {
        let list = self.list(screen);
        let place = list.place(row);
        match place.map_or((0, 0), |place| (place.checked, place.tabs.len())) {
            (0, _) => Mark::None,
            (checked, tabs) if checked < tabs => Mark::Some,
            _ => Mark::All,
        }
    }

    /// Follow the session. The current row and the checks stay with their tab
    /// or group. When the current one is gone, the nearest row that is left
    /// becomes current: for a section that was dissolved, its first tab.
    pub(super) fn follow(&mut self, screen: &Screen) {
        if self.checked_count() > 0 {
            let open: HashSet<_> = screen.tabs.iter().map(|tab| tab.id).collect();
            if !self.checked.iter().flatten().all(|id| open.contains(id)) {
                self.check(|checked| {
                    let checked = checked.iter_mut();
                    checked.for_each(|checked| checked.retain(|id| open.contains(id)));
                });
            }
        }
        let list = self.list(screen);
        let shown = |row: &Row| list.place(*row).is_some();
        self.current = self
            .current
            .filter(shown)
            .or_else(|| nearest(&self.followed, self.current?, &list))
            .or(list.rows().next());
        self.click = self.click.filter(|click| shown(&click.row));
        self.followed = list;
    }

    /// The highlighted row, which there is only with Multi Select off.
    pub(crate) fn highlighted(&self) -> Option<Row> {
        self.current.filter(|_| !self.multi_select())
    }

    /// The first of the `rows` lines that are shown.
    pub(crate) fn start(&self, list: &List, rows: u16) -> usize {
        let current = self.current.and_then(|row| list.line(row, rows));
        let current = current.unwrap_or_default();
        let lines = list.lines(rows).len();
        let rows = usize::from(rows);
        self.top
            .min(lines.saturating_sub(rows))
            .clamp((current + 1).saturating_sub(rows), current)
    }

    /// Remember where the list is, now that it shows `rows` lines.
    pub(super) fn shown(&mut self, screen: &Screen, rows: u16) {
        self.top = self.start(&self.list(screen), rows);
    }

    /// Make another row current. Paging moves by the `rows` lines shown and
    /// always onto a row; blank lines are never current.
    fn step(&mut self, movement: Movement, screen: &Screen, rows: u16) {
        let list = self.list(screen);
        let lines = list.lines(rows);
        let Some(at) = self.current.and_then(|row| list.line(row, rows)) else {
            return;
        };
        let page = usize::from(rows.max(1));
        let before = |end: usize| lines[..end].iter().rposition(Option::is_some);
        let after = |start: usize| {
            let rest = lines.iter().skip(start);
            rest.clone()
                .position(Option::is_some)
                .map(|line| start + line)
        };
        let to = match movement {
            Movement::Up => before(at),
            Movement::Down => after(at + 1),
            Movement::PageUp => after(at.saturating_sub(page))
                .filter(|to| *to < at)
                .or_else(|| before(at)),
            Movement::PageDown => before((at + page + 1).min(lines.len()))
                .filter(|to| *to > at)
                .or_else(|| after(at + 1)),
            Movement::Home | Movement::Start => after(0),
            Movement::End | Movement::Finish => before(lines.len()),
            _ => None,
        };
        if let Some(to) = to {
            self.current = lines[to];
        }
    }

    /// Turn Multi Select on with nothing checked, or off without a trace of
    /// what was checked.
    fn toggle_multi_select(&mut self) {
        self.check(|checked| {
            *checked = match checked {
                None => Some(HashSet::new()),
                Some(_) => None,
            };
        });
    }

    /// Toggle a row's box, turning Multi Select on if it is off. A heading
    /// checks all its tabs, also those that the filter hides, unless all of
    /// them are checked already.
    fn toggle(&mut self, row: Row, screen: &Screen) {
        let all = self.mark(row, screen) == Mark::All;
        self.check(|checked| {
            let checked = checked.get_or_insert_default();
            for tab in row.tabs(screen) {
                if all {
                    checked.remove(&tab.id);
                } else {
                    checked.insert(tab.id);
                }
            }
        });
        self.current = Some(row);
    }

    /// Check the tabs shown, besides those that are checked.
    fn check_shown(&mut self, screen: &Screen) {
        let list = self.list(screen);
        let shown = list.rows().filter_map(|row| match row {
            Row::Tab(id) => Some(id),
            Row::Pinned | Row::Group(_) => None,
        });
        self.check(|checked| checked.get_or_insert_default().extend(shown));
    }

    /// The buttons above the list.
    pub(crate) fn tools(&self) -> Vec<Button> {
        let mut tools = vec![Button::MultiSelect];
        if self.multi_select() {
            tools.push(Button::SelectAll);
        }
        if self.checked_count() > 0 {
            tools.push(Button::ClearSelection);
        }
        tools
    }

    /// The buttons below the list: exactly the actions that apply to the
    /// target, in the order they are shown. There are none while the filter
    /// matches no tab.
    pub(crate) fn actions(&self, screen: &Screen) -> Vec<Button> {
        let list = self.list(screen);
        match self.target() {
            Some(target @ Target::Row(row)) => {
                let tab = list.place(row).map(|place| &screen.tabs[place.tabs.start]);
                target.offers(tab.as_slice(), screen)
            }
            Some(Target::Checked(_)) => list.actions.clone(),
            None => Vec::new(),
        }
    }

    /// What the action buttons act on: the highlighted row or, with Multi
    /// Select on, the checked tabs.
    pub(super) fn target(&self) -> Option<Target<'_>> {
        match &self.checked {
            Some(checked) => Some(Target::Checked(checked)),
            None => self.current.map(Target::Row),
        }
    }

    /// The button that closes the target.
    pub(super) fn close_button(&self) -> Button {
        match self.highlighted() {
            Some(Row::Pinned) => Button::ClosePinned,
            Some(Row::Group(_)) => Button::CloseGroup,
            _ => Button::Close,
        }
    }

    /// The pane to return to when a close stops at `tab`. A section's close
    /// returns to the section's row, and any other to the tab.
    pub(super) fn stopped_at(&self, tab: TabId, section: Option<Placement>) -> Self {
        let mut pane = self.clone();
        pane.current = section.and_then(Row::heading).or(Some(Row::Tab(tab)));
        pane
    }
}

/// The row of `old` nearest to `gone` that is in `list`. Of two that are as
/// near, it is the later one.
fn nearest(old: &List, gone: Row, list: &List) -> Option<Row> {
    let at = old.line(gone, 0)?;
    let left = (old.rows().enumerate()).filter(|(_, row)| list.place(*row).is_some());
    left.min_by_key(|(index, _)| (index.abs_diff(at), *index < at))
        .map(|(_, row)| row)
}

/// The edit of the filter that a command stands for while it has the focus.
/// Moving up and down is for the list.
fn filter_edit(command: Command) -> Option<Edit> {
    match command {
        Command::Backspace => Some(Edit::Backspace),
        Command::Delete => Some(Edit::Delete),
        Command::SelectAll => Some(Edit::SelectAll),
        Command::Move(Movement::Left, _) => Some(Edit::Left),
        Command::Move(Movement::Right, _) => Some(Edit::Right),
        Command::Move(Movement::Home | Movement::Start, _) => Some(Edit::Home),
        Command::Move(Movement::End | Movement::Finish, _) => Some(Edit::End),
        _ => None,
    }
}

impl AppState {
    /// `tabs`: open the pane over the editor.
    pub(crate) fn open_tabs(&mut self) {
        self.opener = self.focus;
        self.help = false;
        self.show_tabs(Pane::new(&self.screen), Control::TabList);
    }

    /// Show the pane, brought up to date, with the focus on `focus`.
    pub(super) fn show_tabs(&mut self, mut pane: Pane, focus: Control) {
        pane.click = None;
        self.modal = Some(Modal::Tabs(pane));
        self.focus = Some(focus);
        self.capture = None;
        // A paste into a field that was open before is not for the filter.
        self.field_generation = self.field_generation.wrapping_add(1);
        self.field_paste = None;
        self.field_error = None;
        self.dirty = true;
        self.follow_tabs();
    }

    /// Typed text goes into the pane's filter.
    pub(crate) fn tabs_filter_focused(&self) -> bool {
        self.focus == Some(Control::TabsFilter) && matches!(self.modal, Some(Modal::Tabs(_)))
    }

    /// Move the focus to the filter, for text that is typed or pasted while the
    /// list has it, or a button that only changes what the list has checked: a
    /// click leaves the focus there. Returns whether the filter has the focus.
    pub(super) fn focus_tabs_filter(&mut self) -> bool {
        let is_for_list = matches!(
            self.focus,
            Some(
                Control::TabList
                    | Control::TabsButton(
                        Button::MultiSelect | Button::SelectAll | Button::ClearSelection
                    )
            )
        );
        if is_for_list && matches!(self.modal, Some(Modal::Tabs(_))) {
            self.focus = Some(Control::TabsFilter);
            self.dirty = true;
        }
        self.tabs_filter_focused()
    }

    /// Apply one edit to the filter.
    pub(super) fn tabs_filter_edit(&mut self, edit: Edit) -> bool {
        let Some(Modal::Tabs(pane)) = &mut self.modal else {
            return false;
        };
        self.dirty = true;
        match pane.edit_filter(edit, &self.screen) {
            Ok(()) => {
                self.field_error = None;
                true
            }
            Err(error) => {
                self.field_message(error);
                false
            }
        }
    }

    /// Put the caret where the filter was clicked, `cell` cells into `area`.
    pub(super) fn tabs_filter_click(&mut self, cell: u16, area: ratatui::layout::Rect) {
        if let Some(Modal::Tabs(pane)) = &self.modal {
            let offset = pane.filter.hit(cell.into(), area.width.into());
            self.edit_field(FieldEdit::Picker(Edit::Click(offset)));
        }
    }

    /// Escape: empty a filter that has text, before a second one closes the
    /// pane.
    pub(super) fn clear_tabs_filter(&mut self) -> bool {
        let filtered =
            matches!(&self.modal, Some(Modal::Tabs(pane)) if !pane.filter.text.is_empty());
        filtered && self.tabs_filter_edit(Edit::SelectAll) && self.tabs_filter_edit(Edit::Delete)
    }

    /// Close the pane whatever its filter holds: **Back** or a click outside.
    pub(super) fn close_tabs(&mut self, layout: &LayoutSnapshot) -> Option<Intent> {
        self.clear_tabs_filter();
        self.command(Command::Cancel, layout)
    }

    /// Bring the open pane up to date with the screen.
    pub(super) fn follow_tabs(&mut self) {
        if let Some(Modal::Tabs(pane)) = &mut self.modal {
            pane.follow(&self.screen);
        }
    }

    /// The row that the second click of a double-click is on: the same as the
    /// first one, also when that changed the pane so that something else is
    /// under the pointer now. In a small window that can be a button.
    pub(super) fn tabs_second_click(&self, mouse: &MouseEvent) -> Option<Control> {
        let Some(Modal::Tabs(pane)) = &self.modal else {
            return None;
        };
        let click = pane.click.filter(|click| click.y == mouse.row)?;
        let row = Control::TabsRow(click.row);
        let second = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => click.at.elapsed() <= self.click_interval,
            MouseEventKind::Up(MouseButton::Left) => self
                .capture
                .is_some_and(|press| press.control == row && press.y == click.y),
            _ => false,
        };
        second.then_some(row)
    }

    /// Forget the last click, unless `mouse` presses or releases the same row
    /// on the same line.
    pub(super) fn keep_tabs_click(&mut self, hit: Option<Control>, mouse: &MouseEvent) {
        if let Some(Modal::Tabs(pane)) = &mut self.modal {
            pane.click = pane
                .click
                .filter(|click| hit == Some(Control::TabsRow(click.row)) && click.y == mouse.row);
        }
    }

    /// Other input came after the last click.
    pub(super) fn forget_tabs_click(&mut self) {
        if let Some(Modal::Tabs(pane)) = &mut self.modal {
            pane.click = None;
        }
    }

    /// Space, wherever the focus is: turn Multi Select on if it is off, and
    /// toggle the current row's box.
    pub(super) fn tabs_space(&mut self) {
        if let Some(Modal::Tabs(pane)) = &mut self.modal
            && let Some(row) = pane.current
        {
            pane.toggle(row, &self.screen);
            self.focus = Some(Control::TabList);
            self.dirty = true;
        }
    }

    /// A completed click on `row`.
    pub(super) fn tabs_click(&mut self, row: Row, mouse: &MouseEvent) -> Option<Intent> {
        let Some(Modal::Tabs(pane)) = &mut self.modal else {
            return None;
        };
        self.focus = Some(Control::TabList);
        self.dirty = true;
        pane.current = Some(row);
        let click = Click {
            row,
            y: mouse.row,
            at: Instant::now(),
        };
        // Whatever else was clicked or pressed before is forgotten by now.
        let double = pane
            .click
            .replace(click)
            .is_some_and(|first| first.at.elapsed() <= CLICK_INTERVAL);
        if double || pane.multi_select() {
            self.choose_tabs_row()
        } else {
            None
        }
    }

    /// Enter or `select_row` on the current row, or a double-click: switch to
    /// its tab or, with Multi Select on, toggle its box.
    fn choose_tabs_row(&mut self) -> Option<Intent> {
        let Some(Modal::Tabs(pane)) = &mut self.modal else {
            return None;
        };
        let row = pane.current?;
        if pane.multi_select() {
            pane.toggle(row, &self.screen);
            if self.focus != Some(Control::TabsFilter) {
                self.focus = Some(Control::TabList);
            }
            self.dirty = true;
            return None;
        }
        let Row::Tab(tab) = row else {
            return None;
        };
        self.modal = None;
        self.tab_change(Action::Switch(tab))
    }

    pub(super) fn tabs_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let filtering = self.tabs_filter_focused();
        if filtering && let Some(edit) = filter_edit(command) {
            self.edit_field(FieldEdit::Picker(edit));
            return None;
        }
        let Some(Modal::Tabs(pane)) = &mut self.modal else {
            return None;
        };
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Move(movement, _) => {
                pane.step(movement, &self.screen, layout.list_rows());
                if !filtering {
                    self.focus = Some(Control::TabList);
                }
                self.dirty = true;
            }
            Command::Find => {
                self.focus = Some(Control::TabsFilter);
                self.dirty = true;
            }
            Command::SelectRow => return self.choose_tabs_row(),
            Command::TabContextMenu => self.tab_menu_in_pane(),
            Command::CloseSelectedTab => return self.press_tabs_button(Button::Close),
            Command::Activate | Command::Newline => match self.focus? {
                Control::TabListBack => return self.close_tabs(layout),
                Control::TabList | Control::TabsFilter => return self.choose_tabs_row(),
                Control::TabsButton(button) => return self.press_tabs_button(button),
                _ => {}
            },
            _ => {}
        }
        None
    }

    /// Run a button that the pane offers for its target.
    pub(super) fn press_tabs_button(&mut self, button: Button) -> Option<Intent> {
        let Some(Modal::Tabs(pane)) = &mut self.modal else {
            return None;
        };
        if !pane.tools().contains(&button) && !pane.actions(&self.screen).contains(&button) {
            return None;
        }
        self.dirty = true;
        let target = pane.target().into_iter();
        let targets: Vec<_> = target
            .flat_map(|target| target.tabs(&self.screen))
            .map(|tab| (tab.id, tab.placement))
            .collect();
        let tabs = targets.iter().map(|(id, _)| *id);
        match button {
            Button::MultiSelect => pane.toggle_multi_select(),
            Button::SelectAll => pane.check_shown(&self.screen),
            Button::ClearSelection => {
                pane.check(|checked| *checked = Some(HashSet::new()));
                // This button goes with the last check.
                self.focus = Some(Control::TabsButton(Button::SelectAll));
            }
            Button::Details => {
                let pane = pane.clone();
                self.open_tab_details(targets.first().map(|(id, _)| *id), Some(pane));
            }
            // The pane shows a change only when it is made. Until then the same
            // button is there, and pressing it again would repeat the change.
            button if button.places() && self.placing => {}
            Button::Pin | Button::Unpin | Button::Ungroup => {
                let to = if button == Button::Pin {
                    PlaceTo::Pinned
                } else {
                    PlaceTo::Ungrouped
                };
                let session = self.screen.session.as_ref()?.id;
                self.placing = true;
                return Some(Intent::Editor(Action::Placement(PlacementRequest::Place {
                    session,
                    tabs: targets,
                    to,
                    gate: Some(Arc::default()),
                })));
            }
            Button::AddToGroup => {
                let tabs = tabs.collect();
                let back = (self.modal.take()?, self.focus);
                self.open_group_chooser(tabs, Some(back));
            }
            Button::Move => {
                if let Some(Row::Group(group)) = pane.highlighted() {
                    let pane = pane.clone();
                    return self.open_group_move(pane, group);
                }
                let placed = targets
                    .iter()
                    .filter(|(_, placement)| *placement != Placement::Ungrouped);
                match placed.count() {
                    0 => {
                        let (pane, tabs) = (pane.clone(), tabs.collect());
                        return self.open_move(pane, tabs);
                    }
                    placed => self.message(&blocked_move(placed)),
                }
            }
            Button::Close | Button::CloseGroup | Button::ClosePinned => {
                let section = pane.highlighted().and_then(Row::section);
                let (pane, tabs) = (pane.clone(), tabs.collect());
                return self.start_tab_close(tabs, section, Some(pane));
            }
            Button::RenameGroup => {
                let Some(Row::Group(id)) = pane.current else {
                    return None;
                };
                let back = (self.modal.take()?, self.focus);
                self.open_group_rename(id, Some(back));
            }
            Button::UngroupAll | Button::UnpinAll => {
                let section = match pane.current? {
                    Row::Group(id) => Section::Group(id),
                    _ => Section::Pinned,
                };
                let session = self.screen.session.as_ref()?.id;
                self.placing = true;
                return Some(Intent::Editor(Action::Placement(
                    PlacementRequest::Dissolve {
                        session,
                        section,
                        gate: Some(Arc::default()),
                    },
                )));
            }
        }
        None
    }

    /// Close `tab` as the pane's own **Close** does, after Tab Details
    /// returned to the pane: an unsaved-changes prompt that is cancelled
    /// comes back to it.
    pub(super) fn close_tab_from_tabs(&mut self, tab: TabId) -> Option<Intent> {
        if self.switching.is_some() || !self.screen.tabs.iter().any(|entry| entry.id == tab) {
            return None;
        }
        let Some(Modal::Tabs(pane)) = &self.modal else {
            return None;
        };
        let pane = pane.clone();
        self.start_tab_close([tab].into(), None, Some(pane))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        app::{
            clicks::tests::{age_last_click, spared_buttons},
            groups::tests::*,
        },
        editor::shared::NotPlaced,
        recovery::catalog::registry::PlacementError,
    };
    use ratatui::layout::Rect;

    pub(crate) fn pane(app: &AppState) -> &Pane {
        match &app.modal {
            Some(Modal::Tabs(pane)) => pane,
            modal => panic!("the Tabs pane is not open: {modal:?}"),
        }
    }

    /// The highlighted or, with Multi Select on, the keyboard's row.
    pub(crate) fn current(app: &AppState) -> Option<Row> {
        pane(app).current
    }

    /// The checked tabs by ID; none while Multi Select is off.
    pub(crate) fn checked(app: &AppState) -> Vec<TabId> {
        let mut checked: Vec<_> = pane(app).checked.iter().flatten().copied().collect();
        checked.sort_unstable_by_key(|id| id.0);
        checked
    }

    /// Open the pane with `tab`'s row highlighted.
    pub(crate) fn open_on(app: &mut AppState, tab: TabId) {
        app.open_tabs();
        highlight(app, Row::Tab(tab));
    }

    /// Highlight a row, which may be scrolled out of view.
    pub(crate) fn highlight(app: &mut AppState, row: Row) {
        if let Some(Modal::Tabs(pane)) = &mut app.modal {
            pane.current = Some(row);
        }
    }

    /// Turn Multi Select on with exactly `tabs` checked.
    pub(crate) fn check(app: &mut AppState, tabs: &[TabId]) {
        if let Some(Modal::Tabs(pane)) = &mut app.modal {
            pane.check(|checked| *checked = Some(tabs.iter().copied().collect()));
        }
    }

    /// The row called `name`: **Pinned**, a group, or a tab.
    pub(crate) fn row(app: &AppState, name: &str) -> Row {
        let mut groups = app.screen.groups.iter();
        if name == "Pinned" {
            Row::Pinned
        } else if let Some(group) = groups.find(|group| &*group.name == name) {
            Row::Group(group.id)
        } else {
            Row::Tab(id(app, name))
        }
    }

    /// Open the pane with the row called `name` highlighted, by a click.
    pub(crate) fn open_at(app: &mut AppState, name: &str) {
        app.open_tabs();
        click_row(app, name);
        app.forget_click();
    }

    fn click_row(app: &mut AppState, name: &str) -> Option<Intent> {
        let row = row(app, name);
        click_on(app, Control::TabsRow(row))
    }

    /// Turn Multi Select on, unless it is, with exactly the tabs called
    /// `names` checked. The keyboard's row stays where it is.
    fn check_only(app: &mut AppState, names: &str) {
        let tabs: Vec<_> = names.split_whitespace().map(|name| id(app, name)).collect();
        check(app, &tabs);
    }

    /// The labels of the checked tabs, in display order. All of them are open.
    fn checks(app: &AppState) -> String {
        let checked = checked(app);
        let tabs = app.screen.tabs.iter();
        let labels: Vec<_> = tabs
            .filter(|tab| checked.contains(&tab.id))
            .map(|tab| &*tab.label)
            .collect();
        assert_eq!(labels.len(), checked.len(), "a closed tab is checked");
        labels.join(" ")
    }

    /// What the current row is called.
    fn current_name(app: &AppState) -> String {
        match current(app) {
            None => "nothing".into(),
            Some(Row::Pinned) => "Pinned".into(),
            Some(Row::Group(id)) => {
                let mut groups = app.screen.groups.iter();
                let group = groups.find(|group| group.id == id);
                group.unwrap().name.to_string()
            }
            Some(Row::Tab(id)) => {
                let mut tabs = app.screen.tabs.iter();
                tabs.find(|tab| tab.id == id).unwrap().label.to_string()
            }
        }
    }

    /// Press a button with the keyboard. It has to be there.
    pub(crate) fn press(app: &mut AppState, button: Button) -> Option<Intent> {
        let control = Control::TabsButton(button);
        assert!(layout(app, AREA).contains(control), "{button:?}");
        app.focus = Some(control);
        key(app, KeyCode::Enter)
    }

    /// The action buttons shown, as text and in focus order after **Back**.
    fn buttons(app: &mut AppState) -> String {
        let (_, layout, _) = draw(app, AREA);
        let rows = dialog_rows(app, AREA);
        let row = &rows[rows.len() - 2];
        let (_, shown) = row.split_once("[Back]").unwrap();
        // No gap in the row, and a focus stop for exactly what is shown.
        let shown = shown.trim_end_matches('│').trim_start().to_owned();
        let count = if shown.is_empty() {
            0
        } else {
            shown.split("] [").count()
        };
        let mut focus = Some(Control::TabListBack);
        for _ in 0..count {
            focus = layout.next(focus, false);
            assert!(matches!(focus, Some(Control::TabsButton(_))), "{shown}");
        }
        let first = Control::TabsButton(Button::MultiSelect);
        assert_eq!(layout.next(focus, false), Some(first), "{shown}");
        shown
    }

    /// The tab that `intent` closes first, and the placement it must still have.
    fn guarded(intent: Option<Intent>) -> (TabId, Option<Placement>) {
        match intent {
            Some(Intent::Editor(Action::Guard(After::Close(tab)))) => (tab, None),
            Some(Intent::Editor(Action::GuardInSection(tab, section, _))) => (tab, Some(section)),
            intent => panic!("expected a close: {intent:?}"),
        }
    }

    /// The tabs whose new session is being chosen.
    fn moved(app: &AppState) -> &[TabId] {
        match &app.modal {
            Some(Modal::Sessions(dialog)) => &dialog.moving.as_ref().unwrap().tabs,
            modal => panic!("no session is being chosen: {modal:?}"),
        }
    }

    /// Answer the close of `tab` with a question, and cancel it.
    fn cancel_close(app: &mut AppState, tab: TabId) {
        app.expect_guard_for(1, After::Close(tab));
        app.event(Event::Guard(1, After::Close(tab), true));
        assert!(matches!(app.modal, Some(Modal::Confirm(..))));
        assert!(matches!(
            key(app, KeyCode::Esc),
            Some(Intent::Editor(Action::CancelGuard))
        ));
    }

    const MIXED: &str = "*p *q Docs:a Docs:b Build:c Build:d Build:e x ~v y";
    const ROWS: [&str; 13] = [
        "Pinned", "p", "q", "Docs", "a", "b", "Build", "c", "d", "e", "x", "v", "y",
    ];

    /// C3: with Multi Select off, one row is highlighted and no box is drawn.
    /// The keys go over every kind of row and skip the blank ones, and a click
    /// highlights a row.
    #[test]
    fn one_row_is_highlighted_and_the_keys_move_it() {
        let mut app = session(MIXED, "x");
        let bars = |app: &mut AppState| {
            let (buffer, layout, _) = draw(app, AREA);
            let area = layout.overlay.unwrap();
            let name = |y: u16| {
                let cells = area.x + 1..area.right() - 1;
                cells.map(|x| buffer[(x, y)].symbol()).collect::<String>()
            };
            let rows = area.y..area.bottom();
            for y in rows.clone() {
                assert!(!name(y).contains("[ ]") && !name(y).contains("[x]"));
            }
            let bar = |y: &u16| buffer[(area.right() - 2, *y)].bg == ratatui::style::Color::Cyan;
            rows.filter(bar).map(name).collect::<Vec<_>>()
        };
        app.open_tabs();
        assert_eq!(app.focus, Some(Control::TabList));
        assert_eq!(current_name(&app), "x", "the active tab");
        let step = |app: &mut AppState, code: KeyCode, expected: &str| {
            assert!(key(app, code).is_none());
            assert_eq!(current_name(app), expected, "{code:?}");
            let bars = bars(app);
            assert_eq!(bars.len(), 1, "{bars:?}");
            assert!(bars[0].contains(expected), "{bars:?}");
        };
        step(&mut app, KeyCode::Home, "Pinned");
        step(&mut app, KeyCode::Up, "Pinned");
        for name in &ROWS[1..] {
            step(&mut app, KeyCode::Down, name);
        }
        step(&mut app, KeyCode::Down, "y");
        for name in ROWS[..12].iter().rev() {
            step(&mut app, KeyCode::Up, name);
        }
        step(&mut app, KeyCode::End, "y");
        for name in ROWS {
            assert!(click_row(&mut app, name).is_none());
            assert_eq!(current_name(&app), name);
            assert_eq!(bars(&mut app).len(), 1);
            assert_eq!(app.focus, Some(Control::TabList));
        }
        // Clicks beside the rows, on a blank line, change nothing.
        let area = layout(&mut app, AREA)
            .target_area(Control::TabsRow(row(&app, "Docs")))
            .unwrap();
        assert!(click(&mut app, area.x + 3, area.y - 1).is_none());
        assert_eq!(current_name(&app), "y");
    }

    /// C3: a page is as many lines as the list shows, and ends on a row.
    #[test]
    fn paging_ends_on_a_row() {
        let mut app = session(MIXED, "p");
        app.open_tabs();
        let small = Rect::new(0, 0, 80, 14);
        let mut page = |command, expected: &str| {
            let layout = layout(&mut app, small);
            assert_eq!(layout.list_rows(), 6);
            app.command(command, &layout);
            assert_eq!(current_name(&app), expected);
        };
        let up = Command::Move(Movement::PageUp, false);
        let down = Command::Move(Movement::PageDown, false);
        // 0 Pinned, 1 p, 2 q, 3 -, 4 Docs, 5 a, 6 b, 7 -, 8 Build, 9 c, 10 d,
        // 11 e, 12 -, 13 x, 14 v, 15 y
        // From line 6 to 12, which is blank, so 11.
        for name in ["b", "e", "y", "y"] {
            page(down, name);
        }
        // To line 9, then 3, which is blank, so 4.
        for name in ["c", "Docs", "Pinned", "Pinned"] {
            page(up, name);
        }
        page(Command::Move(Movement::Down, false), "p");
        page(down, "b");
        page(up, "Pinned");
    }

    /// Stage 08: with a group for each of 150 tabs, the pane lists
    /// each heading and each tab, and the keys reach the last one.
    #[test]
    fn a_group_for_every_tab_is_listed() {
        let count = 150;
        let tabs: String = (1..=count).map(|n| format!("g{n}:t{n} ")).collect();
        let mut app = session(&tabs, "t1");
        app.open_tabs();
        let rows = (1..=count).flat_map(|n| [format!("g{n}"), format!("t{n}")]);
        let rows: Vec<_> = rows.map(|name| row(&app, &name)).collect();
        let mut missing = rows.clone();
        for _ in 0..rows.len() {
            let layout = layout(&mut app, AREA);
            missing.retain(|row| !layout.contains(Control::TabsRow(*row)));
            if current(&app) == rows.last().copied() {
                break;
            }
            let page = Command::Move(Movement::PageDown, false);
            app.command(page, &layout);
        }
        assert_eq!(missing, []);
    }

    /// C4: Enter and a double-click switch to a tab and close the pane. On a
    /// heading they do nothing.
    #[test]
    fn enter_and_double_click_switch_only_to_a_tab() {
        for name in ROWS {
            for double_click in [false, true] {
                let mut app = session(MIXED, "x");
                open_at(&mut app, name);
                let intent = if double_click {
                    assert!(click_row(&mut app, name).is_none());
                    click_row(&mut app, name)
                } else {
                    key(&mut app, KeyCode::Enter)
                };
                match row(&app, name) {
                    Row::Tab(tab) => {
                        assert!(
                            matches!(intent, Some(Intent::Editor(Action::Switch(to))) if to == tab),
                            "{name}: {intent:?}"
                        );
                        assert!(app.modal.is_none());
                    }
                    _ => {
                        assert!(intent.is_none(), "{name}");
                        assert_eq!(current_name(&app), name);
                    }
                }
            }
        }
        // Clicks on two rows, or with a key between them, are single clicks.
        let mut app = session(MIXED, "x");
        app.open_tabs();
        for name in ["a", "b", "a"] {
            assert!(click_row(&mut app, name).is_none());
        }
        key(&mut app, KeyCode::Left);
        assert!(click_row(&mut app, "a").is_none());
        assert!(click_row(&mut app, "a").is_some());
    }

    /// C4: a click does not scroll the list, so that a second one is on the
    /// same row. The keys scroll it only as far as they must.
    #[test]
    fn a_double_click_works_in_a_scrolled_list() {
        let tabs: Vec<_> = (0..40).map(|n| format!("t{n:02}")).collect();
        let mut app = session(&tabs.join(" "), "t39");
        app.open_tabs();
        let area = layout(&mut app, AREA)
            .target_area(Control::TabList)
            .unwrap();
        assert_eq!(area.height, 18);
        let shown = |app: &mut AppState| {
            let layout = layout(app, AREA);
            let at = |y| match layout.hit(area.x, y) {
                Some(Control::TabsRow(Row::Tab(tab))) => tab.0 - 1,
                hit => panic!("{hit:?}"),
            };
            (at(area.y), at(area.bottom() - 1))
        };
        assert_eq!(shown(&mut app), (22, 39));
        for expected in [false, true] {
            let intent = click(&mut app, area.x + 3, area.y + 2);
            assert_eq!(intent.is_some(), expected);
            if !expected {
                assert_eq!(current_name(&app), "t24");
                assert_eq!(shown(&mut app), (22, 39));
            }
        }
        app.open_tabs();
        assert_eq!(shown(&mut app), (22, 39));
        for _ in 0..18 {
            key(&mut app, KeyCode::Up);
        }
        assert_eq!(current_name(&app), "t21");
        assert_eq!(shown(&mut app), (21, 38));
        key(&mut app, KeyCode::Home);
        assert_eq!(shown(&mut app), (0, 17));
    }

    /// C4, C8: the first click can wrap the buttons of a small pane, which
    /// moves its rows. The second one still is on the same row, and on neither
    /// a button that took its place nor a blank line.
    #[test]
    fn a_double_click_stays_on_its_row() {
        for (height, tabs, multi_select) in [
            (8, "*p x y", false),
            (8, "*p x y", true),
            (14, "*p a b c x", false),
            (14, "*p a b c x", true),
        ] {
            let area = Rect::new(0, 0, 40, height);
            for (late, missed) in [(false, false), (true, false), (true, true)] {
                let mut app = session(tabs, "x");
                app.open_tabs();
                // The list ends with x, above a single row of buttons.
                layout(&mut app, area);
                let p = row(&app, "p");
                highlight(&mut app, p);
                if multi_select {
                    check_only(&mut app, "");
                }
                let x = id(&app, "x");
                let place = layout(&mut app, area)
                    .target_area(Control::TabsRow(Row::Tab(x)))
                    .unwrap();
                let at = (place.right() - 4, place.y);
                assert!(click_in(&mut app, area, at.0, at.1).is_none());
                assert_eq!(current_name(&app), "x");
                assert_eq!(checks(&app), if multi_select { "x" } else { "" });
                let below = layout(&mut app, area).hit(at.0, at.1);
                assert_ne!(below, Some(Control::TabsRow(Row::Tab(x))));
                if late {
                    let Some(Modal::Tabs(pane)) = &mut app.modal else {
                        unreachable!()
                    };
                    let click = pane.click.as_mut().unwrap();
                    click.at -= CLICK_INTERVAL + std::time::Duration::from_millis(1);
                    age_last_click(&mut app, CLICK_INTERVAL * 2);
                }
                if late && !missed {
                    // Too late for a double-click, so it is on what is there.
                    let intent = click_in(&mut app, area, at.0, at.1);
                    let pressed = matches!(below, Some(Control::TabsButton(_)));
                    assert_eq!(height == 8, pressed, "{below:?}");
                    let acted = intent.is_some() || !matches!(app.modal, Some(Modal::Tabs(_)));
                    assert_eq!(acted, pressed);
                    continue;
                }
                // A press that the terminal left out was in time, however late
                // it is known, so it is on the row.
                let second = if missed { missed_click_in } else { click_in };
                let intent = second(&mut app, area, at.0, at.1);
                if multi_select {
                    assert!(intent.is_none());
                    assert_eq!(checks(&app), "");
                } else if missed {
                    // The first click ended too long ago to switch.
                    assert!(intent.is_none());
                    assert_eq!(current_name(&app), "x");
                } else {
                    assert!(matches!(
                        intent,
                        Some(Intent::Editor(Action::Switch(tab))) if tab == x
                    ));
                }
            }
        }
        // The row that was clicked is gone. A quick second click is not on the
        // one that took its place, and a later one is a first click.
        let mut app = session("a b c", "b");
        open_at(&mut app, "c");
        assert!(click_row(&mut app, "b").is_none());
        update(&mut app, "a c");
        for _ in 0..2 {
            assert!(click_row(&mut app, "c").is_none());
        }
        age_last_click(&mut app, CLICK_INTERVAL * 2);
        assert!(click_row(&mut app, "c").is_none());
        assert_eq!(current_name(&app), "c");
        assert!(matches!(
            click_row(&mut app, "c"),
            Some(Intent::Editor(Action::Switch(_)))
        ));
        // Select All is followed by Clear Selection in the same place.
        let area = Rect::new(0, 0, 52, 8);
        let mut app = session("x y z", "x");
        app.open_tabs();
        check_only(&mut app, "");
        let all = Control::TabsButton(Button::SelectAll);
        let place = layout(&mut app, area).target_area(all).unwrap();
        for _ in 0..2 {
            click_in(&mut app, area, place.x + 2, place.y);
            let below = layout(&mut app, area).hit(place.x + 2, place.y);
            let clear = Control::TabsButton(Button::ClearSelection);
            assert_eq!(below, Some(clear));
            assert_eq!(checks(&app), "x y z");
        }
        // A quick click beside it is on another button.
        click_in(&mut app, area, place.x + 4, place.y);
        assert_eq!(checks(&app), "");
        // The second click can be on the edge of the pane beside the row.
        let mut app = session("a b c", "a");
        app.open_tabs();
        let b = Control::TabsRow(row(&app, "b"));
        let place = layout(&mut app, AREA).target_area(b).unwrap();
        assert!(click(&mut app, place.right() - 1, place.y).is_none());
        assert!(matches!(
            click(&mut app, place.right(), place.y),
            Some(Intent::Editor(Action::Switch(_)))
        ));
        // One on the next line is on the next row.
        let mut app = session("a b c", "a");
        app.open_tabs();
        assert!(click(&mut app, place.x, place.y).is_none());
        assert!(click(&mut app, place.x, place.y + 1).is_none());
        assert_eq!(current_name(&app), "c");
    }

    /// Another window closed what a button was for, so its change is refused and
    /// the button is there for the next row. The second click of a double-click
    /// does not change that one. A later click does.
    #[test]
    fn a_double_click_changes_only_the_row_it_was_on() {
        for (tabs, at, button, left) in [
            ("a b c", "b", Button::Pin, "a c"),
            ("*a *b c", "a", Button::Unpin, "*b c"),
            ("D:a D:b c", "a", Button::Ungroup, "D:b c"),
            ("D:a T:b c", "D", Button::UngroupAll, "T:b c"),
            ("*a b c", "Pinned", Button::UnpinAll, "*b c"),
        ] {
            let mut app = session(tabs, "c");
            open_at(&mut app, at);
            let control = Control::TabsButton(button);
            let gate = match click_on(&mut app, control) {
                Some(Intent::Editor(Action::Placement(
                    PlacementRequest::Place { gate, .. } | PlacementRequest::Dissolve { gate, .. },
                ))) => gate.unwrap(),
                intent => panic!("{button:?}: {intent:?}"),
            };
            update(&mut app, left);
            let refusal = NotPlaced::Refused(PlacementError::Changed);
            app.event(Event::Placed(gate, Err(refusal)));
            for _ in 0..2 {
                assert!(click_on(&mut app, control).is_none(), "{button:?}");
            }
            age_last_click(&mut app, CLICK_INTERVAL * 2);
            assert!(click_on(&mut app, control).is_some(), "{button:?}");
        }
    }

    /// A click on a row makes the buttons act on that row. In a small window one
    /// can be a cell away. A quick second click there does not press it, but a
    /// later click does.
    #[test]
    fn a_double_click_on_a_row_presses_no_button() {
        let start = || {
            let mut app = session("a b c d e f g h", "a");
            app.open_tabs();
            app
        };
        let none = |_: &mut AppState, intent: Option<Intent>| assert!(intent.is_none());
        for (width, height) in [(40, 8), (60, 12), (100, 12)] {
            let spared = spared_buttons(Rect::new(0, 0, width, height), start, none);
            let pane = |(first, _): &_| matches!(first, Control::TabsRow(_));
            assert!(spared.iter().any(pane), "{width}x{height}");
        }
    }

    /// Nothing else is chosen between quick clicks on a button, so each of them
    /// counts.
    #[test]
    fn quick_clicks_turn_multi_select_on_and_off() {
        let mut app = session("a b", "a");
        app.open_tabs();
        let button = Control::TabsButton(Button::MultiSelect);
        let place = layout(&mut app, AREA).target_area(button).unwrap();
        for on in [true, false, true] {
            assert!(click_in(&mut app, AREA, place.x + 1, place.y).is_none());
            assert_eq!(pane(&app).checked.is_some(), on);
        }
    }

    /// A click leaves the focus on the button, which takes no text.
    #[test]
    fn typing_after_a_click_on_a_button_is_for_the_filter() {
        let mut app = session("aa bb", "aa");
        app.open_tabs();
        for button in [Button::MultiSelect, Button::SelectAll] {
            let place = layout(&mut app, AREA)
                .target_area(Control::TabsButton(button))
                .unwrap();
            assert!(click_in(&mut app, AREA, place.x + 1, place.y).is_none());
            assert_eq!(app.focus, Some(Control::TabsButton(button)));
            for ch in ["b", " ", "x"] {
                let shown = layout(&mut app, AREA);
                assert!(app.input(Input::Text(ch.into()), &shown).is_none());
            }
            assert_eq!(pane(&app).filter.text, "b x");
            assert_eq!(app.focus, Some(Control::TabsFilter));
            app.edit_field(FieldEdit::Picker(Edit::SelectAll));
            app.edit_field(FieldEdit::Picker(Edit::Text(String::new())));
        }
    }

    /// The second click on a row can be canceled by a change of the pane. It
    /// was on the row, so a quick third one is not on the button that took the
    /// row's place.
    #[test]
    fn a_canceled_second_click_was_on_its_row() {
        let area = Rect::new(0, 0, 40, 8);
        let mut app = session("*p x y", "x");
        app.open_tabs();
        layout(&mut app, area);
        let p = row(&app, "p");
        highlight(&mut app, p);
        let x = Control::TabsRow(row(&app, "x"));
        let place = layout(&mut app, area).target_area(x).unwrap();
        let (column, line) = (place.right() - 4, place.y);
        assert!(click_in(&mut app, area, column, line).is_none());
        for kind in [MouseEventKind::Down, MouseEventKind::Up] {
            let mouse = MouseEvent {
                kind: kind(MouseButton::Left),
                column,
                row: line,
                modifiers: KeyModifiers::NONE,
            };
            let layout = layout(&mut app, area);
            assert!(app.input(Input::Pointer(mouse), &layout).is_none());
        }
        let there = layout(&mut app, area).hit(column, line);
        assert!(matches!(there, Some(Control::TabsButton(_))), "{there:?}");
        for _ in 0..2 {
            let taken = app.pointer_press;
            assert!(click_in(&mut app, area, column, line).is_none());
            assert_eq!(app.pointer_press, taken);
        }
    }

    /// The change that a button makes can come while the next quick click holds
    /// the button down, which cancels that click. The one after it is on the
    /// same button all the same, and not on what took its place.
    #[test]
    fn a_canceled_click_keeps_the_next_one_on_its_button() {
        let mut app = session("Docs:a Docs:b c d", "c");
        open_at(&mut app, "Docs");
        let control = Control::TabsButton(Button::UngroupAll);
        let place = layout(&mut app, AREA).target_area(control).unwrap();
        let (x, y) = (place.x + 1, place.y);
        let send = |app: &mut AppState, kind| {
            let mouse = MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            };
            let layout = layout(app, AREA);
            app.input(Input::Pointer(mouse), &layout)
        };
        let left = MouseButton::Left;
        assert!(click(&mut app, x, y).is_some());
        // Each click is in time after the one before it, but not after the
        // first.
        let wait = |app: &mut AppState| {
            app.last_press.as_mut().unwrap().at -= CLICK_INTERVAL * 2 / 3;
        };
        wait(&mut app);
        assert!(send(&mut app, MouseEventKind::Down(left)).is_none());
        update(&mut app, "a b c d");
        assert!(send(&mut app, MouseEventKind::Up(left)).is_none());
        let there = layout(&mut app, AREA).hit(x, y);
        assert!(matches!(there, Some(Control::TabsButton(button)) if button != Button::UngroupAll));
        for _ in 0..2 {
            wait(&mut app);
            assert!(click(&mut app, x, y).is_none());
            assert!(matches!(app.modal, Some(Modal::Tabs(_))));
        }
    }

    /// Quick clicks at the place of a button that opened something do not reach
    /// it, however many there are, also when the pointer moves a little. A
    /// later click does, and so does one at another place, or after a key or a
    /// click of another button.
    #[test]
    fn repeated_clicks_stay_out_of_what_a_button_opens() {
        // Whether a press at this place is taken by anything.
        let press_as = |app: &mut AppState, area, x, y, input: fn(MouseEvent) -> Input| {
            let layout = layout(app, area);
            let mouse = |kind| MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            };
            let left = MouseButton::Left;
            app.input(input(mouse(MouseEventKind::Down(left))), &layout);
            let taken = app.capture.take().is_some();
            let up = Input::Pointer(mouse(MouseEventKind::Up(left)));
            assert!(app.input(up, &layout).is_none());
            taken
        };
        let press_at = |app: &mut AppState, area, x, y| press_as(app, area, x, y, Input::Pointer);
        let missed = |mouse| Input::MissedPress(mouse, Instant::now());
        let later = CLICK_INTERVAL + std::time::Duration::from_millis(1);
        for (name, button) in [
            ("Docs", Button::Move),
            ("Docs", Button::RenameGroup),
            ("x", Button::Move),
            ("x", Button::AddToGroup),
            ("x", Button::Details),
        ] {
            for area in [Rect::new(0, 0, 40, 8), Rect::new(0, 0, 40, 14), AREA] {
                let start = || {
                    let mut app = session("*p Docs:a Docs:b x", "x");
                    open_at(&mut app, name);
                    let control = Control::TabsButton(button);
                    let place = layout(&mut app, area).target_area(control).unwrap();
                    click_in(&mut app, area, place.x + 2, place.y);
                    if let Some(Modal::Sessions(_)) = app.modal {
                        let mut target = app.screen.session.clone().unwrap();
                        target.id = Id::fresh().unwrap();
                        app.sessions_reply(vec![target].into(), None);
                    }
                    assert!(!matches!(app.modal, Some(Modal::Tabs(_))));
                    (app, place.x + 2, place.y)
                };
                // What is there now takes it, a blank part of the frame aside.
                let takes = |app: &mut AppState, x, y| {
                    let there = layout(app, area);
                    !there.overlay.unwrap().contains((x, y).into()) || there.hit(x, y).is_some()
                };
                let (mut app, x, y) = start();
                let shown = dialog_rows(&mut app, area);
                age_last_click(&mut app, std::time::Duration::ZERO);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (-1, -1)] {
                    // Each one comes in time after the one before it, but not
                    // after the first.
                    app.last_press.as_mut().unwrap().at -= CLICK_INTERVAL / 2;
                    let (x, y) = (x.strict_add_signed(dx), y.strict_add_signed(dy));
                    assert!(!press_at(&mut app, area, x, y), "{button:?} {area}");
                }
                // One whose press the terminal left out is as quick, although
                // it is known only from its release.
                age_last_click(&mut app, later);
                assert!(!press_as(&mut app, area, x, y, missed));
                assert_eq!(dialog_rows(&mut app, area), shown);
                age_last_click(&mut app, later);
                let there = takes(&mut app, x, y);
                assert_eq!(press_at(&mut app, area, x, y), there, "{button:?} {area}");

                for (dx, dy) in [(2, 0), (-2, 0), (0, -2)] {
                    let (mut app, x, y) = start();
                    let (x, y) = (x.strict_add_signed(dx), y.strict_add_signed(dy));
                    let there = takes(&mut app, x, y);
                    assert_eq!(press_at(&mut app, area, x, y), there, "{button:?} {area}");
                }
                // A click outside the dialog is one at another place.
                let (mut app, x, y) = start();
                assert!(press_at(&mut app, area, 0, area.height - 1));
                assert_eq!(press_at(&mut app, area, x, y), there);
                let (mut app, x, y) = start();
                press_as(&mut app, area, x, y, |mouse| {
                    let kind = MouseEventKind::Down(MouseButton::Right);
                    Input::Pointer(MouseEvent { kind, ..mouse })
                });
                assert_eq!(press_at(&mut app, area, x, y), there);
                let (mut app, x, y) = start();
                let layout = layout(&mut app, area);
                app.input(
                    Input::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
                    &layout,
                );
                assert_eq!(press_at(&mut app, area, x, y), there);
            }
        }
    }

    /// C5: each kind of row has its own buttons.
    #[test]
    fn a_row_has_exactly_the_buttons_that_apply() {
        for (name, expected) in [
            (
                "x",
                "[Details] [Pin] [Add to Group] [Move to Session] [Close]",
            ),
            ("a", "[Details] [Add to Group] [Ungroup] [Close]"),
            ("p", "[Details] [Unpin] [Close]"),
            ("v", "[Details] [Close]"),
            (
                "Docs",
                "[Rename Group] [Ungroup All] [Move to Session] [Close Group]",
            ),
            ("Pinned", "[Unpin All] [Close Pinned]"),
        ] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            assert_eq!(buttons(&mut app), expected, "{name}");
        }
        let mut app = session("Docs:a x", "x");
        app.screen.session = None;
        app.open_tabs();
        assert_eq!(buttons(&mut app), "[Details] [Close]");
        open_at(&mut app, "Docs");
        let group = "[Rename Group] [Ungroup All] [Close Group]";
        assert_eq!(buttons(&mut app), group);
        check_only(&mut app, "x");
        assert_eq!(buttons(&mut app), "[Close 1]");
    }

    /// C6: with Multi Select off, a button acts on the highlighted tab alone,
    /// whatever was checked before.
    #[test]
    fn a_button_acts_on_the_highlighted_tab() {
        let start = |name: &str| {
            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            check_only(&mut app, "p a c v y");
            press(&mut app, Button::MultiSelect);
            assert!(!pane(&app).multi_select());
            assert_eq!(current_name(&app), name);
            app
        };
        for (name, button, to, next) in [
            (
                "x",
                Button::Pin,
                PlaceTo::Pinned,
                "*p *q *x Docs:a Docs:b Build:c Build:d Build:e ~v y",
            ),
            (
                "q",
                Button::Unpin,
                PlaceTo::Ungrouped,
                "*p Docs:a Docs:b Build:c Build:d Build:e q x ~v y",
            ),
            (
                "a",
                Button::Ungroup,
                PlaceTo::Ungrouped,
                "*p *q Docs:b Build:c Build:d Build:e a x ~v y",
            ),
        ] {
            let mut app = start(name);
            let tab = id(&app, name);
            let from = app.screen.tabs.iter().find(|entry| entry.id == tab);
            let from = from.unwrap().placement;
            let (tabs, target, _) = placed(press(&mut app, button));
            assert_eq!((tabs, target), (vec![(tab, from)], to));
            // The pane stays open, and the highlight goes with the tab.
            update(&mut app, next);
            assert_eq!(current_name(&app), name);
        }

        let mut app = start("a");
        assert!(press(&mut app, Button::AddToGroup).is_none());
        let title = dialog_rows(&mut app, AREA)[0].clone();
        assert!(title.contains("Add a to a group"), "{title}");
        key(&mut app, KeyCode::Esc);
        assert_eq!(current_name(&app), "a");
        assert_eq!(app.focus, Some(Control::TabsButton(Button::AddToGroup)));

        let mut app = start("x");
        assert!(press(&mut app, Button::Details).is_none());
        assert!(
            matches!(&app.modal, Some(Modal::TabDetails { tab, .. }) if *tab == Some(id(&app, "x")))
        );
        key(&mut app, KeyCode::Esc);
        assert_eq!(current_name(&app), "x");
        assert_eq!(app.focus, Some(Control::TabsButton(Button::Details)));

        let x = id(&app, "x");
        assert!(press(&mut app, Button::Move).is_some());
        assert_eq!(moved(&app), [x]);
        key(&mut app, KeyCode::Esc);
        assert_eq!(current_name(&app), "x");
        assert_eq!(app.focus, Some(Control::TabList));

        let mut app = start("x");
        assert_eq!(guarded(press(&mut app, Button::Close)), (x, None));
        cancel_close(&mut app, x);
        assert_eq!(current_name(&app), "x");
        assert_eq!(app.tab_close.as_ref().map(|batch| batch.total), None);
        assert_eq!(guarded(press(&mut app, Button::Close)), (x, None));
        app.expect_guard_for(2, After::Close(x));
        assert!(matches!(
            app.event(Event::Proceed(2, After::Close(x))),
            Some(Intent::Editor(Action::RemoveTab(tab))) if tab == x
        ));
        update(&mut app, "*p *q Docs:a Docs:b Build:c Build:d Build:e ~v y");
        assert!(app.modal.is_none() && app.tab_close.is_none());
    }

    /// C7: a heading's buttons act on its whole section. A close that stops
    /// comes back to the heading, and a completed one to the editor.
    #[test]
    fn a_heading_acts_on_its_section() {
        for (name, dissolve, close, next, freed) in [
            (
                "Docs",
                Button::UngroupAll,
                Button::CloseGroup,
                "*p *q Build:c Build:d Build:e a b x ~v y",
                "a",
            ),
            (
                "Pinned",
                Button::UnpinAll,
                Button::ClosePinned,
                "Docs:a Docs:b Build:c Build:d Build:e p q x ~v y",
                "p",
            ),
        ] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            let heading = current(&app).unwrap();
            let expected = match heading {
                Row::Group(id) => Section::Group(id),
                _ => Section::Pinned,
            };
            assert!(matches!(
                press(&mut app, dissolve),
                Some(Intent::Editor(Action::Placement(PlacementRequest::Dissolve {
                    section, ..
                }))) if section == expected
            ));
            assert_eq!(current_name(&app), name, "until it is done");
            update(&mut app, next);
            assert_eq!(current_name(&app), freed);
            assert_eq!(app.focus, Some(Control::TabsButton(dissolve)));
            // The button went with the section.
            layout(&mut app, AREA);
            assert_eq!(app.focus, Some(Control::TabList));

            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            let heading = current(&app).unwrap();
            let tabs: Vec<_> = heading.tabs(&app.screen).map(|tab| tab.id).collect();
            let section = heading.section();
            assert_eq!(guarded(press(&mut app, close)), (tabs[0], section));
            // The first is closed, and the second has unsaved changes.
            app.expect_guard_for(1, After::Close(tabs[0]));
            let Some(Intent::Sequence(steps)) = app.event(Event::Proceed(1, After::Close(tabs[0])))
            else {
                panic!("the next tab is guarded");
            };
            assert_eq!(steps.len(), 2);
            let rest = MIXED.replace("*p ", "").replace("Docs:a ", "");
            update(&mut app, &rest);
            cancel_close(&mut app, tabs[1]);
            assert_eq!(current_name(&app), name);
            assert_eq!(app.focus, Some(Control::TabsButton(close)));
            assert!(!pane(&app).multi_select());

            // Its last tab closes, and the section with it.
            assert_eq!(guarded(press(&mut app, close)), (tabs[1], section));
            app.expect_guard_for(2, After::Close(tabs[1]));
            app.event(Event::Proceed(2, After::Close(tabs[1])));
            update(&mut app, "Build:c Build:d Build:e x ~v y");
            assert!(app.modal.is_none() && app.tab_close.is_none());
            layout(&mut app, AREA);
            assert_eq!(app.focus, Some(Control::Content));
        }
    }

    /// C8: with Multi Select on there is no highlight bar: the keyboard's row
    /// has its box in reverse video. Space, Enter and a click toggle a box,
    /// and nothing switches tabs.
    #[test]
    fn multi_select_toggles_boxes() {
        let mut app = session(MIXED, "x");
        app.open_tabs();
        press(&mut app, Button::MultiSelect);
        assert_eq!(checks(&app), "");
        let reversed = |app: &mut AppState| {
            let (buffer, layout, _) = draw(app, AREA);
            let mut found = Vec::new();
            for name in ROWS {
                let control = Control::TabsRow(row(app, name));
                let area = layout.target_area(control).unwrap();
                let cell = |x: u16| &buffer[(area.x + x, area.y)];
                for x in 0..area.width {
                    assert_ne!(cell(x).bg, ratatui::style::Color::Cyan, "{name}");
                }
                let reversed = |x: &u16| {
                    let modifier = cell(*x).modifier;
                    modifier.contains(ratatui::style::Modifier::REVERSED)
                };
                match (0..area.width).filter(reversed).count() {
                    0 => {}
                    3 => found.push(name),
                    cells => panic!("{name}: {cells} cells"),
                }
            }
            found
        };
        assert_eq!(reversed(&mut app), ["x"]);
        key(&mut app, KeyCode::Tab);
        for (code, row) in [
            (KeyCode::Home, "Pinned"),
            (KeyCode::Down, "p"),
            (KeyCode::End, "y"),
            (KeyCode::Up, "v"),
            (KeyCode::Up, "x"),
            (KeyCode::Up, "e"),
        ] {
            assert!(key(&mut app, code).is_none());
            assert_eq!(reversed(&mut app), [row]);
            assert_eq!(checks(&app), "", "moving checks nothing");
        }
        for code in [KeyCode::Char(' '), KeyCode::Enter] {
            assert!(key(&mut app, code).is_none());
            assert_eq!(checks(&app), "e");
            assert!(key(&mut app, code).is_none());
            assert_eq!(checks(&app), "");
        }
        // Each click toggles, also the second of a double-click, and the
        // keyboard goes on from the clicked row.
        for expected in ["a", "", "a"] {
            assert!(click_row(&mut app, "a").is_none());
            assert_eq!(checks(&app), expected);
            assert_eq!(reversed(&mut app), ["a"]);
        }
        let area = layout(&mut app, AREA)
            .target_area(Control::TabsRow(row(&app, "b")))
            .unwrap();
        assert!(click(&mut app, area.x, area.y).is_none(), "on the box");
        assert!(click(&mut app, area.right() - 1, area.y).is_none());
        assert_eq!(checks(&app), "a");
        assert!(pane(&app).multi_select());
    }

    /// C9: a heading's box shows and toggles all its tabs. Select All and
    /// Clear Selection reach the rows that are scrolled out of view.
    #[test]
    fn a_heading_checks_its_tabs() {
        let mut app = session(MIXED, "x");
        app.open_tabs();
        press(&mut app, Button::MultiSelect);
        let marks = |app: &mut AppState| {
            let rows = dialog_rows(app, AREA);
            let mark = |name: &str| {
                let row = rows.iter().find(|row| row.contains(name)).unwrap();
                row.chars().skip(1).take(3).collect::<String>()
            };
            [mark("Pinned"), mark("Docs"), mark("Build")].join("")
        };
        for (name, expected, shown) in [
            ("Build", "c d e", "[ ][ ][x]"),
            ("d", "c e", "[ ][ ][-]"),
            ("Build", "c d e", "[ ][ ][x]"),
            ("Build", "", "[ ][ ][ ]"),
            ("Pinned", "p q", "[x][ ][ ]"),
            ("a", "p q a", "[x][-][ ]"),
            ("b", "p q a b", "[x][x][ ]"),
            ("Docs", "p q", "[x][ ][ ]"),
        ] {
            click_row(&mut app, name);
            assert_eq!(checks(&app), expected, "{name}");
            assert_eq!(marks(&mut app), shown, "{name}");
        }

        let tabs: Vec<_> = (0..50).map(|n| format!("Docs:t{n}")).collect();
        let mut app = session(&format!("*p {} x", tabs.join(" ")), "p");
        app.open_tabs();
        press(&mut app, Button::MultiSelect);
        assert!(!layout(&mut app, AREA).contains(Control::TabsButton(Button::ClearSelection)));
        press(&mut app, Button::SelectAll);
        assert_eq!(checked(&app).len(), 52);
        assert_eq!(app.focus, Some(Control::TabsButton(Button::SelectAll)));
        press(&mut app, Button::ClearSelection);
        assert_eq!(checked(&app).len(), 0);
        layout(&mut app, AREA);
        assert_eq!(app.focus, Some(Control::TabsButton(Button::SelectAll)));
        assert!(pane(&app).multi_select());
    }

    /// C10: each button is there exactly for the checked tabs it applies to.
    #[test]
    fn a_selection_has_exactly_the_buttons_that_apply() {
        for (names, expected) in [
            ("", ""),
            ("x y", "[Pin] [Add to Group] [Move to Session] [Close 2]"),
            ("x", "[Pin] [Add to Group] [Move to Session] [Close 1]"),
            ("p q", "[Unpin] [Close 2]"),
            ("a c", "[Add to Group] [Ungroup] [Close 2]"),
            // Every tab of Docs: a group moves only from its own row.
            ("a b", "[Add to Group] [Ungroup] [Close 2]"),
            ("a x", "[Add to Group] [Move to Session] [Close 2]"),
            ("p x", "[Move to Session] [Close 2]"),
            ("p a", "[Close 2]"),
            ("p a x", "[Move to Session] [Close 3]"),
            // `v` has no shared row: it can only be closed.
            ("v", "[Close 1]"),
            ("v x", "[Move to Session] [Close 2]"),
            ("v a", "[Close 2]"),
            ("v p", "[Close 2]"),
        ] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, "y");
            check_only(&mut app, names);
            assert_eq!(buttons(&mut app), expected, "{names:?}");
        }
    }

    /// C10: a selection with pinned or grouped tabs is not moved.
    #[test]
    fn a_mixed_selection_is_not_moved() {
        for (names, message) in [
            ("x p", "Unpin or ungroup 1 tab to move"),
            ("x a", "Unpin or ungroup 1 tab to move"),
            ("x y p q a c", "Unpin or ungroup 4 tabs to move"),
        ] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, "x");
            check_only(&mut app, names);
            let before = checks(&app);
            assert!(press(&mut app, Button::Move).is_none());
            assert_eq!(app.status.text(), message);
            assert_eq!(checks(&app), before);
        }
    }

    /// C11: a button acts on the checked tabs and not on the keyboard's row,
    /// and the boxes stay checked after a change of placement.
    #[test]
    fn a_button_acts_on_the_checked_tabs() {
        let start = |at: &str, names: &str| {
            let mut app = session(MIXED, "x");
            open_at(&mut app, at);
            check_only(&mut app, names);
            app
        };
        for (at, names, button, to, next) in [
            (
                "a",
                "x y",
                Button::Pin,
                PlaceTo::Pinned,
                "*p *q *x *y Docs:a Docs:b Build:c Build:d Build:e ~v",
            ),
            (
                "x",
                "p q",
                Button::Unpin,
                PlaceTo::Ungrouped,
                "Docs:a Docs:b Build:c Build:d Build:e p q x ~v y",
            ),
            (
                "x",
                "a d",
                Button::Ungroup,
                PlaceTo::Ungrouped,
                "*p *q Docs:b Build:c Build:e a d x ~v y",
            ),
        ] {
            let mut app = start(at, names);
            let (tabs, target, _) = placed(press(&mut app, button));
            assert!(target == to);
            let tabs: Vec<_> = tabs.into_iter().map(|(tab, _)| tab).collect();
            let mut expected: Vec<_> = names.split(' ').map(|name| id(&app, name)).collect();
            assert_eq!(tabs, expected);
            update(&mut app, next);
            expected.sort_unstable_by_key(|id| id.0);
            assert_eq!(checked(&app), expected);
            assert_eq!(current_name(&app), at);
        }

        let mut app = start("y", "a x");
        press(&mut app, Button::AddToGroup);
        let title = dialog_rows(&mut app, AREA)[0].clone();
        assert!(title.contains("Add 2 tabs to a group"), "{title}");
        let (tabs, _, gate) = placed(key(&mut app, KeyCode::Enter));
        assert_eq!(tabs.len(), 2);
        update(
            &mut app,
            "*p *q Docs:b Build:c Build:d Build:e Build:a Build:x ~v y",
        );
        app.event(Event::Placed(gate.unwrap(), Ok(())));
        assert_eq!(checks(&app), "a x");
        assert_eq!(current_name(&app), "y");

        let mut app = start("a", "x y");
        assert!(press(&mut app, Button::Move).is_some());
        assert_eq!(moved(&app), [id(&app, "x"), id(&app, "y")]);
        key(&mut app, KeyCode::Esc);
        assert_eq!(
            (checks(&app), current_name(&app)),
            ("x y".into(), "a".into())
        );

        let mut app = start("a", "p x");
        assert_eq!(guarded(press(&mut app, Button::Close)).1, None);
        let batch = app.tab_close.as_ref().unwrap();
        assert_eq!(
            (batch.total, &batch.remaining),
            (2, &[id(&app, "x")].into())
        );
    }

    /// C6, C7: a change is asked for once, until it is on the screen or failed.
    /// A failure goes to the status row, and the pane stays as it is.
    #[test]
    fn a_change_is_asked_for_once() {
        use crate::editor::shared::NotPlaced;
        for (row, button, next) in [
            ("x", Button::Pin, "*p *x Docs:a y"),
            ("a", Button::Ungroup, "*p a x y"),
            ("Docs", Button::UngroupAll, "*p a x y"),
            ("Pinned", Button::UnpinAll, "Docs:a p x y"),
        ] {
            let mut app = session("*p Docs:a x y", "x");
            open_at(&mut app, row);
            let ask = |app: &mut AppState| match press(app, button) {
                None => None,
                Some(Intent::Editor(Action::Placement(request))) => {
                    Some(request.gate().unwrap().clone())
                }
                intent => panic!("{intent:?}"),
            };
            let gate = ask(&mut app).unwrap();
            assert!(ask(&mut app).is_none(), "{button:?}");
            // A screen from before the change.
            let before = app.screen.clone();
            app.update(before, true);
            assert!(ask(&mut app).is_none(), "{button:?}");
            let failed = NotPlaced::Failed("No space left".into());
            app.event(Event::Placed(gate, Err(failed)));
            assert_eq!(app.status.text(), "No space left");
            assert_eq!(current_name(&app), row);

            // It can arrive when a dialog was opened from the pane.
            let gate = ask(&mut app).unwrap();
            match row {
                "Docs" => assert!(press(&mut app, Button::RenameGroup).is_none()),
                "Pinned" => {}
                _ => assert!(press(&mut app, Button::AddToGroup).is_none()),
            }
            let failed = NotPlaced::Failed("Disk failed".into());
            app.event(Event::Placed(gate, Err(failed)));
            assert_eq!(app.status.text(), "Disk failed");
            open_at(&mut app, row);

            let gate = ask(&mut app).unwrap();
            app.event(Event::Placed(gate, Ok(())));
            assert!(ask(&mut app).is_none(), "{button:?}");
            update(&mut app, next);
            open_at(&mut app, "y");
            assert!(press(&mut app, Button::Pin).is_some());
        }
    }

    /// C12: the checks last until Multi Select is turned off or the pane is
    /// left. A close that stops comes back with the tabs that are left.
    #[test]
    fn checks_last_as_long_as_multi_select() {
        for (name, expected) in [("x", "x"), ("Docs", "a b"), ("Pinned", "p q")] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, name);
            // From a button too, Space is about the row.
            app.focus = Some(Control::TabListBack);
            assert!(key(&mut app, KeyCode::Char(' ')).is_none());
            assert!(pane(&app).multi_select());
            assert_eq!(checks(&app), expected);
            assert_eq!(current_name(&app), name);
            assert_eq!(app.focus, Some(Control::TabList));
            press(&mut app, Button::MultiSelect);
            assert_eq!(checks(&app), "");
            assert_eq!(pane(&app).highlighted(), Some(row(&app, name)));
            press(&mut app, Button::MultiSelect);
            assert_eq!(checks(&app), "", "nothing was remembered");
        }

        for fail in [false, true] {
            let mut app = session(MIXED, "x");
            open_at(&mut app, "y");
            check_only(&mut app, "p a x");
            let (first, second) = (id(&app, "p"), id(&app, "a"));
            assert_eq!(guarded(press(&mut app, Button::Close)), (first, None));
            app.expect_guard_for(1, After::Close(first));
            app.event(Event::Proceed(1, After::Close(first)));
            update(&mut app, &MIXED.replace("*p ", ""));
            if fail {
                app.expect_guard_for(2, After::Close(second));
                app.event(Event::Guard(2, After::Close(second), true));
                let failed = crate::editor::SaveResult::Failed;
                app.event(Event::Saved(second, failed, "disk full".into()));
                assert!(matches!(app.modal, Some(Modal::SaveError(_))));
                key(&mut app, KeyCode::Esc);
                assert_eq!(app.focus, Some(Control::TabsButton(Button::Close)));
            } else {
                cancel_close(&mut app, second);
            }
            assert!(pane(&app).multi_select());
            assert_eq!(checks(&app), "a x");
            assert_eq!(current_name(&app), "a", "where it stopped");

            press(&mut app, Button::Close);
            let third = id(&app, "x");
            for (sequence, tab) in [(3, second), (4, third)] {
                app.expect_guard_for(sequence, After::Close(tab));
                app.event(Event::Proceed(sequence, After::Close(tab)));
            }
            update(&mut app, "*q Docs:b Build:c Build:d Build:e ~v y");
            assert!(app.modal.is_none() && app.tab_close.is_none());
            app.open_tabs();
            assert!(!pane(&app).multi_select());
            assert_eq!(checks(&app), "");
        }
    }

    /// C15: rows, checks and the current row follow the tabs and groups that
    /// another window changes.
    #[test]
    fn the_pane_follows_another_window() {
        for multi_select in [false, true] {
            let mut app = session("*p Docs:a Docs:b x y z", "x");
            open_at(&mut app, "y");
            if multi_select {
                check_only(&mut app, "a y z");
            }
            let expect = |app: &mut AppState, tabs: &str, row: &str, boxes: &str, first: &str| {
                update(app, tabs);
                assert_eq!(current_name(app), row, "{tabs}");
                assert_eq!(checks(app), if multi_select { boxes } else { "" }, "{tabs}");
                let rows = dialog_rows(app, AREA);
                let boxes = if multi_select { 5 } else { 1 };
                let row: String = rows[3].chars().skip(boxes).collect();
                assert!(row.trim_start().starts_with(first), "{tabs}: {row}");
            };
            let pinned = "▪ Pinned · 2 tabs";
            let app = &mut app;
            expect(app, "*p *y Docs:a Docs:b x z", "y", "y a z", pinned);
            let joined = "Docs  · 4 tabs";
            expect(app, "Docs:a Docs:b Docs:y Docs:p x z", "y", "a y z", joined);
            // Its row closes: the later neighbour is as near as the earlier.
            expect(
                app,
                "Docs:a Docs:b Docs:p x z",
                "p",
                "a z",
                "Docs  · 3 tabs",
            );
            expect(app, "x z", "x", "z", "x");
            expect(app, "x", "x", "", "x");
        }
        // A group that is renamed keeps the highlight.
        let mut app = session("Docs:a Docs:b x", "x");
        open_at(&mut app, "Docs");
        let mut groups = app.screen.groups.to_vec();
        groups[0].name = "Text".into();
        let mut screen = app.screen.clone();
        screen.groups = groups.into();
        app.update(screen, false);
        assert_eq!(current_name(&app), "Text");
        // The last tab goes.
        update(&mut app, "");
        assert_eq!(current(&app), None);
        assert_eq!(buttons(&mut app), "");
        update(&mut app, "n");
        assert_eq!(current_name(&app), "n");
    }

    /// C15: what changes while a dialog from the pane is open is there on the
    /// way back.
    #[test]
    fn a_return_to_the_pane_catches_up() {
        type Open = fn(&mut AppState);
        let details: Open = |app| assert!(press(app, Button::Details).is_none());
        let chooser: Open = |app| assert!(press(app, Button::AddToGroup).is_none());
        let sessions: Open = |app| assert!(press(app, Button::Move).is_some());
        for open in [details, chooser, sessions] {
            let mut app = session("Docs:a x y z", "x");
            open_at(&mut app, "x");
            open(&mut app);
            assert!(!matches!(app.modal, Some(Modal::Tabs(_))));
            update(&mut app, "Docs:a y z");
            if !matches!(app.modal, Some(Modal::Tabs(_))) {
                key(&mut app, KeyCode::Esc);
            }
            assert_eq!(current_name(&app), "y");
        }
    }

    /// C17: `select_row` does what Enter does in the list, and
    /// `close_selected_tab` presses the tab's or the selection's Close.
    #[test]
    fn the_unbound_commands_act_on_the_row() {
        let run = |app: &mut AppState, command| {
            // They work from any button.
            app.focus = Some(Control::TabListBack);
            let layout = layout(app, AREA);
            app.command(command, &layout)
        };
        let mut app = session(MIXED, "x");
        for name in ["Docs", "Pinned"] {
            open_at(&mut app, name);
            assert!(run(&mut app, Command::SelectRow).is_none());
            assert!(run(&mut app, Command::CloseSelectedTab).is_none());
            assert_eq!(current_name(&app), name);
        }
        open_at(&mut app, "a");
        let a = id(&app, "a");
        assert_eq!(guarded(run(&mut app, Command::CloseSelectedTab)), (a, None));
        app.tab_close = None;
        open_at(&mut app, "a");
        assert!(matches!(
            run(&mut app, Command::SelectRow),
            Some(Intent::Editor(Action::Switch(tab))) if tab == a
        ));
        open_at(&mut app, "Docs");
        check_only(&mut app, "");
        assert!(run(&mut app, Command::CloseSelectedTab).is_none());
        assert!(pane(&app).multi_select());
        assert!(run(&mut app, Command::SelectRow).is_none());
        assert_eq!(checks(&app), "a b");
        assert_eq!(guarded(run(&mut app, Command::CloseSelectedTab)), (a, None));
        assert_eq!(app.tab_close.as_ref().unwrap().total, 2);
    }
}
