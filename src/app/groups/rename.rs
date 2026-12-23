//! The dialog that renames a group.

use super::*;
use crate::{app::folder::name::NameField, editor::shared::NotPlaced, picker::FieldEdit as Edit};

/// The group is gone: closed, ungrouped, or moved with its tabs.
const GROUP_GONE: PlacementError = PlacementError::GroupGone;

/// The open **Rename group** dialog.
///
/// It follows the session while it is open: [`AppState::follow_rename`] runs
/// on every screen the editor publishes.
#[derive(Clone, Debug)]
pub(crate) struct Rename {
    id: Id,
    /// The group's name that the user is changing. The catalog refuses the new
    /// name when another window has changed this one meanwhile.
    name: String,
    pub(crate) field: NameField,
    /// The catalog said that `name` is out of date: load the current one as
    /// soon as a screen has it.
    outdated: bool,
    /// Set while the editor has not answered.
    pub(super) pending: Option<Arc<RequestGate>>,
    back: Back,
}

impl Rename {
    /// Show `name` as the current one, selected so that typing replaces it.
    fn load(&mut self, name: &str) {
        name.clone_into(&mut self.name);
        self.field = NameField::new(name, 0..name.len());
        self.outdated = false;
    }
}

impl AppState {
    /// Open the dialog for the group over the editor, or over the dialog in
    /// `back` with the control that had its focus.
    pub(crate) fn open_group_rename(&mut self, id: Id, back: Option<(Modal, Option<Control>)>) {
        let Some(group) = self.screen.groups.iter().find(|group| group.id == id) else {
            return;
        };
        let name = group.name.to_string();
        if back.is_none() {
            self.opener = self.focus;
        }
        self.reset_path_field();
        self.modal = Some(Modal::RenameGroup(Box::new(Rename {
            id,
            field: NameField::new(&name, 0..name.len()),
            name,
            outdated: false,
            pending: None,
            back: back.map(|(modal, focus)| (Box::new(modal), focus)),
        })));
        self.focus = Some(Control::PathField);
    }

    /// Typed text goes into the dialog's name field.
    pub(crate) fn rename_field_focused(&self) -> bool {
        self.focus == Some(Control::PathField)
            && matches!(&self.modal, Some(Modal::RenameGroup(dialog)) if dialog.pending.is_none())
    }

    /// Apply one edit to the name, unless the editor is renaming the group.
    pub(in crate::app) fn rename_edit(&mut self, edit: Edit) -> bool {
        let Some(Modal::RenameGroup(dialog)) = &mut self.modal else {
            return false;
        };
        if dialog.pending.is_some() {
            return false;
        }
        let result = dialog.field.edit(edit);
        self.field_error = result.err().map(Into::into);
        self.dirty = true;
        result.is_ok()
    }

    /// Put the caret where the field was clicked, `cell` cells into `area`.
    pub(in crate::app) fn rename_field_click(&mut self, cell: u16, area: ratatui::layout::Rect) {
        self.focus = Some(Control::PathField);
        self.dirty = true;
        if let Some(Modal::RenameGroup(dialog)) = &self.modal {
            let start = dialog.field.scroll(usize::from(area.width));
            let offset = dialog.field.hit(start, usize::from(cell));
            self.edit_field(FieldEdit::Picker(Edit::Click(offset)));
        }
    }

