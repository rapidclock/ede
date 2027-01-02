//! Tab groups from the terminal side: the group chooser, the rename dialog,
//! and the tab commands that add a tab to a group, take it out, and close the
//! tabs beside it.

use super::*;
use crate::{
    editor::{
        GroupSummary,
        shared::{NotPlaced, RequestGate},
    },
    recovery::{
        Id,
        catalog::{
            groups::{check_name, pick_color, random},
            registry::{PlaceTo, PlacementError, Tabs},
        },
    },
};
mod rename;
pub(crate) use rename::Rename;

/// Another window closed, moved or placed every tab that a command was about.
pub(crate) const TABS_CHANGED: &str = "Tabs changed in another window.";

/// The dialog to return to and the control that had its focus, or `None` for
/// the editor.
type Back = Option<(Box<Modal>, Option<Control>)>;

/// The dialog that puts tabs in an existing group or in a new one.
///
/// It follows the session while it is open: [`AppState::follow_groups`] runs
/// on every screen the editor publishes.
#[derive(Clone, Debug)]
pub(crate) struct Chooser {
    /// The tabs to add. Tabs closed, moved or pinned elsewhere leave the list.
    pub(crate) tabs: Vec<TabId>,
    /// The groups offered, in display order. **+ New Group** follows them.
    pub(crate) rows: Vec<Id>,
    /// The highlighted row; `rows.len()` is **+ New Group**.
    pub(crate) highlight: usize,
    /// The name typed for a new group, kept while another row is highlighted.
    pub(crate) name: String,
    /// The color a new group gets, unless another window takes it first.
    pub(crate) color: u8,
    /// Changes with the listed rows, so a press never lands on another group.
    pub(crate) revision: u64,
    /// Set while the editor has not answered an Add.
    pub(super) pending: Option<Arc<RequestGate>>,
    /// The first click on a group row, to recognize a double-click.
    pub(super) click: Option<(Id, u16, Instant)>,
    back: Back,
}

impl Chooser {
    /// **+ New Group** is highlighted, so the name applies.
    pub(crate) fn new_group(&self) -> bool {
        self.highlight == self.rows.len()
    }

