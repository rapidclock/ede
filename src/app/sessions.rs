//! The Sessions picker and create/rename field use ordinary editor intents.

use super::*;
use crate::{
    editor::shared::{MoveRequest, RequestGate, SessionRow},
    recovery::{Id, catalog::registry::Cursor},
};

/// A bounded page with stable row selection and complete-click tracking.
#[derive(Clone, Debug, Default)]
pub(crate) struct Dialog {
    pub(crate) rows: Arc<[SessionRow]>,
    pub(crate) highlight: usize,
    pub(crate) revision: u64,
    pub(crate) next: Option<Cursor>,
    pub(crate) previous: Vec<Option<Cursor>>,
    pub(crate) loading: bool,
    pub(super) current: Option<Cursor>,
    pub(super) click: Option<(Id, u16, Instant)>,
    pub(crate) moving: Option<Selection>,
    pub(crate) pending: Option<Arc<RequestGate>>,
    pub(crate) error: Option<String>,
    /// The close dialog this chooser returns to when choosing a Move All destination.
    pub(crate) closing: Option<Box<super::closing::Dialog>>,
    /// Move All was submitted and awaits the coordinator.
    pub(crate) close_busy: bool,
    /// The highlighted session was the one on screen, and is gone. The one that is on
    /// screen next takes its place.
    pub(super) lost: bool,
    /// A row whose folder was missing was activated: the listing is being
    /// read again, and the activation goes ahead if the folder is back.
    pub(crate) recheck: Option<Id>,
}

impl Dialog {
    /// The chooser lists destinations rather than sessions to switch to.
    pub(crate) fn choosing(&self) -> bool {
        self.moving.is_some() || self.closing.is_some()
    }

    /// A submitted move or close blocks further selection until it replies.
    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some() || self.close_busy
    }
}

/// Keep the original selection until success, even if a peer removes a row.
#[derive(Clone, Debug)]
pub(crate) struct Selection {
    pub(super) tabs: Vec<TabId>,
    /// The ID and name of the group that moves as a whole, with `tabs` as all
    /// of its tabs.
    group: Option<(Id, Arc<str>)>,
    /// A move was refused. From then on the group is taken as it is now, so
    /// that trying again moves what the heading says.
    refused: bool,
    /// The Tabs pane to return to when the move is cancelled.
    pane: tabs::Pane,
}

impl Selection {
    fn new(pane: tabs::Pane, tabs: Vec<TabId>) -> Self {
        Self {
            tabs,
            group: None,
            refused: false,
            pane,
        }
    }

    /// The name of the group that moves, and how many tabs it has.
    pub(crate) fn group(&self) -> Option<(&str, usize)> {
        let (_, name) = self.group.as_ref()?;
        Some((name, self.tabs.len()))
    }

    /// Take the group's name and tabs from the screen while it has the group.
    fn follow(&mut self, screen: &Screen) {
        if let Some((id, name)) = &mut self.group
            && let Some(group) = screen.groups.iter().find(|group| group.id == *id)
        {
            name.clone_from(&group.name);
            let tabs = tabs::Row::Group(*id).tabs(screen);
            self.tabs = tabs.map(|tab| tab.id).collect();
        }
    }
}

impl AppState {
    /// Choose the session to move `tabs` to, over the Tabs pane.
    pub(super) fn open_move(&mut self, pane: tabs::Pane, tabs: Vec<TabId>) -> Option<Intent> {
        self.choose_destination(Selection::new(pane, tabs))
    }

    /// Choose the session to move a whole group to, over the Tabs pane.
    pub(super) fn open_group_move(&mut self, pane: tabs::Pane, group: Id) -> Option<Intent> {
        let mut selection = Selection::new(pane, Vec::new());
        selection.group = Some((group, Arc::default()));
        selection.follow(&self.screen);
        self.choose_destination(selection)
    }

