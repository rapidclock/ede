//! The context menu of a tab, a group or the checked tabs: a right-click in
//! the tab strip or the Tabs pane, Shift+F10 in the pane, and
//! `tab_context_menu` for the active tab.
//!
//! A [`Menu`] acts on what it was opened for, which need not be the active
//! tab. What applies to that is decided by the rules of the pane's buttons,
//! and a menu in the pane runs the button itself. `ui::tab_menu` places and
//! draws the menu.

use super::{
    tabs::{Button, Row, Target},
    *,
};
use crate::recovery::{
    Id,
    catalog::registry::{PlaceTo, Section},
};

/// An action of the menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Item {
    /// **Collapse Group** or **Expand Group**, for a chip.
    Toggle,
    /// What the button of the Tabs pane does.
    Button(Button),
    /// **Close Tabs to the Left** of the menu's tab, in its section.
    CloseToLeft,
    /// **Close Tabs to the Right** of the menu's tab, in its section.
    CloseToRight,
}

/// Where the menu goes: below this, or above it when there is no room below.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Anchor {
    /// The mouse, by column and row.
    Pointer(u16, u16),
    /// A heading in the strip, or a row of the pane.
    Control(Control),
}

/// Where the menu was opened, which decides its target.
#[derive(Clone, Debug)]
enum Source {
    /// The editor: a tab or a group in the strip.
    Strip(Row),
    /// The Tabs pane, a [`Modal::Tabs`], which stays visible under the menu.
    /// The target is the one of the pane's buttons.
    Pane(Box<Modal>),
}

/// An open context menu.
#[derive(Clone, Debug)]
pub(crate) struct Menu {
    source: Source,
    pub(crate) anchor: Anchor,
    session: Option<Id>,
    /// The target's tabs and where they were when the menu opened. Empty for
    /// a group and for the pinned tabs, whose menu is for any tab they have.
    placed: Vec<(TabId, Placement)>,
}

impl Menu {
    /// What the menu acts on.
    fn target(&self) -> Option<Target<'_>> {
        match &self.source {
            Source::Strip(row) => Some(Target::Row(*row)),
            Source::Pane(under) => match &**under {
                Modal::Tabs(pane) => pane.target(),
                _ => None,
            },
        }
    }

    /// The dialog that stays visible under the menu.
    pub(crate) fn under(&self) -> Option<&Modal> {
        match &self.source {
            Source::Strip(_) => None,
            Source::Pane(under) => Some(under),
        }
    }

    /// The row that the menu is for, or `None` for the checked tabs.
    pub(crate) fn row(&self) -> Option<Row> {
        match self.target()? {
            Target::Row(row) => Some(row),
            Target::Checked(_) => None,
        }
    }

    /// The tabs that the menu acts on, in display order.
    pub(crate) fn tabs<'a>(&self, screen: &'a Screen) -> Vec<&'a TabSummary> {
        let target = self.target().into_iter();
        target.flat_map(|target| target.tabs(screen)).collect()
    }

    /// The items, exactly those that apply, in the order they are shown.
    pub(crate) fn items(&self, screen: &Screen) -> Vec<Item> {
        let Some(target) = self.target() else {
            return Vec::new();
        };
        let strip = matches!(self.source, Source::Strip(_));
        let row = self.row();
        let mut items = Vec::new();
        if strip && matches!(row, Some(Row::Group(_))) {
            items.push(Item::Toggle);
        }
        let buttons = target.actions(screen).into_iter();
        items.extend(
            buttons
                .filter(|button| match button {
                    Button::Details => false,
                    // Only the pane moves tabs, and one tab there has the
                    // button for it.
                    Button::Move => !strip && !matches!(row, Some(Row::Tab(_))),
                    _ => true,
                })
                .map(Item::Button),
        );
        // Beside a tab in a filtered list are other tabs than in its section.
        let filtered = matches!(self.under(), Some(Modal::Tabs(pane)) if pane.is_filtered());
        if let Some(Row::Tab(tab)) = row
            && !filtered
        {
            let sides = [(true, Item::CloseToLeft), (false, Item::CloseToRight)];
            let offered = sides.into_iter().filter(|(left, _)| {
                groups::beside(screen, tab, *left).is_some_and(|(_, tabs)| !tabs.is_empty())
            });
            items.extend(offered.map(|(_, item)| item));
        }
        items
    }

    /// What the menu was opened for is still there and where it was.
    fn applies(&self, screen: &Screen) -> bool {
        let unmoved = |(id, placement): &(TabId, Placement)| {
            let mut tabs = screen.tabs.iter();
            tabs.any(|tab| tab.id == *id && tab.placement == *placement)
        };
        self.session == screen.session.as_ref().map(|session| session.id)
            && self.placed.iter().all(unmoved)
            && !self.tabs(screen).is_empty()
    }
}

impl AppState {
    /// The dialog on the screen: the open one or, under a context menu, the
    /// Tabs pane or nothing.
    pub(crate) fn surface(&self) -> Option<&Modal> {
        match &self.modal {
            Some(Modal::TabMenu(menu)) => menu.under(),
            modal => modal.as_ref(),
        }
    }

    /// The row whose menu a right-click on `hit` opens. With Multi Select on
    /// that is a checked tab, for all the checked ones.
    pub(super) fn tab_menu_row(&self, hit: Option<Control>) -> Option<Row> {
        if self.help || self.guard_request.is_some() {
            return None;
        }
        match (&self.modal, hit?) {
            (None, Control::Tab(tab) | Control::TabClose(tab)) => Some(Row::Tab(tab)),
            (None, Control::TabGroup(id)) => Some(Row::Group(id)),
            (Some(Modal::Tabs(pane)), Control::TabsRow(row)) => {
                let checked = matches!(row, Row::Tab(tab) if pane.is_checked(tab));
                (checked || !pane.multi_select()).then_some(row)
            }
            _ => None,
        }
    }

    /// A completed right-click on `row`, which [`Self::tab_menu_row`] gave.
    pub(super) fn tab_menu_click(&mut self, row: Row, mouse: &MouseEvent) {
        let anchor = Anchor::Pointer(mouse.column, mouse.row);
        if let Some(Modal::Tabs(pane)) = &mut self.modal {
            // The checked tabs keep their row and the keyboard its own.
            if !pane.multi_select() {
                pane.highlight(row);
            }
            self.open_pane_menu(anchor);
        } else {
            self.open_tab_menu(Source::Strip(row), anchor);
        }
    }

    /// `tab_context_menu` in the Tabs pane: the menu for the target of its
    /// buttons, below the current row.
    pub(super) fn tab_menu_in_pane(&mut self) {
        if let Some(Modal::Tabs(pane)) = &self.modal
            && let Some(row) = pane.current()
            && self.focus == Some(Control::TabList)
        {
            self.open_pane_menu(Anchor::Control(Control::TabsRow(row)));
        }
    }

    fn open_pane_menu(&mut self, anchor: Anchor) {
        if let Some(pane) = self.modal.take_if(|modal| matches!(modal, Modal::Tabs(_))) {
            self.open_tab_menu(Source::Pane(Box::new(pane)), anchor);
        }
    }

    /// `tab_context_menu` in the editor: the active tab's menu, below its
    /// heading, which the strip brings into view. A pinned tab without a
    /// heading has it below the slot that counts it. While another tab is on
    /// its way to the front, the key does nothing: the menu would be about the
    /// tab that is being left.
    pub(super) fn active_tab_menu(&mut self, layout: &LayoutSnapshot) {
        let Some(tab) = self.settled_tab() else {
            return;
        };
        let (row, heading) = (Row::Tab(tab.id), Control::Tab(tab.id));
        // The strip may not be in `layout`, which can be the Actions menu's.
        let shown = LayoutSnapshot::for_app(layout.area, self, layout.generation);
        if tab.placement != Placement::Pinned && !shown.contains(heading) {
            self.tab_strip = None;
        }
        self.open_tab_menu(Source::Strip(row), Anchor::Control(heading));
    }

    fn open_tab_menu(&mut self, source: Source, anchor: Anchor) {
        let mut menu = Menu {
            source,
            anchor,
            session: self.screen.session.as_ref().map(|session| session.id),
            placed: Vec::new(),
        };
        if menu.row().and_then(Row::section).is_none() {
            let tabs = menu.tabs(&self.screen).into_iter();
            menu.placed = tabs.map(|tab| (tab.id, tab.placement)).collect();
        }
        if menu.under().is_none() {
            self.opener = self.focus;
        }
        let first = menu.items(&self.screen).first().copied();
        self.modal = Some(Modal::TabMenu(Box::new(menu)));
        self.focus = first.map(Control::TabMenuItem);
        self.capture = None;
        self.dirty = true;
        if first.is_none() {
            self.close_tab_menu();
        }
    }

    /// Return to the pane or the editor, where the menu was opened.
    fn close_tab_menu(&mut self) {
        let Some(Modal::TabMenu(menu)) = self.modal.take() else {
            return;
        };
        match menu.source {
            Source::Pane(under) => {
                if let Modal::Tabs(pane) = *under {
                    self.show_tabs(pane, Control::TabList);
                }
            }
            Source::Strip(_) => {
                self.focus = self.opener.take().or(Some(Control::Content));
                self.capture = None;
                self.dirty = true;
            }
        }
    }

