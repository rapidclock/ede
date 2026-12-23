//! Notices: what the window itself writes to the status row.
//!
//! The row has two writers. The editor publishes a message with every screen;
//! the window says why it refused an action, or what became of one. A notice
//! holds the row until the user acts, so that it is read before the editor's
//! next screen, which can follow within milliseconds. [`AppState::message`]
//! and [`AppState::show_notice`] set it, and [`AppState::screen_status`]
//! decides what the row shows. Nothing else writes to the row.

use super::AppState;
use crate::{
    editor::Screen,
    input::Input,
    status::{Severity, StatusMessage},
};
use crossterm::event::{KeyEventKind, MouseEventKind};

/// Whether `input` is something the user does on purpose, and so ends a
/// notice. The end of a press or of a paste, a drag and a pointer movement
/// belong to an earlier input, which may just have caused the notice.
pub(super) fn is_deliberate(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.kind != KeyEventKind::Release,
        Input::Pointer(mouse) | Input::MissedPress(mouse) => !matches!(
            mouse.kind,
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) | MouseEventKind::Moved
        ),
        Input::Command(_) | Input::Text(_) | Input::PasteStarted(_) => true,
        Input::Paste(_)
        | Input::PasteRejected(_)
        | Input::Notice(_)
        | Input::KeyboardSupported
        | Input::FocusLost
        | Input::FocusGained
        | Input::Resize(..) => false,
    }
}

/// What the row still has to tell besides the editor's current message.
#[derive(Default)]
pub(super) struct Notices {
    /// Holds the row until the user's next deliberate input, news from the
    /// editor or another notice.
    shown: Option<StatusMessage>,
    /// The editor's news, until a frame shows it. A notice that comes first
    /// goes before it.
    unseen: Option<StatusMessage>,
    /// The last news of the shown tab. Saying it again is no news.
    told: String,
}

impl Notices {
    /// The notice that holds the row.
    pub(super) fn shown(&self) -> Option<&StatusMessage> {
        self.shown.as_ref()
    }

    /// Take note of `next`, which is about to replace the screen `last`. News
    /// ends the notice, unless it says the same.
    ///
    /// What another tab says when it comes to the front was there before, and
    /// [routine](Screen::is_routine) messages are no news, except that a live
    /// tab has just failed.
    fn hear(&mut self, last: &Screen, next: &Screen) {
        let news = || StatusMessage::new(Severity::Info, &next.message);
        let says = |status: &StatusMessage| status.text() == news().text();
        if last.tab != next.tab {
            self.unseen = None;
            self.told.clone_from(&next.message);
        } else if next.is_routine() {
            if next.is_ready() {
                self.told.clear();
            }
            if next.has_failed_since(last) {
                self.shown = None;
                self.unseen = Some(news());
            }
        } else if next.message != self.told && next.message != last.message {
            self.told.clone_from(&next.message);
            if !self.shown.as_ref().is_some_and(says) {
                self.shown = None;
                self.unseen = Some(news());
            }
        }
    }
}

impl AppState {
    /// Show `text` as a notice.
    pub(super) fn message(&mut self, text: &str) {
        self.show_notice(StatusMessage::new(Severity::Info, text));
    }

    /// Give the status row to `notice` until the user's next deliberate input,
    /// news from the editor or another notice.
    pub(crate) fn show_notice(&mut self, notice: StatusMessage) {
        let same = |news: &mut StatusMessage| news.text() == notice.text();
        self.notices.unseen.take_if(same);
        self.notices.shown = Some(notice);
        self.refresh_status();
    }

    /// Replace the notice that began with `start`. Once the user has gone on
    /// from it, or something newer has the row, `text` stays unsaid.
    pub(super) fn continue_notice(&mut self, start: &str, text: &str) {
        let start = StatusMessage::new(Severity::Info, start);
        let notice = self.notices.shown.as_ref();
        if notice.is_some_and(|notice| notice.text().starts_with(start.text())) {
            self.message(text);
        }
    }

    /// Return the status row to the editor's current message. News that no
    /// frame has shown because the notice came first goes before it.
    pub(super) fn end_notice(&mut self) {
        if self.notices.shown.take().is_some() {
            let current = StatusMessage::new(Severity::Info, &self.screen.message);
            let passed = |news: &StatusMessage| *news != current;
            self.notices.shown = self.notices.unseen.take().filter(passed);
            self.refresh_status();
        }
    }

    /// Whether the row is free for messages; see [`crate::ui`].
    fn status_visible(&self) -> bool {
        self.paste.is_none() && !self.guard_waiting()
    }