    /// Follow the session's groups. The highlight stays on its group or, when
    /// that is no longer listed, moves to the row that took its place.
    fn list(&mut self, rows: Vec<Id>) {
        if rows == self.rows {
            return;
        }
        self.highlight = match self.rows.get(self.highlight) {
            Some(id) => rows
                .iter()
                .position(|row| row == id)
                .unwrap_or(self.highlight.min(rows.len())),
            None => rows.len(),
        };
        self.rows = rows;
        self.click = None;
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The groups to offer for `targets`: all but one that holds them all already.
fn listed(groups: &[GroupSummary], tabs: &[TabSummary], targets: &[TabId]) -> Vec<Id> {
    let holds_all = |id: Id| {
        let mut held = tabs.iter().filter(|tab| targets.contains(&tab.id));
        held.all(|tab| tab.placement == Placement::Group(id))
    };
    let offered = groups.iter().filter(|group| !holds_all(group.id));
    offered.map(|group| group.id).collect()
}

/// The section of `target` and the tabs before or after it there, or `None`
/// for a pinned tab. A comparison tab has no placement of its own and counts
/// as ungrouped.
pub(super) fn beside(
    screen: &Screen,
    target: TabId,
    left: bool,
) -> Option<(Placement, VecDeque<TabId>)> {
    let mut tabs = screen.tabs.iter();
    let section = tabs.find(|tab| tab.id == target)?.placement;
    if section == Placement::Pinned {
        return None;
    }
    let tabs = screen.tabs.iter().filter(|tab| tab.placement == section);
    let mut ids = tabs.map(|tab| tab.id);
    let before: VecDeque<_> = ids.by_ref().take_while(|id| *id != target).collect();
    Some((section, if left { before } else { ids.collect() }))
}

impl AppState {
    /// The active tab, unless another one is on its way to the front.
    pub(super) fn settled_tab(&self) -> Option<&TabSummary> {
        if self.switching.is_some() {
            return None;
        }
        let active = self.screen.tab?;
        self.screen.tabs.iter().find(|tab| tab.id == active)
    }

    /// The active tab, for a command that changes where it sits. Without a
    /// session to change, the status row says so.
    fn placeable_tab(&mut self) -> Option<TabSummary> {
        let tab = self.settled_tab()?.clone();
        if self.screen.session.is_none() {
            self.message(NEEDS_SESSION);
            return None;
        }
        Some(tab)
    }

    /// `add_tab_to_group`: choose a group for the active tab.
    pub(super) fn add_tab_to_group(&mut self) {
        let Some(tab) = self.placeable_tab() else {
            return;
        };
        if !tab.shared {
            self.message(&PlacementError::Private.to_string());
        } else if tab.placement == Placement::Pinned {
            let name = Tabs::One(tab.label.to_string());
            self.message(&PlacementError::Pinned(name).to_string());
        } else {
            self.open_group_chooser(vec![tab.id], None);
        }
    }

    /// `remove_tab_from_group`: ungroup the active tab.
    pub(super) fn remove_tab_from_group(&mut self) -> Option<Intent> {
        let tab = self.placeable_tab()?;
        if !tab.shared {
            self.message(&PlacementError::Private.to_string());
            return None;
        }
        if !matches!(tab.placement, Placement::Group(_)) {
            self.message(&format!("{} is not in a group.", tab.label));
            return None;
        }
        Some(Intent::Editor(Action::Placement(PlacementRequest::Place {
            session: self.screen.session.as_ref()?.id,
            tabs: vec![(tab.id, tab.placement)],
            to: PlaceTo::Ungrouped,
            gate: None,
        })))
    }

    /// `collapse_tab_group`: collapse the active tab's group in this window.
    pub(super) fn collapse_tab_group(&mut self) -> Option<Intent> {
        let tab = self.placeable_tab()?;
        let Placement::Group(id) = tab.placement else {
            self.message(&format!("{} is not in a group.", tab.label));
            return None;
        };
        let session = self.screen.session.as_ref()?.id;
        self.tab_change(Action::CollapseGroup {
            session,
            id,
            collapsed: true,
        })
    }

    /// A chip was clicked or activated: collapse its group, or expand it. The
    /// strip stays where it is, also when the tabs of an expanded group are the
    /// first that do not fit. It moves only as far as it takes to show the chip,
    /// with its first tab when expanded, or a tab that is shown instead.
    pub(super) fn toggle_group(&mut self, id: Id, layout: &LayoutSnapshot) -> Option<Intent> {
        let group = self.screen.groups.iter().find(|group| group.id == id)?;
        let action = Action::CollapseGroup {
            session: self.screen.session.as_ref()?.id,
            id,
            collapsed: !group.collapsed,
        };
        self.hold_strip(layout, None, Some(id));
        self.tab_change(action)
    }

    /// Whether collapsing or expanding a group shows another tab: collapsing the
    /// active tab's group does, and expanding while no tab is shown. After any
    /// other toggle the user can type on.
    pub(crate) fn toggle_switches(&self, group: Id, collapsed: bool) -> bool {
        if self.switching.is_some() {
            return true;
        }
        match self.settled_tab() {
            Some(tab) => collapsed && tab.placement == Placement::Group(group),
            None => !collapsed,
        }
    }

    /// `close_tabs_to_left` and `close_tabs_to_right`: close the tabs before or
    /// after the active one in its own section, through the ordinary guard.
    /// Closing needs no session, so these also work without one.
    pub(super) fn close_tabs_beside(&mut self, left: bool) -> Option<Intent> {
        let target = self.settled_tab()?.id;
        let Some((_, tabs)) = beside(&self.screen, target, left) else {
            self.message("Close Tabs to the Left and Right do not apply to pinned tabs.");
            return None;
        };
        if tabs.is_empty() {
            let side = if left { "left" } else { "right" };
            self.message(&format!("No tabs to close on the {side}."));
            return None;
        }
        self.close_beside(target, left, None)
    }

    /// Close the tabs before or after `target` in its section. `pane` is the
    /// Tabs pane with the target highlighted, when the request came from
    /// there.
    pub(super) fn close_beside(
        &mut self,
        target: TabId,
        left: bool,
        pane: Option<tabs::Pane>,
    ) -> Option<Intent> {
        let (section, tabs) = beside(&self.screen, target, left)?;
        let (mut batch, first) = TabCloseBatch::new(tabs, Some(section), pane)?;
        batch.beside = Some(target);
        batch.from_menu = batch.pane.is_some();
        Some(self.begin_tab_close(batch, first))
    }

    /// Open the chooser for `tabs` over the editor, or over the dialog in
    /// `back` with the control that had its focus.
    pub(super) fn open_group_chooser(
        &mut self,
        tabs: Vec<TabId>,
        back: Option<(Modal, Option<Control>)>,
    ) {
        if back.is_none() {
            self.opener = self.focus;
        }
        self.reset_path_field();
        let used = self.screen.groups.iter().map(|group| group.color);
        self.modal = Some(Modal::GroupChooser(Box::new(Chooser {
            rows: listed(&self.screen.groups, &self.screen.tabs, &tabs),
            tabs,
            highlight: 0,
            name: String::new(),
            // Any color will do when the system has no random numbers.
            color: pick_color(used, random().unwrap_or_default()),
            revision: 0,
            pending: None,
            click: None,
            back: back.map(|(modal, focus)| (Box::new(modal), focus)),
        })));
        self.focus = Some(Control::GroupList);
    }

    /// Typed text goes into the chooser's name field.
    pub(crate) fn group_name_focused(&self) -> bool {
        self.focus == Some(Control::GroupList)
            && matches!(&self.modal, Some(Modal::GroupChooser(dialog))
                if dialog.new_group() && dialog.pending.is_none())
    }

    /// Follow a new screen: list the session's groups and drop target tabs
    /// that were closed, moved away or pinned. An Add under way is answered
    /// first, so its own effect is not mistaken for a change elsewhere.
    pub(super) fn follow_groups(&mut self) {
        let Some(Modal::GroupChooser(dialog)) = &mut self.modal else {
            return;
        };
        if dialog.pending.is_some() {
            return;
        }
        let tabs = &self.screen.tabs;
        dialog.tabs.retain(|id| {
            let tab = tabs.iter().find(|tab| tab.id == *id);
            tab.is_some_and(|tab| tab.placement != Placement::Pinned)
        });
        if dialog.tabs.is_empty() {
            self.close_group_chooser();
            self.message(TABS_CHANGED);
        } else {
            dialog.list(listed(&self.screen.groups, tabs, &dialog.tabs));
        }
    }

    /// Escape, **Cancel** or a click outside. Once the editor has admitted an
    /// Add, its answer closes the dialog.
    pub(super) fn cancel_group_chooser(&mut self) {
        if let Some(Modal::GroupChooser(dialog)) = &self.modal
            && dialog.pending.as_ref().is_none_or(|gate| gate.dismiss())
        {
            self.close_group_chooser();
        }
    }

    /// Return to where the chooser was opened.
    fn close_group_chooser(&mut self) {
        if let Some(Modal::GroupChooser(dialog)) = self.modal.take() {
            self.return_to(dialog.back);
        }
    }

    /// Show the dialog that a closed one was opened from, or the editor.
    fn return_to(&mut self, back: Back) {
        self.reset_path_field();
        self.focus = match back {
            Some((modal, focus)) => {
                self.modal = Some(*modal);
                self.follow_tabs();
                focus
            }
            None => self.opener.take().or(Some(Control::Content)),
        };
    }

    /// The editor answered a request that a dialog or the Tabs pane waits for.
    /// The status row reports what was done. When it was not done, the dialog
    /// that asked stays open and shows why. For the pane the status row does,
    /// also when a dialog was opened from it in the meantime.
    pub(super) fn placement_reply(
        &mut self,
        gate: &Arc<RequestGate>,
        result: Result<(), NotPlaced>,
    ) {
        let asked = |pending: &Option<Arc<RequestGate>>| {
            pending.as_ref().is_some_and(|own| Arc::ptr_eq(own, gate))
        };
        match &mut self.modal {
            Some(Modal::RenameGroup(dialog)) if asked(&dialog.pending) => {
                self.rename_reply(result);
            }
            Some(Modal::GroupChooser(dialog)) if asked(&dialog.pending) => {
                dialog.pending = None;
                match result {
                    Ok(()) => self.close_group_chooser(),
                    Err(error) => {
                        self.group_error(error.to_string());
                        self.follow_groups();
                    }
                }
            }
            _ => {
                if let Err(error) = result {
                    self.placing = false;
                    self.message(&error.to_string());
                }
            }
        }
    }

    /// Show `error` in place of the color line, ready for another choice.
    fn group_error(&mut self, error: String) {
        self.field_error = Some(error);
        self.focus = Some(Control::GroupList);
        self.capture = None;
        self.dirty = true;
    }

    /// Add the tabs to the highlighted group, or to a new one with the typed
    /// name.
    fn add_to_group(&mut self) -> Option<Intent> {
        let Some(Modal::GroupChooser(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.pending.is_some() {
            return None;
        }
        let to = if let Some(&id) = dialog.rows.get(dialog.highlight) {
            PlaceTo::Group(id)
        } else {
            if let Some(paste) = &mut self.field_paste {
                paste.submit = true;
                return None;
            }
            let names = self.screen.groups.iter().map(|group| &*group.name);
            match check_name(&dialog.name, names) {
                Ok(name) => PlaceTo::NewGroup {
                    name,
                    color: dialog.color,
                },
                Err(error) => {
                    self.group_error(error.to_string());
                    return None;
                }
            }
        };
        let session = self.screen.session.as_ref()?.id;
        let tabs = self.screen.tabs.iter();
        let tabs = tabs.filter(|tab| dialog.tabs.contains(&tab.id));
        let gate = Arc::new(RequestGate::default());
        let request = PlacementRequest::Place {
            session,
            tabs: tabs.map(|tab| (tab.id, tab.placement)).collect(),
            to,
            gate: Some(gate.clone()),
        };
        dialog.pending = Some(gate);
        dialog.click = None;
        self.field_error = None;
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::Placement(request)))
    }

    /// Highlight a row and give the list the focus.
    fn highlight_group(&mut self, row: usize) {
        // Enter during a paste already chose the new group.
        let submitted = self.field_submit.is_some()
            || self.field_paste.as_ref().is_some_and(|paste| paste.submit);
        if let Some(Modal::GroupChooser(dialog)) = &mut self.modal
            && dialog.pending.is_none()
            && !submitted
        {
            if dialog.highlight != row {
                dialog.highlight = row;
                self.field_error = None;
            }
            self.focus = Some(Control::GroupList);
            self.dirty = true;
        }
    }

    /// A completed click on `control` in the chooser's list or name field.
    pub(super) fn group_click(&mut self, control: Control, line: u16) -> Option<Intent> {
        let Some(Modal::GroupChooser(dialog)) = &mut self.modal else {
            return None;
        };
        let Control::GroupRow(id) = control else {
            let row = dialog.rows.len();
            self.highlight_group(row);
            return None;
        };
        let row = dialog.rows.iter().position(|row| *row == id)?;
        let now = Instant::now();
        let double = dialog.click.is_some_and(|(old, at_line, at)| {
            old == id && at_line == line && now.duration_since(at) <= CLICK_INTERVAL
        });
        dialog.click = (!double).then_some((id, line, now));
        self.highlight_group(row);
        double.then(|| self.add_to_group()).flatten()
    }

    pub(super) fn group_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let Some(Modal::GroupChooser(dialog)) = &self.modal else {
            return None;
        };
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Backspace if self.group_name_focused() => {
                self.edit_field(FieldEdit::Backspace);
            }
            Command::Move(movement, _) => {
                let rows = layout.list_rows() as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                let row = dialog.highlight.saturating_add_signed(delta);
                self.highlight_group(row.min(dialog.rows.len()));
            }
            Command::Activate | Command::Newline | Command::SelectRow => match self.focus? {
                Control::PathCancel => return self.command(Command::Cancel, layout),
                Control::GroupList | Control::GroupAdd => return self.add_to_group(),
                _ => {}
            },
            _ => {}
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        app::clicks::tests::{age_last_click, spared_buttons},
        recovery::catalog::groups::NameError,
    };
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, style::Color};

    pub(crate) const AREA: Rect = Rect::new(0, 0, 100, 26);

    /// A session whose tabs are `tabs`: `*a` is pinned, `Docs:b` is in the
    /// group Docs, `~c` is a private comparison and `d` is ungrouped. Tab IDs
    /// count from 1 and `active` is the label of the active tab.
    pub(crate) fn session(tabs: &str, active: &str) -> AppState {
        let mut app = AppState::new();
        app.focus = Some(Control::Content);
        app.screen.loading = false;
        app.screen.session = Some(crate::editor::shared::SessionRow {
            id: Id::fresh().unwrap(),
            membership: 1,
            label: "default".into(),
            name: None,
            default: true,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        });
        app.screen = follow(&app, tabs);
        app.screen.tab = app
            .screen
            .tabs
            .iter()
            .find(|t| &*t.label == active)
            .map(|t| t.id);
        app
    }