    /// Follow a new screen. The menu closes when its target is gone or was
    /// placed elsewhere; the pane under it follows in any case.
    pub(super) fn follow_tab_menu(&mut self) {
        let Some(Modal::TabMenu(menu)) = &mut self.modal else {
            return;
        };
        if !menu.applies(&self.screen) {
            self.close_tab_menu();
        } else if let Source::Pane(under) = &mut menu.source
            && let Modal::Tabs(pane) = &mut **under
        {
            pane.follow(&self.screen);
            // The menu for the checked tabs stays below the keyboard's row.
            if let Anchor::Control(Control::TabsRow(_)) = menu.anchor
                && let Some(row) = pane.current()
            {
                menu.anchor = Anchor::Control(Control::TabsRow(row));
            }
        }
    }

    pub(super) fn tab_menu_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        let Some(Modal::TabMenu(menu)) = &self.modal else {
            return None;
        };
        if command == Command::Cancel {
            self.close_tab_menu();
            return None;
        }
        let items = menu.items(&self.screen);
        let last = items.len().checked_sub(1)?;
        let current = |item: &Item| self.focus == Some(Control::TabMenuItem(*item));
        let at = items.iter().position(current).unwrap_or_default();
        let to = match command {
            Command::Move(Movement::Up, _) | Command::FocusPrevious => at + last,
            Command::Move(Movement::Down, _) | Command::FocusNext | Command::Tab => at + 1,
            Command::Move(Movement::Home | Movement::Start, _) => 0,
            Command::Activate | Command::Newline => {
                return self.run_menu_item(*items.get(at)?, layout);
            }
            _ => return None,
        };
        self.focus = Some(Control::TabMenuItem(items[to % items.len()]));
        self.dirty = true;
        None
    }

    /// The mouse while the menu is open. A click runs an item. A click outside
    /// with either button closes the menu and does nothing else.
    pub(super) fn tab_menu_pointer(
        &mut self,
        mouse: &MouseEvent,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        let (MouseEventKind::Down(button) | MouseEventKind::Up(button)) = mouse.kind else {
            return None;
        };
        let at = (mouse.column, mouse.row).into();
        let hit = if layout.overlay?.contains(at) {
            layout.hit(mouse.column, mouse.row)
        } else {
            layout.area.contains(at).then_some(Control::PaneOutside)
        };
        let hit = hit.filter(|hit| match button {
            MouseButton::Left => true,
            MouseButton::Right => *hit == Control::PaneOutside,
            MouseButton::Middle => false,
        });
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            self.pointer_press = self.pointer_press.wrapping_add(1);
            self.capture = hit.map(|control| Capture {
                control,
                generation: layout.generation,
                press: self.pointer_press,
                x: mouse.column,
                y: mouse.row,
                click: false,
            });
            if let Some(Control::TabMenuItem(_)) = hit {
                self.focus = hit;
                self.dirty = true;
            }
            return None;
        }
        let press = self.capture.take()?;
        if press.generation != layout.generation || hit != Some(press.control) {
            return None;
        }
        self.click_completed();
        match press.control {
            Control::TabMenuItem(item) => self.run_menu_item(item, layout),
            _ => {
                self.close_tab_menu();
                None
            }
        }
    }

    /// Close the menu and run one of its items on the menu's target.
    fn run_menu_item(&mut self, item: Item, layout: &LayoutSnapshot) -> Option<Intent> {
        let Some(Modal::TabMenu(menu)) = &self.modal else {
            return None;
        };
        if !menu.items(&self.screen).contains(&item) {
            return None;
        }
        let row = menu.row();
        let tabs = menu.tabs(&self.screen).into_iter();
        let tabs: Vec<_> = tabs.map(|tab| (tab.id, tab.placement)).collect();
        self.close_tab_menu();
        let pane = match &self.modal {
            Some(Modal::Tabs(pane)) => Some(pane.clone()),
            _ => None,
        };
        match (item, row) {
            (Item::Toggle, Some(Row::Group(id))) => self.toggle_group(id, layout),
            (Item::CloseToLeft | Item::CloseToRight, Some(Row::Tab(tab))) => {
                self.close_beside(tab, item == Item::CloseToLeft, pane)
            }
            (Item::Button(button), _) if pane.is_some() => {
                let intent = self.press_tabs_button(button);
                if let Some(Intent::Editor(Action::Guard(_) | Action::GuardInSection(..))) = intent
                    && let Some(batch) = &mut self.tab_close
                {
                    batch.from_menu = true;
                }
                intent
            }
            (Item::Button(button), Some(row)) => self.strip_action(button, row, tabs),
            _ => None,
        }
    }

    /// Do what a button of the pane does, for a tab or a group of the strip.
    /// It returns to the editor, and nothing waits for the answer to a change.
    fn strip_action(
        &mut self,
        button: Button,
        row: Row,
        tabs: Vec<(TabId, Placement)>,
    ) -> Option<Intent> {
        let place = |to| {
            Some(PlacementRequest::Place {
                session: self.screen.session.as_ref()?.id,
                tabs: tabs.clone(),
                to,
                gate: None,
            })
        };
        let request = match (button, row) {
            (Button::Pin, _) => place(PlaceTo::Pinned)?,
            (Button::Unpin | Button::Ungroup, _) => place(PlaceTo::Ungrouped)?,
            (Button::UngroupAll, Row::Group(id)) => PlacementRequest::Dissolve {
                session: self.screen.session.as_ref()?.id,
                section: Section::Group(id),
                gate: None,
            },
            (Button::AddToGroup, Row::Tab(tab)) => {
                self.open_group_chooser(vec![tab], None);
                return None;
            }
            (Button::RenameGroup, Row::Group(id)) => {
                self.open_group_rename(id, None);
                return None;
            }
            (Button::Close, Row::Tab(tab)) => return self.close_tab(tab),
            (Button::CloseGroup, Row::Group(_)) => {
                let tabs = tabs.into_iter().map(|(tab, _)| tab).collect();
                return self.start_tab_close(tabs, row.section(), None);
            }
            _ => return None,
        };
        Some(Intent::Editor(Action::Placement(request)))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        app::{
            groups::tests::*,
            tabs::tests::{check, checked, current, highlight, open_at, pane, row},
        },
        recovery::catalog::registry::blocked_move,
    };
    use ratatui::layout::Rect;
    use unicode_width::UnicodeWidthStr;

    /// Press and release the right button at two places.
    fn right_drag(app: &mut AppState, area: Rect, from: (u16, u16), to: (u16, u16)) {
        let layout = layout(app, area);
        for (kind, (column, row)) in [
            (MouseEventKind::Down(MouseButton::Right), from),
            (MouseEventKind::Up(MouseButton::Right), to),
        ] {
            let mouse = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            assert!(app.input(Input::Pointer(mouse), &layout).is_none());
        }
    }

    pub(crate) fn right_click(app: &mut AppState, area: Rect, x: u16, y: u16) {
        right_drag(app, area, (x, y), (x, y));
    }

    fn at(app: &mut AppState, area: Rect, control: Control) -> (u16, u16) {
        let target = layout(app, area).target_area(control).unwrap();
        (target.x, target.y)
    }

    pub(crate) fn right_click_on(app: &mut AppState, control: Control) {
        let (x, y) = at(app, AREA, control);
        right_click(app, AREA, x, y);
    }

    /// The heading or the chip called `name`.
    fn heading(app: &AppState, name: &str) -> Control {
        match row(app, name) {
            Row::Tab(id) => Control::Tab(id),
            Row::Group(id) => Control::TabGroup(id),
            Row::Pinned => panic!("the pinned tabs have no heading"),
        }
    }

    fn is_open(app: &AppState) -> bool {
        matches!(app.modal, Some(Modal::TabMenu(_)))
    }

    /// The text of the open menu's items, as drawn.
    fn texts(app: &mut AppState, area: Rect) -> Vec<String> {
        assert!(is_open(app), "no menu is open: {:?}", app.modal);
        let rows = dialog_rows(app, area);
        let (first, last) = (&rows[0], &rows[rows.len() - 1]);
        assert!(first.starts_with('┌') && first.ends_with('┐'), "{rows:?}");
        assert!(last.starts_with('└') && last.ends_with('┘'), "{rows:?}");
        let items = rows[1..rows.len() - 1].iter();
        let text = |row: &String| {
            let cells = row.trim_start_matches("│ ").trim_end_matches('│');
            cells.trim_end().to_owned()
        };
        items.map(text).collect()
    }

    /// Choose the item called `text` with the keyboard.
    pub(crate) fn choose(app: &mut AppState, text: &str) -> Option<Intent> {
        let texts = texts(app, AREA);
        let index = texts.iter().position(|item| item == text);
        let index = index.unwrap_or_else(|| panic!("{text} is not in {texts:?}"));
        for _ in 0..index {
            assert!(key(app, KeyCode::Down).is_none());
        }
        key(app, KeyCode::Enter)
    }

    fn shift_f10(app: &mut AppState) {
        let layout = layout(app, AREA);
        let key = KeyEvent::new(KeyCode::F(10), KeyModifiers::SHIFT);
        assert!(app.input(Input::Key(key), &layout).is_none());
    }

    fn set_collapsed(app: &mut AppState, name: &str) {
        let mut groups = app.screen.groups.to_vec();
        let group = groups.iter_mut().find(|group| &*group.name == name);
        group.unwrap().collapsed = true;
        app.screen.groups = groups.into();
    }

    const PIN: &str = "Pin Tab";
    const UNPIN: &str = "Unpin Tab";
    const ADD: &str = "Add to Group…";
    const ADD_OTHER: &str = "Add to Another Group…";
    const REMOVE: &str = "Remove from Group";
    const MOVE: &str = "Move to Session…";
    const CLOSE: &str = "Close Tab";
    const LEFT: &str = "Close Tabs to the Left";
    const RIGHT: &str = "Close Tabs to the Right";
    const RENAME: &str = "Rename Group…";
    const UNGROUP: &str = "Ungroup All";
    const CLOSE_GROUP: &str = "Close Group";

    /// C1: a tab's items, from its heading and from its row in the pane, with
    /// each side empty in turn, and without a session.
    #[test]
    fn a_tab_offers_exactly_what_applies() {
        let tabs = "*p *q Docs:a Docs:b Docs:c Build:d x ~v y";
        for (name, expected) in [
            ("p", &[UNPIN, CLOSE][..]),
            ("q", &[UNPIN, CLOSE]),
            ("a", &[ADD_OTHER, REMOVE, CLOSE, RIGHT]),
            ("b", &[ADD_OTHER, REMOVE, CLOSE, LEFT, RIGHT]),
            ("c", &[ADD_OTHER, REMOVE, CLOSE, LEFT]),
            ("d", &[ADD_OTHER, REMOVE, CLOSE]),
            ("x", &[PIN, ADD, CLOSE, RIGHT]),
            ("v", &[CLOSE, LEFT, RIGHT]),
            ("y", &[PIN, ADD, CLOSE, LEFT]),
        ] {
            let mut app = session(tabs, "x");
            let control = heading(&app, name);
            right_click_on(&mut app, control);
            assert_eq!(texts(&mut app, AREA), expected, "{name}");

            let mut app = session(tabs, "x");
            app.open_tabs();
            let control = Control::TabsRow(row(&app, name));
            right_click_on(&mut app, control);
            assert_eq!(texts(&mut app, AREA), expected, "{name} in the pane");
        }
        for (name, expected) in [
            ("a", &[CLOSE, RIGHT][..]),
            ("b", &[CLOSE, LEFT, RIGHT]),
            ("v", &[CLOSE, LEFT]),
        ] {
            let mut app = session("a b ~v", "a");
            app.screen.session = None;
            let control = heading(&app, name);
            right_click_on(&mut app, control);
            assert_eq!(texts(&mut app, AREA), expected, "{name}");
        }
        let mut app = session("a", "a");
        app.screen.session = None;
        let control = heading(&app, "a");
        right_click_on(&mut app, control);
        assert_eq!(texts(&mut app, AREA), [CLOSE]);
    }

    /// The tabs beside one in a filtered list are not those of its section, so
    /// it does not offer to close them.
    #[test]
    fn a_filtered_list_has_no_tabs_beside_one() {
        let mut app = session("Docs:a1 Docs:b Docs:a2 Docs:a3", "b");
        app.open_tabs();
        let shown = layout(&mut app, AREA);
        app.input(Input::Text("a".into()), &shown);
        let control = Control::TabsRow(row(&app, "a2"));
        right_click_on(&mut app, control);
        assert_eq!(texts(&mut app, AREA), [ADD_OTHER, REMOVE, CLOSE]);
    }

    /// C1: a chip, a group row and the Pinned row.
    #[test]
    fn a_section_offers_its_own_actions() {
        let mut app = session("*p Docs:a Docs:b x", "x");
        let chip = heading(&app, "Docs");
        right_click_on(&mut app, chip);
        let expected = ["Collapse Group", RENAME, UNGROUP, CLOSE_GROUP];
        assert_eq!(texts(&mut app, AREA), expected);

        let mut app = session("*p Docs:a Docs:b x", "x");
        set_collapsed(&mut app, "Docs");
        let chip = heading(&app, "Docs");
        right_click_on(&mut app, chip);
        let expected = ["Expand Group", RENAME, UNGROUP, CLOSE_GROUP];
        assert_eq!(texts(&mut app, AREA), expected);

        for (name, expected) in [
            ("Docs", &[RENAME, UNGROUP, MOVE, CLOSE_GROUP][..]),
            ("Pinned", &["Unpin All", "Close Pinned"]),
        ] {
            let mut app = session("*p Docs:a Docs:b x", "x");
            app.open_tabs();
            let control = Control::TabsRow(row(&app, name));
            right_click_on(&mut app, control);
            assert_eq!(texts(&mut app, AREA), expected, "{name}");
        }
    }

    /// Stage 08: the menu's border is whole when a wide character of the list
    /// under it begins in the cell before it.
    #[test]
    fn a_menu_over_wide_names_keeps_its_border() {
        let area = Rect::new(0, 0, 60, 14);
        let mut app = session("Docs:a 日本.md 漢字.md x", "x");
        open_at(&mut app, "a");
        let (before, ..) = draw(&mut app, area);
        shift_f10(&mut app);
        let (buffer, layout, _) = draw(&mut app, area);
        let overlay = layout.overlay.unwrap();
        let wide = |y: &u16| before[(overlay.x - 1, *y)].symbol().width() > 1;
        let covered = (overlay.top()..overlay.bottom()).filter(wide).count();
        assert_eq!(covered, 2, "both names reach under the menu");
        let left: String = (overlay.top()..overlay.bottom())
            .map(|y| buffer[(overlay.x, y)].symbol())
            .collect();
        let sides = "│".repeat(usize::from(overlay.height) - 2);
        assert_eq!(left, format!("┌{sides}└"));
    }

    /// The highlighted item is in reverse video, and the ones that close tabs
    /// are red.
    #[test]
    fn items_that_close_tabs_are_red() {
        use ratatui::style::{Color, Modifier};
        let tabs = "*p Docs:a Docs:b Docs:c x y";
        let checked = || {
            let mut app = session(tabs, "x");
            app.open_tabs();
            let ids = [id(&app, "x"), id(&app, "y")];
            check(&mut app, &ids);
            shift_f10(&mut app);
            app
        };
        let open = |name: &str, in_pane: bool| {
            let mut app = session(tabs, "x");
            open_for(&mut app, name, in_pane);
            app
        };
        for (mut app, close) in [
            (open("b", false), 3),
            (open("Docs", false), 1),
            (open("p", true), 1),
            (open("Docs", true), 1),
            (open("Pinned", true), 1),
            (checked(), 1),
        ] {
            let texts = texts(&mut app, AREA);
            for step in 0..texts.len() {
                let (buffer, layout, _) = draw(&mut app, AREA);
                let menu = layout.overlay.unwrap();
                let mut red = 0;
                for (index, text) in texts.iter().enumerate() {
                    let cell = &buffer[(menu.x + 2, menu.y + 1 + index as u16)];
                    assert_eq!(cell.fg == Color::Red, text.starts_with("Close"), "{text}");
                    red += usize::from(cell.fg == Color::Red);
                    let reversed = cell.modifier.contains(Modifier::REVERSED);
                    assert_eq!(reversed, index == step, "{text}");
                }
                assert_eq!(red, close, "{texts:?}");
                assert!(key(&mut app, KeyCode::Down).is_none());
            }
        }
    }

    /// The menu's box over a window of `area`.
    fn menu_box(app: &mut AppState, area: Rect) -> Rect {
        assert!(is_open(app));
        layout(app, area).overlay.unwrap()
    }

    /// The row the open menu is for.
    fn target(app: &AppState) -> Option<Row> {
        match &app.modal {
            Some(Modal::TabMenu(menu)) => menu.row(),
            modal => panic!("no menu is open: {modal:?}"),
        }
    }

    /// C2: a press and release of the right button on one heading or chip
    /// opens its menu and does nothing else.
    #[test]
    fn a_right_click_in_the_strip_opens_the_menu_of_what_it_is_on() {
        let tabs = "*p Docs:a Docs:b x y";
        for name in ["p", "Docs", "a", "x", "y"] {
            let mut app = session(tabs, "x");
            let control = heading(&app, name);
            right_click_on(&mut app, control);
            assert_eq!(target(&app), Some(row(&app, name)));
            assert_eq!(app.screen.tab, Some(id(&app, "x")), "{name}");
            assert!(app.tab_strip.is_none() && app.tab_close.is_none());
        }
        // The label and the `×` are one heading.
        for (from, to) in [(true, true), (true, false), (false, true)] {
            let mut app = session(tabs, "x");
            let y = id(&app, "y");
            let mut on = |close: bool| {
                let control = if close {
                    Control::TabClose(y)
                } else {
                    Control::Tab(y)
                };
                at(&mut app, AREA, control)
            };
            let (from, to) = (on(from), on(to));
            right_drag(&mut app, AREA, from, to);
            assert_eq!(target(&app), Some(Row::Tab(y)));
            assert!(app.guard_request.is_none() && app.tab_close.is_none());
        }
    }

    /// C2: everything else in the header has no menu, and neither has a press
    /// on one heading that ends on another.
    #[test]
    fn a_right_click_elsewhere_in_the_header_does_nothing() {
        let nothing = |app: &mut AppState, area: Rect, from, to| {
            let before = app.focus;
            right_drag(app, area, from, to);
            assert!(app.modal.is_none(), "{from:?} to {to:?}: {:?}", app.modal);
            assert_eq!(app.focus, before);
        };
        let many: Vec<_> = (0..40).map(|n| format!("t{n:02}")).collect();
        let pins = "*p1 *p2 *p3 *p4 *p5 *p6 *p7 *p8 *p9";
        let mut app = session(&format!("{pins} Docs:a {}", many.join(" ")), "t20");
        let shown = layout(&mut app, AREA);
        for control in [
            Control::TabStripPrev,
            Control::TabStripNext,
            Control::TabPins,
            Control::Sessions,
            Control::Tabs,
            Control::Menu,
            Control::Quit,
            Control::TabDivider,
            Control::PinDivider,
            Control::Content,
        ] {
            assert!(shown.contains(control), "{control:?}");
            let place = at(&mut app, AREA, control);
            nothing(&mut app, AREA, place, place);
        }
        let mut app = session("*p Docs:a x y", "x");
        let names = ["p", "Docs", "a", "x", "y"];
        let places = names.map(|name| {
            let control = heading(&app, name);
            at(&mut app, AREA, control)
        });
        // Empty space after the last heading.
        nothing(&mut app, AREA, (60, 0), (60, 0));
        for from in places {
            for to in places.into_iter().chain([(60, 0), (5, 9)]) {
                if from != to {
                    nothing(&mut app, AREA, from, to);
                }
            }
            nothing(&mut app, AREA, (60, 0), from);
        }
        // A release is not a click without a press before it, or when the
        // window lost the focus or another button was pressed in between.
        let layout = layout(&mut app, AREA);
        let (column, row) = places[3];
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let press = || mouse(MouseEventKind::Down(MouseButton::Right));
        let release = || mouse(MouseEventKind::Up(MouseButton::Right));
        let middle = mouse(MouseEventKind::Down(MouseButton::Middle));
        for inputs in [
            vec![release()],
            vec![press(), Input::FocusLost, release()],
            vec![press(), middle, release()],
        ] {
            for input in inputs {
                assert!(app.input(input, &layout).is_none());
            }
            assert!(app.modal.is_none());
        }
        // Moving the mouse in between does not matter.
        let moved = mouse(MouseEventKind::Drag(MouseButton::Right));
        for input in [press(), moved, release()] {
            assert!(app.input(input, &layout).is_none());
        }
        assert!(is_open(&app));
        assert!(key(&mut app, KeyCode::Esc).is_none());
        // Without mouse capture there are no clicks, and while a close waits
        // for its answer there is nothing to choose.
        app.mouse_capture = false;
        nothing(&mut app, AREA, places[3], places[3]);
        app.mouse_capture = true;
        app.guard_request = Some(1);
        nothing(&mut app, AREA, places[3], places[3]);
        app.guard_request = None;
        right_click(&mut app, AREA, places[3].0, places[3].1);
        assert!(is_open(&app));
    }

    /// The cells outside the menu are those of the window before it opened.
    fn assert_only_the_menu_is_new(
        app: &mut AppState,
        area: Rect,
        before: &ratatui::buffer::Buffer,
    ) {
        let (buffer, layout, cursor) = draw(app, area);
        let overlay = layout.overlay.unwrap();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if !overlay.contains((x, y).into()) {
                    assert_eq!(buffer[(x, y)], before[(x, y)], "{x}, {y}");
                }
            }
        }
        assert_eq!(cursor, (0, 0), "the caret is hidden");
    }

    /// C3: the menu starts on the row below the pointer and at its column, or
    /// as far to the left as it must to fit. What it was opened on stays
    /// visible, and so does the rest of the window.
    #[test]
    fn a_menu_in_the_strip_is_below_the_pointer_and_on_the_screen() {
        for (width, height) in [120, 60, 40]
            .into_iter()
            .flat_map(|width| [8, 14, 26].map(|height| (width, height)))
        {
            let area = Rect::new(0, 0, width, height);
            for name in ["p", "Docs", "a", "b", "x", "y"] {
                let active = if name == "Docs" { "a" } else { name };
                let mut app = session("*p Docs:a Docs:b x y", active);
                let control = heading(&app, name);
                let (before, shown, _) = draw(&mut app, area);
                let Some(target) = shown.target_area(control) else {
                    continue;
                };
                for x in [target.x, target.right() - 1] {
                    right_click(&mut app, area, x, target.y);
                    let texts = texts(&mut app, area);
                    let menu = menu_box(&mut app, area);
                    let widest = texts.iter().map(|text| text.chars().count()).max();
                    assert_eq!(usize::from(menu.width), widest.unwrap() + 4);
                    assert_eq!(usize::from(menu.height), texts.len() + 2);
                    assert_eq!(menu.x, x.min(width - menu.width), "{name} {area}");
                    assert_eq!(menu.y, 1);
                    assert_only_the_menu_is_new(&mut app, area, &before);
                    assert!(key(&mut app, KeyCode::Esc).is_none());
                    assert!(app.modal.is_none());
                }
            }
        }
    }

    /// C3, C4: the same in the pane. Near the bottom the menu ends on the row
    /// above the pointer. Only in a window with too few rows for either does it
    /// cover the pointer.
    #[test]
    fn a_menu_in_the_pane_is_beside_the_pointer_and_on_the_screen() {
        let tabs = "*p Docs:a Docs:b Docs:c x1 x2 x3 x4 x5 x6 x7 x8 x9";
        let mut sides = [0; 3];
        for (width, height, active) in [120, 60, 40]
            .into_iter()
            .flat_map(|width| [8, 14, 26].map(|height| (width, height)))
            .flat_map(|(width, height)| ["p", "b", "x5"].map(|active| (width, height, active)))
        {
            let area = Rect::new(0, 0, width, height);
            let start = || {
                let mut app = session(tabs, active);
                app.open_tabs();
                let shown = layout(&mut app, area);
                (app, shown)
            };
            let overlay = start().1.overlay.unwrap();
            for y in overlay.top()..overlay.bottom() {
                for x in [overlay.x + 1, overlay.x + width / 2, overlay.right() - 2] {
                    let (mut app, shown) = start();
                    let Some(Control::TabsRow(row)) = shown.hit(x, y) else {
                        continue;
                    };
                    highlight(&mut app, row);
                    let (before, shown, _) = draw(&mut app, area);
                    if shown.hit(x, y) != Some(Control::TabsRow(row)) {
                        // Its buttons take another row, which moved the list.
                        continue;
                    }
                    right_click(&mut app, area, x, y);
                    assert_eq!(target(&app), Some(row));
                    texts(&mut app, area);
                    let menu = menu_box(&mut app, area);
                    assert_eq!(menu.x, x.min(width - menu.width), "{area}");
                    let side = if y + 1 + menu.height <= height {
                        assert_eq!(menu.y, y + 1);
                        0
                    } else if y >= menu.height {
                        assert_eq!(menu.bottom(), y);
                        1
                    } else {
                        assert_eq!(menu.bottom(), height);
                        2
                    };
                    sides[side] += 1;
                    assert_only_the_menu_is_new(&mut app, area, &before);
                }
            }
        }
        assert!(sides.iter().all(|count| *count > 0), "{sides:?}");
    }

    /// C4: with Multi Select off a right-click highlights the row and opens
    /// its menu. Blank rows and buttons have none.
    #[test]
    fn a_right_click_in_the_pane_highlights_the_row_first() {
        for name in ["Pinned", "p", "Docs", "b", "x"] {
            let mut app = session("*p *q Docs:a Docs:b x", "a");
            app.open_tabs();
            app.focus = Some(Control::TabListBack);
            let clicked = row(&app, name);
            right_click_on(&mut app, Control::TabsRow(clicked));
            assert_eq!(target(&app), Some(clicked));
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!(current(&app), Some(clicked), "{name}");
            assert_eq!(app.focus, Some(Control::TabList));
            assert!(!pane(&app).multi_select());
        }
        let mut app = session("*p *q Docs:a Docs:b x", "a");
        app.open_tabs();
        let rows = layout(&mut app, AREA);
        let docs = rows
            .target_area(Control::TabsRow(row(&app, "Docs")))
            .unwrap();
        assert_eq!(rows.hit(docs.x, docs.y - 1), Some(Control::TabList));
        right_click(&mut app, AREA, docs.x, docs.y - 1);
        for control in [Control::TabsButton(Button::Close), Control::TabListBack] {
            right_click_on(&mut app, control);
        }
        // Outside the pane, and from one row to another.
        right_click(&mut app, AREA, 0, 0);
        right_drag(&mut app, AREA, (docs.x, docs.y), (docs.x, docs.y + 1));
        assert_eq!(current(&app), Some(row(&app, "a")));
        assert_eq!(app.focus, Some(Control::TabList));
    }

    /// C4: Shift+F10 opens the menu below the highlighted row, while the list
    /// has the focus.
    #[test]
    fn shift_f10_opens_the_menu_below_the_highlighted_row() {
        for name in ["Pinned", "q", "Docs", "b", "x"] {
            let mut app = session("*p *q Docs:a Docs:b x", "a");
            open_at(&mut app, name);
            let control = Control::TabsRow(row(&app, name));
            let (before, shown, _) = draw(&mut app, AREA);
            let line = shown.target_area(control).unwrap();
            shift_f10(&mut app);
            assert_eq!(target(&app), Some(row(&app, name)));
            let menu = menu_box(&mut app, AREA);
            assert_eq!((menu.x, menu.y), (line.x + ROW_INDENT, line.y + 1));
            assert_only_the_menu_is_new(&mut app, AREA, &before);
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!(current(&app), Some(row(&app, name)));
        }
        let mut app = session("*p x", "x");
        open_at(&mut app, "x");
        app.focus = Some(Control::TabsButton(Button::Close));
        shift_f10(&mut app);
        assert_eq!(
            current(&app),
            Some(row(&app, "x")),
            "the pane is still open"
        );
        // An empty session has no row.
        let mut app = session("", "");
        app.open_tabs();
        shift_f10(&mut app);
        assert!(matches!(app.modal, Some(Modal::Tabs(_))));
    }

    const ROW_INDENT: u16 = 2;

    /// C4: with Multi Select on the menu is for the checked tabs and has the
    /// actions of the pane's button row. It opens from a checked tab only, and
    /// leaves the pane as it was.
    #[test]
    fn the_checked_tabs_have_a_menu_of_their_own() {
        let tabs = "*p *q Docs:a Docs:b Build:c x y ~v";
        let every = [
            Button::Pin,
            Button::Unpin,
            Button::AddToGroup,
            Button::Ungroup,
            Button::Move,
            Button::Close,
        ];
        for (names, expected) in [
            ("x", &[PIN, ADD, MOVE, "Close 1 Tab"][..]),
            ("p", &[UNPIN, "Close 1 Tab"]),
            ("a", &[ADD, REMOVE, "Close 1 Tab"]),
            ("v", &["Close 1 Tab"]),
            ("x y", &["Pin Tabs", ADD, MOVE, "Close 2 Tabs"]),
            ("p q", &["Unpin Tabs", "Close 2 Tabs"]),
            ("a c", &[ADD, REMOVE, "Close 2 Tabs"]),
            ("a x", &[ADD, MOVE, "Close 2 Tabs"]),
            ("p a x v", &[MOVE, "Close 4 Tabs"]),
            ("p v", &["Close 2 Tabs"]),
        ] {
            let mut app = session(tabs, "y");
            open_at(&mut app, "b");
            let ids: Vec<_> = names.split(' ').map(|name| id(&app, name)).collect();
            check(&mut app, &ids);
            let (before, shown, _) = draw(&mut app, AREA);
            let buttons = every.map(|button| shown.contains(Control::TabsButton(button)));
            let list = Control::TabsRow(Row::Tab(id(&app, "b")));
            let keyboard = shown.target_area(list).unwrap();
            for with_key in [false, true] {
                if with_key {
                    shift_f10(&mut app);
                    let menu = menu_box(&mut app, AREA);
                    let below = (keyboard.x + ROW_INDENT, keyboard.y + 1);
                    assert_eq!((menu.x, menu.y), below);
                } else {
                    right_click_on(&mut app, Control::TabsRow(Row::Tab(ids[0])));
                }
                assert_eq!(target(&app), None);
                assert_eq!(texts(&mut app, AREA), expected, "{names}");
                assert_only_the_menu_is_new(&mut app, AREA, &before);
                let shown = layout(&mut app, AREA);
                let items =
                    every.map(|button| shown.contains(Control::TabMenuItem(Item::Button(button))));
                assert_eq!(items, buttons, "{names}: the buttons' actions");
                assert!(key(&mut app, KeyCode::Esc).is_none());
                assert_eq!(checked(&app), ids);
                assert_eq!(current(&app), Some(row(&app, "b")));
                assert_eq!(app.focus, Some(Control::TabList));
            }
        }

        // Without a session only closing is left.
        let mut app = session("a b", "a");
        app.screen.session = None;
        app.open_tabs();
        let ids = [id(&app, "a"), id(&app, "b")];
        check(&mut app, &ids);
        shift_f10(&mut app);
        assert_eq!(texts(&mut app, AREA), ["Close 2 Tabs"]);

        // Nothing opens from an unchecked tab, a heading or an empty choice.
        let mut app = session(tabs, "y");
        open_at(&mut app, "b");
        let docs = [id(&app, "a"), id(&app, "b")];
        for (ids, names) in [
            (&docs[..], &["x", "c", "Docs", "Pinned", "Build"][..]),
            (&[], &["a", "x", "Docs", "Pinned"]),
        ] {
            check(&mut app, ids);
            for name in names {
                let control = Control::TabsRow(row(&app, name));
                right_click_on(&mut app, control);
                assert_eq!(checked(&app), ids, "{name}");
                assert_eq!(current(&app), Some(row(&app, "b")), "{name}");
            }
        }
        shift_f10(&mut app);
        assert!(pane(&app).multi_select(), "nothing is checked");
    }

    /// C4: in a scrolled list the pane keeps its place, under the menu and
    /// after it closes.
    #[test]
    fn a_menu_does_not_scroll_the_list() {
        let tabs: Vec<_> = (0..40).map(|n| format!("t{n:02}")).collect();
        for multi in [false, true] {
            let mut app = session(&tabs.join(" "), "t39");
            app.open_tabs();
            layout(&mut app, AREA);
            let ids = [id(&app, "t25"), id(&app, "t30")];
            if multi {
                check(&mut app, &ids);
            }
            let line = |app: &mut AppState| {
                let row = Control::TabsRow(Row::Tab(ids[1]));
                at(app, AREA, row)
            };
            let before = line(&mut app);
            right_click(&mut app, AREA, before.0, before.1);
            assert!(is_open(&app));
            layout(&mut app, AREA);
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!(line(&mut app), before);
        }
    }

    /// C4: Shift+F10 has a meaning in the Tabs pane and the folder panel only.
    #[test]
    fn shift_f10_does_nothing_in_other_dialogs() {
        let start = || session("Docs:a b", "b");
        let mut opened = Vec::new();
        for command in [
            Command::Menu,
            Command::Settings,
            Command::About,
            Command::TabDetails,
            Command::AddTabToGroup,
            Command::GoTo,
            Command::OpenUrl,
            Command::Open,
            Command::SyntaxTheme,
            Command::Help,
        ] {
            let mut app = start();
            let shown = layout(&mut app, AREA);
            app.command(command, &shown);
            opened.push((format!("{command:?}"), app));
        }
        let modals = [
            Modal::Confirm(After::Quit, None),
            Modal::Details("text".into(), None),
            Modal::SaveError("text".into()),
            Modal::PersistenceError("text".into()),
            Modal::FolderOptions,
        ];
        for modal in modals {
            let mut app = start();
            let name = format!("{modal:?}");
            app.modal = Some(modal);
            opened.push((name, app));
        }
        let mut app = start();
        let docs = group(&app, "Docs");
        app.open_group_rename(docs, None);
        opened.push(("rename".into(), app));
        for (name, mut app) in opened {
            let kind = |app: &AppState| app.modal.as_ref().map(std::mem::discriminant);
            let (modal, help) = (kind(&app), app.help);
            let focus = {
                layout(&mut app, AREA);
                app.focus
            };
            shift_f10(&mut app);
            assert_eq!(kind(&app), modal, "{name}");
            assert_eq!((app.help, app.focus), (help, focus), "{name}");
        }
        // Outside dialogs the key is not bound either.
        let mut app = start();
        shift_f10(&mut app);
        assert!(app.modal.is_none());
    }

    /// A window too narrow for all of its tabs, and their labels.
    fn many(active: &str) -> AppState {
        let tabs: Vec<_> = (0..40).map(|n| format!("t{n:02}")).collect();
        session(&format!("*p Docs:a {}", tabs.join(" ")), active)
    }

    /// C5: the command opens the active tab's menu below its heading, from the
    /// Actions menu and from a key of the user's.
    #[test]
    fn the_command_opens_the_active_tabs_menu_below_its_heading() {
        for run in [from_menu, from_binding] {
            for name in ["p", "a", "x"] {
                let mut app = session("*p *q Docs:a Docs:b x y", name);
                assert!(run(&mut app, Command::TabContextMenu).is_none());
                assert_eq!(target(&app), Some(row(&app, name)));
                let menu = menu_box(&mut app, AREA);
                assert!(key(&mut app, KeyCode::Esc).is_none());
                assert!(app.modal.is_none());
                assert_eq!(app.focus, Some(Control::Content));
                let heading = heading(&app, name);
                assert_eq!((menu.x, menu.y - 1), at(&mut app, AREA, heading));
            }
            // The heading was scrolled out of the strip.
            let mut app = many("t03");
            let heading = heading(&app, "t03");
            let next = |app: &mut AppState| {
                let (x, y) = at(app, AREA, Control::TabStripNext);
                assert!(click(app, x, y).is_none());
            };
            for _ in 0..5 {
                next(&mut app);
            }
            assert!(!layout(&mut app, AREA).contains(heading));
            app.focus = Some(Control::Content);
            assert!(run(&mut app, Command::TabContextMenu).is_none());
            let menu = menu_box(&mut app, AREA);
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!((menu.x, menu.y - 1), at(&mut app, AREA, heading));

            // One that is in view stays where the user scrolled it.
            next(&mut app);
            app.focus = Some(Control::Content);
            let before = at(&mut app, AREA, heading);
            assert!(app.tab_strip.is_some());
            assert!(run(&mut app, Command::TabContextMenu).is_none());
            let menu = menu_box(&mut app, AREA);
            assert_eq!((menu.x, menu.y - 1), before);
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!(at(&mut app, AREA, heading), before);

            let mut app = session("Docs:a", "");
            assert!(run(&mut app, Command::TabContextMenu).is_none());
            assert!(app.modal.is_none(), "no tab is shown");
        }

        // Another tab is on its way to the front. The menu would be about the
        // one that is being left.
        let mut app = session("a b", "a");
        app.switching = Some(1);
        assert!(from_binding(&mut app, Command::TabContextMenu).is_none());
        assert!(app.modal.is_none(), "{:?}", app.modal);
        app.switching = None;
        assert!(from_binding(&mut app, Command::TabContextMenu).is_none());
        assert_eq!(target(&app), Some(row(&app, "a")));
    }

    /// C5: a pinned tab whose heading does not fit has its menu below the slot
    /// that counts it, and the rest of the strip stays where it is.
    #[test]
    fn the_command_opens_below_the_slot_for_a_pinned_tab_without_a_heading() {
        let pins: Vec<_> = (0..9).map(|n| format!("*pinned{n}")).collect();
        let tabs: Vec<_> = (0..20).map(|n| format!("t{n:02}")).collect();
        let tabs = format!("{} {}", pins.join(" "), tabs.join(" "));
        let (mut below, mut scrolled) = ([0; 2], 0);
        for width in 40..=120 {
            let area = Rect::new(0, 0, width, 14);
            let mut app = session(&tabs, "pinned8");
            if let Some(next) = layout(&mut app, area).target_area(Control::TabStripNext) {
                click_in(&mut app, area, next.x, next.y);
                app.focus = Some(Control::Content);
                scrolled += 1;
            }
            let strip = app.tab_strip;
            let shown = layout(&mut app, area);
            let pinned = Control::Tab(id(&app, "pinned8"));
            let control = if shown.contains(pinned) {
                pinned
            } else {
                Control::TabPins
            };
            below[usize::from(control == Control::TabPins)] += 1;
            let expected = shown.target_area(control).unwrap();
            app.command(Command::TabContextMenu, &shown);
            assert_eq!(texts(&mut app, area), [UNPIN, CLOSE]);
            let menu = menu_box(&mut app, area);
            assert_eq!((menu.x, menu.y), (expected.x, 1), "{width}");
            assert_eq!(app.tab_strip, strip);
        }
        assert!(below.iter().all(|count| *count > 0), "{below:?}");
        assert!(scrolled > 40, "{scrolled}");
    }

    /// The item with the highlight.
    fn highlighted(app: &mut AppState) -> String {
        let texts = texts(app, AREA);
        let (buffer, layout, _) = draw(app, AREA);
        let menu = layout.overlay.unwrap();
        let reversed = |y: &u16| {
            let cells = menu.x + 1..menu.right() - 1;
            let count = cells.filter(|x| {
                let cell = &buffer[(*x, *y)];
                cell.modifier.contains(ratatui::style::Modifier::REVERSED)
            });
            let count = count.count();
            assert!(count == 0 || count == usize::from(menu.width) - 2);
            count > 0
        };
        let rows: Vec<_> = (menu.y..menu.bottom()).filter(reversed).collect();
        assert_eq!(rows.len(), 1);
        texts[usize::from(rows[0] - menu.y) - 1].clone()
    }

    /// C6: the keys move the highlight around the menu, Enter runs the item,
    /// and Escape leaves everything as it was.
    #[test]
    fn the_keys_choose_an_item() {
        let mut app = session("a b", "b");
        right_click_on(&mut app, Control::Tab(TabId(1)));
        for (code, expected) in [
            (KeyCode::Up, RIGHT),
            (KeyCode::Down, PIN),
            (KeyCode::Down, ADD),
            (KeyCode::Tab, CLOSE),
            (KeyCode::Down, RIGHT),
            (KeyCode::Down, PIN),
            (KeyCode::BackTab, RIGHT),
            (KeyCode::Home, PIN),
        ] {
            assert!(key(&mut app, code).is_none());
            assert_eq!(highlighted(&mut app), expected, "{code:?}");
        }
        // Nothing else has a meaning here, and nothing gets to the editor.
        for code in [
            KeyCode::Char('x'),
            KeyCode::Char(' '),
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::PageDown,
            KeyCode::Delete,
            KeyCode::Backspace,
            KeyCode::F(4),
        ] {
            assert!(key(&mut app, code).is_none());
            assert_eq!(highlighted(&mut app), PIN, "{code:?}");
        }
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));
    }

    /// C6: a click runs the item it is on. A press and release on two items,
    /// or on the border, runs nothing.
    #[test]
    fn the_mouse_chooses_an_item() {
        let start = || {
            let mut app = session("a b", "b");
            right_click_on(&mut app, Control::Tab(TabId(1)));
            let menu = menu_box(&mut app, AREA);
            (app, menu)
        };
        let (mut app, menu) = start();
        let intent = click(&mut app, menu.x + 3, menu.y + 1);
        assert_eq!(placed(intent).0, [(TabId(1), Placement::Ungrouped)]);
        assert!(app.modal.is_none());

        let (mut app, menu) = start();
        assert!(click(&mut app, menu.x, menu.y + 1).is_none());
        assert!(is_open(&app), "the border is part of the menu");
        let shown = layout(&mut app, AREA);
        let mut mouse = |kind, column, row| {
            let modifiers = KeyModifiers::NONE;
            let mouse = MouseEvent {
                kind,
                column,
                row,
                modifiers,
            };
            app.input(Input::Pointer(mouse), &shown)
        };
        let left = MouseButton::Left;
        let right = MouseButton::Right;
        for (from, to) in [
            ((menu.x + 2, menu.y + 1), (menu.x + 2, menu.y + 2)),
            ((menu.x + 2, menu.y + 1), (0, 20)),
            ((0, 20), (menu.x + 2, menu.y + 1)),
        ] {
            assert!(mouse(MouseEventKind::Down(left), from.0, from.1).is_none());
            assert!(mouse(MouseEventKind::Up(left), to.0, to.1).is_none());
        }
        // The right button chooses nothing inside the menu.
        for button in [right, MouseButton::Middle] {
            assert!(mouse(MouseEventKind::Down(button), menu.x + 2, menu.y + 1).is_none());
            assert!(mouse(MouseEventKind::Up(button), menu.x + 2, menu.y + 1).is_none());
        }
        for kind in [
            MouseEventKind::ScrollDown,
            MouseEventKind::ScrollRight,
            MouseEventKind::Moved,
            MouseEventKind::Drag(left),
        ] {
            assert!(mouse(kind, 5, 0).is_none());
        }
        assert!(is_open(&app));
    }

    /// C6: a click outside with either button closes the menu and does nothing
    /// to what it was on.
    #[test]
    fn a_click_outside_only_closes_the_menu() {
        let outside = |app: &mut AppState, right: bool, (x, y): (u16, u16)| {
            assert!(is_open(app));
            if right {
                right_click(app, AREA, x, y);
            } else {
                assert!(click(app, x, y).is_none());
            }
        };
        for right in [false, true] {
            // On a heading, its `×`, a button of the header and the text.
            for control in [
                Control::Tab(TabId(2)),
                Control::TabClose(TabId(2)),
                Control::Quit,
                Control::Tab(TabId(1)),
            ] {
                let mut app = session("a b", "a");
                let place = at(&mut app, AREA, control);
                right_click_on(&mut app, Control::Tab(TabId(1)));
                outside(&mut app, right, place);
                assert!(app.modal.is_none(), "{control:?}");
                assert_eq!(app.focus, Some(Control::Content));
            }
            // In the pane: a row and a button of it, and outside the pane.
            for control in [
                Some(Control::TabsRow(Row::Tab(TabId(2)))),
                Some(Control::TabsButton(Button::MultiSelect)),
                None,
            ] {
                let mut app = session("*a b", "a");
                open_at(&mut app, "a");
                let place = control.map_or((0, 25), |control| at(&mut app, AREA, control));
                shift_f10(&mut app);
                outside(&mut app, right, place);
                assert_eq!(current(&app), Some(Row::Tab(TabId(1))), "{control:?}");
                assert!(!pane(&app).multi_select());
            }
        }
    }

    /// Open the menu of `name`, from the strip or from the pane.
    pub(crate) fn open_for(app: &mut AppState, name: &str, in_pane: bool) {
        let control = if in_pane {
            app.open_tabs();
            Control::TabsRow(row(app, name))
        } else {
            heading(app, name)
        };
        right_click_on(app, control);
    }

    /// C7: each item runs on the tab or the group that the menu is for, while
    /// another tab is active.
    #[test]
    fn every_item_runs_on_the_menus_target() {
        let tabs = "*p *q Docs:a Docs:b Docs:c x y z";
        for in_pane in [false, true] {
            let run = |name: &str, text: &str| {
                let mut app = session(tabs, "y");
                open_for(&mut app, name, in_pane);
                let intent = choose(&mut app, text);
                assert_eq!(app.screen.tab, Some(id(&app, "y")));
                (app, intent)
            };
            // Back in the pane with the row highlighted, or in the editor.
            let returned = |app: &AppState, name: &str| {
                if in_pane {
                    assert_eq!(current(app), Some(row(app, name)));
                    assert_eq!(app.focus, Some(Control::TabList));
                } else {
                    assert!(app.modal.is_none(), "{:?}", app.modal);
                    assert_eq!(app.focus, Some(Control::Content));
                }
            };
            for (name, text, to) in [
                ("x", PIN, PlaceTo::Pinned),
                ("p", UNPIN, PlaceTo::Ungrouped),
                ("b", REMOVE, PlaceTo::Ungrouped),
            ] {
                let (app, intent) = run(name, text);
                let (tabs, place, gate) = placed(intent);
                let mut summaries = app.screen.tabs.iter();
                let tab = summaries.find(|tab| &*tab.label == name).unwrap();
                assert_eq!(tabs, [(tab.id, tab.placement)], "{text}");
                assert_eq!((place, gate.is_some()), (to, in_pane));
                returned(&app, name);
            }
            let (app, intent) = run("Docs", UNGROUP);
            let docs = group(&app, "Docs");
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::Placement(PlacementRequest::Dissolve {
                    section: Section::Group(id),
                    gate,
                    ..
                }))) if id == docs && gate.is_some() == in_pane
            ));
            returned(&app, "Docs");

            for (name, text) in [("x", ADD), ("b", ADD_OTHER)] {
                let (mut app, intent) = run(name, text);
                assert!(intent.is_none());
                match &app.modal {
                    Some(Modal::GroupChooser(dialog)) => {
                        assert_eq!(dialog.tabs, [id(&app, name)]);
                    }
                    modal => panic!("{text}: {modal:?}"),
                }
                assert!(key(&mut app, KeyCode::Esc).is_none());
                returned(&app, name);
            }
            let (mut app, intent) = run("Docs", RENAME);
            assert!(intent.is_none());
            let rows = dialog_rows(&mut app, AREA);
            assert!(rows.iter().any(|row| row.contains("Docs")), "{rows:?}");
            assert!(matches!(app.modal, Some(Modal::RenameGroup(_))));
            assert!(key(&mut app, KeyCode::Esc).is_none());
            returned(&app, "Docs");

            let (app, intent) = run("b", CLOSE);
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::Guard(After::Close(tab)))) if tab == id(&app, "b")
            ));
            for (name, text, expected) in [
                ("b", LEFT, "a"),
                ("b", RIGHT, "c"),
                ("x", RIGHT, "y z"),
                ("z", LEFT, "x y"),
                ("Docs", CLOSE_GROUP, "a b c"),
            ] {
                let (app, intent) = run(name, text);
                let Some(Intent::Editor(Action::GuardInSection(first, section, beside))) = intent
                else {
                    panic!("{text}: {intent:?}");
                };
                let batch = app.tab_close.as_ref().unwrap();
                let ids = [first].into_iter().chain(batch.remaining.iter().copied());
                let expected: Vec<_> = expected.split(' ').map(|name| id(&app, name)).collect();
                assert_eq!(ids.collect::<Vec<_>>(), expected, "{text}");
                let grouped = !matches!(name, "x" | "z");
                let docs = Placement::Group(group(&app, "Docs"));
                assert_eq!(section, if grouped { docs } else { Placement::Ungrouped });
                let target = (text != CLOSE_GROUP).then(|| id(&app, name));
                assert_eq!(beside, target);
                assert_eq!(batch.pane.is_some(), in_pane);
            }
        }
        // Only a chip collapses, and only the pane moves a group.
        for (text, collapsed) in [("Collapse Group", false), ("Expand Group", true)] {
            let mut app = session(tabs, "y");
            if collapsed {
                set_collapsed(&mut app, "Docs");
            }
            open_for(&mut app, "Docs", false);
            let intent = choose(&mut app, text);
            let docs = group(&app, "Docs");
            assert!(matches!(
                intent,
                Some(Intent::Editor(Action::CollapseGroup { id, collapsed: to, .. }))
                    if id == docs && to != collapsed
            ));
            assert_eq!(app.focus, Some(Control::Content));
        }
        let mut app = session(tabs, "y");
        open_for(&mut app, "Docs", true);
        choose(&mut app, MOVE);
        match &app.modal {
            Some(Modal::Sessions(dialog)) => {
                let ids = ["a", "b", "c"].map(|name| id(&app, name));
                assert_eq!(dialog.moving.as_ref().unwrap().tabs, ids);
            }
            modal => panic!("{modal:?}"),
        }
        // The pinned tabs together.
        let mut app = session(tabs, "y");
        open_for(&mut app, "Pinned", true);
        assert!(matches!(
            choose(&mut app, "Unpin All"),
            Some(Intent::Editor(Action::Placement(
                PlacementRequest::Dissolve {
                    section: Section::Pinned,
                    ..
                }
            )))
        ));
        let mut app = session(tabs, "y");
        open_for(&mut app, "Pinned", true);
        let first = id(&app, "p");
        assert!(matches!(
            choose(&mut app, "Close Pinned"),
            Some(Intent::Editor(Action::GuardInSection(tab, Placement::Pinned, None)))
                if tab == first
        ));
    }

    /// C7: from the strip, a chip in the menu keeps the strip where the user
    /// scrolled it, as a click on the chip does.
    #[test]
    fn collapsing_from_the_menu_holds_the_strip() {
        let start = || {
            let mut app = many("t39");
            let chip = heading(&app, "Docs");
            for _ in 0..40 {
                let shown = layout(&mut app, AREA);
                if let Some(prev) = shown.target_area(Control::TabStripPrev) {
                    assert!(click(&mut app, prev.x, prev.y).is_none());
                }
            }
            assert!(layout(&mut app, AREA).contains(chip));
            app
        };
        let mut app = start();
        let chip = heading(&app, "Docs");
        assert!(click_on(&mut app, chip).is_some());
        let clicked = app.tab_strip;
        assert!(clicked.is_some());

        let mut app = start();
        let chip = heading(&app, "Docs");
        right_click_on(&mut app, chip);
        assert!(choose(&mut app, "Collapse Group").is_some());
        let docs = Control::TabGroup(app.tab_strip.unwrap().toggled.unwrap());
        assert_eq!(docs, chip);
        let active = |strip: Option<TabStrip>| strip.map(|strip| strip.active);
        assert_eq!(active(app.tab_strip), active(clicked));
    }

    /// C7: the items for the checked tabs act on those, not on the row under
    /// the pointer or the highlighted one.
    #[test]
    fn the_checked_tabs_menu_acts_on_the_checked_tabs() {
        let tabs = "*p Docs:a Docs:b x y z";
        let run = |names: &str, text: &str| {
            let mut app = session(tabs, "z");
            open_at(&mut app, "z");
            let ids: Vec<_> = names.split(' ').map(|name| id(&app, name)).collect();
            check(&mut app, &ids);
            right_click_on(&mut app, Control::TabsRow(Row::Tab(ids[1])));
            let intent = choose(&mut app, text);
            (app, ids, intent)
        };
        for (names, text, to) in [
            ("x y", "Pin Tabs", PlaceTo::Pinned),
            ("a b", REMOVE, PlaceTo::Ungrouped),
        ] {
            let (app, ids, intent) = run(names, text);
            let (tabs, place, _) = placed(intent);
            let tabs: Vec<_> = tabs.into_iter().map(|(tab, _)| tab).collect();
            assert_eq!((tabs, place), (ids.clone(), to));
            assert_eq!(checked(&app), ids, "the pane is back with its checks");
        }
        let (mut app, ids, _) = run("a x", ADD);
        match &app.modal {
            Some(Modal::GroupChooser(dialog)) => assert_eq!(dialog.tabs, ids),
            modal => panic!("{modal:?}"),
        }
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert_eq!(checked(&app), ids);
        assert_eq!(app.focus, Some(Control::TabList));

        let (app, ids, _) = run("x y", MOVE);
        match &app.modal {
            Some(Modal::Sessions(dialog)) => {
                assert_eq!(dialog.moving.as_ref().unwrap().tabs, ids);
            }
            modal => panic!("{modal:?}"),
        }
        // A mixed selection is refused as by the button.
        let (app, ids, intent) = run("a x", MOVE);
        assert!(intent.is_none());
        assert_eq!(app.status.text(), blocked_move(1));
        assert_eq!(checked(&app), ids);

        let (app, ids, intent) = run("p x y", "Close 3 Tabs");
        let batch = app.tab_close.as_ref().unwrap();
        assert_eq!(batch.remaining, &ids[1..]);
        assert!(matches!(
            intent,
            Some(Intent::Editor(Action::Guard(After::Close(tab)))) if tab == ids[0]
        ));
    }

    /// Answer the close of `tab` with a question.
    fn ask(app: &mut AppState, tab: TabId) {
        app.expect_guard_for(1, After::Close(tab));
        assert!(
            app.event(Event::Guard(1, After::Close(tab), true))
                .is_none()
        );
        layout(app, AREA);
        assert!(matches!(app.modal, Some(Modal::Confirm(..))));
    }

    /// C8: a close that is cancelled or fails returns to where the menu was,
    /// and in the pane to the menu's row.
    #[test]
    fn a_stopped_close_returns_to_where_the_menu_was_opened() {
        let tabs = "*p *q Docs:a Docs:b Docs:c Docs:d x y z";
        for (name, text, first, back) in [
            ("b", CLOSE, "b", "b"),
            ("b", RIGHT, "c", "b"),
            ("c", LEFT, "a", "c"),
            ("y", RIGHT, "z", "y"),
            ("Docs", CLOSE_GROUP, "a", "Docs"),
            ("Pinned", "Close Pinned", "p", "Pinned"),
        ] {
            for in_pane in [false, true] {
                if name == "Pinned" && !in_pane {
                    continue; // The pinned tabs have no chip.
                }
                let start = || {
                    let mut app = session(tabs, "x");
                    open_for(&mut app, name, in_pane);
                    assert!(choose(&mut app, text).is_some());
                    ask(&mut app, id(&session(tabs, "x"), first));
                    app
                };
                let returned = |app: &mut AppState| {
                    layout(app, AREA);
                    if in_pane {
                        assert_eq!(current(app), Some(row(app, back)), "{text}");
                        assert_eq!(app.focus, Some(Control::TabList), "{text}");
                    } else {
                        assert!(app.modal.is_none(), "{:?}", app.modal);
                        assert_eq!(app.focus, Some(Control::Content));
                    }
                    assert!(app.tab_close.is_none());
                };
                let mut app = start();
                assert!(matches!(
                    key(&mut app, KeyCode::Esc),
                    Some(Intent::Editor(Action::CancelGuard))
                ));
                returned(&mut app);

                let mut app = start();
                app.event(Event::Failure("disk full".into()));
                assert!(matches!(app.modal, Some(Modal::Details(..))));
                assert!(key(&mut app, KeyCode::Esc).is_none());
                returned(&mut app);
            }
        }
    }

    /// C8: a completed batch returns to the editor. **Close Tabs to the Left**
    /// and **Right** say how many they closed.
    #[test]
    fn a_completed_close_returns_to_the_editor() {
        for in_pane in [false, true] {
            for (name, text, left, status) in [
                ("b", RIGHT, "Docs:a Docs:b x", "Closed 2 tabs"),
                ("Docs", CLOSE_GROUP, "x", ""),
                ("x", CLOSE, "Docs:a Docs:b Docs:c Docs:d", ""),
            ] {
                let mut app = session("Docs:a Docs:b Docs:c Docs:d x", "a");
                open_for(&mut app, name, in_pane);
                let mut next = choose(&mut app, text);
                let mut sequence = 0;
                while let Some(intent) = next.take() {
                    let steps = match intent {
                        Intent::Sequence(steps) => steps,
                        step => vec![step],
                    };
                    for step in steps {
                        let Intent::Editor(
                            Action::Guard(After::Close(tab)) | Action::GuardInSection(tab, ..),
                        ) = step
                        else {
                            continue;
                        };
                        sequence += 1;
                        app.expect_guard_for(sequence, After::Close(tab));
                        next = app.event(Event::Guard(sequence, After::Close(tab), false));
                    }
                }
                update(&mut app, left);
                assert!(app.modal.is_none(), "{:?}", app.modal);
                assert!(app.tab_close.is_none());
                if status.is_empty() {
                    assert!(!app.status.text().starts_with("Closed"), "{text}");
                } else {
                    assert_eq!(app.status.text(), status);
                }
            }
        }
    }

    /// C9: the menu closes when another window closes, pins or groups its
    /// target, or dissolves it. Other changes leave it open, with the items
    /// that apply then.
    #[test]
    fn the_menu_follows_its_target() {
        let tabs = "*p *q Docs:a Docs:b x y z";
        let start = |name: &str, in_pane: bool| {
            let mut app = session(tabs, "y");
            open_for(&mut app, name, in_pane);
            app
        };
        for in_pane in [false, true] {
            for (name, after) in [
                ("x", "*p *q Docs:a Docs:b y z"),
                ("x", "*p *q *x Docs:a Docs:b y z"),
                ("x", "*p *q Docs:a Docs:b Docs:x y z"),
                ("p", "*q Docs:a Docs:b x y z p"),
                ("a", "*p *q Docs:b x y z a"),
                ("a", "*p *q Docs:b New:a x y z"),
                ("Docs", "*p *q x y z a b"),
                ("Docs", "*p *q x y z"),
            ] {
                let mut app = start(name, in_pane);
                update(&mut app, after);
                layout(&mut app, AREA);
                if in_pane {
                    assert!(matches!(app.modal, Some(Modal::Tabs(_))), "{name}: {after}");
                    assert_eq!(app.focus, Some(Control::TabList));
                } else {
                    assert!(app.modal.is_none(), "{name}: {after}");
                    assert_eq!(app.focus, Some(Control::Content));
                }
            }
            for (name, after, expected) in [
                ("x", "*p Docs:a x y", &[PIN, ADD, CLOSE, RIGHT][..]),
                ("x", "*p Docs:a w x", &[PIN, ADD, CLOSE, LEFT]),
                ("x", "x", &[PIN, ADD, CLOSE]),
                ("a", "*p Docs:c Docs:a x", &[ADD_OTHER, REMOVE, CLOSE, LEFT]),
            ] {
                let mut app = start(name, in_pane);
                assert!(key(&mut app, KeyCode::Up).is_none());
                update(&mut app, after);
                assert_eq!(texts(&mut app, AREA), expected);
                assert!(matches!(app.focus, Some(Control::TabMenuItem(_))));
                highlighted(&mut app);
                assert!(key(&mut app, KeyCode::Esc).is_none());
                if in_pane {
                    assert_eq!(current(&app), Some(row(&app, name)));
                }
            }
        }
        // The pinned tabs change, and then there are none.
        let mut app = start("Pinned", true);
        update(&mut app, "*q x y z p");
        assert!(is_open(&app));
        update(&mut app, "x y z p q");
        assert!(matches!(app.modal, Some(Modal::Tabs(_))));

        // One of the checked tabs is enough.
        let mut app = session(tabs, "y");
        app.open_tabs();
        let ids = [id(&app, "x"), id(&app, "y")];
        check(&mut app, &ids);
        right_click_on(&mut app, Control::TabsRow(Row::Tab(ids[0])));
        update(&mut app, "*p Docs:a Docs:b x y z new");
        assert!(is_open(&app));
        update(&mut app, "*p Docs:a Docs:b y z new");
        assert_eq!(checked(&app), [ids[1]]);

        // The menu stays below the keyboard's row, also when that is another.
        let mut app = session(tabs, "y");
        open_at(&mut app, "z");
        let ids = [id(&app, "a"), id(&app, "x")];
        check(&mut app, &ids);
        shift_f10(&mut app);
        for (after, name) in [
            ("*p *q Docs:a Docs:b x y z", "z"),
            ("*p *q Docs:a Docs:b x y", "y"),
            ("*q Docs:a Docs:b x y", "y"),
        ] {
            update(&mut app, after);
            let (buffer, shown, _) = draw(&mut app, AREA);
            let menu = shown.overlay.unwrap();
            let cells = (0..AREA.width).map(|x| buffer[(x, menu.y - 1)].symbol());
            let line: String = cells.collect();
            assert!(line.contains(&format!("[ ]  {name}")), "{line}");
        }
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert_eq!(current(&app), Some(row(&app, "y")));

        // Another session has other tabs and groups.
        let mut app = start("x", false);
        let mut screen = app.screen.clone();
        screen.session.as_mut().unwrap().id = Id::fresh().unwrap();
        app.update(screen, false);
        assert!(app.modal.is_none());
    }

    /// A press on an item is dropped when another window changes the items
    /// before its release.
    #[test]
    fn a_press_is_dropped_when_the_items_change() {
        let mut app = session("a b c", "a");
        open_for(&mut app, "b", false);
        let menu = menu_box(&mut app, AREA);
        // `Close Tabs to the Left`, where `… Right` will be.
        let (x, y) = (menu.x + 2, menu.y + 4);
        let before = layout(&mut app, AREA);
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            })
        };
        let left = MouseButton::Left;
        assert!(
            app.input(mouse(MouseEventKind::Down(left)), &before)
                .is_none()
        );
        update(&mut app, "b c");
        let after = layout(&mut app, AREA);
        assert_eq!(
            after.hit(x, y),
            Some(Control::TabMenuItem(Item::CloseToRight))
        );
        assert!(app.input(mouse(MouseEventKind::Up(left)), &after).is_none());
        assert!(is_open(&app) && app.tab_close.is_none());
        // Also when the item under the pointer is still the same.
        let mut same = session("a b c", "a");
        open_for(&mut same, "b", false);
        let first = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: x,
                row: menu.y + 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        let pressed = layout(&mut same, AREA);
        assert!(
            same.input(first(MouseEventKind::Down(left)), &pressed)
                .is_none()
        );
        update(&mut same, "b c");
        let after = layout(&mut same, AREA);
        assert_eq!(after.hit(x, menu.y + 1), pressed.hit(x, menu.y + 1));
        assert!(
            same.input(first(MouseEventKind::Up(left)), &after)
                .is_none()
        );
        assert!(is_open(&same));
        // A click on the item that is gone, before the window is drawn again.
        for kind in [MouseEventKind::Down(left), MouseEventKind::Up(left)] {
            assert!(app.input(mouse(kind), &before).is_none());
        }
        assert!(is_open(&app) && app.tab_close.is_none());
    }

    /// The second click of a double-click on an item is not for what came up
    /// under the pointer: a row or a button of the pane, a dialog, a prompt, or
    /// the text. In a small window that can be a button such as Close.
    #[test]
    fn a_double_click_on_an_item_runs_it_once() {
        let tabs = "*p *q Docs:a Docs:b Docs:c x y z";
        for (width, height) in (40..=100)
            .step_by(3)
            .flat_map(|width| [8, 14, 26].map(|height| (width, height)))
        {
            let area = Rect::new(0, 0, width, height);
            for (name, in_pane) in [
                ("b", false),
                ("Docs", false),
                ("p", false),
                ("y", true),
                ("b", true),
                ("Docs", true),
                ("Pinned", true),
            ] {
                let start = || {
                    let active = if name == "p" { "p" } else { "b" };
                    let mut app = session(tabs, active);
                    if in_pane {
                        app.open_tabs();
                        let row = row(&app, name);
                        highlight(&mut app, row);
                        app.focus = Some(Control::TabList);
                        let shown = layout(&mut app, area);
                        app.command(Command::TabContextMenu, &shown);
                    } else {
                        let control = heading(&app, name);
                        let place = layout(&mut app, area).target_area(control)?;
                        right_click(&mut app, area, place.x, place.y);
                    }
                    assert!(is_open(&app), "{name} {area}");
                    Some(app)
                };
                let Some(mut app) = start() else {
                    continue;
                };
                for index in 0..texts(&mut app, area).len() as u16 {
                    let mut app = start().unwrap();
                    let menu = menu_box(&mut app, area);
                    let (x, y) = (menu.x + 2, menu.y + 1 + index);
                    let first = click_in(&mut app, area, x, y);
                    if let Some(Intent::Editor(
                        Action::Guard(After::Close(tab)) | Action::GuardInSection(tab, ..),
                    )) = first
                    {
                        ask(&mut app, tab);
                    }
                    let shown = |app: &AppState| (format!("{:?}", app.modal), app.focus);
                    layout(&mut app, area);
                    let before = shown(&app);
                    for _ in 0..2 {
                        let again = click_in(&mut app, area, x, y);
                        assert!(again.is_none(), "{name} {index} {area}: {again:?}");
                        assert_eq!(shown(&app), before, "{name} {index} {area}");
                    }
                }
            }
        }
        // A later click there is one of its own.
        let mut app = session("a b", "b");
        open_for(&mut app, "a", true);
        let menu = menu_box(&mut app, AREA);
        assert!(click(&mut app, menu.x + 2, menu.y + 1).is_some());
        let place = at(&mut app, AREA, Control::TabsButton(Button::Close));
        assert!(click(&mut app, place.0 + 1, place.1).is_some());
    }
}
