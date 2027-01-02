//! Dialogs that come up by themselves: about a save that had to wait for its server
//! and then failed, an untitled tab that another window has changed too, or what Save
//! All left. By then the user can be typing in another tab. So nothing that was meant
//! for that one may press a button here, and going on leaves them where they are.

use super::{AppState, Control, Intent, Modal};
use crate::{
    command::Command,
    editor::{Action, TabId},
    input::Input,
};
use crossterm::event::{KeyCode, KeyEventKind};
use std::time::{Duration, Instant};

/// How long such a dialog takes no keys after it has come up, and after a key that it
/// did not take.
pub(crate) const QUIET: Duration = Duration::from_millis(500);

/// What is known of the dialog on the screen when it has come up by itself.
#[derive(Debug)]
pub(super) struct Late {
    /// Until when it takes no keys.
    quiet: Instant,
    /// What the status row says once it is closed. The tab on the screen says its own.
    outcome: Option<String>,
}

impl Late {
    /// Whether `input` is part of what the user was typing as the dialog came up.
    fn ignores(&mut self, input: &Input, now: Instant) -> bool {
        let ignores = can_be_typed(input) && now < self.quiet;
        if ignores {
            self.quiet = now + QUIET;
        }
        ignores
    }
}

/// Whether somebody who types a text can cause this. Escape is no part of a text.
pub(super) fn can_be_typed(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.kind != KeyEventKind::Release && key.code != KeyCode::Esc,
        Input::Command(command) => *command != Command::Cancel,
        Input::Text(_) => true,
        _ => false,
    }
}

impl AppState {
    /// Show `modal`, a dialog that the editor asks for. Somebody who closes a tab waits
    /// for what becomes of its save (`is_awaited`). Anything else comes up by itself.
    pub(super) fn come_up(&mut self, modal: Modal, focus: Control, is_awaited: bool) {
        self.late = None;
        if !is_awaited {
            if self.modal.is_none() && !self.help {
                self.opener = self.focus;
            }
            self.late = Some(Late {
                quiet: Instant::now() + QUIET,
                outcome: None,
            });
        }
        self.help = false;
        self.help_scroll = 0;
        self.modal = Some(modal);
        self.focus = Some(focus);
        self.capture = None;
        self.dirty = true;
    }

    /// The same for a dialog about `tab`, which says `text`.
    pub(super) fn come_up_about(
        &mut self,
        tab: TabId,
        text: String,
        modal: Modal,
        focus: Control,
        is_awaited: bool,
    ) {
        let is_told = self.is_on_screen(tab);
        self.come_up(modal, focus, is_awaited);
        if let Some(late) = &mut self.late {
            late.outcome = (!is_told).then_some(text);
        }
    }

    /// Whether the user is in `tab`, and not on the way to another one.
    pub(super) fn is_on_screen(&self, tab: TabId) -> bool {
        self.screen.tab == Some(tab) && self.switching.is_none()
    }

    /// `text` about `tab` as it reads in another one: it names the tab, and does not
    /// take it for the one on the screen.
    pub(super) fn seen_from_here(&self, tab: TabId, text: &str) -> String {
        if self.is_on_screen(tab) {
            return text.to_owned();
        }
        let text = text.replace("still in this Tab", "still in its Tab");
        match self.known_label(Some(tab)) {
            Some(name) if !text.contains(name) => format!("{name}: {text}"),
            _ => text,
        }
    }

    /// The dialog on the screen, when it has come up by itself.
    fn late(&mut self) -> Option<&mut Late> {
        let can_be_late = matches!(
            self.modal,
            Some(
                Modal::SaveConflict(..)
                    | Modal::ScratchConflict(..)
                    | Modal::SaveError(_)
                    | Modal::PersistenceError(_)
                    | Modal::NotSaved(_)
            )
        );
        if !can_be_late {
            self.late = None;
        }
        self.late.as_mut()
    }

    /// Whether a dialog has just come up by itself while the user was typing `input`.
    pub(super) fn is_typed_before(&mut self, input: &Input) -> bool {
        self.is_typed_before_at(input, Instant::now())
    }

    fn is_typed_before_at(&mut self, input: &Input, now: Instant) -> bool {
        let is_covered = self.question().is_some();
        let Some(late) = self.late() else {
            return false;
        };
        if is_covered {
            // It comes into sight once that is answered.
            late.quiet = now + QUIET;
            return false;
        }
        late.ignores(input, now)
    }