    fn choose_destination(&mut self, selection: Selection) -> Option<Intent> {
        self.screen.session.as_ref()?;
        self.modal = Some(Modal::Sessions(Box::new(Dialog {
            moving: Some(selection),
            loading: true,
            ..Default::default()
        })));
        self.focus = Some(Control::SessionList);
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::ListSessions(None)))
    }

    pub(super) fn cancel_move(&mut self) -> Option<Intent> {
        let Some(Modal::Sessions(d)) = &self.modal else {
            return None;
        };
        if d.pending.as_ref().is_some_and(|gate| !gate.dismiss()) {
            return None;
        }
        let pane = d.moving.as_ref()?.pane.clone();
        self.show_tabs(pane, Control::TabList);
        Some(Intent::Editor(Action::DismissSessions))
    }

    /// Bring a group that is to be moved up to date once a move was refused.
    pub(super) fn follow_move(&mut self) {
        if let Some(Modal::Sessions(dialog)) = &mut self.modal
            && let Some(selection) = &mut dialog.moving
            && selection.refused
        {
            selection.follow(&self.screen);
        }
    }

    /// See [`Dialog::lost`].
    pub(super) fn follow_shown_session(&mut self) {
        let shown = self.screen.session.as_ref().map(|row| row.id);
        if let Some(Modal::Sessions(dialog)) = &mut self.modal
            && dialog.lost
            && let Some(row) = dialog.rows.iter().position(|row| Some(row.id) == shown)
        {
            dialog.highlight = row;
            dialog.lost = false;
        }
    }

    pub(super) fn move_reply(&mut self, gate: &Arc<RequestGate>, result: Result<(), String>) {
        let Some(Modal::Sessions(d)) = &mut self.modal else {
            return;
        };
        if !d.pending.as_ref().is_some_and(|p| Arc::ptr_eq(p, gate)) {
            return;
        }
        self.capture = None;
        self.dirty = true;
        if let Err(error) = result {
            d.pending = None;
            d.error = Some(error);
            d.click = None;
            if let Some(selection) = &mut d.moving {
                selection.refused = true;
            }
            self.focus = Some(Control::SessionList);
            self.follow_move();
        } else {
            self.modal = None;
            self.opener = None;
            self.focus = Some(Control::Content);
        }
    }

    pub(super) fn open_sessions(&mut self) -> Option<Intent> {
        self.screen.session.as_ref()?;
        self.opener = self.focus;
        self.focus = Some(Control::SessionList);
        self.modal = Some(Modal::Sessions(Box::new(Dialog {
            loading: true,
            ..Default::default()
        })));
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::ListSessions(None)))
    }

    /// A listing arrived. Returns the activation of a row that was waiting
    /// for it ([`Dialog::recheck`]) when its folder is back.
    pub(super) fn sessions_reply(
        &mut self,
        rows: Arc<[SessionRow]>,
        next: Option<Cursor>,
    ) -> Option<Intent> {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        let recheck = dialog.recheck.take();
        let excluded = match &dialog.closing {
            Some(parent) => Some(parent.session),
            None if dialog.moving.is_some() => self.screen.session.as_ref().map(|s| s.id),
            None => None,
        };
        let rows = if dialog.choosing() {
            rows.iter()
                .filter(|row| Some(row.id) != excluded)
                .cloned()
                .collect()
        } else {
            rows
        };
        let shown = self.screen.session.as_ref().map(|row| row.id);
        if dialog.loading || dialog.rows != rows || dialog.next != next {
            let selected = if dialog.loading {
                dialog
                    .current
                    .is_none()
                    .then(|| self.screen.session.as_ref().map(|row| row.id))
                    .flatten()
            } else {
                dialog.rows.get(dialog.highlight).map(|row| row.id)
            };
            let position = rows.iter().position(|row| Some(row.id) == selected);
            if dialog.choosing()
                && !dialog.loading
                && position.is_none()
                && (selected.is_some() || dialog.error.is_some())
            {
                dialog.error = Some("Destination gone. Choose again.".into());
                dialog.highlight = rows.len();
            } else {
                let is_shown = |row: &SessionRow| Some(row.id) == shown;
                dialog.lost = !dialog.loading
                    && position.is_none()
                    && selected.is_some()
                    && selected == shown;
                let shown = || rows.iter().position(is_shown);
                dialog.highlight = position.or_else(shown).unwrap_or_default();
            }
            dialog.rows = rows;
            dialog.next = next;
            dialog.loading = false;
            dialog.click = None;
            dialog.revision = dialog.revision.wrapping_add(1);
            self.capture = None;
            self.dirty = true;
        }
        let row = dialog.rows.iter().find(|row| Some(row.id) == recheck)?;
        if let Some(error) = &row.folder_error
            && (dialog.choosing() || !row.can_be_shown())
        {
            let next_step = if dialog.choosing() {
                "choose another session"
            } else {
                "close the session"
            };
            dialog.error = Some(format!(
                "{}: {error}. Restore the folder or {next_step}.",
                row.label
            ));
            dialog.click = None;
            self.dirty = true;
            return None;
        }
        let id = row.id;
        self.select_session(id)
    }

    pub(super) fn session_click(&mut self, id: Id, line: u16) -> Option<Intent> {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.loading || dialog.busy() {
            return None;
        }
        dialog.highlight = dialog.rows.iter().position(|row| row.id == id)?;
        let now = Instant::now();
        let double = dialog.click.is_some_and(|(old, row, at)| {
            old == id && row == line && now.duration_since(at) <= CLICK_INTERVAL
        });
        dialog.click = (!double).then_some((id, line, now));
        self.focus = Some(Control::SessionList);
        self.dirty = true;
        double.then(|| self.select_session(id)).flatten()
    }

    fn select_session(&mut self, id: Id) -> Option<Intent> {
        // A folder session whose folder was missing can not be given tabs, nor be
        // entered without kept edits. The mark may be stale (the folder restored since
        // the listing), so list again; the reply goes ahead or explains.
        if let Some(Modal::Sessions(d)) = &mut self.modal
            && let Some(row) = d.rows.iter().find(|row| row.id == id)
            && row.folder_error.is_some()
            && (d.choosing() || !row.can_be_shown())
        {
            d.recheck = Some(id);
            d.error = None;
            d.click = None;
            self.dirty = true;
            return Some(Intent::Editor(Action::ListSessions(d.current)));
        }
        if let Some(Modal::Sessions(d)) = &self.modal
            && d.closing.is_some()
        {
            let row = d.rows.iter().find(|r| r.id == id)?.clone();
            return self.close_move_to(&row);
        }
        if let Some(Modal::Sessions(d)) = &mut self.modal
            && let Some(selection) = &d.moving
        {
            let row = d.rows.iter().find(|r| r.id == id)?;
            let source = self.screen.session.as_ref()?;
            let gate = Arc::new(RequestGate::default());
            let request = MoveRequest {
                source: (source.id, source.membership),
                destination: (row.id, row.membership),
                tabs: selection.tabs.clone(),
                group: selection.group.as_ref().map(|(id, _)| *id),
                gate: gate.clone(),
            };
            d.pending = Some(gate);
            d.error = None;
            d.click = None;
            self.capture = None;
            self.dirty = true;
            self.revoke_clipboard_target();
            return Some(Intent::Editor(Action::MoveTabs(request)));
        }
        self.modal = None;
        self.close_search();
        self.revoke_clipboard_target();
        self.tab_change(Action::SelectSession(id))
    }

    pub(super) fn sessions_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        if matches!(
            command,
            Command::Tab | Command::FocusNext | Command::FocusPrevious
        ) {
            let backwards = command == Command::FocusPrevious;
            self.focus = match &self.modal {
                Some(Modal::Sessions(dialog)) => {
                    let row = dialog.rows.get(dialog.highlight).map(|row| row.id);
                    layout.next_in_sessions(self.focus, backwards, row)
                }
                _ => layout.next(self.focus, backwards),
            };
            self.dirty = true;
            return None;
        }
        if let Some(Modal::SessionName { session, text }) = &mut self.modal {
            match command {
                Command::Backspace if self.focus == Some(Control::PathField) => {
                    self.edit_field(FieldEdit::Backspace)
                }
                Command::SelectAll if self.focus == Some(Control::PathField) => {
                    text.clear();
                    self.dirty = true;
                }
                Command::Activate | Command::Newline
                    if matches!(self.focus, Some(Control::PathField | Control::PathSubmit)) =>
                {
                    if let Some(paste) = &mut self.field_paste {
                        paste.submit = true;
                        return None;
                    }
                    let name = text.clone();
                    let action = match session.take() {
                        Some(row) => Action::RenameSession(row.id, row.name, name),
                        None => {
                            self.close_search();
                            self.revoke_clipboard_target();
                            Action::NewSession(name)
                        }
                    };
                    self.modal = None;
                    return self.tab_change(action);
                }
                _ => {}
            }
            return None;
        }
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.loading || dialog.busy() {
            return None;
        }
        match command {
            Command::Move(movement, _) => {
                dialog.error = None;
                let rows = layout.list_rows() as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                dialog.highlight = dialog
                    .highlight
                    .saturating_add_signed(delta)
                    .min(dialog.rows.len().saturating_sub(1));
                dialog.click = None;
                self.focus = Some(Control::SessionList);
                self.dirty = true;
            }
            Command::Activate | Command::Newline | Command::SelectRow => {
                let row = dialog.rows.get(dialog.highlight).cloned();
                match self.focus? {
                    Control::TabListBack if dialog.closing.is_some() => {
                        return self.close_chooser_back();
                    }
                    Control::TabListBack => return self.cancel_move(),
                    Control::SessionBack => return self.command(Command::Cancel, layout),
                    Control::SessionClose => {
                        let row = row.filter(|row| !row.default)?;
                        return self.open_close(&row);
                    }
                    Control::SessionReconnect(id) => {
                        dialog.highlight = dialog.rows.iter().position(|row| row.id == id)?;
                        self.dirty = true;
                        return Some(Intent::Editor(Action::Reconnect(id)));
                    }
                    Control::SessionList | Control::SessionSwitch | Control::MoveHere => {
                        return self.select_session(row?.id);
                    }
                    Control::SessionNew | Control::SessionRename => {
                        let session = if self.focus == Some(Control::SessionRename) {
                            Some(row.filter(|row| !row.default)?)
                        } else {
                            None
                        };
                        let text = session
                            .as_ref()
                            .and_then(|row| row.name.clone())
                            .unwrap_or_default();
                        self.reset_path_field();
                        self.modal = Some(Modal::SessionName { session, text });
                        self.focus = Some(Control::PathField);
                        self.dirty = true;
                    }
                    Control::SessionNext | Control::SessionPrevious => {
                        if self.focus == Some(Control::SessionNext) {
                            let next = dialog.next?;
                            dialog.previous.push(dialog.current);
                            dialog.current = Some(next);
                        } else {
                            dialog.current = dialog.previous.pop()?;
                        }
                        dialog.loading = true;
                        dialog.error = None;
                        self.focus = Some(Control::SessionList);
                        self.dirty = true;
                        return Some(Intent::Editor(Action::ListSessions(dialog.current)));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        clicks::tests::{age_last_click, spared_buttons},
        groups::tests::{
            AREA, click, click_in, click_on, dialog_rows, follow, group, key, layout,
            missed_click_in, session, update,
        },
        tabs::tests::{current, open_at, press, row},
    };
    use ratatui::layout::Rect;

    fn session_row(name: &str, default: bool) -> SessionRow {
        SessionRow {
            id: Id::fresh().unwrap(),
            membership: 1,
            label: name.into(),
            name: (!default).then(|| name.into()),
            default,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        }
    }

    fn render(app: &mut AppState, area: Rect) -> (LayoutSnapshot, ratatui::buffer::Buffer) {
        use ratatui::{Terminal, backend::TestBackend};
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        (layout, terminal.backend().buffer().clone())
    }

    /// ede exchanges a session that was made for a folder for the one that already
    /// has it. The list can say so before the screen does.
    #[test]
    fn the_highlight_stays_on_the_session_on_screen_when_it_is_exchanged() {
        let [first, made, found] = [("default", true), ("site", false), ("web1", false)]
            .map(|(name, is)| session_row(name, is));
        let highlight = |app: &AppState| match &app.modal {
            Some(Modal::Sessions(dialog)) => dialog.rows[dialog.highlight].label.clone(),
            _ => panic!("no dialog"),
        };
        for is_screen_first in [false, true] {
            let mut app = session("a", "a");
            app.screen.session = Some(made.clone());
            app.modal = Some(Modal::Sessions(Box::default()));
            app.sessions_reply(vec![first.clone(), made.clone()].into(), None);
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.highlight = 1;
            }
            let mut screen = app.screen.clone();
            screen.session = Some(found.clone());
            let listed = vec![first.clone(), found.clone()];
            if is_screen_first {
                app.update(screen, false);
                app.sessions_reply(listed.into(), None);
            } else {
                app.sessions_reply(listed.into(), None);
                app.update(screen, false);
            }
            assert_eq!(&*highlight(&app), "web1", "{is_screen_first}");
            // It is over, and the user can go on.
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.highlight = 0;
            }
            app.update(app.screen.clone(), false);
            assert_eq!(&*highlight(&app), "default");
        }
    }

    /// U2, U3. Back sits at the bottom left; the actions are right-aligned
    /// with one-cell gaps and keep their places when the highlight hides
    /// Rename and Close Session, which shrinks to Close at 40×8.
    #[test]
    fn sessions_buttons_are_right_aligned_colored_and_stable() {
        use ratatui::style::Color;
        let rows = vec![session_row("default", true), session_row("Work", false)];
        for (area, close, above) in [
            (Rect::new(0, 0, 80, 24), "Close Session", 0),
            (Rect::new(0, 0, 40, 8), "Close", 1),
        ] {
            let mut app = AppState::new();
            app.screen.session = Some(rows[1].clone());
            app.modal = Some(Modal::Sessions(Box::default()));
            app.sessions_reply(rows.clone().into(), None);
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.highlight = 1;
            }
            app.focus = Some(Control::SessionList);
            let (layout, buffer) = render(&mut app, area);
            let overlay = layout.overlay.unwrap();
            let right = overlay.right() - 1;
            let bottom = overlay.bottom() - 2;
            assert_eq!(
                layout.target_area(Control::SessionBack),
                Some(Rect::new(overlay.x + 1, bottom, 6, 1)),
                "Back at {area:?}"
            );
            assert_eq!(buffer[(overlay.x + 2, bottom)].symbol(), "B");
            assert_eq!(buffer[(overlay.x + 2, bottom)].fg, Color::Reset, "Back");
            let close_width = close.len() as u16 + 2;
            let y = bottom - above;
            let mut x = right - (5 + 8 + 8 + close_width + 3);
            let mut places = Vec::new();
            for (control, width, color) in [
                (Control::SessionNew, 5, Color::Green),
                (Control::SessionRename, 8, crate::ui::ACCENT_ORANGE),
                (Control::SessionSwitch, 8, crate::ui::ACCENT_BLUE),
                (Control::SessionClose, close_width, Color::Red),
            ] {
                assert_eq!(
                    layout.target_area(control),
                    Some(Rect::new(x, y, width, 1)),
                    "{control:?} at {area:?}"
                );
                assert_eq!(buffer[(x + 1, y)].fg, color, "{control:?}");
                places.push((control, x));
                x += width + 1;
            }
            assert_eq!(x - 1, right, "right-aligned at {area:?}");
            let shown: String = (right - close_width..right)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            assert_eq!(shown, format!("[{close}]"));
            assert!(layout.list_rows() >= 1, "a list row stays at {area:?}");
            assert_eq!(
                buffer[(overlay.x, overlay.y)].fg,
                crate::ui::ACCENT_ORANGE,
                "border"
            );
            let row = layout.target_area(Control::SessionRow(rows[1].id)).unwrap();
            let cell = &buffer[(row.right() - 1, row.y)];
            let bar = (Color::Cyan, Color::Indexed(16));
            assert_eq!((cell.bg, cell.fg), bar, "row bar");
            for pair in [
                Control::SessionList,
                Control::SessionBack,
                Control::SessionNew,
                Control::SessionRename,
                Control::SessionSwitch,
                Control::SessionClose,
            ]
            .windows(2)
            {
                assert_eq!(layout.next(Some(pair[0]), false), Some(pair[1]));
            }

            // `default` hides Rename and Close; the others stay where they were.
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.highlight = 0;
            }
            let (layout, _) = render(&mut app, area);
            assert!(!layout.contains(Control::SessionRename));
            assert!(!layout.contains(Control::SessionClose));
            for (control, x) in places {
                if let Some(target) = layout.target_area(control) {
                    assert_eq!(target.x, x, "{control:?} moved");
                }
            }
            assert!(layout.contains(Control::SessionSwitch));

            // Back dismisses the pane like Escape.
            app.focus = Some(Control::SessionBack);
            assert!(matches!(
                app.command(Command::Activate, &layout),
                Some(Intent::Editor(Action::DismissSessions))
            ));
            assert!(app.modal.is_none());
        }
    }

    /// U3. At 40×8 with a notice and paging the list would lose its last
    /// row, so Back is left out; Escape still dismisses the pane.
    #[test]
    fn sessions_back_yields_the_last_list_row() {
        let rows = vec![session_row("default", true), session_row("Work", false)];
        let mut app = AppState::new();
        app.modal = Some(Modal::Sessions(Box::default()));
        app.sessions_reply(rows.into(), Some(Cursor::sample()));
        if let Some(Modal::Sessions(dialog)) = &mut app.modal {
            dialog.error = Some("Busy: input rejected; retry when ready".into());
        }
        let (layout, _) = render(&mut app, Rect::new(0, 0, 40, 8));
        assert!(!layout.contains(Control::SessionBack));
        assert_eq!(layout.list_rows(), 1);
        let (layout, _) = render(&mut app, Rect::new(0, 0, 80, 24));
        assert!(layout.contains(Control::SessionBack));
    }

    /// F4. A folder session shows its folder after its name. One whose folder
    /// is missing shows the reason in red, has no Switch, and Enter explains
    /// instead of switching; Rename and Close stay available.
    #[test]
    fn folder_rows_show_their_folder_and_missing_folders_cannot_switch() {
        use ratatui::style::{Color, Modifier};
        let mut folder = session_row("src", false);
        folder.folder = Some("/home/user/src".into());
        let mut broken = session_row("gone", false);
        broken.folder = Some("/home/user/gone".into());
        broken.folder_error = Some("Folder not found".into());
        let rows = vec![session_row("default", true), folder.clone(), broken.clone()];
        let mut app = AppState::new();
        app.screen.session = Some(rows[0].clone());
        app.modal = Some(Modal::Sessions(Box::default()));
        app.sessions_reply(rows.into(), None);
        app.focus = Some(Control::SessionList);
        let (layout, buffer) = render(&mut app, Rect::new(0, 0, 80, 24));
        let line = |id| {
            let area = layout.target_area(Control::SessionRow(id)).unwrap();
            let text: String = (area.x..area.right())
                .map(|x| buffer[(x, area.y)].symbol())
                .collect();
            (area, text)
        };
        let (area, text) = line(folder.id);
        assert!(text.starts_with("  src  /home/user/src"), "{text:?}");
        assert!(
            buffer[(area.x + 7, area.y)]
                .modifier
                .contains(Modifier::DIM)
        );
        let (area, text) = line(broken.id);
        assert!(text.starts_with("  gone  ! Folder not found"), "{text:?}");
        assert_eq!(buffer[(area.x + 8, area.y)].fg, Color::Red);

        if let Some(Modal::Sessions(dialog)) = &mut app.modal {
            dialog.highlight = 2;
        }
        let (layout, _) = render(&mut app, Rect::new(0, 0, 80, 24));
        assert!(!layout.contains(Control::SessionSwitch));
        assert!(layout.contains(Control::SessionRename));
        assert!(layout.contains(Control::SessionClose));
        // Enter checks the folder again (F08): a fresh listing that still
        // marks it explains instead of switching.
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::ListSessions(None)))
        ));
        let rows = vec![session_row("default", true), folder.clone(), broken.clone()];
        assert!(app.sessions_reply(rows.into(), None).is_none());
        let Some(Modal::Sessions(dialog)) = &app.modal else {
            panic!("the pane stays open");
        };
        assert_eq!(
            dialog.error.as_deref(),
            Some("gone: Folder not found. Restore the folder or close the session.")
        );

        // With kept edits it can be entered, since there is no other way to them.
        broken.kept = 1;
        let rows = vec![session_row("default", true), folder, broken.clone()];
        app.sessions_reply(rows.into(), None);
        let (layout, _) = render(&mut app, Rect::new(0, 0, 80, 24));
        assert!(layout.contains(Control::SessionSwitch));
        let intent = app.command(Command::Activate, &layout);
        assert!(
            matches!(intent, Some(Intent::Editor(Action::SelectSession(id))) if id == broken.id),
            "{intent:?}"
        );
        assert!(app.modal.is_none());
    }

    /// F08. A folder restored while Sessions is open: Enter on its marked
    /// row lists again and, with the folder back, switches to it.
    #[test]
    fn enter_on_a_restored_folder_switches() {
        let mut broken = session_row("gone", false);
        broken.folder = Some("/home/user/gone".into());
        broken.folder_error = Some("Folder not found".into());
        let mut app = AppState::new();
        app.screen.session = Some(session_row("default", true));
        app.modal = Some(Modal::Sessions(Box::default()));
        app.sessions_reply(
            vec![session_row("default", true), broken.clone()].into(),
            None,
        );
        if let Some(Modal::Sessions(dialog)) = &mut app.modal {
            dialog.highlight = 1;
        }
        app.focus = Some(Control::SessionList);
        let (layout, _) = render(&mut app, Rect::new(0, 0, 80, 24));
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::ListSessions(None)))
        ));
        let mut restored = broken.clone();
        restored.folder_error = None;
        let intent = app.sessions_reply(vec![session_row("default", true), restored].into(), None);
        assert!(
            matches!(intent, Some(Intent::Editor(Action::SelectSession(id))) if id == broken.id),
            "{intent:?}"
        );
        assert!(app.modal.is_none());
    }

    /// F13. Move Here is not offered for a session whose folder is missing,
    /// and Enter on it checks again and refuses while it is still missing.
    #[test]
    fn missing_folders_are_not_move_destinations() {
        let source = session_row("Source", false);
        let mut broken = session_row("gone", false);
        broken.folder = Some("/home/user/gone".into());
        broken.folder_error = Some("Folder not found".into());
        broken.kept = 1;
        let tab = TabId(3);
        let mut app = AppState::new();
        app.screen.session = Some(source.clone());
        app.modal = Some(Modal::Sessions(Box::new(Dialog {
            moving: Some(Selection::new(tabs::Pane::new(&app.screen), vec![tab])),
            loading: true,
            ..Default::default()
        })));
        app.sessions_reply(vec![source.clone(), broken.clone()].into(), None);
        app.focus = Some(Control::SessionList);
        let (layout, _) = render(&mut app, Rect::new(0, 0, 80, 24));
        assert!(!layout.contains(Control::MoveHere));
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::ListSessions(None)))
        ));
        assert!(
            app.sessions_reply(vec![source, broken].into(), None)
                .is_none()
        );
        let Some(Modal::Sessions(dialog)) = &app.modal else {
            panic!("the chooser stays open");
        };
        assert_eq!(
            dialog.error.as_deref(),
            Some("gone: Folder not found. Restore the folder or choose another session.")
        );
        assert!(dialog.pending.is_none(), "nothing was moved");
    }

    /// U3. The destination chooser and the name dialog put Back or Cancel at
    /// the left and the confirming button at the right.
    #[test]
    fn chooser_and_name_dialog_put_dismissal_left() {
        use ratatui::style::Color;
        let source = session_row("Source", false);
        let target = session_row("Target", false);
        let tab = TabId(3);
        let mut app = AppState::new();
        app.screen.session = Some(source.clone());
        app.modal = Some(Modal::Sessions(Box::new(Dialog {
            moving: Some(Selection::new(tabs::Pane::new(&app.screen), vec![tab])),
            rows: vec![target].into(),
            ..Default::default()
        })));
        app.focus = Some(Control::SessionList);
        for area in [Rect::new(0, 0, 80, 24), Rect::new(0, 0, 40, 8)] {
            let (layout, buffer) = render(&mut app, area);
            let overlay = layout.overlay.unwrap();
            let bottom = overlay.bottom() - 2;
            assert_eq!(
                layout.target_area(Control::TabListBack),
                Some(Rect::new(overlay.x + 1, bottom, 6, 1))
            );
            let here = layout.target_area(Control::MoveHere).unwrap();
            assert_eq!((here.right(), here.y), (overlay.right() - 1, bottom));
            assert_eq!(buffer[(here.x + 1, bottom)].fg, Color::Green);
            assert_eq!(
                buffer[(overlay.x, overlay.y)].fg,
                crate::ui::ACCENT_ORANGE,
                "chooser border"
            );
            let row = layout.target_area(Control::SessionList).unwrap();
            let cell = &buffer[(row.right() - 1, row.y)];
            assert_eq!(
                (cell.bg, cell.fg),
                (Color::Cyan, Color::Indexed(16)),
                "chooser row bar"
            );
            assert_eq!(
                layout.next(Some(Control::TabListBack), false),
                Some(Control::MoveHere)
            );
        }

        app.modal = Some(Modal::SessionName {
            session: None,
            text: String::new(),
        });
        app.focus = Some(Control::PathField);
        let (layout, buffer) = render(&mut app, Rect::new(0, 0, 40, 8));
        let overlay = layout.overlay.unwrap();
        let bottom = overlay.bottom() - 2;
        assert_eq!(
            layout.target_area(Control::PathCancel),
            Some(Rect::new(overlay.x + 1, bottom, 8, 1))
        );
        let ok = layout.target_area(Control::PathSubmit).unwrap();
        assert_eq!(ok, Rect::new(overlay.right() - 5, bottom, 4, 1));
        assert_eq!(buffer[(ok.x + 1, bottom)].fg, Color::Green);
        assert_eq!(buffer[(overlay.x, overlay.y)].fg, crate::ui::ACCENT_ORANGE);
    }

    /// A deleted destination and a replacement with the same name have different IDs.
    #[test]
    fn move_tabs_lost_destination_requires_fresh_selection() {
        let row = |name: &str| SessionRow {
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
        };
        let mut app = AppState::new();
        app.screen.session = Some(row("Source"));
        let old = row("Target");
        let replacement = row("Target");
        let tab = TabId(7);
        app.modal = Some(Modal::Sessions(Box::new(Dialog {
            moving: Some(Selection::new(tabs::Pane::new(&app.screen), vec![tab])),
            rows: vec![old.clone()].into(),
            ..Default::default()
        })));
        let area = Rect::new(0, 0, 40, 8);
        assert!(app.session_click(old.id, 2).is_none());
        app.sessions_reply(Arc::from([]), None);
        app.sessions_reply(vec![replacement.clone()].into(), None);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(!layout.contains(Control::MoveHere));
        assert!(app.sessions_command(Command::Activate, &layout).is_none());
        assert!(app.session_click(replacement.id, 2).is_none());
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        let Some(Intent::Editor(Action::MoveTabs(request))) =
            app.sessions_command(Command::Activate, &layout)
        else {
            panic!("explicit selection must enable Move")
        };
        assert_eq!(request.destination.0, replacement.id);
        assert_eq!(request.tabs, [tab]);
    }

    const DOCS: &str = "*p Docs:a Docs:b Docs:c Text:d x";

    /// Press **Move to Session** on the row of the group Docs, and list the
    /// window's own session and the session Target, whose row this returns.
    fn choosing(app: &mut AppState) -> SessionRow {
        open_at(app, "Docs");
        assert!(matches!(
            press(app, tabs::Button::Move),
            Some(Intent::Editor(Action::ListSessions(None)))
        ));
        let target = session_row("Target", false);
        let own = app.screen.session.clone().unwrap();
        assert!(
            app.sessions_reply(vec![own, target.clone()].into(), None)
                .is_none()
        );
        target
    }

    fn move_request(intent: Option<Intent>) -> MoveRequest {
        match intent {
            Some(Intent::Editor(Action::MoveTabs(request))) => request,
            intent => panic!("expected a move: {intent:?}"),
        }
    }

    fn labels(app: &AppState, tabs: &[TabId]) -> String {
        let label = |id: &TabId| {
            let mut tabs = app.screen.tabs.iter();
            tabs.find(|tab| tab.id == *id).unwrap().label.to_string()
        };
        tabs.iter().map(label).collect::<Vec<_>>().join(" ")
    }

    fn heading(app: &mut AppState, area: Rect) -> String {
        let row = dialog_rows(app, area).swap_remove(0);
        let text = row.trim_matches(|ch| "╭╮┌┐─".contains(ch));
        text.trim().to_owned()
    }

    fn move_error(app: &AppState) -> Option<&str> {
        match &app.modal {
            Some(Modal::Sessions(dialog)) => dialog.error.as_deref(),
            modal => panic!("no session is being chosen: {modal:?}"),
        }
    }

    /// C1, C10: Enter, a double-click and **Move Here** ask for the whole group
    /// to move, and the finished move returns to the editor.
    #[test]
    fn a_group_moves_from_its_row() {
        type Choose = fn(&mut AppState, &SessionRow) -> Option<Intent>;
        let enter: Choose = |app, _| key(app, KeyCode::Enter);
        let twice: Choose = |app, target| {
            let row = Control::SessionRow(target.id);
            assert!(click_on(app, row).is_none());
            click_on(app, row)
        };
        let here: Choose = |app, _| click_on(app, Control::MoveHere);
        for choose in [enter, twice, here] {
            let mut app = session(DOCS, "x");
            let source = app.screen.session.clone().unwrap();
            let target = choosing(&mut app);
            let expected = "Move group Docs · 3 tabs to session";
            assert_eq!(heading(&mut app, AREA), expected);
            let request = move_request(choose(&mut app, &target));
            assert_eq!(request.group, Some(group(&app, "Docs")));
            assert_eq!(labels(&app, &request.tabs), "a b c");
            assert_eq!(request.source, (source.id, source.membership));
            assert_eq!(request.destination, (target.id, target.membership));
            // Until the answer nothing can be chosen again.
            assert!(choose_again(&mut app, &target).is_none());
            app.event(Event::Moved(request.gate, Ok(())));
            assert!(app.modal.is_none());
            assert_eq!(app.focus, Some(Control::Content));
        }
        // Tabs that move keep the heading they had.
        let mut app = session(DOCS, "x");
        open_at(&mut app, "x");
        assert!(press(&mut app, tabs::Button::Move).is_some());
        let target = session_row("Target", false);
        app.sessions_reply(vec![target].into(), None);
        assert_eq!(heading(&mut app, AREA), "Move to session");
        let request = move_request(key(&mut app, KeyCode::Enter));
        assert_eq!(request.group, None);
        assert_eq!(labels(&app, &request.tabs), "x");
    }

    fn choose_again(app: &mut AppState, target: &SessionRow) -> Option<Intent> {
        app.focus = Some(Control::SessionList);
        key(app, KeyCode::Enter).or_else(|| app.session_click(target.id, 2))
    }

    /// C10: Escape, **Back** and a click outside return to the pane with the
    /// group's row highlighted. Nothing was asked for.
    #[test]
    fn a_cancelled_group_move_returns_to_its_row() {
        type Cancel = fn(&mut AppState) -> Option<Intent>;
        let escape: Cancel = |app| key(app, KeyCode::Esc);
        let back: Cancel = |app| click_on(app, Control::TabListBack);
        let outside: Cancel = |app| click(app, 0, AREA.height - 2);
        for cancel in [escape, back, outside] {
            let mut app = session(DOCS, "x");
            choosing(&mut app);
            let intent = cancel(&mut app);
            assert!(
                matches!(intent, Some(Intent::Editor(Action::DismissSessions))),
                "{intent:?}"
            );
            assert_eq!(current(&app), Some(row(&app, "Docs")));
            assert_eq!(app.focus, Some(Control::TabList));
        }
    }

    /// C6: what moves is the group that the user saw when the list opened.
    /// Once that was refused, the heading and the next attempt have the group
    /// as it is by then.
    #[test]
    fn a_refused_group_move_takes_up_the_changed_group() {
        let refuse = |app: &mut AppState, request: MoveRequest, reason: &str| {
            app.event(Event::Moved(request.gate, Err(reason.into())));
            assert_eq!(move_error(app), Some(reason));
            assert_eq!(app.focus, Some(Control::SessionList));
        };
        const CHANGED: &str = "Group changed in another window. Try again.";
        let mut app = session(DOCS, "x");
        let target = choosing(&mut app);
        let docs = group(&app, "Docs");
        let added = "*p Docs:a Docs:b Docs:c Docs:x Text:d";
        // The change arrives before the attempt ...
        assert!(click_on(&mut app, Control::SessionRow(target.id)).is_none());
        update(&mut app, added);
        assert!(
            click_on(&mut app, Control::SessionRow(target.id)).is_none(),
            "a double-click does not span the change"
        );
        let seen = "Move group Docs · 3 tabs to session";
        assert_eq!(heading(&mut app, AREA), seen);
        let request = move_request(key(&mut app, KeyCode::Enter));
        assert_eq!(labels(&app, &request.tabs), "a b c");
        refuse(&mut app, request, CHANGED);
        let now = "Move group Docs · 4 tabs to session";
        assert_eq!(heading(&mut app, AREA), now);
        let request = move_request(key(&mut app, KeyCode::Enter));
        assert_eq!(request.group, Some(docs));
        assert_eq!(labels(&app, &request.tabs), "a b c x");
        // ... or after its refusal, and the group can have another name.
        refuse(&mut app, request, CHANGED);
        let mut screen = follow(&app, "*p Docs:b Docs:a Text:d x c");
        let mut groups = screen.groups.to_vec();
        groups[0].name = "Papers".into();
        screen.groups = groups.into();
        app.update(screen, false);
        let now = "Move group Papers · 2 tabs to session";
        assert_eq!(heading(&mut app, AREA), now);
        assert_eq!(move_error(&app), Some(CHANGED), "it stays until a key");
        let request = move_request(key(&mut app, KeyCode::Enter));
        assert_eq!(request.group, Some(docs));
        assert_eq!(labels(&app, &request.tabs), "b a");
        // A group that is gone cannot be moved. Its first tab has its place.
        update(&mut app, "*p Text:d x c b a");
        refuse(&mut app, request, "That group no longer exists.");
        assert_eq!(heading(&mut app, AREA), now);
        key(&mut app, KeyCode::Esc);
        assert_eq!(current(&app), Some(row(&app, "a")));
    }

    /// C6: the second click of a double-click on **Move Here** does not move
    /// what the group has become when the first one is refused. A later click
    /// does.
    #[test]
    fn a_double_click_moves_only_the_group_it_was_on() {
        let mut app = session(DOCS, "x");
        choosing(&mut app);
        let request = move_request(click_on(&mut app, Control::MoveHere));
        assert_eq!(labels(&app, &request.tabs), "a b c");
        update(&mut app, "*p Docs:a Docs:b Docs:c Docs:x Text:d");
        let changed = "Group changed in another window. Try again.";
        app.event(Event::Moved(request.gate, Err(changed.into())));
        for _ in 0..2 {
            assert!(click_on(&mut app, Control::MoveHere).is_none());
            assert_eq!(move_error(&app), Some(changed));
        }
        age_last_click(&mut app, CLICK_INTERVAL * 2);
        let request = move_request(click_on(&mut app, Control::MoveHere));
        assert_eq!(labels(&app, &request.tabs), "a b c x");
    }

    /// C10: **Back** leads to the pane, which can have its own **Back** in the
    /// same place. A double-click closes the list alone.
    #[test]
    fn a_double_click_on_back_returns_to_the_pane() {
        let back = Control::TabListBack;
        let mut same = 0;
        for (width, height) in (40..=100).flat_map(|width| [(width, 8), (width, 14), (width, 26)]) {
            let area = Rect::new(0, 0, width, height);
            let mut app = session(DOCS, "x");
            choosing(&mut app);
            let place = layout(&mut app, area).target_area(back).unwrap();
            let x = place.right() - 1;
            assert!(click_in(&mut app, area, x, place.y).is_some());
            let there = layout(&mut app, area).hit(x, place.y);
            for _ in 0..2 {
                assert!(click_in(&mut app, area, x, place.y).is_none());
                assert_eq!(current(&app), Some(row(&app, "Docs")), "{area}");
            }
            if there == Some(back) {
                same += 1;
                age_last_click(&mut app, CLICK_INTERVAL * 2);
                assert!(click_in(&mut app, area, x, place.y).is_none());
                assert!(app.modal.is_none(), "{area}");
            }
        }
        assert!(same > 0);
    }

    /// The second click of a double-click starts over when the group changed
    /// between the two, also when no tab came, went or changed its place.
    #[test]
    fn a_double_click_does_not_span_a_change_of_the_group() {
        let mut app = session("Docs:a Docs:b Text:c x", "x");
        let target = Control::SessionRow(choosing(&mut app).id);
        assert!(click_on(&mut app, target).is_none());
        update(&mut app, "Docs:a Text:b Text:c x");
        assert!(click_on(&mut app, target).is_none());
        assert!(click_on(&mut app, target).is_some());
    }

    /// A click on a session, or on the arrow to the next page, chooses what the
    /// buttons below are for. The second click of a double-click presses none of
    /// them, also when it is a cell off.
    #[test]
    fn a_double_click_on_a_session_presses_no_button() {
        let page = |first: usize| -> Arc<[SessionRow]> {
            let rows = first..first + 9;
            rows.map(|n| session_row(&n.to_string(), false)).collect()
        };
        let mut spared = Vec::new();
        for (moving, more) in [(false, false), (true, false), (false, true)] {
            let start = || {
                let mut app = session(DOCS, "x");
                let tabs = || Selection::new(tabs::Pane::new(&app.screen), vec![TabId(1)]);
                let moving = moving.then(tabs);
                app.modal = Some(Modal::Sessions(Box::new(Dialog {
                    moving,
                    ..Default::default()
                })));
                app.sessions_reply(page(1), more.then(Cursor::sample));
                app
            };
            for (width, height) in [(40, 8), (45, 9), (80, 8)] {
                let area = Rect::new(0, 0, width, height);
                spared.extend(spared_buttons(area, start, |app, intent| {
                    if let Some(Intent::Editor(Action::ListSessions(Some(_)))) = intent {
                        app.sessions_reply(page(10), None);
                    }
                }));
            }
        }
        for button in [
            Control::SessionSwitch,
            Control::SessionRename,
            Control::SessionClose,
            Control::MoveHere,
        ] {
            let beside = |pair: &_| matches!(pair, (Control::SessionRow(_), is) if *is == button);
            assert!(spared.iter().any(beside), "{button:?}");
        }
        assert!(spared.contains(&(Control::SessionNext, Control::SessionRename)));
    }

    /// The first click on **Move to Session** opens the list, and the second
    /// one of a double-click is then over something else. That can be **Move
    /// Here**, also when it is a cell beside the first. It chooses nothing, and
    /// neither does a later click below the last session.
    #[test]
    fn only_a_choice_moves_the_group() {
        let asked = |app: &AppState| match &app.modal {
            Some(Modal::Sessions(dialog)) => dialog.pending.is_some(),
            modal => panic!("the list closed: {modal:?}"),
        };
        let (mut buttons, mut beside, mut blanks) = (0, 0, 0);
        for (width, height) in (40..=100).flat_map(|width| [(width, 8), (width, 14), (width, 26)]) {
            let area = Rect::new(0, 0, width, height);
            for (name, end) in [("Docs", false), ("Docs", true), ("x", false), ("x", true)] {
                let mut app = session(DOCS, "x");
                open_at(&mut app, name);
                let button = Control::TabsButton(tabs::Button::Move);
                let place = layout(&mut app, area).target_area(button).unwrap();
                let at = (if end { place.right() - 1 } else { place.x }, place.y);
                assert!(click_in(&mut app, area, at.0, at.1).is_some());
                let target = session_row("Target", false);
                app.sessions_reply(vec![target.clone()].into(), None);
                let below = layout(&mut app, area).hit(at.0, at.1);
                buttons += usize::from(below == Some(Control::MoveHere));
                for (dx, dy) in [(0, 0), (-1, -1), (1, -1), (-1, 1), (1, 1), (0, 0)] {
                    let at = (at.0.strict_add_signed(dx), at.1.strict_add_signed(dy));
                    let there = layout(&mut app, area).hit(at.0, at.1);
                    beside += usize::from(dy != 0 && there == Some(Control::MoveHere));
                    assert!(click_in(&mut app, area, at.0, at.1).is_none());
                    assert!(!asked(&app), "{width}x{height} {name}");
                }
                // One whose press the terminal left out is as quick, although
                // it is known only from its release.
                age_last_click(&mut app, CLICK_INTERVAL * 2);
                assert!(missed_click_in(&mut app, area, at.0, at.1).is_none());
                assert!(!asked(&app), "{width}x{height} {name}");
                // Too late for a double-click.
                age_last_click(&mut app, CLICK_INTERVAL * 2);
                let layout = layout(&mut app, area);
                let row = layout.target_area(Control::SessionRow(target.id)).unwrap();
                if layout.hit(row.x, row.y + 1) == Some(Control::SessionList) {
                    blanks += 1;
                    app.focus = Some(Control::TabListBack);
                    for _ in 0..2 {
                        assert!(click_in(&mut app, area, row.x, row.y + 1).is_none());
                        assert!(!asked(&app));
                        assert_eq!(app.focus, Some(Control::SessionList));
                    }
                }
                let here = layout.target_area(Control::MoveHere).unwrap();
                let request = move_request(click_in(&mut app, area, here.x, here.y));
                assert_eq!(request.group.is_some(), name == "Docs");
            }
        }
        let seen = [buttons, beside, blanks];
        assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    }

    /// The reason for a refusal has as many rows as it needs, and the sessions
    /// come after it. Where the window has no room, it is cut.
    #[test]
    fn a_long_refusal_leaves_the_sessions_readable() {
        const CHANGED: &str = "Group changed in another window. Try again.";
        const MISSING: &str =
            "work: Folder not found. Restore the folder or choose another session.";
        const WRAPPED: &[&str] = &["Group changed in another window.", "Try again.", "  Target"];
        for (width, height, paged, reason, expected) in [
            (100, 26, false, CHANGED, &[CHANGED, "  Target"] as &[&str]),
            (40, 14, true, CHANGED, WRAPPED),
            (40, 8, false, CHANGED, WRAPPED),
            (
                40,
                8,
                true,
                CHANGED,
                &["Group changed in another window. …", "  Target"],
            ),
            (
                40,
                14,
                false,
                MISSING,
                &[
                    "work: Folder not found. Restore",
                    "the folder or choose another",
                    "session.",
                    "  Target",
                ],
            ),
            (
                40,
                8,
                false,
                MISSING,
                &[
                    "work: Folder not found. Restore",
                    "the folder or choose another sess…",
                    "  Target",
                ],
            ),
        ] {
            let area = Rect::new(0, 0, width, height);
            let mut app = session(DOCS, "x");
            let target = choosing(&mut app);
            let request = move_request(key(&mut app, KeyCode::Enter));
            app.event(Event::Moved(request.gate, Err(reason.into())));
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.next = paged.then(Cursor::sample);
            }
            let rows = dialog_rows(&mut app, area);
            let shown = rows[1..=expected.len()].iter();
            let shown = shown.map(|row| row.trim_matches('│').trim_end());
            assert_eq!(shown.collect::<Vec<_>>(), expected, "{width}x{height}");
            // The row is where it is drawn.
            let before = LayoutSnapshot::signature(&app);
            let layout = layout(&mut app, area);
            let overlay = layout.overlay.unwrap();
            let line = overlay.y + expected.len() as u16;
            let hit = layout.hit(overlay.x + 3, line);
            assert_eq!(hit, Some(Control::SessionRow(target.id)));
            let list = layout.target_area(Control::SessionList).unwrap();
            assert_eq!(list.y, line, "the list starts below the notice");
            assert!(layout.contains(Control::TabListBack));
            // Another notice moves the rows, which drops a press on them.
            if let Some(Modal::Sessions(dialog)) = &mut app.modal {
                dialog.error = Some("Busy".into());
            }
            assert!(LayoutSnapshot::signature(&app) != before);
        }
    }

    /// The heading gives up its last words first and then the end of a long
    /// name, but never the number of tabs.
    #[test]
    fn a_narrow_heading_keeps_the_tab_count() {
        let long = "A-group-name-of-24-cells";
        for (name, width, expected) in [
            ("Docs", 42, "Move group Docs · 1 tab to session"),
            ("Docs", 41, "Move group Docs · 1 tab"),
            (
                long,
                80,
                "Move group A-group-name-of-24-cells · 1 tab to session",
            ),
            (long, 40, "Move group A-group-name… · 1 tab"),
        ] {
            let mut app = session(&format!("{name}:a x"), "x");
            open_at(&mut app, name);
            press(&mut app, tabs::Button::Move);
            let area = Rect::new(0, 0, width, 8);
            assert_eq!(heading(&mut app, area), expected, "{width}");
        }
    }

    /// While a move waits, only its own gate's note is shown; a failure
    /// during a move or a Move All close stays in the chooser with the
    /// reason instead of replacing it.
    #[test]
    fn move_waiting_and_failure_stay_in_the_chooser() {
        let tab = TabId(7);
        let gate = Arc::new(RequestGate::default());
        let mut app = AppState::new();
        app.modal = Some(Modal::Sessions(Box::new(Dialog {
            moving: Some(Selection::new(tabs::Pane::new(&app.screen), vec![tab])),
            pending: Some(gate.clone()),
            rows: vec![session_row("Target", false)].into(),
            loading: true,
            ..Default::default()
        })));
        let error = |app: &AppState| match &app.modal {
            Some(Modal::Sessions(dialog)) => (dialog.error.clone(), dialog.loading),
            other => panic!("the chooser closed: {other:?}"),
        };
        app.event(Event::MoveWaiting(
            Arc::new(RequestGate::default()),
            "other".into(),
        ));
        assert_eq!(error(&app), (None, true), "another move's note is ignored");
        app.event(Event::MoveWaiting(gate, "Waiting for Target".into()));
        assert_eq!(error(&app), (Some("Waiting for Target".into()), true));
        app.event(Event::Failure("Target is full".into()));
        assert_eq!(error(&app), (Some("Target is full".into()), false));

        let mut app = AppState::new();
        app.modal = Some(Modal::Sessions(Box::new(Dialog {
            closing: Some(Box::new(super::super::closing::Dialog {
                session: Id::fresh().unwrap(),
                label: "Work".into(),
                server: None,
                summary: None,
                stage: super::super::closing::Stage::Working,
                note: None,
                committing: false,
            })),
            close_busy: true,
            ..Default::default()
        })));
        app.event(Event::Failure("Move All failed".into()));
        let Some(Modal::Sessions(dialog)) = &app.modal else {
            panic!("the chooser closed");
        };
        assert!(!dialog.close_busy);
        assert_eq!(dialog.error.as_deref(), Some("Move All failed"));

        let mut app = AppState::new();
        app.modal = Some(Modal::Sessions(Box::default()));
        app.event(Event::Failure("plain".into()));
        assert!(
            matches!(&app.modal, Some(Modal::Details(message, None)) if message == "plain"),
            "outside a move a failure is shown on its own"
        );
    }

    /// The answer to the last close comes while the user chooses where to move
    /// tabs. The chooser says why it failed, and the status row that another
    /// window keeps the tab. Nothing is said again when the tab goes.
    #[test]
    fn a_close_that_fails_during_a_move_is_told_once() {
        use crate::editor::After;
        let tab = TabId(2);
        let failed = Event::RemoveFailed(tab, "why".into());
        let kept = Event::RemoveKept {
            tab,
            name: "b".into(),
            reason: "why".into(),
        };
        let named = "Another window keeps b open. Save or close it in that window.";
        for (answer, told, row) in [(failed, Some("why"), None), (kept, None, Some(named))] {
            let mut app = session("a b", "a");
            open_at(&mut app, "b");
            press(&mut app, tabs::Button::Close);
            app.expect_guard_for(2, After::Close(tab));
            app.event(Event::Guard(2, After::Close(tab), false));
            app.modal = Some(Modal::Sessions(Box::new(Dialog {
                moving: Some(Selection::new(tabs::Pane::new(&app.screen), vec![TabId(1)])),
                ..Default::default()
            })));
            let before = app.status.text().to_owned();
            let row = row.unwrap_or(&before);
            app.event(answer);
            assert!(app.tab_close.is_none() && app.guard_return.is_none());
            assert_eq!(app.status.text(), row);
            app.update(follow(&app, "a"), false);
            assert_eq!(app.status.text(), row);
            let Some(Modal::Sessions(dialog)) = &app.modal else {
                panic!("the chooser closed: {:?}", app.modal);
            };
            assert_eq!(dialog.error.as_deref(), told);
        }
    }

    /// A close that began in the Tabs pane is over when the user closes Help
    /// before its answer. A later Cancel goes back to the text, not to the pane.
    #[test]
    fn a_close_that_is_over_has_no_way_back_to_the_pane() {
        use crate::app::groups::tests::key;
        use crossterm::event::KeyCode;
        let mut app = session("a b", "a");
        open_at(&mut app, "b");
        press(&mut app, tabs::Button::Close);
        let tab = TabId(2);
        app.expect_guard_for(2, After::Close(tab));
        app.event(Event::Guard(2, After::Close(tab), false));
        key(&mut app, KeyCode::F(1));
        assert!(app.help);
        key(&mut app, KeyCode::Esc);
        app.update(follow(&app, "a"), false);
        app.expect_guard_for(3, After::Quit);
        app.event(Event::Guard(3, After::Quit, true));
        assert!(matches!(app.modal, Some(Modal::Confirm(..))));
        key(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.focus, Some(Control::Content));
    }
}
