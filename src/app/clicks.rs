//! What a quick further click may press.
//!
//! The first click of a double-click can open, close or move something and so
//! put something else under the pointer. The second one is not meant for that,
//! whatever it is: the **Confirm** button of the next question, **Discard** for
//! the next tab, or a tab's `×` where the strip moved. A click that follows the
//! last one quickly and near it therefore acts only on what was there then.

use super::{AppState, Modal};
use crate::ui::{Control, LayoutSnapshot};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::{mem::Discriminant, time::Instant};

/// The last press of the left button, and what the screen showed then.
pub(super) struct LastPress {
    x: u16,
    y: u16,
    /// When the button last went down or up there.
    pub(super) at: Instant,
    /// Whether Help was open, and which dialog.
    dialog: (bool, Option<Discriminant<Modal>>),
    /// The press was beside the open dialog or menu.
    beside: bool,
    /// What was in the nine cells around the pointer, by row.
    around: [[Option<Control>; 3]; 3],
    /// It became a click, which acted.
    clicked: bool,
}

impl LastPress {
    /// The mouse is where this press was or a cell beside it, in any direction.
    fn is_near(&self, mouse: &MouseEvent) -> bool {
        self.x.abs_diff(mouse.column) <= 1 && self.y.abs_diff(mouse.row) <= 1
    }

    /// Whether `press`, which is near, finds what was there at this one.
    fn is_same(&self, press: &Self) -> bool {
        let (row, column) = (press.y + 1 - self.y, press.x + 1 - self.x);
        let was = self.around[usize::from(row)][usize::from(column)];
        let is = press.around[1][1];
        if self.beside && self.clicked {
            // That closed the dialog. The text and the folder panel were on the
            // screen all along, but not the controls in the first row. Nothing
            // is here when another dialog is open now.
            let shown = |is| is == Control::Content || AppState::folder_control(is);
            return is.is_some_and(|is| was == Some(is) || shown(is));
        }
        // The next question can have the same button in the same place.
        let answered = self.clicked && self.around[1][1].is_some_and(Control::answers);
        // Quick clicks on a tab's `×` close one tab after another.
        let closes = |control| matches!(control, Some(Control::TabClose(_)));
        self.dialog == press.dialog && !answered && (was == is || closes(was) && closes(is))
    }
}

