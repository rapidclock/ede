//! This window's line-number state and the `toggle_line_numbers` command.
//!
//! The saved setting (`[editor] line_numbers`) is the default. The toggle
//! flips this window at once and then saves the new state through the same
//! writer as Settings → Save. A save that cannot run yet (the initial read, a
//! reload or another save is running) waits; the latest state wins. Only a
//! permanent failure (read-only settings, no valid base, a failed write)
//! leaves the change in this window alone, with a message saying so.

use super::AppState;
use crate::settings::{Update, Values};

/// Message suffix while numbers are on but the document is too narrow for them.
const TOO_NARROW: &str = " · too narrow";

/// Window-only line-number state and the toggle's pending save.
#[derive(Debug, Default)]
pub(crate) struct LineNumbers {
    /// This window's state while it differs from the applied setting, or
    /// while a save of it is waiting or running.
    window: Option<bool>,
    /// A toggle's save is waiting for settings to be free.
    waiting: bool,
    /// The state a running toggle save writes.
    saving: Option<bool>,
    /// The toggle's latest message. Editor updates rewrite the status row,
    /// so it is kept until the next deliberate input.
    notice: Option<String>,
}

/// `Line numbers on` or `Line numbers off`.
fn state(shown: bool) -> &'static str {
    if shown {
        "Line numbers on"
    } else {
        "Line numbers off"
    }
}

impl AppState {
    /// Whether a toggle's save is running.
    pub(crate) fn line_numbers_saving(&self) -> bool {
        self.line_numbers.saving.is_some()
    }

    /// Whether this window shows line numbers (where there is room).
    pub(crate) fn line_numbers_shown(&self) -> bool {
        self.line_numbers
            .window
            .unwrap_or(self.settings.applied.values.line_numbers())
    }

    /// This window's state when it differs from the saved setting, for the
    /// Settings row's `(this window: …)` note.
    pub(crate) fn window_line_numbers(&self) -> Option<bool> {
        self.line_numbers
            .window
            .filter(|shown| *shown != self.settings.applied.values.line_numbers())
    }

    /// `message` with ` · too narrow` when numbers are on but the document
    /// is too narrow to show them.
    fn line_numbers_message(&mut self, message: &str) {
        let lines = self.active_line_count().unwrap_or(1);
        // No columns means nothing is drawn yet (or the window is below
        // 40×8): there is no gutter to miss.
        let narrow = self.line_numbers_shown()
            && self.document_columns > 0
            && crate::text::gutter_width(lines, self.document_columns, true) == 0;
        let text = if narrow {
            format!("{message}{TOO_NARROW}")
        } else {
            message.to_owned()
        };
        self.message(&text);
        self.line_numbers.notice = Some(text);
    }

    /// The toggle's message while it still holds the status row.
    pub(crate) fn line_numbers_notice(&self) -> Option<&str> {
        self.line_numbers.notice.as_deref()
    }

    /// Release the status row to ordinary messages.
    pub(crate) fn clear_line_numbers_notice(&mut self) {
        if self.line_numbers.notice.take().is_some() {
            let status = self.screen_status(&self.screen);
            self.notify(status);
        }
    }

    /// `toggle_line_numbers`: flip this window now, then save the new state.
    pub(crate) fn toggle_line_numbers(&mut self) {
        let shown = !self.line_numbers_shown();
        self.line_numbers.window = Some(shown);
        self.dirty = true;
        if self.config_location.user_directory().is_none() {
            self.line_numbers.waiting = false;
            self.line_numbers_message(&format!("{} · not saved (read-only)", state(shown)));
            return;
        }
        self.line_numbers.waiting = true;
        self.line_numbers_message(state(shown));
        self.save_line_numbers();
    }

    /// Start a waiting toggle save once settings are free. Called after each
    /// toggle and from [`AppState::poll_settings`].
    pub(crate) fn save_line_numbers(&mut self) {
        // An open Settings pane owns the draft: wait until it closes, so a
        // toggle's write never replaces unsaved Settings edits.
        if !self.line_numbers.waiting
            || self.line_numbers.saving.is_some()
            || self.settings.busy()
            || self.settings_ui.is_some()
        {
            return;
        }
        self.line_numbers.waiting = false;
        let Some(shown) = self.line_numbers.window else {
            return;
        };
        let applied = self.settings.applied.values;
        if shown == applied.line_numbers() {
            // The file already holds this state: nothing to write.
            self.line_numbers.window = None;
            self.line_numbers_message(&format!("{} (saved)", state(shown)));
            return;
        }
        let result = match self.settings.base.clone() {
            Some(base) => {
                let mut revision = self.settings.applied.clone();
                revision.values.line_numbers = (!shown).then_some(false);
                self.settings.save(&self.config_location, base, revision)
            }
            None => Err("Reload a valid settings file before saving".into()),
        };
        match result {
            Ok(()) => self.line_numbers.saving = Some(shown),
            Err(error) => {
                if self.settings.diagnostic.is_none() {
                    self.settings.diagnostic = Some(error);
                }
                self.line_numbers_message(&format!("{} · unsaved (see Settings)", state(shown)));
            }
        }
    }