    /// **Keep Editing** in the dialog about a conflict of `tab`. The user is shown that
    /// tab when they were asked about it. When the dialog has come up by itself they go
    /// on with what they were doing.
    pub(super) fn keep_editing(&mut self, tab: TabId) -> Option<Intent> {
        if self.close_late() {
            return None;
        }
        self.modal = None;
        let intent = self.tab_change(Action::FocusConflictTab(tab));
        self.reopen_after_error();
        intent
    }

    /// Close a dialog that has come up by itself, and go back to what the user was
    /// doing. The row tells what it was about: they can have pressed Enter for
    /// something else.
    pub(super) fn close_late(&mut self) -> bool {
        let Some(late) = self.late() else {
            return false;
        };
        let outcome = late.outcome.take();
        self.late = None;
        self.modal = None;
        self.focus = self.opener.take().or(Some(Control::Content));
        self.capture = None;
        self.dirty = true;
        if let Some(outcome) = outcome {
            self.message(&outcome);
        }
        self.reopen_after_error();
        self.show_open_error();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{Event, SaveResult},
        editor::{After, NamedConflict, NotSaved, SaveAllReport, TabSummary},
        ui::LayoutSnapshot,
    };
    use ratatui::layout::Rect;
    use std::sync::Arc;

    const MINE: TabId = TabId(1);
    const OTHER: TabId = TabId(2);

    /// A window with a tab on the screen and another one, which `event` is about.
    fn window() -> AppState {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.tabs = Arc::new([
            TabSummary::sample(MINE, "mine.rs"),
            TabSummary::sample(OTHER, "other.txt"),
        ]);
        app.screen.tab = Some(MINE);
        app.screen.document = Some(crate::document::DocumentId(1));
        app.focus = Some(Control::Content);
        app
    }