impl AppState {
    /// Whether `mouse` presses something that came up since the last press
    /// there, as the second click of a double-click or one that follows as
    /// quickly.
    pub(super) fn repeats_click(&mut self, mouse: &MouseEvent, layout: &LayoutSnapshot) -> bool {
        let now = Instant::now();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {}
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(last) = &mut self.last_press
                    && last.is_near(mouse)
                {
                    last.at = now;
                }
                return false;
            }
            MouseEventKind::Moved | MouseEventKind::Drag(_) => return false,
            // The wheel or another button.
            _ => {
                self.last_press = None;
                return false;
            }
        }
        let press = self.press(mouse, layout, now);
        let interval = self.click_interval;
        let quick = |last: &LastPress| last.is_near(mouse) && last.at + interval >= now;
        let last = self.last_press.take().filter(quick);
        let repeated = last.filter(|last| !last.is_same(&press));
        let repeats = repeated.is_some();
        self.last_press = Some(match repeated {
            Some(last) => LastPress { at: now, ..last },
            None => press,
        });
        repeats
    }

    fn press(&self, mouse: &MouseEvent, layout: &LayoutSnapshot, at: Instant) -> LastPress {
        let (x, y) = (mouse.column, mouse.row);
        let beside = |area: ratatui::layout::Rect| !area.contains((x, y).into());
        let beside = layout.overlay.is_some_and(beside);
        // A context menu leaves the controls beside it on the screen.
        let shown = if beside { layout.surface() } else { layout };
        let hit = |row: usize, column: usize| {
            let (x, y) = (usize::from(x) + column, usize::from(y) + row);
            let cell = |at: usize| u16::try_from(at.checked_sub(1)?).ok();
            shown.hit(cell(x)?, cell(y)?)
        };
        let mut around = std::array::from_fn(|row| std::array::from_fn(|column| hit(row, column)));
        if let Some(row) = self.tabs_second_click(mouse) {
            around[1][1] = Some(row);
        }
        LastPress {
            x,
            y,
            at,
            dialog: (self.help, self.modal.as_ref().map(std::mem::discriminant)),
            beside,
            around,
            clicked: false,
        }
    }

    /// The button was released where it went down, so the click acts now.
    pub(super) fn click_completed(&mut self) {
        if let Some(last) = &mut self.last_press {
            last.clicked = true;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        app::{
            After, Intent,
            groups::tests::{click_in, layout, session},
            tab_menu::tests::right_click_on,
        },
        command::Command,
        document::JobId,
        editor::{Action, Event, NamedConflict, TabId},
        input::{CLICK_INTERVAL, Input},
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Rect;
    use std::time::Duration;

    const AREA: Rect = Rect::new(0, 0, 80, 24);

    /// Make the last click `age` old.
    pub(crate) fn age_last_click(app: &mut AppState, age: Duration) {
        app.last_press.as_mut().unwrap().at = Instant::now() - age;
    }

    /// Click three more times where something came up. Each click is in time
    /// after the one before it, but not after the first.
    fn click_on(app: &mut AppState, mut click: impl FnMut(&mut AppState)) {
        for _ in 0..3 {
            app.last_press.as_mut().unwrap().at -= CLICK_INTERVAL * 2 / 3;
            click(app);
        }
        age_last_click(app, CLICK_INTERVAL * 2);
    }

    /// The next question comes up at the same place. A double-click answers the
    /// first one alone, and a later click the next.
    #[test]
    fn a_double_click_answers_one_question() {
        type Ask = fn(&mut AppState, u64);
        let unsaved: Ask = |app, tab| {
            app.expect_guard_for(tab, After::Close(TabId(tab)));
            app.event(Event::Guard(tab, After::Close(TabId(tab)), true));
        };
        // Whether the file was saved is not known, so that is asked separately.
        let uncertain: Ask = |app, step| {
            app.expect_guard_for(step, After::Close(TabId(1)));
            app.event(match step {
                1 => Event::Guard(step, After::Close(TabId(1)), true),
                _ => Event::Uncertain(step, After::Close(TabId(1)), JobId(step)),
            });
        };
        let changed: Ask = |app, tab| {
            let conflict = NamedConflict::sample(TabId(tab));
            app.modal = Some(Modal::SaveConflict(conflict, "changed".into()));
        };
        let scratch: Ask = |app, tab| {
            let conflict = NamedConflict::sample(TabId(tab));
            app.modal = Some(Modal::ScratchConflict(conflict, "changed".into()));
        };
        for (button, ask) in [
            (Control::ConfirmSave, unsaved),
            (Control::ConfirmDiscard, unsaved),
            (Control::ConfirmDiscard, uncertain),
            (Control::OpenSavedVersion, changed),
            (Control::DiscardScratchEdits, scratch),
        ] {
            let mut app = session("a b c", "a");
            ask(&mut app, 1);
            let place = layout(&mut app, AREA).target_area(button).unwrap();
            let click = |app: &mut AppState| match click_in(app, AREA, place.x + 1, place.y) {
                Some(Intent::Editor(Action::Discard(After::Close(_), Some(job)))) => job.0,
                Some(Intent::Editor(
                    Action::SaveGuard(After::Close(tab), None)
                    | Action::Discard(After::Close(tab), None),
                )) => tab.0,
                Some(Intent::Editor(
                    Action::OpenSavedVersion(conflict) | Action::DiscardScratchEdits(conflict),
                )) => conflict.tab.0,
                intent => {
                    assert!(intent.is_none(), "{intent:?}");
                    0
                }
            };
            assert_eq!(click(&mut app), 1, "{button:?}");
            ask(&mut app, 2);
            click_on(&mut app, |app| {
                assert_eq!(click(app), 0, "{button:?}");
                assert!(app.modal.is_some() && !app.guard_busy);
            });
            assert_eq!(click(&mut app), 2, "{button:?}");
        }
    }

    /// One alert follows another. A double-click answers the first one alone,
    /// whether the next one was waiting or came after the click.
    #[test]
    fn a_double_click_answers_one_alert() {
        let buttons = [
            Some(Control::DetailsClose),
            Some(Control::DetailsCloseTab),
            Some(Control::RetryRefresh),
            // Beside the alert.
            None,
        ];
        for button in buttons {
            for waiting in [true, false] {
                let mut app = session("a b c", "a");
                app.screen.path = Some("/tmp/a".into());
                for tab in std::sync::Arc::make_mut(&mut app.screen.tabs) {
                    tab.attention = true;
                    tab.path_hint = Some("/tmp/file".into());
                }
                let alert = |app: &mut AppState, tab: u64| {
                    let failed = Event::TabOpenFailed(TabId(tab), tab.to_string());
                    assert!(app.event(failed).is_none());
                };
                alert(&mut app, 1);
                if waiting {
                    alert(&mut app, 2);
                }
                let shown = layout(&mut app, AREA);
                let place = |button| shown.target_area(button).unwrap();
                let (x, y) = button.map_or((0, 0), |button| (place(button).x + 1, place(button).y));
                let shown = |app: &AppState| match &app.modal {
                    Some(Modal::Details(text, _)) => text.clone(),
                    modal => format!("{modal:?}"),
                };
                // Whether the click dismissed the alert.
                let click = |app: &mut AppState| {
                    let before = shown(app);
                    let intent = click_in(app, AREA, x, y);
                    match (button, intent) {
                        (
                            Some(Control::DetailsCloseTab),
                            Some(Intent::Editor(Action::Guard(After::Close(tab)))),
                        ) => assert_eq!(tab.0.to_string(), before),
                        (_, Some(Intent::Editor(Action::Guard(_)))) => panic!("{button:?}"),
                        _ => {}
                    }
                    shown(app) != before
                };
                assert_eq!(shown(&app), "1");
                assert!(click(&mut app));
                app.guard_request = None;
                match waiting {
                    true => app.show_open_error(),
                    false => alert(&mut app, 2),
                }
                click_on(&mut app, |app| {
                    assert_eq!(shown(app), "2", "{button:?}");
                    assert!(!click(app), "{button:?}");
                });
                assert!(click(&mut app), "{button:?}");
            }
        }
    }

    /// The second click of a double-click on a dialog's **Close** is not on the
    /// text behind it, but a later click is.
    #[test]
    fn a_double_click_on_close_leaves_the_text_alone() {
        for (command, close) in [
            (Command::Help, Control::HelpClose),
            (Command::TabDetails, Control::DetailsClose),
        ] {
            let mut app = with_text();
            open(&mut app, command);
            let place = layout(&mut app, AREA).target_area(close).unwrap();
            assert!(presses(&mut app, place.x, place.y));
            assert!(!is_open(&app), "{command:?}");
            let there = layout(&mut app, AREA).hit(place.x, place.y);
            assert_eq!(there, Some(Control::Content));
            click_on(&mut app, |app| {
                assert!(!presses(app, place.x, place.y), "{command:?}");
            });
            assert!(presses(&mut app, place.x, place.y), "{command:?}");
        }
    }

    /// The first row is blank while a dialog is open. A double-click there only
    /// closes the dialog, also when a tab's `×` or a button is back by then. The
    /// text shows beside the dialog all along, so the second click is on it.
    #[test]
    fn a_double_click_beside_a_dialog_presses_only_what_it_shows() {
        let start = |command| {
            let mut app = with_text();
            open(&mut app, command);
            app
        };
        for command in [
            Command::Menu,
            Command::Tabs,
            Command::Help,
            Command::TabDetails,
            Command::GoTo,
        ] {
            for control in [
                Control::TabClose(TabId(2)),
                Control::Tab(TabId(3)),
                Control::Tabs,
                Control::Quit,
            ] {
                let place = layout(&mut session("a b c", "a"), AREA).target_area(control);
                let (x, y) = place.map(|place| (place.x, place.y)).unwrap();
                let mut app = start(command);
                assert!(click_in(&mut app, AREA, x, y).is_none());
                assert!(!is_open(&app), "{command:?}");
                assert_eq!(layout(&mut app, AREA).hit(x, y), Some(control));
                click_on(&mut app, |app| {
                    assert!(!presses(app, x, y), "{command:?} {control:?}");
                    assert!(!is_open(app), "{command:?} {control:?}");
                });
                let taken = app.pointer_press;
                click_in(&mut app, AREA, x, y);
                assert_ne!(app.pointer_press, taken, "{command:?} {control:?}");
            }
            let mut app = start(command);
            assert!(presses(&mut app, 2, 20));
            assert!(!is_open(&app), "{command:?}");
            assert_eq!(layout(&mut app, AREA).hit(2, 20), Some(Control::Content));
            assert!(presses(&mut app, 2, 20), "{command:?}");
        }
    }

    /// A context menu leaves the tabs beside it on the screen, so the second
    /// click of a double-click on one of them is on that tab. One beside the
    /// pane that the menu covers closes only the menu.
    #[test]
    fn a_double_click_beside_a_context_menu_presses_only_what_it_shows() {
        let mut app = session("aa bb cc", "aa");
        let tab = Control::Tab(TabId(3));
        right_click_on(&mut app, Control::Tab(TabId(1)));
        assert!(matches!(app.modal, Some(Modal::TabMenu(_))));
        let place = layout(&mut app, AREA).surface().target_area(tab).unwrap();
        assert!(click_in(&mut app, AREA, place.x, 0).is_none());
        assert!(app.modal.is_none());
        assert!(matches!(
            click_in(&mut app, AREA, place.x, 0),
            Some(Intent::Editor(Action::Switch(TabId(3))))
        ));

        app.open_tabs();
        let row = Control::TabsRow(crate::app::tabs::Row::Tab(TabId(1)));
        right_click_on(&mut app, row);
        assert!(click_in(&mut app, AREA, 0, 0).is_none());
        assert!(matches!(app.modal, Some(Modal::Tabs(_))));
        click_on(&mut app, |app| {
            assert!(click_in(app, AREA, 0, 0).is_none());
            assert!(matches!(app.modal, Some(Modal::Tabs(_))));
        });
        assert!(click_in(&mut app, AREA, 0, 0).is_none());
        assert!(app.modal.is_none());
    }

    /// A click that a new layout canceled did nothing, so a quick second one on
    /// the same button counts.
    #[test]
    fn a_double_click_makes_up_for_a_canceled_click() {
        let mut app = session("a b c", "a");
        app.expect_guard_for(1, After::Close(TabId(1)));
        app.event(Event::Guard(1, After::Close(TabId(1)), true));
        let place = layout(&mut app, AREA).target_area(Control::ConfirmDiscard);
        let place = place.unwrap();
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: place.x,
                row: place.y,
                modifiers: KeyModifiers::NONE,
            })
        };
        let shown = layout(&mut app, AREA);
        app.input(mouse(MouseEventKind::Down(MouseButton::Left)), &shown);
        let shown = layout(&mut app, AREA);
        let release = app.input(mouse(MouseEventKind::Up(MouseButton::Left)), &shown);
        assert!(release.is_none());
        assert!(matches!(
            click_in(&mut app, AREA, place.x, place.y),
            Some(Intent::Editor(Action::Discard(
                After::Close(TabId(1)),
                None
            )))
        ));
    }

    /// The options of Find come up below the line that shows or hides them, in
    /// small windows also in its place. A double-click changes none of them.
    #[test]
    fn a_double_click_on_finds_options_changes_none() {
        let options = |app: &AppState| {
            let search = &app.search;
            let labels: Vec<_> = (2..=4).chain(11..=13).map(|n| search.label(n)).collect();
            (labels, search.expanded, search.query.clone())
        };
        let line = Control::Search(crate::app::search::OPTIONS);
        let mut elsewhere = 0;
        for area in [AREA, Rect::new(0, 0, 60, 14), Rect::new(0, 0, 40, 8)] {
            let start = || {
                let mut app = with_text();
                app.search.open = true;
                app.focus = Some(Control::Search(0));
                app
            };
            let Some(place) = layout(&mut start(), area).target_area(line) else {
                continue;
            };
            for x in place.left()..place.right() {
                let mut app = start();
                click_in(&mut app, area, x, place.y);
                let first = options(&app);
                assert!(first.1);
                if layout(&mut app, area).hit(x, place.y) == Some(line) {
                    continue;
                }
                elsewhere += 1;
                click_on(&mut app, |app| {
                    click_in(app, area, x, place.y);
                    assert_eq!(options(app), first, "{area} {x}");
                });
            }
        }
        assert!(elsewhere > 0);
    }

    /// The wheel or a key between two clicks makes the second a click of its
    /// own, on whatever is there.
    #[test]
    fn other_input_ends_a_double_click() {
        for wheel in [true, false] {
            let mut app = with_text();
            open(&mut app, Command::Help);
            let close = layout(&mut app, AREA).target_area(Control::HelpClose);
            let close = close.unwrap();
            assert!(presses(&mut app, close.x, close.y));
            let shown = layout(&mut app, AREA);
            let input = match wheel {
                true => Input::Pointer(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: close.x,
                    row: close.y,
                    modifiers: KeyModifiers::NONE,
                }),
                false => Input::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            };
            app.input(input, &shown);
            assert!(presses(&mut app, close.x, close.y), "wheel: {wheel}");
        }
    }

    /// A window with three tabs whose text is loaded.
    fn with_text() -> AppState {
        let mut app = session("a b c", "a");
        app.screen.document = Some(crate::document::DocumentId(1));
        app
    }

    fn open(app: &mut AppState, command: Command) {
        let shown = layout(app, AREA);
        assert!(app.command(command, &shown).is_none());
        assert!(is_open(app), "{command:?}");
    }

    fn is_open(app: &AppState) -> bool {
        app.modal.is_some() || app.help
    }

    /// Whether a click there is taken for one on what is there.
    fn presses(app: &mut AppState, x: u16, y: u16) -> bool {
        let taken = app.pointer_press;
        assert!(click_in(app, AREA, x, y).is_none());
        app.pointer_press != taken
    }
}