    pub(in crate::app) fn rename_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let edit = match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
                return None;
            }
            Command::Activate | Command::Newline => {
                return match self.focus? {
                    Control::PathCancel => self.command(Command::Cancel, layout),
                    Control::PathField | Control::PathSubmit => self.rename_group(),
                    _ => None,
                };
            }
            Command::Backspace => Edit::Backspace,
            Command::Delete => Edit::Delete,
            Command::SelectAll => Edit::SelectAll,
            Command::Move(Movement::Left, _) => Edit::Left,
            Command::Move(Movement::Right, _) => Edit::Right,
            Command::Move(Movement::Home | Movement::Start, _) => Edit::Home,
            Command::Move(Movement::End | Movement::Finish, _) => Edit::End,
            _ => return None,
        };
        if self.rename_field_focused() {
            self.edit_field(FieldEdit::Picker(edit));
        }
        None
    }

    /// Give the group the typed name. The name it has already closes the
    /// dialog without a change; the same name in other letters is a new one.
    fn rename_group(&mut self) -> Option<Intent> {
        let Some(Modal::RenameGroup(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.pending.is_some() {
            return None;
        }
        if let Some(paste) = &mut self.field_paste {
            paste.submit = true;
            return None;
        }
        if dialog.field.text.trim() == dialog.name {
            self.close_rename();
            return None;
        }
        let others = self.screen.groups.iter();
        let others = others.filter(|group| group.id != dialog.id);
        let name = match check_name(&dialog.field.text, others.map(|group| &*group.name)) {
            Ok(name) => name,
            Err(error) => {
                self.rename_error(error.to_string());
                return None;
            }
        };
        let gate = Arc::new(RequestGate::default());
        let request = PlacementRequest::RenameGroup {
            session: self.screen.session.as_ref()?.id,
            id: dialog.id,
            expected_name: dialog.name.clone(),
            name,
            gate: Some(gate.clone()),
        };
        dialog.pending = Some(gate);
        self.field_error = None;
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::Placement(request)))
    }

    /// Show `error` under the field, ready for another name.
    fn rename_error(&mut self, error: String) {
        self.field_error = Some(error);
        self.focus = Some(Control::PathField);
        self.capture = None;
        self.dirty = true;
    }

    /// The editor answered: the status row reports the new name, or the dialog
    /// stays open and shows the error.
    pub(super) fn rename_reply(&mut self, result: Result<(), NotPlaced>) {
        let Some(Modal::RenameGroup(dialog)) = &mut self.modal else {
            return;
        };
        dialog.pending = None;
        match result {
            Ok(()) => self.close_rename(),
            Err(error) => {
                dialog.outdated = matches!(error, NotPlaced::Refused(PlacementError::Renamed));
                self.rename_error(error.to_string());
                self.follow_rename();
            }
        }
    }

    /// Follow a new screen: close the dialog when the group is gone, and load
    /// the name another window gave it once the catalog refused the old one.
    /// A rename under way is answered first.
    pub(in crate::app) fn follow_rename(&mut self) {
        let Some(Modal::RenameGroup(dialog)) = &mut self.modal else {
            return;
        };
        if dialog.pending.is_some() {
            return;
        }
        let mut groups = self.screen.groups.iter();
        match groups.find(|group| group.id == dialog.id) {
            Some(group) if dialog.outdated && *group.name != *dialog.name => {
                dialog.load(&group.name);
                self.dirty = true;
            }
            Some(_) => {}
            None => {
                self.close_rename();
                self.tab_notice(GROUP_GONE.to_string());
            }
        }
    }

    /// Escape, **Cancel** or a click outside. Once the editor has admitted a
    /// rename, its answer closes the dialog.
    pub(in crate::app) fn cancel_rename(&mut self) {
        if let Some(Modal::RenameGroup(dialog)) = &self.modal
            && dialog.pending.as_ref().is_none_or(|gate| gate.dismiss())
        {
            self.close_rename();
        }
    }

    /// Return to where the dialog was opened.
    fn close_rename(&mut self) {
        if let Some(Modal::RenameGroup(dialog)) = self.modal.take() {
            self.return_to(dialog.back);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::*, *};
    use crate::{
        app::{
            clicks::tests::age_last_click,
            tabs::{self, tests::open_at},
        },
        input::CLICK_INTERVAL,
        recovery::catalog::groups::NameError,
    };
    use ratatui::layout::Rect;

    fn dialog(app: &AppState) -> &Rename {
        match &app.modal {
            Some(Modal::RenameGroup(dialog)) => dialog,
            modal => panic!("the rename dialog is not open: {modal:?}"),
        }
    }

    /// Open the dialog for the group Docs over the pane, from its button.
    fn open(tabs: &str) -> AppState {
        let mut app = session(tabs, "x");
        open_at(&mut app, "Docs");
        app.focus = Some(Control::TabsButton(tabs::Button::RenameGroup));
        assert!(key(&mut app, KeyCode::Enter).is_none());
        assert_eq!(dialog(&app).field.text, "Docs");
        app
    }

    /// The request that `intent` sends, as the expected and the new name.
    fn renamed(intent: Option<Intent>) -> (String, String, Arc<RequestGate>) {
        match intent {
            Some(Intent::Editor(Action::Placement(PlacementRequest::RenameGroup {
                expected_name,
                name,
                gate,
                ..
            }))) => (expected_name, name, gate.unwrap()),
            intent => panic!("expected a rename: {intent:?}"),
        }
    }

    fn rename_in(app: &AppState, name: &str) -> Screen {
        let mut screen = app.screen.clone();
        let mut groups = screen.groups.to_vec();
        groups[0].name = name.into();
        screen.groups = groups.into();
        screen
    }

    fn at_the_pane(app: &AppState) -> bool {
        let row = tabs::tests::row(app, &app.screen.groups[0].name);
        matches!(app.modal, Some(Modal::Tabs(_)))
            && tabs::tests::current(app) == Some(row)
            && app.focus == Some(Control::TabsButton(tabs::Button::RenameGroup))
    }

    /// C14: the dialog looks as specified, in the smallest window without its
    /// last blank row, and opens with the name selected.
    #[test]
    fn the_dialog_opens_with_the_name_selected() {
        use ratatui::style::{Color, Modifier};
        let mut app = session("Documentation:a x", "x");
        let id = group(&app, "Documentation");
        app.open_group_rename(id, None);
        assert_eq!(
            dialog_rows(&mut app, AREA),
            [
                "┌ Rename group ────────────────────────────────┐",
                "│                                              │",
                "│ Name [Documentation________________]         │",
                "│                                              │",
                "│[Cancel]                                [OK]  │",
                "│                                              │",
                "└──────────────────────────────────────────────┘",
            ]
        );
        let (buffer, layout, cursor) = draw(&mut app, AREA);
        let area = layout.target_area(Control::PathField).unwrap();
        for x in 0..area.width {
            let modifier = buffer[(area.x + x, area.y)].modifier;
            assert_eq!(modifier.contains(Modifier::REVERSED), x < 13, "cell {x}");
        }
        assert_eq!(cursor, (area.x + 13, area.y));
        let ok = layout.target_area(Control::PathSubmit).unwrap();
        assert_eq!(buffer[(ok.x + 1, ok.y)].fg, Color::Green);
        let small = Rect::new(0, 0, 40, 8);
        let rows = dialog_rows(&mut app, small);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[2], "│ Name [Documentation____________] │");
        assert_eq!(rows[4], "│[Cancel]                    [OK]  │");
        let mut focus = Some(Control::PathField);
        for next in [Control::PathCancel, Control::PathSubmit, Control::PathField] {
            focus = layout.next(focus, false);
            assert_eq!(focus, Some(next));
        }

        // Typing replaces the selection; the field has a caret of its own.
        text(&mut app, "Dcs/");
        assert_eq!(dialog(&app).field.text, "Dcs/");
        for code in [KeyCode::Home, KeyCode::Right] {
            key(&mut app, code);
        }
        text(&mut app, "o");
        for code in [KeyCode::End, KeyCode::Left, KeyCode::Delete] {
            key(&mut app, code);
        }
        assert_eq!(dialog(&app).field.text, "Docs");
        key(&mut app, KeyCode::Backspace);
        assert_eq!(dialog(&app).field.text, "Doc");
        assert!(click(&mut app, area.x + 1, area.y).is_none());
        text(&mut app, "x");
        assert_eq!(dialog(&app).field.text, "Dxoc");
        let layout = layout_of(&mut app);
        let select_all = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        app.input(Input::Key(select_all), &layout);
        text(&mut app, "y");
        assert_eq!(dialog(&app).field.text, "y");
    }

    fn layout_of(app: &mut AppState) -> LayoutSnapshot {
        layout(app, AREA)
    }

    /// C14: Enter and **OK** send the new name, and the dialog closes when the
    /// group has it. Nobody has to retype a name that differs only in case.
    #[test]
    fn a_new_name_is_sent_and_answered() {
        for (typed, name) in [("Text", "Text"), ("  Text ", "Text"), ("DOCS", "DOCS")] {
            for button in [false, true] {
                let mut app = open("Docs:a Other:b x");
                text(&mut app, typed);
                if button {
                    app.focus = Some(Control::PathSubmit);
                }
                let (expected, new, gate) = renamed(key(&mut app, KeyCode::Enter));
                assert_eq!((&*expected, &*new), ("Docs", name));
                // It waits: nothing is sent twice or edited.
                assert!(key(&mut app, KeyCode::Enter).is_none());
                app.focus = Some(Control::PathField);
                key(&mut app, KeyCode::Backspace);
                assert_eq!(dialog(&app).field.text, typed);
                assert!(gate.admit());
                let screen = rename_in(&app, name);
                app.update(screen, false);
                app.event(Event::Placed(gate, Ok(())));
                assert!(at_the_pane(&app));
            }
        }
    }

    /// C14: the name the group has already changes nothing, and neither do
    /// Escape, **Cancel** and a click outside.
    #[test]
    fn leaving_the_dialog_changes_nothing() {
        let leave: [fn(&mut AppState) -> Option<Intent>; 5] = [
            |app| key(app, KeyCode::Enter),
            |app| {
                text(app, " Docs ");
                key(app, KeyCode::Enter)
            },
            |app| {
                text(app, "Text");
                key(app, KeyCode::Esc)
            },
            |app| {
                text(app, "Text");
                click_on(app, Control::PathCancel)
            },
            |app| {
                text(app, "Text");
                click(app, 0, 0)
            },
        ];
        for (case, leave) in leave.into_iter().enumerate() {
            let mut app = open("Docs:a x");
            assert!(leave(&mut app).is_none(), "{case}");
            assert!(at_the_pane(&app), "{case}: {:?}", app.modal);
            // Without a dialog under it, it returns to the editor.
            app.modal = None;
            app.focus = Some(Control::Content);
            app.open_group_rename(group(&app, "Docs"), None);
            assert!(leave(&mut app).is_none(), "{case}");
            assert!(app.modal.is_none(), "{case}");
            assert_eq!(app.focus, Some(Control::Content), "{case}");
        }
        // Once the editor has taken the request up, its answer decides.
        for admitted in [false, true] {
            let mut app = open("Docs:a x");
            text(&mut app, "Text");
            let (_, _, gate) = renamed(key(&mut app, KeyCode::Enter));
            if admitted {
                assert!(gate.admit());
            }
            key(&mut app, KeyCode::Esc);
            assert_eq!(at_the_pane(&app), !admitted);
            assert!(!gate.admit(), "decided");
            app.event(Event::Placed(gate, Ok(())));
            assert!(at_the_pane(&app));
        }
    }

    /// C14: a refused name is explained under the field, which keeps it.
    #[test]
    fn a_refused_name_is_explained_under_the_field() {
        use ratatui::style::Color;
        let error_row = |app: &mut AppState| dialog_rows(app, AREA)[3].clone();
        for (name, error) in [
            ("", "Name the group."),
            ("  ", "Name the group."),
            ("1234567890123456789012345", "Use at most 24 cells."),
            ("a\u{7}", "Use printable characters."),
            ("PINNED", "Pinned is reserved."),
            ("text", "A group named Text already exists."),
        ] {
            let mut app = open("Docs:a Text:b x");
            key(&mut app, KeyCode::Backspace);
            app.apply_field_edit(FieldEdit::Text(name.into()));
            app.focus = Some(Control::PathSubmit);
            assert!(key(&mut app, KeyCode::Enter).is_none());
            assert_eq!(dialog(&app).field.text, name);
            let shown = error_row(&mut app);
            assert!(shown.starts_with(&format!("│      {error} ")), "{shown}");
            let (buffer, layout, _) = draw(&mut app, AREA);
            let area = layout.target_area(Control::PathField).unwrap();
            assert_eq!(buffer[(area.x, area.y + 1)].fg, Color::Red);
            assert_eq!(app.focus, Some(Control::PathField), "ready to edit");
            text(&mut app, "x");
            assert_eq!(error_row(&mut app).trim_matches('│').trim(), "");
        }

        // Taken, or failed to be saved, after the dialog last saw the groups.
        let taken = PlacementError::Name(NameError::Taken("Text".into()));
        for (error, message) in [
            (
                NotPlaced::Refused(taken),
                "A group named Text already exists.",
            ),
            (NotPlaced::Failed("disk full".into()), "disk full"),
        ] {
            let mut app = open("Docs:a x");
            text(&mut app, "text");
            let (_, _, gate) = renamed(key(&mut app, KeyCode::Enter));
            assert!(gate.admit());
            app.event(Event::Placed(gate, Err(error)));
            assert!(error_row(&mut app).contains(message));
            assert_eq!(dialog(&app).field.text, "text");
            // It can be tried again.
            renamed(key(&mut app, KeyCode::Enter));
        }
    }

    /// C14: another window renamed the group first. The dialog says so and
    /// loads its name, whether that arrives before or after the refusal.
    #[test]
    fn a_name_changed_elsewhere_is_loaded() {
        const MESSAGE: &str = "Group was renamed in another window.";
        for screen_first in [false, true] {
            let mut app = open("Docs:a x");
            text(&mut app, "Text");
            let (_, _, gate) = renamed(key(&mut app, KeyCode::Enter));
            assert!(gate.admit());
            let screen = rename_in(&app, "Notes");
            let refusal = NotPlaced::Refused(PlacementError::Renamed);
            if screen_first {
                app.update(screen, false);
                assert_eq!(dialog(&app).field.text, "Text", "answered first");
                app.event(Event::Placed(gate, Err(refusal)));
            } else {
                app.event(Event::Placed(gate, Err(refusal)));
                assert!(dialog_rows(&mut app, AREA)[3].contains(MESSAGE));
                app.update(screen, false);
            }
            assert!(dialog_rows(&mut app, AREA)[3].contains(MESSAGE));
            assert_eq!(dialog(&app).field.text, "Notes");
            assert_eq!(dialog(&app).field.selection(), 0..5);
            text(&mut app, "Text");
            let (expected, name, _) = renamed(key(&mut app, KeyCode::Enter));
            assert_eq!((&*expected, &*name), ("Notes", "Text"));
        }
        // Until the user asks for a rename, what they type is left alone.
        let mut app = open("Docs:a x");
        text(&mut app, "Te");
        let screen = rename_in(&app, "Notes");
        app.update(screen, false);
        assert_eq!(dialog(&app).field.text, "Te");
        text(&mut app, "xt");
        assert_eq!(renamed(key(&mut app, KeyCode::Enter)).0, "Docs");
    }

    /// C14: the second click of a double-click on **OK** does not accept the
    /// name that another window gave the group. A later click does.
    #[test]
    fn a_double_click_accepts_only_the_name_it_was_for() {
        let mut app = open("Docs:a x");
        text(&mut app, "Text");
        let (_, _, gate) = renamed(click_on(&mut app, Control::PathSubmit));
        let screen = rename_in(&app, "Notes");
        app.update(screen, false);
        app.event(Event::Placed(
            gate,
            Err(NotPlaced::Refused(PlacementError::Renamed)),
        ));
        for _ in 0..2 {
            assert!(click_on(&mut app, Control::PathSubmit).is_none());
            assert_eq!(dialog(&app).field.text, "Notes");
        }
        age_last_click(&mut app, CLICK_INTERVAL * 2);
        assert!(click_on(&mut app, Control::PathSubmit).is_none());
        assert!(at_the_pane(&app));
    }

    /// C14: when the group is gone, so is the dialog.
    #[test]
    fn a_deleted_group_closes_the_dialog() {
        const GONE: &str = "That group no longer exists.";
        let mut app = open("Docs:a y x");
        update(&mut app, "a y x");
        assert_eq!(app.status.text(), GONE);
        assert_eq!(
            tabs::tests::current(&app),
            Some(tabs::tests::row(&app, "a")),
            "the pane caught up"
        );
        // While a request waits, its answer closes the dialog.
        let mut app = open("Docs:a y x");
        text(&mut app, "Text");
        let (_, _, gate) = renamed(key(&mut app, KeyCode::Enter));
        assert!(gate.admit());
        update(&mut app, "a y x");
        assert_eq!(dialog(&app).field.text, "Text");
        app.event(Event::Placed(gate, Ok(())));
        assert_eq!(
            tabs::tests::current(&app),
            Some(tabs::tests::row(&app, "a"))
        );
    }

    /// A paste replaces the selection when it arrives, keys typed after it
    /// follow it, and Enter waits for it.
    #[test]
    fn a_paste_is_part_of_the_name() {
        let mut app = open("Docs:a x");
        let window = layout(&mut app, AREA);
        let paste = Arc::new(crate::spool::Spool::new().unwrap());
        let Some(Intent::Editor(Action::FieldPaste(_, generation))) =
            app.input(Input::Paste(paste), &window)
        else {
            panic!("the paste is read first");
        };
        text(&mut app, "xt");
        assert!(key(&mut app, KeyCode::Enter).is_none());
        assert_eq!(dialog(&app).field.text, "Docs");
        app.event(Event::FieldPaste(generation, Ok("Te".into())));
        assert_eq!(dialog(&app).field.text, "Text");
        let window = layout(&mut app, AREA);
        let (_, name, _) = renamed(app.tick(std::time::Duration::ZERO, &window));
        assert_eq!(name, "Text");
    }
}