    fn press(app: &mut AppState, input: Input) -> Option<Intent> {
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 100, 24), app, 1);
        app.sync_layout(&layout);
        app.input(input, &layout)
    }

    fn text(text: &str) -> Input {
        Input::Text(text.into())
    }

    /// The user has not typed anything for long enough.
    fn pause(app: &mut AppState) {
        let late = app.late().expect("it has come up by itself");
        late.quiet = Instant::now();
    }

    /// Everything that comes up by itself about the other tab, with what its first
    /// button is.
    fn dialogs() -> Vec<(&'static str, Event, Control)> {
        let conflict = NamedConflict::sample(OTHER);
        let saved = |result, text: &str| Event::Saved(OTHER, result, text.into());
        let report = SaveAllReport {
            session: None,
            label: "docs".into(),
            server: None,
            saved: 1,
            left: vec![NotSaved {
                tab: OTHER,
                label: "other.txt".into(),
                folder: None,
                reason: "changed on disk".into(),
            }],
            unnamed: Vec::new(),
            stopped: None,
        };
        let still = "changed on web1. Your edits are still in this Tab.";
        vec![
            (
                "a conflict",
                saved(
                    SaveResult::Conflict(conflict),
                    &format!("other.txt {still}"),
                ),
                Control::KeepEditing,
            ),
            (
                "a failed save",
                saved(SaveResult::Failed, "Save failed: No space left."),
                Control::PathCancel,
            ),
            (
                "an uncertain save",
                saved(SaveResult::Uncertain, "Destination may have changed."),
                Control::PathCancel,
            ),
            (
                "a scratch",
                Event::ScratchConflict(
                    conflict,
                    "other.txt changed in another window. Your edits are still in this Tab.".into(),
                ),
                Control::KeepEditing,
            ),
            (
                "a store that failed",
                Event::PersistenceFailed(OTHER, After::Close(OTHER), "full".into()),
                Control::RecoveryErrorCancel,
            ),
            (
                "what Save All left",
                Event::SavedAll(None, Arc::new(report)),
                Control::NotSavedClose,
            ),
        ]
    }

    /// The user types in one tab while the dialog about another one comes up. Nothing of
    /// that presses a button, whichever keys it has in it.
    #[test]
    fn what_is_being_typed_presses_no_button() {
        for (what, event, first) in dialogs() {
            let mut app = window();
            assert!(app.event(event).is_none(), "{what}");
            assert_eq!(app.focus, Some(first), "{what}");
            let typed = [
                text("x"),
                Input::Command(Command::Tab),
                Input::Command(Command::Tab),
                text("foo();"),
                Input::Command(Command::Newline),
                Input::Command(Command::FocusPrevious),
                text(" "),
                Input::Command(Command::Activate),
                Input::Command(Command::SaveAs),
            ];
            for input in typed {
                assert!(
                    press(&mut app, input.clone()).is_none(),
                    "{what}: {input:?}"
                );
                assert!(app.modal.is_some(), "{what}: {input:?}");
                assert_eq!(app.focus, Some(first), "{what}: {input:?}");
            }
            // It takes them once they have paused.
            pause(&mut app);
            press(&mut app, Input::Command(Command::FocusNext));
            assert_ne!(app.focus, Some(first), "{what}");
        }
    }

    /// The half second begins again with each key that is not taken, and Escape works at
    /// once.
    #[test]
    fn a_pause_of_half_a_second_is_needed() {
        let mut app = window();
        app.event(dialogs().swap_remove(0).1);
        let shown = app.late().unwrap().quiet - QUIET;
        let mut ignores = |input: Input, after: u64| {
            app.is_typed_before_at(&input, shown + Duration::from_millis(after))
        };
        let enter = Input::Command(Command::Activate);
        assert!(ignores(text("x"), 400));
        assert!(!ignores(Input::Command(Command::Cancel), 500));
        assert!(ignores(text("x"), 850));
        assert!(ignores(enter, 1_300));
        assert!(!ignores(text("x"), 1_801));
    }

    /// Enter and Escape go on where the user is, also in a field. The row tells what
    /// the dialog was about.
    #[test]
    fn going_on_leaves_the_tab_and_the_focus() {
        for close in [Command::Newline, Command::Cancel] {
            for (what, event, _) in dialogs() {
                let mut app = window();
                app.search.open = true;
                app.focus = Some(Control::Search(0));
                app.event(event);
                pause(&mut app);
                assert!(press(&mut app, Input::Command(close)).is_none(), "{what}");
                assert!(app.modal.is_none(), "{what}");
                assert_eq!(app.screen.tab, Some(MINE), "{what}");
                assert_eq!(app.focus, Some(Control::Search(0)), "{what}");
                let row = app.status.text();
                assert!(row.contains("other.txt"), "{what}: {row}");
            }
        }
    }

    /// A tab that is not on the screen is named, and not called "this Tab".
    #[test]
    fn the_dialog_says_which_tab_it_is_about() {
        let shown = |app: &AppState| match app.modal.as_ref().unwrap() {
            Modal::SaveConflict(_, text, _)
            | Modal::ScratchConflict(_, text)
            | Modal::SaveError(text) => text.clone(),
            _ => unreachable!(),
        };
        let told = |is_shown: bool| {
            dialogs().into_iter().take(4).map(move |(_, event, _)| {
                let mut app = window();
                app.screen.tab = Some(if is_shown { OTHER } else { MINE });
                app.event(event);
                shown(&app)
            })
        };
        assert_eq!(
            told(false).collect::<Vec<_>>(),
            [
                "other.txt changed on web1. Your edits are still in its Tab.",
                "other.txt: Save failed: No space left.",
                "other.txt: Destination may have changed.",
                "other.txt changed in another window. Your edits are still in its Tab.",
            ]
        );
        assert_eq!(
            told(true).collect::<Vec<_>>(),
            [
                "other.txt changed on web1. Your edits are still in this Tab.",
                "Save failed: No space left.",
                "Destination may have changed.",
                "other.txt changed in another window. Your edits are still in this Tab.",
            ]
        );
    }

    /// Somebody who closes a tab waits for its save and answers at once. Keep Editing
    /// shows that tab.
    #[test]
    fn a_dialog_that_is_awaited_takes_keys_at_once() {
        for (what, event, _) in dialogs() {
            if matches!(event, Event::SavedAll(..)) {
                continue;
            }
            let mut app = window();
            app.expect_guard_for(5, After::Close(OTHER));
            app.event(Event::Guard(5, After::Close(OTHER), true));
            app.event(event);
            let has_conflict = matches!(
                app.modal,
                Some(Modal::SaveConflict(..) | Modal::ScratchConflict(..))
            );
            let intent = press(&mut app, Input::Command(Command::Newline));
            assert!(app.modal.is_none(), "{what}");
            let shows = matches!(
                intent,
                Some(Intent::Editor(Action::FocusConflictTab(OTHER)))
            );
            assert_eq!(shows, has_conflict, "{what}: {intent:?}");
        }
    }

    /// A dialog that the user has opened since takes keys at once.
    #[test]
    fn only_the_dialog_that_came_up_waits() {
        let mut app = window();
        app.event(dialogs().swap_remove(0).1);
        app.modal = Some(Modal::GoTo(String::new()));
        app.focus = Some(Control::PathField);
        press(&mut app, text("7"));
        assert!(matches!(&app.modal, Some(Modal::GoTo(line)) if line == "7"));
        assert!(app.late.is_none());
    }
}