    /// Keep export completion pending until it can be painted in the status row.
    pub(crate) fn present_export_feedback(&mut self) {
        if self.status_visible()
            && let Some(feedback) = self.export_feedback.take()
        {
            self.show_notice(feedback);
        }
    }

    /// A frame has shown the status row.
    pub(crate) fn status_drawn(&mut self) {
        if self.status_visible() && self.notices.shown.is_none() {
            self.notices.unseen = None;
        }
    }

    /// Write the status row for `next`, which is about to replace the screen.
    pub(super) fn update_status(&mut self, next: &Screen) {
        self.notices.hear(&self.screen, next);
        self.write_status(self.screen_status(next));
    }

    /// Write the status row again after something it shows has changed.
    pub(super) fn refresh_status(&mut self) {
        self.write_status(self.screen_status(&self.screen));
    }

    /// The only place that writes the row: the display-safe, bounded `status`.
    fn write_status(&mut self, status: StatusMessage) {
        if self.status != status {
            self.status = status;
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Cancellation,
        editor::{After, Event, StreamStatus, TabId},
        ui::{Control, LayoutSnapshot},
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent};
    use ratatui::layout::Rect;

    const NOTICE: &str = "loop leads back to a folder above it.";

    /// A window over a loaded tab whose editor says `message`, with its layout.
    fn window(message: &str) -> (AppState, LayoutSnapshot) {
        let mut app = AppState::new();
        let mut screen = app.screen.clone();
        screen.tab = Some(TabId(1));
        screen.loading = false;
        screen.message = message.into();
        app.update(screen, false);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        (app, layout)
    }

    /// N1, N2: a screen that repeats the editor's message leaves the notice,
    /// and the next input returns the row to that message.
    #[test]
    fn a_notice_stays_while_the_editor_repeats_itself() {
        let (mut app, layout) = window("Refreshed from disk");
        app.message(NOTICE);
        for _ in 0..3 {
            app.update(app.screen.clone(), false);
            assert_eq!(app.status.text(), NOTICE);
        }
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), "Refreshed from disk");
    }

    /// N1: progress, `Ready` and the state of a live tab leave it.
    #[test]
    fn a_notice_outlasts_routine_messages() {
        let (mut app, _) = window("Changed on disk; local edits preserved");
        app.message(NOTICE);
        for bytes in 1..4 {
            let mut screen = app.screen.clone();
            screen.report_routine(format!("Following | {bytes} bytes · read-only"));
            app.update(screen, false);
            assert_eq!(app.status.text(), NOTICE);
        }
        let mut screen = app.screen.clone();
        screen.message = "Ready".into();
        app.update(screen.clone(), false);
        assert_eq!(app.status.text(), NOTICE);
        // A tab that is loaded again says how far it is.
        screen.loading = true;
        screen.message = "Loading 163 bytes (read-only preview)".into();
        app.update(screen, false);
        assert_eq!(app.status.text(), NOTICE);
    }

    /// N3: a new message, also one that ends the loading, takes the row, and
    /// the notice does not come back.
    #[test]
    fn news_replaces_a_notice() {
        for loading in [false, true] {
            let (mut app, layout) = window("Ready");
            app.screen.loading = loading;
            app.message(NOTICE);
            let mut screen = app.screen.clone();
            screen.loading = false;
            screen.message = "Changed on disk; local edits preserved".into();
            app.update(screen.clone(), false);
            assert_eq!(app.status.text(), "Changed on disk; local edits preserved");
            screen.message = "Ready".into();
            app.update(screen, false);
            assert_eq!(app.status.text(), "Ready");
            app.input(Input::Text("x".into()), &layout);
            assert_eq!(app.status.text(), "Ready");
        }
    }

    /// N3: a message that comes back after routine ones is no news, unless
    /// `Ready` said in between that it was over.
    #[test]
    fn news_is_told_once() {
        const NEWS: &str = "Changed on disk; local edits preserved";
        let (mut app, _) = window(NEWS);
        app.message(NOTICE);
        let mut screen = app.screen.clone();
        for shown in [NOTICE, NOTICE, NEWS] {
            screen.report_routine("Scratch checkpoint retained");
            app.update(screen.clone(), false);
            if shown == NEWS {
                screen.message = "Ready".into();
                app.update(screen.clone(), false);
            }
            assert_eq!(app.status.text(), NOTICE);
            screen.message = NEWS.into();
            app.update(screen.clone(), false);
            assert_eq!(app.status.text(), shown);
        }
    }

    /// N3: news that says the same as the notice leaves it, and its severity.
    #[test]
    fn news_with_the_same_text_keeps_the_notice() {
        let reason = "Could not delete big: Permission denied";
        let warning = StatusMessage::new(Severity::Warning, reason);
        for screen_first in [false, true] {
            let (mut app, layout) = window("Ready");
            let mut screen = app.screen.clone();
            screen.message = reason.into();
            if screen_first {
                app.update(screen.clone(), false);
            }
            app.show_notice(warning.clone());
            app.update(screen.clone(), false);
            assert_eq!(app.status, warning);
            screen.report_routine("Following | 5 bytes");
            app.update(screen, false);
            assert_eq!(app.status, warning);
            // It was said once: the next key shows the state of the tab.
            app.input(Input::Text("x".into()), &layout);
            assert_eq!(app.status.text(), "Following | 5 bytes");
        }
    }

    /// N3: screens are read before events. News that no frame has shown yet
    /// when a notice comes on top of it follows the notice.
    #[test]
    fn unseen_news_follows_the_notice() {
        const NEWS: &str = "Scratch persistence failed: No space left";
        for (drawn, moved) in [(false, false), (true, false), (false, true)] {
            let (mut app, layout) = window("Ready");
            let mut screen = app.screen.clone();
            screen.message = NEWS.into();
            app.update(screen.clone(), false);
            if drawn {
                app.status_drawn();
            }
            app.message(NOTICE);
            app.status_drawn();
            assert_eq!(app.status.text(), NOTICE);
            screen.report_routine("Scratch checkpoint retained");
            if moved {
                // What another tab said does not belong to this one.
                screen.tab = Some(TabId(2));
            }
            app.update(screen.clone(), false);
            app.input(Input::Text("x".into()), &layout);
            let follows = !drawn && !moved;
            let retained = "Scratch checkpoint retained";
            let expected = if follows { NEWS } else { retained };
            assert_eq!(app.status.text(), expected, "drawn {drawn}, moved {moved}");
            app.update(screen, false);
            assert_eq!(app.status.text(), expected);
            app.input(Input::Text("x".into()), &layout);
            assert_eq!(app.status.text(), retained);
        }
    }

    /// N3: the editor tells what became of the window as a notice, so that a
    /// change of tabs or the new tab's own message does not hide it.
    #[test]
    fn the_editor_can_give_a_notice() {
        const CLOSED: &str = "Work was closed. Switched to default.";
        for screen_first in [false, true] {
            let (mut app, _) = window("Ready");
            app.message(NOTICE);
            let mut screen = app.screen.clone();
            screen.tab = Some(TabId(2));
            screen.message = CLOSED.into();
            if screen_first {
                app.update(screen.clone(), false);
            }
            app.event(Event::Notice(CLOSED.into()));
            app.update(screen.clone(), false);
            assert_eq!(app.status.text(), CLOSED);
            screen.report_routine("Following | 5 bytes");
            app.update(screen, false);
            assert_eq!(app.status.text(), CLOSED);
        }
    }

    /// N3: a live tab's report is news when the tab has just failed, not when
    /// it repeats the failure with another time or count.
    #[test]
    fn a_new_failure_of_a_live_tab_is_news() {
        let (mut app, _) = window("Ready");
        let report = |app: &mut AppState, text: &str, detail: Option<&str>| {
            let mut screen = app.screen.clone();
            screen.stream = Some(StreamStatus {
                detail: detail.map(Into::into),
                ..StreamStatus::default()
            });
            screen.report_routine(text);
            app.update(screen, false);
            app.status.text().to_owned()
        };
        report(&mut app, "Following | 1 bytes", None);
        app.message(NOTICE);
        assert_eq!(report(&mut app, "Following | 2 bytes", None), NOTICE);
        let failed = "Following | 2 bytes | gone";
        assert_eq!(report(&mut app, failed, Some("gone")), failed);
        app.message(NOTICE);
        let again = "Following | 3 bytes | gone";
        assert_eq!(report(&mut app, again, Some("gone")), NOTICE);
        let other = "Following | 3 bytes | denied";
        assert_eq!(report(&mut app, other, Some("denied")), other);
    }

    /// N3: a second notice replaces the first. A tab that comes to the front
    /// brings an old message, which waits.
    #[test]
    fn another_notice_replaces_it_and_another_tab_does_not() {
        let (mut app, layout) = window("Ready");
        app.message(NOTICE);
        app.message("Closed 2 tabs");
        assert_eq!(app.status.text(), "Closed 2 tabs");
        let mut screen = app.screen.clone();
        screen.tab = Some(TabId(2));
        screen.message = "Refreshed from disk".into();
        app.update(screen.clone(), false);
        assert_eq!(app.status.text(), "Closed 2 tabs");
        app.update(screen, false);
        assert_eq!(app.status.text(), "Closed 2 tabs");
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), "Refreshed from disk");
    }

    /// N2: what the user does on purpose ends a notice; the rest of an earlier
    /// input, focus and size changes do not.
    #[test]
    fn only_deliberate_input_ends_a_notice() {
        let key = |kind| {
            let (code, none) = (KeyCode::Char('x'), KeyModifiers::NONE);
            Input::Key(KeyEvent::new_with_kind(code, none, kind))
        };
        let mouse = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: 40,
                row: 12,
                modifiers: KeyModifiers::NONE,
            })
        };
        let left = MouseButton::Left;
        for (input, ends) in [
            (key(KeyEventKind::Press), true),
            (key(KeyEventKind::Repeat), true),
            (Input::Text("x".into()), true),
            (Input::Command(crate::command::Command::Cancel), true),
            (Input::PasteStarted(Cancellation::default()), true),
            (mouse(MouseEventKind::Down(left)), true),
            (mouse(MouseEventKind::ScrollDown), true),
            (key(KeyEventKind::Release), false),
            (mouse(MouseEventKind::Up(left)), false),
            (mouse(MouseEventKind::Drag(left)), false),
            (mouse(MouseEventKind::Moved), false),
            (Input::FocusLost, false),
            (Input::FocusGained, false),
            (Input::KeyboardSupported, false),
            (Input::Resize(80, 24), false),
            (Input::Notice("Paste cancelled".into()), false),
        ] {
            let (mut app, layout) = window("Ready");
            app.message(NOTICE);
            let name = format!("{input:?}");
            app.input(input, &layout);
            let shown = match ends {
                true => "Ready",
                false if name.starts_with("Notice") => "Paste cancelled",
                false => NOTICE,
            };
            assert_eq!(app.status.text(), shown, "{name}");
        }
    }

    /// N2, N5: a notice that came while a paste had the row shows after it. The
    /// end of the paste belongs to its start, which was the deliberate input.
    #[test]
    fn a_notice_waits_for_the_end_of_a_paste() {
        let (mut app, layout) = window("Ready");
        app.focus = Some(Control::Content);
        app.screen.document = Some(crate::document::DocumentId(1));
        app.input(Input::PasteStarted(Cancellation::default()), &layout);
        app.message(NOTICE);
        assert!(app.receiving_paste_status().is_some());
        let spool = crate::spool::Spool::new().unwrap();
        app.input(Input::Paste(spool.into()), &layout);
        assert!(app.receiving_paste_status().is_none());
        assert_eq!(app.status.text(), NOTICE);
    }

    /// N5: a clipboard outcome that arrives behind a notice shows after it.
    #[test]
    fn a_clipboard_outcome_waits_behind_a_notice() {
        const FAILED: &str = "Copied internally | Terminal write failed";
        let (mut app, layout) = window("Ready");
        let mut screen = app.screen.clone();
        screen.message = "Copied internally".into();
        screen.clipboard_sequence = Some(2);
        app.update(screen.clone(), false);
        app.message(NOTICE);
        app.report_clipboard(2, FAILED);
        app.update(screen, false);
        assert_eq!(app.status.text(), NOTICE);
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), FAILED);
    }

    /// N4, N5: the outcome of another tab's save and a warning stay as well, the
    /// warning with its severity.
    #[test]
    fn save_outcomes_and_warnings_stay() {
        let (mut app, _) = window("Ready");
        let saved = |tab, text: &str| {
            let result = crate::editor::SaveResult::Saved;
            Event::Saved(TabId(tab), result, text.into())
        };
        app.event(saved(2, "b.txt — Saved"));
        app.update(app.screen.clone(), false);
        assert_eq!(app.status.text(), "b.txt — Saved");
        // The shown tab's message already went on from the save to the next
        // step. The event, read later, does not bring the older one back.
        let mut screen = app.screen.clone();
        screen.message = "Copy saved; original reloaded".into();
        app.update(screen, false);
        app.event(saved(1, "Saved copy to c.txt"));
        assert_eq!(app.status.text(), "Copy saved; original reloaded");
        // A tab that is about to leave the front takes its message along.
        app.switching = Some(u64::MAX);
        app.event(saved(1, "a.txt — Saved"));
        assert_eq!(app.status.text(), "a.txt — Saved");
        app.switching = None;
        for after in [After::Close(TabId(1)), After::Quit] {
            app.expect_guard_for(1, after);
            app.event(saved(1, &format!("a.txt — Saved for {after:?}")));
            let said = app.status.text().starts_with("a.txt — Saved for");
            assert!(said, "{:?}", app.status);
        }
        let busy = StatusMessage::new(Severity::Warning, "Busy: retry");
        app.show_notice(busy.clone());
        app.update(app.screen.clone(), false);
        assert_eq!(app.status, busy);
    }
}