    /// The next screen of `app` with other `tabs`. Tabs and groups that were
    /// there before keep their IDs, and group colors count up from 0.
    pub(crate) fn follow(app: &AppState, tabs: &str) -> Screen {
        let mut screen = app.screen.clone();
        let old = &app.screen;
        let mut next = old.tabs.iter().map(|tab| tab.id.0).max().unwrap_or(0);
        let mut groups: Vec<GroupSummary> = Vec::new();
        let mut summaries = Vec::new();
        for item in tabs.split_whitespace() {
            let (group, label) = item.split_once(':').unwrap_or(("", item));
            let name = label.trim_start_matches(['*', '~']);
            let id = old.tabs.iter().find(|tab| &*tab.label == name).map_or_else(
                || {
                    next += 1;
                    TabId(next)
                },
                |tab| tab.id,
            );
            let placement = if label.starts_with('*') {
                Placement::Pinned
            } else if group.is_empty() {
                Placement::Ungrouped
            } else {
                if groups.last().is_none_or(|last| &*last.name != group) {
                    let known = old.groups.iter().find(|known| &*known.name == group);
                    groups.push(GroupSummary {
                        id: known.map_or_else(|| Id::fresh().unwrap(), |known| known.id),
                        name: group.into(),
                        color: known.map_or(groups.len() as u8 % 8, |known| known.color),
                        tabs: 0,
                        collapsed: known.is_some_and(|known| known.collapsed),
                    });
                }
                let last = groups.last_mut().unwrap();
                last.tabs += 1;
                Placement::Group(last.id)
            };
            summaries.push(TabSummary {
                placement,
                shared: !label.starts_with('~'),
                ..TabSummary::sample(id, name)
            });
        }
        screen.tabs = summaries.into();
        screen.groups = groups.into();
        screen
    }

    pub(crate) fn update(app: &mut AppState, tabs: &str) {
        let screen = follow(app, tabs);
        app.update(screen, false);
    }

    pub(crate) fn id(app: &AppState, label: &str) -> TabId {
        let mut tabs = app.screen.tabs.iter();
        tabs.find(|tab| &*tab.label == label).unwrap().id
    }

    pub(crate) fn group(app: &AppState, name: &str) -> Id {
        let mut groups = app.screen.groups.iter();
        groups.find(|group| &*group.name == name).unwrap().id
    }

    fn chooser(app: &AppState) -> &Chooser {
        match &app.modal {
            Some(Modal::GroupChooser(dialog)) => dialog,
            modal => panic!("the chooser is not open: {modal:?}"),
        }
    }

    /// The name of the highlighted row.
    fn highlighted(app: &AppState) -> String {
        let dialog = chooser(app);
        dialog.rows.get(dialog.highlight).map_or_else(
            || "+ New Group".into(),
            |id| {
                let mut groups = app.screen.groups.iter();
                let group = groups.find(|group| group.id == *id);
                group.unwrap().name.to_string()
            },
        )
    }