    /// Reconcile this window's state with a settings update. `before` is the
    /// applied values before the update.
    pub(crate) fn line_numbers_settled(&mut self, update: Update, before: Values) {
        let after = self.settings.applied.values.line_numbers();
        if let Some(shown) = self.line_numbers.saving.take() {
            if update == Update::WriteApplied {
                if self.line_numbers.window == Some(after) {
                    self.line_numbers.window = None;
                }
                if !self.line_numbers.waiting {
                    self.line_numbers_message(&format!("{} (saved)", state(shown)));
                }
            } else {
                // A failed or cancelled save is permanent: stop trying.
                self.line_numbers.waiting = false;
                let shown = self.line_numbers_shown();
                self.line_numbers_message(&format!("{} · unsaved (see Settings)", state(shown)));
            }
        } else if !self.line_numbers.waiting
            && matches!(update, Update::ReadApplied | Update::WriteApplied)
            && before.line_numbers() != after
        {
            // Settings → Save or Reload applied a different value.
            self.line_numbers.window = None;
        }
        if self.line_numbers.window == Some(after) && !self.line_numbers.waiting {
            self.line_numbers.window = None;
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::Command,
        editor::{Action, PointerGesture},
        input::Input,
        settings::Location,
        ui::{Control, LayoutSnapshot},
    };
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    /// Wait until no settings read or write is running.
    fn settle(app: &mut AppState) {
        let deadline = Instant::now() + crate::test_support::timeout();
        loop {
            app.poll_settings(None);
            if !app.settings.busy() {
                return;
            }
            assert!(Instant::now() < deadline, "settings never settled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A window whose settings were read from `config`.
    fn loaded(config: &Path) -> AppState {
        let mut app = AppState::new();
        app.config_location = Location::isolated(config.to_owned());
        app.settings.startup(&app.config_location);
        settle(&mut app);
        app
    }

    fn file(config: &Path) -> String {
        std::fs::read_to_string(config.join("config.toml")).unwrap_or_default()
    }

    /// A6: the toggle flips the window at once, saves `line_numbers = false`,
    /// and turning numbers back on removes the key; each save reports
    /// `(saved)` until the next input.
    #[test]
    fn toggle_flips_and_saves_minimally() {
        let config = tempfile::tempdir().unwrap();
        std::fs::write(config.path().join("config.toml"), "# mine\n").unwrap();
        let mut app = loaded(config.path());
        assert!(app.line_numbers_shown());
        app.toggle_line_numbers();
        assert!(!app.line_numbers_shown(), "flipped before the save");
        assert_eq!(app.line_numbers_notice(), Some("Line numbers off"));
        settle(&mut app);
        assert_eq!(app.line_numbers_notice(), Some("Line numbers off (saved)"));
        assert!(file(config.path()).contains("line_numbers = false"));
        assert!(file(config.path()).contains("# mine"));
        assert_eq!(app.window_line_numbers(), None, "the saved value matches");
        app.toggle_line_numbers();
        settle(&mut app);
        assert!(app.line_numbers_shown());
        assert_eq!(app.line_numbers_notice(), Some("Line numbers on (saved)"));
        assert!(!file(config.path()).contains("line_numbers"));
        // A document too narrow for the gutter says so.
        app.document_columns = 22;
        app.toggle_line_numbers();
        app.toggle_line_numbers();
        settle(&mut app);
        assert_eq!(
            app.line_numbers_notice(),
            Some("Line numbers on (saved) · too narrow")
        );
        app.document_columns = 80;
        // The next deliberate input releases the status row.
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.input(Input::Command(Command::Help), &layout);
        assert_eq!(app.line_numbers_notice(), None);
    }

    /// A6: read-only settings and a missing base keep the change in the
    /// window with their messages; Settings shows the window's state.
    #[test]
    fn permanent_failures_keep_the_window_state() {
        let mut app = AppState::new();
        app.config_location = Location::discover(true);
        app.toggle_line_numbers();
        assert!(!app.line_numbers_shown());
        assert_eq!(
            app.line_numbers_notice(),
            Some("Line numbers off · not saved (read-only)")
        );
        assert_eq!(app.window_line_numbers(), Some(false));

        let config = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        app.config_location = Location::isolated(config.path().to_owned());
        // No settings read happened: there is no verified base.
        app.toggle_line_numbers();
        assert_eq!(
            app.line_numbers_notice(),
            Some("Line numbers off · unsaved (see Settings)")
        );
        assert_eq!(
            app.settings.diagnostic.as_deref(),
            Some("Reload a valid settings file before saving")
        );
        assert!(!app.line_numbers_shown());
        assert!(!config.path().join("config.toml").exists());
    }

    /// A6 ordering: toggles pressed while another settings operation holds
    /// the writer wait; once it is free exactly the final state is written.
    #[test]
    fn toggles_wait_for_a_busy_writer_and_the_latest_wins() {
        let config = tempfile::tempdir().unwrap();
        let mut app = loaded(config.path());
        // Hold a settings operation open.
        app.settings.starting = true;
        for _ in 0..3 {
            app.toggle_line_numbers();
            app.poll_settings(None);
        }
        assert!(!app.line_numbers_shown());
        assert!(
            !config.path().join("config.toml").exists(),
            "nothing written yet"
        );
        assert!(app.line_numbers.waiting);
        // Release it: one save of the final state.
        app.settings.starting = false;
        settle(&mut app);
        assert!(file(config.path()).contains("line_numbers = false"));
        assert_eq!(app.line_numbers_notice(), Some("Line numbers off (saved)"));
        assert_eq!(app.window_line_numbers(), None);
        // An even number of toggles while held writes nothing at all: the
        // file is not even replaced.
        use std::os::unix::fs::MetadataExt;
        let identity = || {
            let metadata = std::fs::metadata(config.path().join("config.toml")).unwrap();
            (metadata.ino(), metadata.mtime_nsec(), metadata.mtime())
        };
        let before = identity();
        app.settings.starting = true;
        app.toggle_line_numbers();
        app.toggle_line_numbers();
        app.settings.starting = false;
        settle(&mut app);
        assert_eq!(identity(), before);
        assert!(!app.line_numbers_shown());
    }

    /// A toggle waits while Settings is open; a reload that applies a
    /// different value meanwhile does not drop it, and the save runs once
    /// Settings closes.
    #[test]
    fn a_waiting_toggle_survives_an_open_settings_pane_and_a_reload() {
        let config = tempfile::tempdir().unwrap();
        let path = config.path().join("config.toml");
        let mut app = loaded(config.path());
        app.open_settings();
        app.toggle_line_numbers();
        settle(&mut app);
        assert!(app.line_numbers.waiting, "held while Settings is open");
        assert!(!path.exists());
        // A reload applying a different value keeps the waiting toggle.
        std::fs::write(&path, "[editor]\nline_numbers = false\n").unwrap();
        std::fs::write(&path, "[recovery]\ncheckpoint_interval_seconds = 9\n").unwrap();
        app.settings.applied.values.line_numbers = Some(false);
        app.settings.reload();
        settle(&mut app);
        assert!(!app.line_numbers_shown());
        assert!(app.line_numbers.waiting);
        app.close_settings();
        settle(&mut app);
        let saved = file(config.path());
        assert!(saved.contains("line_numbers = false"), "{saved}");
        assert!(saved.contains("checkpoint_interval_seconds = 9"), "{saved}");
        assert_eq!(app.line_numbers_notice(), Some("Line numbers off (saved)"));
    }

    /// A6: after a failed save the window keeps its state through reloads
    /// that apply the same value, and a reload applying a different value
    /// replaces it.
    #[test]
    fn reloads_replace_the_window_state_only_on_a_new_value() {
        let config = tempfile::tempdir().unwrap();
        let path = config.path().join("config.toml");
        std::fs::write(&path, "[editor]\nline_numbers = false\n").unwrap();
        let mut app = loaded(config.path());
        assert!(!app.line_numbers_shown());
        // An outside change makes the toggle's save fail.
        std::fs::write(&path, "[editor]\nline_numbers = false # edited\n").unwrap();
        app.toggle_line_numbers();
        settle(&mut app);
        assert_eq!(
            app.line_numbers_notice(),
            Some("Line numbers on · unsaved (see Settings)")
        );
        assert!(app.line_numbers_shown());
        assert_eq!(app.window_line_numbers(), Some(true));
        // A reload that applies the same value keeps the window's state.
        app.settings.reload();
        settle(&mut app);
        assert!(app.line_numbers_shown());
        // One that applies a different value replaces it.
        std::fs::write(&path, "[editor]\nline_numbers = true\n").unwrap();
        std::fs::write(&path, "").unwrap();
        app.settings.reload();
        settle(&mut app);
        assert_eq!(app.window_line_numbers(), None);
        assert!(app.line_numbers_shown());
        std::fs::write(&path, "[editor]\nline_numbers = false\n").unwrap();
        app.settings.reload();
        settle(&mut app);
        assert!(!app.line_numbers_shown(), "the saved value now rules");
    }

    /// A7: a press on a numbered gutter row starts a whole-line gesture
    /// that drags continue anywhere; a text drag into the gutter hits the
    /// first visible column; gutter clicks never become double clicks.
    #[test]
    fn gutter_hits_start_line_gestures() {
        use crate::{
            document::{Cancellation, Document, Edit, OpenOptions, TextRange},
            text::{Checkpoints, LayoutBudget, Position, Reveal, Text, ViewRequest},
        };
        let mut document = Document::new(OpenOptions::default()).unwrap();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: "aa\nbbb\ncc",
                }],
                &Cancellation::default(),
            )
            .unwrap();
        let snapshot = document.snapshot().unwrap();
        let area = Rect::new(0, 0, 80, 24);
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.document = Some(crate::document::DocumentId(1));
        app.screen.tab = Some(crate::editor::TabId(1));
        app.screen.tabs = vec![crate::editor::TabSummary::sample(
            crate::editor::TabId(1),
            "a.txt",
        )]
        .into();
        app.focus = Some(Control::Content);
        let content = LayoutSnapshot::for_app(area, &app, 1).content();
        let view = Text::new(&snapshot, &Cancellation::default())
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: content.width,
                    height: content.height,
                    reveal: Reveal::None,
                    generation: 1,
                    gutter: 4,
                },
                &mut Checkpoints::default(),
                &LayoutBudget::shared(),
            )
            .unwrap();
        app.screen.view = Some(std::sync::Arc::new(view));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        let mouse = |kind, column, row| {
            Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let hit = |intent: Option<crate::app::Intent>| match intent {
            Some(crate::app::Intent::Editor(Action::Hit { caret, gesture, .. })) => {
                (caret, gesture)
            }
            other => panic!("{other:?}"),
        };
        // Press on line 2's number (row 3): a line gesture at the line's end.
        let (caret, gesture) = hit(app.input(
            mouse(MouseEventKind::Down(MouseButton::Left), 1, 3),
            &layout,
        ));
        assert_eq!(caret, 6);
        let PointerGesture::Lines { press, start: true } = gesture else {
            panic!("{gesture:?}");
        };
        // Dragging onto the text of line 3 continues the line gesture.
        let (caret, gesture) = hit(app.input(
            mouse(MouseEventKind::Drag(MouseButton::Left), 10, 4),
            &layout,
        ));
        assert_eq!(caret, 9);
        assert_eq!(
            gesture,
            PointerGesture::Lines {
                press,
                start: false
            }
        );
        app.input(mouse(MouseEventKind::Up(MouseButton::Left), 10, 4), &layout);
        // A second gutter click on the same cell is not a double click.
        app.input(
            mouse(MouseEventKind::Down(MouseButton::Left), 1, 3),
            &layout,
        );
        let up = app.input(mouse(MouseEventKind::Up(MouseButton::Left), 1, 3), &layout);
        assert!(up.is_none(), "{up:?}");
        // A text press dragged into the gutter hits the first visible column.
        let (_, gesture) = hit(app.input(
            mouse(MouseEventKind::Down(MouseButton::Left), 6, 2),
            &layout,
        ));
        assert!(matches!(gesture, PointerGesture::Press(_)));
        let (caret, gesture) = hit(app.input(
            mouse(MouseEventKind::Drag(MouseButton::Left), 1, 3),
            &layout,
        ));
        assert!(matches!(gesture, PointerGesture::Drag(_)));
        assert_eq!(caret, 3, "the start of line 2");
    }
}
