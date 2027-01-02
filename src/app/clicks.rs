//! What a quick further click may press.
//!
//! The first click of a double-click can open, close or move something and so
//! put something else under the pointer. The second one is not meant for that,
//! whatever it is: the **Confirm** button of the next question, **Discard** for
//! the next tab, or a tab's `×` where the strip moved. A click that follows the
//! last one quickly and near it therefore acts only on what was there then.

use super::{AppState, Modal};
use crate::{
    input::Input,
    ui::{Control, LayoutSnapshot},
};
use crossterm::event::{KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::{mem::Discriminant, time::Instant};

/// The last press of the left button, and what the screen showed then.
pub(super) struct LastPress {
    x: u16,
    y: u16,
    /// When the button last went down there, or up.
    pub(super) at: Instant,
    /// Whether the Find window was shown, and which dialog. Help hides Find, and
    /// no other window has its buttons. The last is a question of `ssh` over
    /// all of it.
    open: (bool, Option<Discriminant<Modal>>, Option<u64>),
    /// The open dialog, menu or Find window, if the press was beside it.
    beside: Option<Rect>,
    /// What was in the nine cells around the pointer, by row. A context menu
    /// that the press was beside is left out.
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
        let (first, is) = (self.around[1][1], press.around[1][1]);
        // A click beside a window closes it. Only Find, which is open without a
        // dialog, can still be there then: it stays while its search cannot be
        // told to stop.
        let find = |press: &Self| press.beside.is_some() && press.open == (true, None, None);
        let stays = find(self) && find(press);
        if let Some(window) = self.beside.filter(|_| self.clicked && !stays) {
            // The text and the folder panel were on the screen all along, but
            // not what the window covered or the controls in the first row.
            // Beside another window that is open now, a click would close that
            // one too.
            let covered = window.contains((press.x, press.y).into());
            let shown = |is| is == Control::Content || AppState::folder_control(is);
            return press.beside.is_none()
                && !covered
                && is.is_some_and(|is| was == Some(is) || shown(is));
        }
        // The next question can have the same button in the same place, and the
        // buttons next to a list are for the row that was clicked last.
        let other = first.is_some_and(Control::answers)
            || first.is_some_and(Control::chooses) && is.is_some_and(Control::is_for_choice);
        // Quick clicks on a tab's `×` close one tab after another, and the
        // divider of the folder panel is where the last drag left it.
        let moved = matches!(
            (first, is),
            (Some(Control::TabClose(_)), Some(Control::TabClose(_)))
                | (Some(Control::FolderDivider), Some(Control::FolderDivider))
        );
        self.open == press.open && !(self.clicked && other) && (was == is || moved)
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
                if let Some(last) = &mut self.last_press {
                    last.at = now;
                }
                return false;
            }
            MouseEventKind::Moved | MouseEventKind::Drag(_) => return false,
            // The wheel or another button.
            _ => {
                self.last_press = None;
                self.folder_forget_first_press();
                return false;
            }
        }
        let mut press = self.press(mouse, layout, now);
        let row = self.tabs_second_click(mouse);
        let row = row.or_else(|| self.folder_second_click(mouse, layout));
        if row.is_some() {
            press.around[1][1] = row;
        }
        let interval = self.click_interval;
        let quick = |last: &LastPress| last.is_near(mouse) && last.at + interval >= now;
        let last = self.last_press.take().filter(quick);
        let repeated = last.filter(|last| row.is_none() && !last.is_same(&press));
        let repeats = repeated.is_some();
        self.last_press = Some(repeated.unwrap_or(press));
        repeats
    }

    fn press(&self, mouse: &MouseEvent, layout: &LayoutSnapshot, at: Instant) -> LastPress {
        let (x, y) = (mouse.column, mouse.row);
        let window = layout.overlay.or(layout.search_bounds());
        let beside = window.filter(|area| !area.contains((x, y).into()));
        let shown = beside.map_or(layout, |_| layout.surface());
        let hit = |row: usize, column: usize| {
            let (x, y) = (usize::from(x) + column, usize::from(y) + row);
            let cell = |at: usize| u16::try_from(at.checked_sub(1)?).ok();
            shown.hit(cell(x)?, cell(y)?)
        };
        LastPress {
            x,
            y,
            at,
            open: (
                layout.search_bounds().is_some(),
                self.modal.as_ref().map(std::mem::discriminant),
                self.question().map(|dialog| dialog.id),
            ),
            beside,
            around: std::array::from_fn(|row| std::array::from_fn(|column| hit(row, column))),
            clicked: false,
        }
    }

    /// `input` is no mouse input. A key or a paste ends a double-click. What the
    /// terminal reports by itself, such as the focus, can come in the middle of
    /// one: the first click on a window often brings it to the front.
    pub(super) fn end_double_click(&mut self, input: &Input) {
        let by_itself = match input {
            Input::Key(key) => key.kind == KeyEventKind::Release,
            Input::FocusGained | Input::FocusLost | Input::Resize(..) => true,
            Input::Notice(_) | Input::KeyboardSupported => true,
            _ => false,
        };
        if !by_itself {
            self.last_press = None;
            self.folder_forget_first_press();
        }
    }

    /// A pause: the next click is no part of a double-click.
    #[cfg(test)]
    pub(crate) fn forget_click(&mut self) {
        self.last_press = None;
        self.forget_tabs_click();
    }

    /// The click acts now: the button was released where it went down, or what it
    /// went down on does not wait for that.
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
            tab_menu::tests::{right_click, right_click_on},
        },
        command::Command,
        document::JobId,
        editor::{Action, Event, NamedConflict, SaveResult, TabId},
        input::{CLICK_INTERVAL, Input},
        spool::Spool,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::{sync::Arc, time::Duration};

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
            app.modal = Some(Modal::SaveConflict(conflict, "changed".into(), None));
        };
        let scratch: Ask = |app, tab| {
            let conflict = NamedConflict::sample(TabId(tab));
            app.modal = Some(Modal::ScratchConflict(conflict, "changed".into()));
        };
        let changed_meanwhile: Ask = |app, tab| {
            let conflict = NamedConflict::sample(TabId(tab));
            let found = crate::document::Found::File {
                len: 1,
                modified: 0,
            };
            let warning = crate::document::Warning {
                number: 1,
                again: false,
                found,
            };
            let short = crate::editor::ShortWarning::new(&warning, "changed", "web1");
            app.modal = Some(Modal::SaveConflict(conflict, "changed".into(), short));
        };
        let kept: Ask = |app, tab| {
            app.expect_guard_for(tab, After::Close(TabId(tab)));
            app.event(Event::KeptGuard(tab, After::Close(TabId(tab))));
        };
        // Closing failed, as the recovery files could not be written.
        let failed: Ask = |app, tab| {
            let after = After::Close(TabId(tab));
            app.event(Event::PersistenceFailed(TabId(tab), after, "full".into()));
        };
        for (button, ask) in [
            (Control::RecoveryErrorRetry, failed),
            (Control::ConfirmSave, unsaved),
            (Control::ConfirmDiscard, unsaved),
            (Control::ConfirmDiscard, uncertain),
            (Control::OpenSavedVersion, changed),
            (Control::KeepEditing, changed),
            (Control::DiscardScratchEdits, scratch),
            (Control::KeepSeparateScratch, scratch),
            (Control::KeepEditing, scratch),
            (Control::Overwrite, changed_meanwhile),
            (Control::KeepEditing, changed_meanwhile),
            (Control::ConfirmDiscard, kept),
        ] {
            let mut app = session("a b c", "a");
            ask(&mut app, 1);
            let place = layout(&mut app, AREA).target_area(button).unwrap();
            let click = |app: &mut AppState| match click_in(app, AREA, place.x + 1, place.y) {
                Some(Intent::Editor(Action::Discard(After::Close(_), Some(job)))) => job.0,
                Some(Intent::Editor(
                    Action::Guard(After::Close(tab))
                    | Action::SaveGuard(After::Close(tab), None)
                    | Action::Discard(After::Close(tab), None)
                    | Action::DiscardKept(After::Close(tab)),
                )) => tab.0,
                Some(Intent::Editor(
                    Action::OpenSavedVersion(conflict)
                    | Action::Overwrite(conflict)
                    | Action::DiscardScratchEdits(conflict)
                    | Action::KeepSeparateScratch(conflict),
                )) => conflict.tab.0,
                Some(Intent::Editor(Action::FocusConflictTab(tab))) => tab.0,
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
            // A save that failed.
            Some(Control::PathCancel),
            // Beside the alert.
            None,
        ];
        for button in buttons {
            // A failed save does not wait for the alert before it.
            let save = button == Some(Control::PathCancel);
            let waits: &[bool] = if save { &[false] } else { &[true, false] };
            for &waiting in waits {
                let mut app = session("a b c", "a");
                app.screen.path = Some("/tmp/a".into());
                for tab in Arc::make_mut(&mut app.screen.tabs) {
                    tab.attention = true;
                    tab.path_hint = Some("/tmp/file".into());
                }
                let alert = |app: &mut AppState, tab: u64| {
                    let (id, text) = (TabId(tab), tab.to_string());
                    let failed = match save {
                        true => Event::Saved(id, SaveResult::Failed, text),
                        false => Event::TabOpenFailed(id, text),
                    };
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
                    // The one of another tab names it first.
                    Some(Modal::SaveError(text)) => text.trim_start_matches("b: ").into(),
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

    /// Find is hidden while a dialog is open, and a click beside it closes it. A
    /// double-click on the dialog's **Close** leaves it open, also when the
    /// second click is a cell off.
    #[test]
    fn a_double_click_on_close_leaves_find_open() {
        let mut beside = 0;
        for (command, close) in [
            (Command::Help, Control::HelpClose),
            (Command::TabDetails, Control::DetailsClose),
        ] {
            for (width, height) in [(80, 24), (80, 20), (60, 14), (40, 8)] {
                let area = Rect::new(0, 0, width, height);
                let start = || {
                    let mut app = with_text();
                    app.search.open = true;
                    open(&mut app, command);
                    app
                };
                let place = layout(&mut start(), area).target_area(close).unwrap();
                let ends = [place.x, place.right() - 1].map(|x| (x, place.y));
                for (first, second) in ends
                    .into_iter()
                    .flat_map(|end| near(end).map(move |cell| (end, cell)))
                {
                    let mut app = start();
                    assert!(click_in(&mut app, area, first.0, first.1).is_none());
                    assert!(!is_open(&app));
                    let find = layout(&mut app, area).search_bounds().unwrap();
                    beside += usize::from(!find.contains(second.into()));
                    let taken = app.pointer_press;
                    assert!(click_in(&mut app, area, second.0, second.1).is_none());
                    assert_eq!(
                        app.pointer_press, taken,
                        "{command:?} {area} {first:?} {second:?}"
                    );
                }
            }
        }
        assert!(beside > 0);
    }

    /// The minimized Find is a line that opens its window. A click beside the
    /// window closes it, but not the second one of a double-click on that line.
    #[test]
    fn a_double_click_on_the_minimized_find_keeps_it() {
        let mut beside = 0;
        for (width, height) in [(80, 24), (60, 14), (40, 8)] {
            let area = Rect::new(0, 0, width, height);
            let start = || {
                let mut app = with_text();
                app.search.open = true;
                app.minimize_search();
                app
            };
            let line = Control::Search(crate::app::search::RESTORE);
            let place = layout(&mut start(), area).target_area(line).unwrap();
            for (x, y) in near((place.x + 1, place.y)) {
                let mut app = start();
                assert!(click_in(&mut app, area, place.x + 1, place.y).is_none());
                let find = layout(&mut app, area).search_bounds().unwrap();
                beside += usize::from(!find.contains((x, y).into()));
                let taken = app.pointer_press;
                assert!(click_in(&mut app, area, x, y).is_none());
                assert_eq!(app.pointer_press, taken, "{area} {x} {y}");
                age_last_click(&mut app, CLICK_INTERVAL * 2);
                click_in(&mut app, area, x, y);
                assert_ne!(app.pointer_press, taken, "{area} {x} {y}");
            }
        }
        assert!(beside > 0);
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

            // A click on the text would close Find, which is back by then.
            let mut app = with_text();
            app.search.open = true;
            open(&mut app, command);
            assert!(presses(&mut app, 2, 20));
            assert!(!is_open(&app), "{command:?}");
            click_on(&mut app, |app| {
                assert!(!presses(app, 2, 20), "{command:?}");
            });
            for _ in 0..2 {
                let intent = click_in(&mut app, AREA, 2, 20);
                assert!(matches!(intent, Some(Intent::DismissSearch)), "{command:?}");
                app.close_search();
                // A quick click after that one is on the text.
                assert!(presses(&mut app, 2, 20), "{command:?}");
                app.search.open = true;
                age_last_click(&mut app, CLICK_INTERVAL * 2);
            }
        }
    }

    /// A context menu leaves the tabs beside it on the screen, so the second
    /// click of a double-click on one of them is on that tab. One beside the
    /// pane that the menu covers closes only the menu.
    #[test]
    fn a_double_click_beside_a_context_menu_presses_only_what_it_shows() {
        let mut app = session("aa bb cc", "aa");
        let place = layout(&mut app, AREA).target_area(Control::Tab(TabId(3)));
        let place = place.unwrap();
        right_click_on(&mut app, Control::Tab(TabId(1)));
        assert!(matches!(app.modal, Some(Modal::TabMenu(_))));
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

    /// The menu covers what is below it. A quick second click that is a cell
    /// off and so on what the menu covered presses nothing there.
    #[test]
    fn a_double_click_beside_a_context_menu_spares_what_it_covered() {
        let area = Rect::new(0, 0, 60, 14);
        let start = || {
            let mut app = session("a b c d e", "a");
            app.open_tabs();
            let row = Control::TabsRow(crate::app::tabs::Row::Tab(TabId(2)));
            let place = layout(&mut app, area).target_area(row).unwrap();
            right_click(&mut app, area, place.x + 4, place.y);
            app
        };
        let menu = layout(&mut start(), area).overlay.unwrap();
        let covers = |(x, y): (u16, u16)| menu.contains((x, y).into());
        let mut buttons = 0;
        for (x, y) in (1..area.height - 1).flat_map(|y| (1..area.width - 1).map(move |x| (x, y))) {
            for second in near((x, y)).filter(|cell| !covers((x, y)) && covers(*cell)) {
                let mut app = start();
                assert!(click_in(&mut app, area, x, y).is_none());
                assert!(matches!(app.modal, Some(Modal::Tabs(_))));
                let there = layout(&mut app, area).hit(second.0, second.1);
                buttons += usize::from(matches!(there, Some(Control::TabsButton(_))));
                let taken = app.pointer_press;
                assert!(click_in(&mut app, area, second.0, second.1).is_none());
                assert_eq!(app.pointer_press, taken, "{x} {y} {second:?} {there:?}");
            }
        }
        assert!(buttons > 0);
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

    /// The wheel, another button or a key between two clicks makes the second a
    /// click of its own, on whatever is there. A pointer that moves does not, and
    /// neither does what the terminal reports by itself.
    #[test]
    fn other_input_ends_a_double_click() {
        let key = |code, kind| {
            let none = KeyModifiers::NONE;
            Input::Key(KeyEvent::new_with_kind(code, none, kind))
        };
        // It has no command.
        let unbound = KeyCode::F(24);
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        for (input, ends) in [
            (mouse(MouseEventKind::ScrollDown), true),
            (mouse(MouseEventKind::Down(MouseButton::Middle)), true),
            (mouse(MouseEventKind::Moved), false),
            (key(KeyCode::Down, KeyEventKind::Press), true),
            (key(unbound, KeyEventKind::Press), true),
            (key(unbound, KeyEventKind::Repeat), true),
            (key(unbound, KeyEventKind::Release), false),
            (Input::Text("a".into()), true),
            (Input::Paste(Arc::new(Spool::temporary())), true),
            (Input::Command(Command::Copy), true),
            (Input::FocusLost, false),
            (Input::FocusGained, false),
            (Input::Resize(AREA.width, AREA.height), false),
            (Input::Notice("noted".into()), false),
            (Input::KeyboardSupported, false),
        ] {
            let mut app = with_text();
            open(&mut app, Command::Help);
            let close = layout(&mut app, AREA).target_area(Control::HelpClose);
            let close = close.unwrap();
            assert!(presses(&mut app, close.x, close.y));
            let shown = layout(&mut app, AREA);
            app.input(input.clone(), &shown);
            assert_eq!(presses(&mut app, close.x, close.y), ends, "{input:?}");
        }
    }

    /// Click everything in the window of `start` that chooses what a button is
    /// for, and then quickly such a button in the cells around it. That presses
    /// nothing, and a later click there does. Returns what was clicked in each
    /// case. `answer` gets what the first click asks for.
    pub(crate) fn spared_buttons(
        area: Rect,
        start: impl Fn() -> AppState,
        answer: impl Fn(&mut AppState, Option<Intent>),
    ) -> Vec<(Control, Control)> {
        let mut spared = Vec::new();
        let shown = layout(&mut start(), area);
        for first in (1..area.height - 1).flat_map(|y| (1..area.width - 1).map(move |x| (x, y))) {
            let Some(choice) = shown.hit(first.0, first.1).filter(|is| is.chooses()) else {
                continue;
            };
            for (x, y) in near(first) {
                let button = shown.hit(x, y).filter(|is| is.is_for_choice());
                if button.is_none() {
                    continue;
                }
                let mut app = start();
                let intent = click_in(&mut app, area, first.0, first.1);
                answer(&mut app, intent);
                if layout(&mut app, area).hit(x, y) != button {
                    continue;
                }
                for late in [false, false, true] {
                    if late {
                        age_last_click(&mut app, CLICK_INTERVAL * 2);
                    }
                    let taken = app.pointer_press;
                    let intent = click_in(&mut app, area, x, y);
                    assert!(late || intent.is_none());
                    let pressed = app.pointer_press != taken;
                    assert_eq!(pressed, late, "{area} {first:?} {choice:?} {button:?}");
                }
                spared.push((choice, button.unwrap()));
            }
        }
        spared
    }

    /// The cell and the eight around it.
    pub(crate) fn near((x, y): (u16, u16)) -> impl Iterator<Item = (u16, u16)> {
        (y - 1..=y + 1).flat_map(move |y| (x - 1..=x + 1).map(move |x| (x, y)))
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