    pub(crate) fn layout(app: &mut AppState, area: Rect) -> LayoutSnapshot {
        thread_local!(static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(1) });
        let generation = GENERATION.with(|next| next.replace(next.get() + 1));
        let layout = LayoutSnapshot::for_app(area, app, generation);
        app.sync_layout(&layout);
        layout
    }

    pub(crate) fn key(app: &mut AppState, code: KeyCode) -> Option<Intent> {
        let layout = layout(app, AREA);
        let modifiers = if code == KeyCode::BackTab {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        app.input(Input::Key(KeyEvent::new(code, modifiers)), &layout)
    }

    pub(crate) fn text(app: &mut AppState, text: &str) {
        for ch in text.chars() {
            assert!(key(app, KeyCode::Char(ch)).is_none());
        }
    }

    pub(crate) fn click(app: &mut AppState, x: u16, y: u16) -> Option<Intent> {
        click_in(app, AREA, x, y)
    }

    pub(crate) fn click_in(app: &mut AppState, area: Rect, x: u16, y: u16) -> Option<Intent> {
        click_with(app, area, x, y, Input::Pointer)
    }

    /// A click whose press the terminal left out.
    pub(crate) fn missed_click_in(
        app: &mut AppState,
        area: Rect,
        x: u16,
        y: u16,
    ) -> Option<Intent> {
        let missed = |mouse| Input::MissedPress(mouse, Instant::now());
        click_with(app, area, x, y, missed)
    }

    fn click_with(
        app: &mut AppState,
        area: Rect,
        x: u16,
        y: u16,
        press: fn(MouseEvent) -> Input,
    ) -> Option<Intent> {
        let layout = layout(app, area);
        let mouse = |kind| MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        app.input(
            press(mouse(MouseEventKind::Down(MouseButton::Left))),
            &layout,
        );
        app.input(
            Input::Pointer(mouse(MouseEventKind::Up(MouseButton::Left))),
            &layout,
        )
    }

    pub(crate) fn click_on(app: &mut AppState, control: Control) -> Option<Intent> {
        let area = layout(app, AREA).target_area(control).unwrap();
        click(app, area.x + 3, area.y)
    }

    /// The drawn window, its layout, and the caret, at the origin when hidden.
    pub(crate) fn draw(app: &mut AppState, area: Rect) -> (Buffer, LayoutSnapshot, (u16, u16)) {
        let layout = layout(app, area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        (terminal.backend().buffer().clone(), layout, cursor.into())
    }

    /// The dialog as text, one string per row.
    pub(crate) fn dialog_rows(app: &mut AppState, area: Rect) -> Vec<String> {
        let (buffer, layout, _) = draw(app, area);
        let overlay = layout.overlay.unwrap();
        let rows = overlay.top()..overlay.bottom();
        rows.map(|y| {
            let cells = overlay.left()..overlay.right();
            cells.map(|x| buffer[(x, y)].symbol()).collect()
        })
        .collect()
    }

    pub(crate) type Placed = (Vec<(TabId, Placement)>, PlaceTo, Option<Arc<RequestGate>>);

    pub(crate) fn placed(intent: Option<Intent>) -> Placed {
        match intent {
            Some(Intent::Editor(Action::Placement(PlacementRequest::Place {
                tabs,
                to,
                gate,
                ..
            }))) => (tabs, to, gate),
            intent => panic!("expected a request to place tabs: {intent:?}"),
        }
    }

    /// Choose `command` in the Actions menu.
    pub(crate) fn from_menu(app: &mut AppState, command: Command) -> Option<Intent> {
        let mut menu = menu::Menu::default();
        let tabs = menu::GROUPS.iter().position(|(name, _)| *name == "Tabs");
        menu.select(tabs.unwrap());
        let commands = menu.commands();
        menu.row = commands.iter().position(|row| *row == command).unwrap();
        menu.commands_focused = true;
        app.opener = app.focus;
        app.modal = Some(Modal::Menu(menu));
        key(app, KeyCode::Enter)
    }

    /// While a close waits for its answer, a chip does nothing.
    #[test]
    fn a_chip_waits_for_an_open_question() {
        let mut app = session("Docs:a Docs:b c", "c");
        let chip = Control::TabGroup(group(&app, "Docs"));
        app.guard_request = Some(10);
        assert!(click_on(&mut app, chip).is_none());
        app.guard_request = None;
        assert!(click_on(&mut app, chip).is_some());
    }

    /// C10: a window whose tabs are all in collapsed groups has no tab to
    /// close, pin or group, and its chip and **Tabs** button still work.
    #[test]
    fn commands_for_a_tab_do_nothing_when_none_is_shown() {
        let mut app = session("Docs:a Docs:b", "");
        let mut groups = app.screen.groups.to_vec();
        groups[0].collapsed = true;
        app.screen.groups = groups.into();
        for command in [
            Command::CloseTab,
            Command::TogglePinTab,
            Command::AddTabToGroup,
            Command::RemoveTabFromGroup,
            Command::CollapseTabGroup,
            Command::CloseTabsToLeft,
            Command::CloseTabsToRight,
            Command::TabContextMenu,
            Command::Save,
        ] {
            let layout = layout(&mut app, AREA);
            assert!(app.command(command, &layout).is_none(), "{command:?}");
            assert!(app.modal.is_none(), "{command:?}");
        }
        let chip = Control::TabGroup(group(&app, "Docs"));
        assert!(matches!(
            click_on(&mut app, chip),
            Some(Intent::Editor(Action::CollapseGroup {
                collapsed: false,
                ..
            }))
        ));
        assert!(click_on(&mut app, Control::Tabs).is_none());
        assert!(matches!(app.modal, Some(Modal::Tabs(_))));
    }

    /// Bind F9 to `command` in the `global` context and press it.
    pub(crate) fn from_binding(app: &mut AppState, command: Command) -> Option<Intent> {
        let bundled = AppState::new().settings.applied.clone();
        assert_eq!(bundled.map.shortcuts(Context::Global, command), "");
        let map = &mut app.settings.applied.map;
        let keys = vec!["F9".parse().unwrap()];
        map.set_override(Context::Global, command.id(), keys)
            .unwrap();
        map.revalidate().unwrap();
        key(app, KeyCode::F(9))
    }

    /// C1: the commands follow Pin / Unpin Tab in the menu, and run from there
    /// and from a key the user gave them.
    #[test]
    fn the_commands_run_from_the_menu_and_a_user_binding() {
        let (_, commands) = menu::GROUPS
            .iter()
            .find(|(name, _)| *name == "Tabs")
            .unwrap();
        let pin = commands
            .iter()
            .position(|row| *row == Command::TogglePinTab);
        assert_eq!(
            commands[pin.unwrap() + 1..],
            [
                Command::AddTabToGroup,
                Command::RemoveTabFromGroup,
                Command::CollapseTabGroup,
                Command::CloseTabsToLeft,
                Command::CloseTabsToRight,
                Command::TabContextMenu,
            ]
        );
        for run in [from_menu, from_binding] {
            let mut app = session("Docs:a b Docs:x", "b");
            assert!(run(&mut app, Command::AddTabToGroup).is_none());
            assert_eq!(chooser(&app).tabs, [id(&app, "b")]);
            let rows = dialog_rows(&mut app, AREA);
            assert!(rows[0].starts_with("┌ Add b to a group ─"), "{}", rows[0]);

            let mut app = session("Docs:a Docs:b Docs:c", "b");
            let (tabs, to, _) = placed(run(&mut app, Command::RemoveTabFromGroup));
            let from = Placement::Group(group(&app, "Docs"));
            assert_eq!(tabs, [(id(&app, "b"), from)]);
            assert_eq!(to, PlaceTo::Ungrouped);

            let mut app = session("Docs:a Docs:b c", "b");
            let docs = group(&app, "Docs");
            let intent = run(&mut app, Command::CollapseTabGroup);
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::CollapseGroup { session, id, collapsed: true }))
                    if id == docs && Some(session) == app.screen.session.as_ref().map(|s| s.id)
            ));
            assert!(app.modal.is_none());
            for (tabs, active, name) in [
                ("Docs:a b", "b", "b"),
                ("*a Docs:b", "a", "a"),
                ("Docs:a ~b", "b", "b"),
            ] {
                let mut app = session(tabs, active);
                assert!(run(&mut app, Command::CollapseTabGroup).is_none());
                assert_eq!(app.status.text(), format!("{name} is not in a group."));
            }
            for (command, first) in [
                (Command::CloseTabsToLeft, "a"),
                (Command::CloseTabsToRight, "c"),
            ] {
                let mut app = session("Docs:a Docs:b Docs:c", "b");
                let from = Placement::Group(group(&app, "Docs"));
                let expected = id(&app, first);
                assert!(matches!(
                    run(&mut app, command),
                    Some(Intent::Editor(Action::GuardInSection(tab, section, Some(beside))))
                        if tab == expected && section == from && beside == id(&app, "b")
                ));
                assert!(app.modal.is_none());
            }
        }
    }

    /// C1, C9, C10: a command that does not apply says why, and nothing opens
    /// or closes. The message outlives the next screen.
    #[test]
    fn a_command_that_does_not_apply_says_why() {
        const PRIVATE: &str = "This tab cannot be pinned or grouped.";
        const PINNED: &str = "Close Tabs to the Left and Right do not apply to pinned tabs.";
        use Command::{AddTabToGroup, CloseTabsToLeft, CloseTabsToRight, RemoveTabFromGroup};
        for (tabs, active, command, message) in [
            (
                "*a *b c",
                "a",
                AddTabToGroup,
                "Unpin a before adding it to a group.",
            ),
            ("*a *b c", "a", RemoveTabFromGroup, "a is not in a group."),
            ("*a *b c", "a", CloseTabsToRight, PINNED),
            ("*a *b c", "b", CloseTabsToLeft, PINNED),
            ("a ~b c", "b", AddTabToGroup, PRIVATE),
            ("a ~b c", "b", RemoveTabFromGroup, PRIVATE),
            ("a b", "b", RemoveTabFromGroup, "b is not in a group."),
            (
                "*a Docs:b c",
                "c",
                CloseTabsToLeft,
                "No tabs to close on the left.",
            ),
            (
                "a b",
                "b",
                CloseTabsToRight,
                "No tabs to close on the right.",
            ),
            (
                "Docs:a Text:b c",
                "a",
                CloseTabsToRight,
                "No tabs to close on the right.",
            ),
            (
                "Docs:a Text:b c",
                "b",
                CloseTabsToLeft,
                "No tabs to close on the left.",
            ),
        ] {
            let mut app = session(tabs, active);
            assert!(from_binding(&mut app, command).is_none(), "{message}");
            assert!(app.modal.is_none() && app.tab_close.is_none());
            assert_eq!(app.status.text(), message);
            update(&mut app, tabs);
            assert_eq!(app.status.text(), message, "kept over a new screen");
            key(&mut app, KeyCode::Right);
            assert_ne!(app.status.text(), message, "until the next input");
        }
        for command in [
            AddTabToGroup,
            RemoveTabFromGroup,
            CloseTabsToLeft,
            CloseTabsToRight,
        ] {
            let mut app = session("a b c", "b");
            app.screen.session = None;
            let intent = from_binding(&mut app, command);
            // Closing needs no session, and the context menu offers it too.
            let closes = match command {
                CloseTabsToLeft => Some("a"),
                CloseTabsToRight => Some("c"),
                _ => None,
            };
            if let Some(name) = closes {
                let first = id(&app, name);
                let beside = Some(id(&app, "b"));
                let section = Placement::Ungrouped;
                assert!(matches!(
                    intent,
                    Some(Intent::Editor(Action::GuardInSection(tab, from, next)))
                        if (tab, from, next) == (first, section, beside)
                ));
            } else {
                assert!(intent.is_none());
                assert_eq!(app.status.text(), NEEDS_SESSION);
            }
            assert!(app.modal.is_none());

            let mut app = session("", "");
            app.screen.message = "before".into();
            assert!(from_binding(&mut app, command).is_none(), "no tab is shown");
            assert!(app.modal.is_none());
            assert_eq!(app.status.text(), "before");

            // Another tab is on its way to the front.
            let mut app = session("a b c", "b");
            app.switching = Some(1);
            assert!(from_binding(&mut app, command).is_none());
            assert!(app.modal.is_none() && app.tab_close.is_none());
        }
    }

    /// C2: every part of the dialog is where the mockup has it.
    #[test]
    fn the_dialog_matches_the_mockup() {
        let mut app = session("Docs:a Docs:b Build:c Build:d Build:e f g", "f");
        let targets = vec![id(&app, "f"), id(&app, "g")];
        app.open_group_chooser(targets, None);
        assert_eq!(highlighted(&app), "Docs", "the first group");
        key(&mut app, KeyCode::PageDown);
        text(&mut app, "Research");
        let blank = format!("│{}│", " ".repeat(54));
        let rows = dialog_rows(&mut app, AREA);
        let expected = [
            "┌ Add 2 tabs to a group ───────────────────────────────┐",
            &blank,
            "│    Docs                                      2 tabs  │",
            "│    Build                                     3 tabs  │",
            "│ > + New Group                                        │",
            &blank,
            "│ Name [Research______________________]                │",
            "│      Gets a random color:  Research                  │",
            &blank,
            "│[Cancel]                                  [Add Here]  │",
            &blank,
            "└ Enter to add · Esc to cancel ────────────────────────┘",
        ];
        assert_eq!(rows, expected);

        let (buffer, layout, cursor) = draw(&mut app, AREA);
        let overlay = layout.overlay.unwrap();
        assert_eq!((overlay.width, overlay.height), (56, 12));
        let cell = |x: u16, y: u16| &buffer[(overlay.x + x, overlay.y + y)];
        assert_eq!(cursor, (overlay.x + 16, overlay.y + 6), "after the name");
        for (row, shade) in [(2, 69), (3, 178)] {
            for x in [4, 5, 6] {
                assert_eq!(cell(x, row).bg, Color::Indexed(shade), "chip in row {row}");
                assert_eq!(cell(x, row).fg, Color::Indexed(16));
            }
            assert_eq!(cell(3, row).bg, Color::Reset);
            assert!(
                cell(47, row)
                    .modifier
                    .contains(ratatui::style::Modifier::DIM)
            );
        }
        let bar = cell(1, 4).bg;
        assert_ne!(bar, Color::Reset, "the bar covers the highlighted row");
        assert_eq!(cell(54, 4).bg, bar);
        assert_eq!(cell(43, 9).fg, Color::Green, "Add Here is green");
        let shade = [69, 178, 71, 167, 175, 140, 80, 209][usize::from(chooser(&app).color)];
        assert_eq!(cell(28, 7).bg, Color::Indexed(shade));
        assert_eq!(cell(37, 7).bg, Color::Indexed(shade));
        assert_eq!(cell(38, 7).bg, Color::Reset);
        assert_eq!(cell(0, 0).fg, crate::ui::ACCENT_BLUE);
    }

    /// Twelve groups of one tab each, `g1` to `g12`, and `z` to add to one.
    fn twelve_groups() -> AppState {
        let groups: String = (1..=12).map(|n| format!("g{n}:t{n} ")).collect();
        let mut app = session(&format!("{groups} z"), "z");
        app.open_group_chooser(vec![id(&app, "z")], None);
        app
    }

    /// C2: the list gives up rows first and scrolls with **+ New Group** in
    /// it; the smallest window keeps two rows, the field and the buttons.
    #[test]
    fn the_dialog_shrinks_with_the_window() {
        let mut app = twelve_groups();
        let rows = dialog_rows(&mut app, AREA);
        assert_eq!(rows.len(), 13 + 9, "all of it fits");
        let listed = |rows: &[String]| {
            let mut names = Vec::new();
            for row in &rows[1..] {
                if let Some(name) = row.split_whitespace().find(|word| word.starts_with('g')) {
                    names.push(name.to_owned());
                }
            }
            names
        };

        let medium = Rect::new(0, 0, 60, 17);
        let rows = dialog_rows(&mut app, medium);
        assert_eq!((rows.len(), rows[0].chars().count()), (15, 56));
        assert_eq!(listed(&rows), ["g1", "g2", "g3", "g4", "g5", "g6"]);
        assert!(rows[2].starts_with("│ >  g1 "), "{}", rows[2]);
        assert!(rows[9].starts_with("│ Name [____"));
        assert!(rows[10].contains("Gets a random color:  New Group "));
        assert!(rows[12].starts_with("│[Cancel]") && rows[12].ends_with("[Add Here]  │"));
        for _ in 0..12 {
            key(&mut app, KeyCode::Down);
        }
        let rows = dialog_rows(&mut app, medium);
        assert_eq!(listed(&rows), ["g8", "g9", "g10", "g11", "g12"]);
        assert!(rows[7].starts_with("│ > + New Group "), "{}", rows[7]);

        let smallest = Rect::new(0, 0, 40, 8);
        let rows = dialog_rows(&mut app, smallest);
        assert_eq!(
            rows,
            [
                "┌ Add z to a group ────────────────┐",
                "│    g12                    1 tab  │",
                "│ > + New Group                    │",
                "│ Name [_________________________] │",
                "│[Cancel]              [Add Here]  │",
                "└ Enter to add · Esc to cancel ────┘",
            ]
        );
        // Without its color line, an error is on the border.
        key(&mut app, KeyCode::Enter);
        let rows = dialog_rows(&mut app, smallest);
        assert_eq!(rows[5], "└ Name the group. ─────────────────┘");
    }

    /// C2: long and wide names are clipped, never drawn over the borders.
    #[test]
    fn long_names_are_clipped() {
        let wide = "界".repeat(12);
        let name = "n".repeat(80);
        let mut app = session(&format!("{wide}:a {name}"), &name);
        app.open_group_chooser(vec![id(&app, &name)], None);
        for area in [AREA, Rect::new(0, 0, 40, 12)] {
            let (buffer, layout, _) = draw(&mut app, area);
            let overlay = layout.overlay.unwrap();
            for y in overlay.top() + 1..overlay.bottom() - 1 {
                assert_eq!(buffer[(overlay.x, y)].symbol(), "│");
                assert_eq!(buffer[(overlay.right() - 1, y)].symbol(), "│");
            }
            let rows = dialog_rows(&mut app, area);
            assert!(rows[0].contains("n… to a group ─") || rows[0].contains("n… to a group ┐"));
            assert!(rows.iter().any(|row| row.ends_with(" 1 tab  │")));
        }
        key(&mut app, KeyCode::Down);
        text(&mut app, &"x".repeat(40));
        text(&mut app, "end");
        let rows = dialog_rows(&mut app, AREA);
        assert!(
            rows[5].contains("xxxend_] "),
            "the end is shown: {}",
            rows[5]
        );
        key(&mut app, KeyCode::Enter);
        let rows = dialog_rows(&mut app, AREA);
        assert!(
            rows[6].contains("│      Use at most 24 cells."),
            "{}",
            rows[6]
        );
        // The longest error needs the whole width.
        let name = "y".repeat(24);
        let mut app = session(&format!("{name}:a b"), "b");
        app.open_group_chooser(vec![id(&app, "b")], None);
        key(&mut app, KeyCode::Down);
        text(&mut app, &name);
        key(&mut app, KeyCode::Enter);
        let rows = dialog_rows(&mut app, AREA);
        assert_eq!(rows[6], format!("│A group named {name} already exists.│"));
    }

    /// C3: the arrows move the highlight while text goes to the name, which
    /// only **+ New Group** takes; Tab walks the three stops.
    #[test]
    fn the_keyboard_drives_the_dialog() {
        let mut app = session("Docs:a Build:b c", "c");
        app.focus = Some(Control::Content);
        from_menu(&mut app, Command::AddTabToGroup);
        assert_eq!(highlighted(&app), "Docs");
        text(&mut app, "ignored");
        key(&mut app, KeyCode::Backspace);
        assert_eq!(chooser(&app).name, "");
        assert_eq!(draw(&mut app, AREA).2, (0, 0), "no caret on a group");
        key(&mut app, KeyCode::Up);
        assert_eq!(highlighted(&app), "Docs");
        key(&mut app, KeyCode::Down);
        assert_eq!(highlighted(&app), "Build");
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Down);
        assert_eq!(highlighted(&app), "+ New Group");
        text(&mut app, "My notesX");
        key(&mut app, KeyCode::Backspace);
        assert_eq!(chooser(&app).name, "My notes");
        key(&mut app, KeyCode::Up);
        text(&mut app, "ignored");
        assert_eq!(highlighted(&app), "Build");
        assert_eq!(chooser(&app).name, "My notes", "kept");
        key(&mut app, KeyCode::Down);

        for (code, focus) in [
            (KeyCode::Tab, Control::PathCancel),
            (KeyCode::Tab, Control::GroupAdd),
            (KeyCode::Tab, Control::GroupList),
            (KeyCode::BackTab, Control::GroupAdd),
            (KeyCode::BackTab, Control::PathCancel),
        ] {
            key(&mut app, code);
            assert_eq!(app.focus, Some(focus));
        }
        text(&mut app, "ignored");
        assert_eq!(chooser(&app).name, "My notes", "the list has no focus");
        assert!(key(&mut app, KeyCode::Enter).is_none(), "Cancel is focused");
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        // Enter adds from the list and from Add Here; Escape changes nothing.
        for stops in [0, 2] {
            app.add_tab_to_group();
            for _ in 0..stops {
                key(&mut app, KeyCode::Tab);
            }
            let (tabs, to, _) = placed(key(&mut app, KeyCode::Enter));
            assert_eq!(tabs, [(id(&app, "c"), Placement::Ungrouped)]);
            assert_eq!(to, PlaceTo::Group(group(&app, "Docs")));
            app.modal = None;
        }
        app.add_tab_to_group();
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert!(app.modal.is_none());
    }

    /// C4: click and double-click in the list, click in the field, the wheel,
    /// the buttons, and a click outside.
    #[test]
    fn the_mouse_drives_the_dialog() {
        let mut app = session("Docs:a Build:b c", "c");
        app.add_tab_to_group();
        let build = Control::GroupRow(group(&app, "Build"));
        assert!(
            click_on(&mut app, build).is_none(),
            "a click only highlights"
        );
        assert_eq!(highlighted(&app), "Build");
        let docs = Control::GroupRow(group(&app, "Docs"));
        assert!(click_on(&mut app, docs).is_none(), "not a double-click");
        assert!(click_on(&mut app, build).is_none());
        let (_, to, _) = placed(click_on(&mut app, build));
        assert_eq!(to, PlaceTo::Group(group(&app, "Build")));

        app.modal = None;
        app.add_tab_to_group();
        assert!(click_on(&mut app, build).is_none());
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Up);
        assert!(
            click_on(&mut app, build).is_none(),
            "a key ends the sequence"
        );
        assert!(click_on(&mut app, Control::GroupName).is_none());
        assert_eq!(highlighted(&app), "+ New Group");
        text(&mut app, "Notes");
        key(&mut app, KeyCode::Tab);
        click_on(&mut app, docs);
        assert_eq!(app.focus, Some(Control::GroupList));
        click_on(&mut app, Control::GroupNew);
        assert!(
            click_on(&mut app, Control::GroupNew).is_none(),
            "adds nothing"
        );
        text(&mut app, "!");
        let (_, to, _) = placed(click_on(&mut app, Control::GroupAdd));
        assert!(matches!(to, PlaceTo::NewGroup { name, .. } if name == "Notes!"));

        let mut app = twelve_groups();
        let area = layout(&mut app, AREA)
            .target_area(Control::GroupList)
            .unwrap();
        for (kind, name) in [
            (MouseEventKind::ScrollDown, "g4"),
            (MouseEventKind::ScrollUp, "g1"),
        ] {
            let mouse = MouseEvent {
                kind,
                column: area.x,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            };
            let layout = layout(&mut app, AREA);
            app.input(Input::Pointer(mouse), &layout);
            assert_eq!(highlighted(&app), name);
        }
        for close in [Control::PathCancel, Control::PaneOutside] {
            app.add_tab_to_group();
            let intent = match close {
                Control::PaneOutside => click(&mut app, 0, 0),
                control => click_on(&mut app, control),
            };
            assert!(intent.is_none() && app.modal.is_none(), "{close:?}");
        }
    }

    /// C5, C7: a new group is asked for with the trimmed name and a color no
    /// other group has. Only one request is under way at a time, and its
    /// answer closes the dialog where it was opened.
    #[test]
    fn adding_waits_for_the_answer() {
        let mut app = session("A:a B:b C:c D:d E:e F:f G:g h", "h");
        app.add_tab_to_group();
        assert_eq!(chooser(&app).color, 7, "the free one");
        key(&mut app, KeyCode::PageDown);
        text(&mut app, "  Notes ");
        let (tabs, to, gate) = placed(key(&mut app, KeyCode::Enter));
        let gate = gate.unwrap();
        assert_eq!(tabs, [(id(&app, "h"), Placement::Ungrouped)]);
        let name = "Notes".to_owned();
        assert_eq!(to, PlaceTo::NewGroup { name, color: 7 });

        assert!(key(&mut app, KeyCode::Enter).is_none());
        assert!(click_on(&mut app, Control::GroupAdd).is_none());
        app.focus = Some(Control::GroupList);
        text(&mut app, "more");
        key(&mut app, KeyCode::Up);
        assert_eq!(chooser(&app).name, "  Notes ");
        assert_eq!(highlighted(&app), "+ New Group");
        // The new group can arrive before the answer.
        update(&mut app, "A:a B:b C:c D:d E:e F:f G:g Notes:h");
        assert_eq!(chooser(&app).rows.len(), 7);
        app.event(Event::Placed(Arc::default(), Ok(())));
        assert!(app.modal.is_some(), "another dialog's answer");
        app.event(Event::Placed(gate, Ok(())));
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        // Escape dismisses a request that the editor has not taken up; later
        // it has to wait for the answer.
        for admitted in [false, true] {
            app.add_tab_to_group();
            let (_, _, gate) = placed(key(&mut app, KeyCode::Enter));
            let gate = gate.unwrap();
            if admitted {
                assert!(gate.admit());
            }
            key(&mut app, KeyCode::Esc);
            assert_eq!(app.modal.is_some(), admitted);
            assert!(!gate.admit(), "decided");
            app.event(Event::Placed(gate, Ok(())));
            assert!(app.modal.is_none());
        }

        // Opened over another dialog, it returns there.
        for cancel in [false, true] {
            let tab = id(&app, "h");
            let close = Control::TabsButton(tabs::Button::Close);
            tabs::tests::open_on(&mut app, tab);
            let back = (app.modal.clone().unwrap(), Some(close));
            app.opener = Some(Control::Tabs);
            app.open_group_chooser(vec![tab], Some(back));
            if cancel {
                key(&mut app, KeyCode::Esc);
            } else {
                let (_, _, gate) = placed(key(&mut app, KeyCode::Enter));
                app.event(Event::Placed(gate.unwrap(), Ok(())));
            }
            assert_eq!(tabs::tests::current(&app), Some(tabs::Row::Tab(tab)));
            assert_eq!(app.focus, Some(close));
            assert_eq!(app.opener, Some(Control::Tabs));
        }
    }

    /// C5: a group that already holds every target is not offered.
    #[test]
    fn a_group_that_holds_the_tabs_is_not_listed() {
        let mut app = session("Docs:a Docs:b Text:c", "a");
        app.add_tab_to_group();
        assert_eq!(chooser(&app).rows, [group(&app, "Text")]);
        let (tabs, to, _) = placed(key(&mut app, KeyCode::Enter));
        assert_eq!(tabs[0].1, Placement::Group(group(&app, "Docs")));
        assert_eq!(to, PlaceTo::Group(group(&app, "Text")));
        app.modal = None;
        app.open_group_chooser(vec![id(&app, "a"), id(&app, "c")], None);
        assert_eq!(chooser(&app).rows.len(), 2, "neither holds both");
        app.modal = None;
        app.open_group_chooser(vec![id(&app, "a"), id(&app, "b")], None);
        assert_eq!(highlighted(&app), "Text");
        // With no other group, the new one is highlighted at once.
        let mut app = session("Docs:a", "a");
        app.add_tab_to_group();
        assert_eq!(highlighted(&app), "+ New Group");
        text(&mut app, "x");
        assert_eq!(chooser(&app).name, "x");
    }

    /// C6: a refused name is explained under the field and kept, whether this
    /// window or the registry refuses it. Editing brings the color line back.
    #[test]
    fn a_refused_name_is_explained() {
        let control = "a\u{7}";
        for (name, error) in [
            ("", "Name the group."),
            ("   ", "Name the group."),
            ("1234567890123456789012345", "Use at most 24 cells."),
            (control, "Use printable characters."),
            ("pinned", "Pinned is reserved."),
            ("DOCS", "A group named Docs already exists."),
        ] {
            let mut app = session("Docs:a b", "b");
            app.add_tab_to_group();
            key(&mut app, KeyCode::Down);
            app.apply_field_edit(FieldEdit::Text(name.into()));
            let line = |app: &mut AppState| dialog_rows(app, AREA)[6].clone();
            assert!(line(&mut app).contains("Gets a random color:"));
            key(&mut app, KeyCode::Tab);
            key(&mut app, KeyCode::Tab);
            assert!(key(&mut app, KeyCode::Enter).is_none());
            assert_eq!(chooser(&app).name, name);
            let shown = line(&mut app);
            assert!(shown.starts_with(&format!("│      {error} ")), "{shown}");
            assert_eq!(app.focus, Some(Control::GroupList), "ready to edit");
            let (buffer, layout, _) = draw(&mut app, AREA);
            let overlay = layout.overlay.unwrap();
            assert_eq!(buffer[(overlay.x + 7, overlay.y + 6)].fg, Color::Red);
            text(&mut app, "x");
            assert!(line(&mut app).contains("Gets a random color:"));
        }

        let mut app = session("Docs:a b", "b");
        app.add_tab_to_group();
        key(&mut app, KeyCode::Down);
        text(&mut app, "Text");
        let (_, _, gate) = placed(key(&mut app, KeyCode::Enter));
        let taken = "A group named Text already exists.";
        let refusal = PlacementError::Name(NameError::Taken("Text".into()));
        app.event(Event::Placed(
            gate.unwrap(),
            Err(NotPlaced::Refused(refusal)),
        ));
        assert!(dialog_rows(&mut app, AREA)[6].contains(taken));
        update(&mut app, "Docs:a Text:c b");
        assert_eq!(highlighted(&app), "+ New Group");
        assert!(
            dialog_rows(&mut app, AREA)[7].contains(taken),
            "still shown"
        );
        text(&mut app, "s");
        let (_, to, _) = placed(key(&mut app, KeyCode::Enter));
        assert!(matches!(to, PlaceTo::NewGroup { name, .. } if name == "Texts"));
    }

    /// C8: the list, the highlight and the title follow the session.
    #[test]
    fn the_dialog_follows_the_session() {
        let mut app = session("A:a B:b C:c d e f", "d");
        let targets = ["d", "e", "f"].map(|label| id(&app, label));
        app.open_group_chooser(targets.into(), None);
        key(&mut app, KeyCode::Down);
        assert_eq!(highlighted(&app), "B");
        // Another group first: the highlight stays on its group.
        update(&mut app, "Z:z A:a B:b C:c d e f");
        assert_eq!(highlighted(&app), "B");
        // Renamed, it keeps its ID and so its row.
        let mut screen = app.screen.clone();
        let mut groups = screen.groups.to_vec();
        groups[2].name = "Bee".into();
        screen.groups = groups.into();
        app.update(screen, false);
        assert_eq!(highlighted(&app), "Bee");
        assert!(dialog_rows(&mut app, AREA)[4].starts_with("│ >  Bee "));
        // Deleted: the row that took its place, and after the last group the
        // new one.
        update(&mut app, "Z:z A:a C:c d e f");
        assert_eq!(highlighted(&app), "C");
        update(&mut app, "Z:z A:a d e f");
        assert_eq!(highlighted(&app), "+ New Group");
        update(&mut app, "Z:z A:a B:b d e f");
        assert_eq!(highlighted(&app), "+ New Group");

        // Closed, moved away or pinned: the tab leaves the targets.
        let title = |app: &mut AppState| dialog_rows(app, AREA)[0].clone();
        assert!(title(&mut app).starts_with("┌ Add 3 tabs to a group ─"));
        update(&mut app, "Z:z A:a B:b d e");
        assert!(title(&mut app).starts_with("┌ Add 2 tabs to a group ─"));
        update(&mut app, "*e Z:z A:a B:b d");
        assert!(title(&mut app).starts_with("┌ Add d to a group ─"));
        // Grouped elsewhere, it stays a target, but not for that group.
        update(&mut app, "*e Z:z A:a B:b B:d");
        assert_eq!(chooser(&app).rows.len(), 2);
        let (tabs, ..) = {
            key(&mut app, KeyCode::Up);
            placed(key(&mut app, KeyCode::Enter))
        };
        assert_eq!(tabs, [(id(&app, "d"), Placement::Group(group(&app, "B")))]);

        for gone in ["Z:z", "*d Z:z"] {
            let mut app = session("Z:z d", "d");
            app.add_tab_to_group();
            update(&mut app, gone);
            assert!(app.modal.is_none());
            assert_eq!(app.focus, Some(Control::Content));
            assert_eq!(app.status.text(), "Tabs changed in another window.");
            update(&mut app, gone);
            assert_eq!(app.status.text(), "Tabs changed in another window.");
        }
    }

    /// C8: a group that was deleted under the request is reported in the
    /// dialog, which then lists the groups there are.
    #[test]
    fn a_deleted_group_is_reported_in_the_dialog() {
        let mut app = session("A:a B:b c", "c");
        app.add_tab_to_group();
        let (_, _, gate) = placed(key(&mut app, KeyCode::Enter));
        update(&mut app, "B:b c");
        assert_eq!(chooser(&app).rows.len(), 2, "answered first");
        let gone = "That group no longer exists. Choose again.";
        let refusal = NotPlaced::Refused(PlacementError::TargetGone);
        app.event(Event::Placed(gate.unwrap(), Err(refusal)));
        assert_eq!(highlighted(&app), "B");
        let rows = dialog_rows(&mut app, AREA);
        assert!(
            rows[6].starts_with(&format!("│      {gone}")),
            "{}",
            rows[6]
        );
        // Another choice clears it.
        key(&mut app, KeyCode::Down);
        assert!(dialog_rows(&mut app, AREA)[6].contains("Gets a random color:"));
    }

    /// A click in the name field chooses a new group. The second click of a
    /// double-click does not add to it, also when it is a cell off.
    #[test]
    fn a_double_click_on_the_name_presses_no_button() {
        let start = || {
            let mut app = session("A:a B:b c", "c");
            app.add_tab_to_group();
            assert!(click_on(&mut app, Control::GroupName).is_none());
            text(&mut app, "Notes");
            let above = Control::GroupRow(group(&app, "A"));
            assert!(click_on(&mut app, above).is_none());
            app.forget_click();
            app
        };
        let none = |_: &mut AppState, intent: Option<Intent>| assert!(intent.is_none());
        let spared = spared_buttons(Rect::new(0, 0, 40, 8), start, none);
        assert!(spared.contains(&(Control::GroupName, Control::GroupAdd)));
    }

    /// C8: the second click of a double-click on **Add Here** does not choose
    /// the group that is highlighted in place of a deleted one. A later click
    /// does.
    #[test]
    fn a_double_click_adds_only_to_the_group_it_was_on() {
        let mut app = session("A:a B:b c", "c");
        app.add_tab_to_group();
        let deleted = group(&app, "A");
        let (_, to, gate) = placed(click_on(&mut app, Control::GroupAdd));
        assert_eq!(to, PlaceTo::Group(deleted));
        // The dialog keeps its size and the button its place.
        update(&mut app, "B:b C:a c");
        let refusal = NotPlaced::Refused(PlacementError::TargetGone);
        app.event(Event::Placed(gate.unwrap(), Err(refusal)));
        assert_eq!(highlighted(&app), "B");
        for _ in 0..2 {
            assert!(click_on(&mut app, Control::GroupAdd).is_none());
        }
        age_last_click(&mut app, crate::input::CLICK_INTERVAL * 2);
        let (_, to, _) = placed(click_on(&mut app, Control::GroupAdd));
        assert_eq!(to, PlaceTo::Group(group(&app, "B")));
    }

    /// Pasted text goes into the name. Enter waits for the paste, and holds
    /// the highlight where it was until then.
    #[test]
    fn a_paste_fills_the_name() {
        let mut app = session("A:a b", "b");
        app.add_tab_to_group();
        let mut spool = crate::spool::Spool::temporary();
        spool.append(b"Notes").unwrap();
        let spool = Arc::new(spool);
        let paste = |app: &mut AppState| {
            let layout = layout(app, AREA);
            app.input(Input::Paste(spool.clone()), &layout)
        };
        assert!(paste(&mut app).is_none(), "a group row takes no text");
        key(&mut app, KeyCode::Down);
        let Some(Intent::Editor(Action::FieldPaste(_, generation))) = paste(&mut app) else {
            panic!("the name takes the paste");
        };
        text(&mut app, "!");
        assert!(key(&mut app, KeyCode::Enter).is_none(), "waits");
        key(&mut app, KeyCode::Up);
        assert_eq!(highlighted(&app), "+ New Group");
        app.event(Event::FieldPaste(generation, Ok("Notes".into())));
        assert_eq!(chooser(&app).name, "Notes!");
        let layout = layout(&mut app, AREA);
        let (_, to, _) = placed(app.tick(Duration::ZERO, &layout));
        assert!(matches!(to, PlaceTo::NewGroup { name, .. } if name == "Notes!"));
    }

    /// The tabs a Close Tabs command would close, in order, by label.
    fn beside(tabs: &str, active: &str, command: Command) -> String {
        let mut app = session(tabs, active);
        let Some(Intent::Editor(Action::GuardInSection(first, ..))) =
            from_binding(&mut app, command)
        else {
            return String::new();
        };
        let batch = app.tab_close.as_ref().unwrap();
        let ids = [first].into_iter().chain(batch.remaining.iter().copied());
        let labels: Vec<_> = ids
            .map(|id| {
                let mut tabs = app.screen.tabs.iter();
                tabs.find(|tab| tab.id == id).unwrap().label.to_string()
            })
            .collect();
        assert_eq!((batch.position, batch.total), (1, labels.len()));
        labels.join(" ")
    }

    /// C10: only tabs of the target's own section are closed, in display
    /// order. Comparison tabs count as ungrouped.
    #[test]
    fn closing_beside_a_tab_stays_in_its_section() {
        let tabs = "*p *q A:a A:b A:c A:d B:e B:f g ~h i j k";
        for (active, left, right) in [
            ("a", "", "b c d"),
            ("b", "a", "c d"),
            ("d", "a b c", ""),
            ("e", "", "f"),
            ("g", "", "h i j k"),
            ("h", "g", "i j k"),
            ("j", "g h i", "k"),
            ("p", "", ""),
            ("q", "", ""),
        ] {
            assert_eq!(
                beside(tabs, active, Command::CloseTabsToLeft),
                left,
                "{active}"
            );
            assert_eq!(
                beside(tabs, active, Command::CloseTabsToRight),
                right,
                "{active}"
            );
        }
    }

    /// C11: a batch from the editor counts what it closed, skips what moved,
    /// and stops in the editor.
    #[test]
    fn a_section_batch_ends_in_the_editor() {
        let start = || {
            let mut app = session("a b c d", "a");
            let intent = from_menu(&mut app, Command::CloseTabsToRight);
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::GuardInSection(
                    TabId(2),
                    Placement::Ungrouped,
                    Some(TabId(1))
                )))
            ));
            app.expect_guard_for(1, After::Close(TabId(2)));
            app
        };
        // `b` closes, `c` is skipped, `d` closes.
        let mut app = start();
        let steps = app.event(Event::Guard(1, After::Close(TabId(2)), false));
        let Some(Intent::Sequence(steps)) = steps else {
            panic!("the next tab follows: {steps:?}");
        };
        assert!(matches!(
            steps[..],
            [
                Intent::Editor(Action::RemoveTab(TabId(2))),
                Intent::Editor(Action::GuardInSection(TabId(3), Placement::Ungrouped, _)),
            ]
        ));
        update(&mut app, "a c d");
        app.expect_guard_for(2, After::Close(TabId(3)));
        assert!(matches!(
            app.event(Event::CloseSkipped(2, TabId(3))),
            Some(Intent::Editor(Action::GuardInSection(TabId(4), ..)))
        ));
        app.expect_guard_for(3, After::Close(TabId(4)));
        assert!(matches!(
            app.event(Event::Guard(3, After::Close(TabId(4)), false)),
            Some(Intent::Editor(Action::RemoveTab(TabId(4))))
        ));
        assert_ne!(app.status.text(), "Closed 2 tabs", "not yet");
        update(&mut app, "a c");
        assert_eq!(app.status.text(), "Closed 2 tabs");
        update(&mut app, "a c");
        assert_eq!(app.status.text(), "Closed 2 tabs", "kept over a new screen");
        assert!(app.modal.is_none() && app.tab_close.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        // The last tab moved between its check and its removal.
        let mut app = session("a b", "a");
        from_menu(&mut app, Command::CloseTabsToRight);
        app.expect_guard_for(1, After::Close(TabId(2)));
        app.event(Event::Guard(1, After::Close(TabId(2)), false));
        app.event(Event::RemoveSkipped(TabId(2), true));
        assert!(app.tab_close.is_none());
        assert_eq!(app.status.text(), TABS_CHANGED);

        // Cancel at the prompt, a failed save and a failed removal all end in
        // the editor, and never in the Tabs pane.
        let mut app = start();
        app.event(Event::Guard(1, After::Close(TabId(2)), true));
        let (buffer, ..) = draw(&mut app, AREA);
        let drawn: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(drawn.contains("Close 1 of 3 — b"));
        assert!(matches!(
            key(&mut app, KeyCode::Esc),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(app.modal.is_none() && app.tab_close.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        let mut app = start();
        app.event(Event::Guard(1, After::Close(TabId(2)), true));
        app.expect_guard_for(2, After::Close(TabId(2)));
        app.event(Event::Saved(
            TabId(2),
            SaveResult::Failed,
            "disk full".into(),
        ));
        assert!(matches!(app.modal, Some(Modal::SaveError(_))));
        key(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none() && app.tab_close.is_none());

        let mut app = session("a b", "a");
        from_menu(&mut app, Command::CloseTabsToRight);
        app.expect_guard_for(1, After::Close(TabId(2)));
        app.event(Event::Guard(1, After::Close(TabId(2)), false));
        app.event(Event::RemoveFailed(TabId(2), "disk full".into()));
        assert!(matches!(app.modal, Some(Modal::Details(..))));
        key(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none() && app.tab_close.is_none());
    }

    /// Stage 08: a batch goes on without the tabs that another window keeps, and
    /// names them at its end, up to three of them.
    #[test]
    fn a_batch_names_the_tabs_that_another_window_keeps() {
        // Close the tabs right of `a`, of which another window keeps `kept`.
        let close = |tabs: &str, kept: &str, meanwhile: fn(&mut AppState)| {
            let mut app = session(tabs, "a");
            app.screen.message = "Ready".into();
            from_menu(&mut app, Command::CloseTabsToRight);
            let names: Vec<_> = tabs.split(' ').collect();
            for (index, name) in names.iter().enumerate().skip(1) {
                let tab = TabId(index as u64 + 1);
                app.expect_guard_for(tab.0, After::Close(tab));
                app.event(Event::Guard(tab.0, After::Close(tab), false));
                if name == names.last().unwrap() {
                    meanwhile(&mut app);
                }
                if kept.contains(name) {
                    app.event(Event::RemoveKept {
                        tab,
                        name: name.to_string(),
                        reason: "why".into(),
                    });
                }
            }
            let left = names[1..].iter().filter(|name| kept.contains(**name));
            let left: Vec<_> = ["a"].iter().chain(left).copied().collect();
            // The screen keeps the numbers of the tabs that are left.
            let mut screen = app.screen.clone();
            screen.tabs = screen
                .tabs
                .iter()
                .filter(|tab| left.contains(&&*tab.label))
                .cloned()
                .collect();
            app.update(screen, false);
            app
        };
        for (tabs, kept, count, expected) in [
            (
                "a b c",
                "b",
                "Closed 1 tab",
                "Another window keeps b open. Save or close it in that window.",
            ),
            (
                "a b c d e",
                "bde",
                "Closed 1 tab",
                "Another window keeps 3 tabs open: b, d, e. Save or close them in that window.",
            ),
            (
                "a b c d e f",
                "bcdef",
                "Ready",
                "Another window keeps 5 tabs open: b, c, d and 2 more. \
                 Save or close them in that window.",
            ),
        ] {
            let mut app = close(tabs, kept, |_| {});
            let Some(Modal::Details(text, None)) = &app.modal else {
                panic!("no alert: {:?}", app.modal);
            };
            assert_eq!(text, expected);
            assert_eq!(app.status.text(), count);
            assert!(app.tab_close.is_none());
            key(&mut app, KeyCode::Esc);
            assert!(app.modal.is_none());
            assert_eq!(app.focus, Some(Control::Content));
        }

        // What the user has begun before the last answer goes on, be the last
        // tab one that is kept or not. The status row tells it then.
        const ONE: &str = "Another window keeps b open. Save or close it in that window.";
        const BOTH: &str =
            "Another window keeps 2 tabs open: b, c. Save or close them in that window.";
        let last = ONE.replace(" b ", " c ");
        for (tabs, kept, told) in [
            ("a b", "b", ONE),
            ("a b c", "b", ONE),
            ("a b c", "c", &last),
            ("a b c", "bc", BOTH),
        ] {
            let quit: fn(&mut AppState) = |app| app.expect_guard_for(9, After::Quit);
            let close_session: fn(&mut AppState) = |app| app.expect_guard(9);
            for begin in [quit, close_session] {
                let app = close(tabs, kept, begin);
                assert!(app.modal.is_none() && app.tab_close.is_none());
                assert_eq!(app.guard_request, Some(9));
                assert_eq!(app.status.text(), told);
            }

            let app = close(tabs, kept, |app| {
                assert!(app.open_remote(picker::Mode::Open).is_none());
                app.edit_field(FieldEdit::Text("mine".into()));
            });
            assert!(
                matches!(&app.modal, Some(Modal::OpenRemote(dialog)) if dialog.address.text == "mine")
            );
            assert!(app.tab_close.is_none());
            assert_eq!(app.status.text(), told);

            let app = close(tabs, kept, |app| app.help = true);
            assert!(app.help && app.modal.is_none() && app.tab_close.is_none());
            assert_eq!(app.status.text(), told);
        }
        for (kept, told) in [("b", ONE), ("bc", BOTH)] {
            let app = close("a b c", kept, |app| {
                key(app, KeyCode::F(1));
                assert!(app.help);
                key(app, KeyCode::Esc);
            });
            assert!(!app.help && app.modal.is_none() && app.tab_close.is_none());
            assert_eq!(app.status.text(), told);

            let app = close("a b c", kept, |app| {
                from_menu(app, Command::CloseTabsToRight);
            });
            assert!(app.modal.is_none());
            assert_eq!(app.status.text(), told);
            assert_eq!(app.tab_close.map(|batch| batch.position), Some(1));
        }

        // Close Tab once more before the answer: both answers name one tab.
        let mut app = close("a b", "b", |app| {
            app.expect_guard_for(9, After::Close(TabId(2)));
        });
        app.event(Event::Guard(9, After::Close(TabId(2)), false));
        app.event(Event::RemoveKept {
            tab: TabId(2),
            name: "b".into(),
            reason: "why".into(),
        });
        assert!(app.modal.is_none() && app.guard_request.is_none());
        assert_eq!(app.status.text(), ONE);
    }

    /// Other unsaved edits have come back to a tab that is being closed. The user is
    /// asked once more, or hears that the tab is still open when they do something else.
    #[test]
    fn a_tab_with_other_edits_does_not_stay_open_in_silence() {
        for is_busy in [false, true] {
            let mut app = session("a b", "a");
            app.screen.message = "Ready".into();
            if is_busy {
                app.modal = Some(Modal::Details("news".into(), None));
            }
            let next = app.event(Event::AskAgain(TabId(2)));
            if is_busy {
                assert!(next.is_none());
                assert_eq!(
                    app.status.text(),
                    "b is still open: other unsaved edits to it have come back"
                );
            } else {
                let Some(Intent::Editor(Action::Guard(After::Close(tab)))) = next else {
                    panic!("not asked");
                };
                assert_eq!(tab, TabId(2));
            }
        }
    }

    /// Close Tab in the Actions menu does nothing while no tab is shown. A later
    /// Cancel does not go back to the menu then.
    #[test]
    fn a_close_without_a_tab_has_no_way_back_to_the_menu() {
        let mut app = session("Docs:a Docs:b", "");
        assert!(from_menu(&mut app, Command::CloseTab).is_none());
        app.expect_guard_for(5, After::Quit);
        app.event(Event::Guard(5, After::Quit, true));
        assert!(matches!(app.modal, Some(Modal::Confirm(..))));
        key(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// A batch that stops at a question or an error still says which tabs it has
    /// left to another window.
    #[test]
    fn a_stopped_batch_names_the_tabs_that_another_window_keeps() {
        const OLD: &str = "Changed on disk; local edits preserved";
        let stops: [fn(&mut AppState) -> bool; 3] = [
            |app| {
                key(app, KeyCode::Esc);
                app.modal.is_none()
            },
            |app| {
                app.event(Event::Saved(TabId(3), SaveResult::Failed, "why".into()));
                matches!(&app.modal, Some(Modal::SaveError(text)) if text == "c: why")
            },
            |app| {
                app.event(Event::Failure("why".into()));
                matches!(&app.modal, Some(Modal::Details(text, None)) if text == "why")
            },
        ];
        for (stop, shown) in stops
            .into_iter()
            .flat_map(|stop| [(stop, false), (stop, true)])
        {
            let mut app = session("a b c d", "a");
            let mut screen = app.screen.clone();
            screen.message = OLD.into();
            app.update(screen.clone(), false);
            from_menu(&mut app, Command::CloseTabsToRight);
            for (tab, modified) in [(TabId(2), false), (TabId(3), true)] {
                app.expect_guard_for(tab.0, After::Close(tab));
                app.event(Event::Guard(tab.0, After::Close(tab), modified));
            }
            app.event(Event::RemoveKept {
                tab: TabId(2),
                name: "b".into(),
                reason: "why".into(),
            });
            assert!(matches!(app.modal, Some(Modal::Confirm(..))));
            assert!(stop(&mut app), "{:?}", app.modal);
            assert!(app.guard_request.is_none() && app.tab_close.is_none());
            let told = "Another window keeps b open. Save or close it in that window.";
            assert_eq!(app.status.text(), told);
            // The next screen tells the failure too when it is one of the shown
            // tab. That tab can also come back to what it told before.
            if shown && app.modal.is_some() {
                screen.message = "why".into();
            } else {
                screen.report_routine("Scratch checkpoint retained");
                app.update(screen.clone(), false);
                screen.message = OLD.into();
            }
            app.update(screen, false);
            assert_eq!(app.status.text(), told);
        }
    }
}
