//! Notices: what the window itself writes to the status row.
//!
//! The row has two writers. The editor publishes a message with every screen;
//! the window says why it refused an action, or what became of one. A notice
//! holds the row until the user acts, so that it is read before the editor's
//! next screen, which can follow within milliseconds. [`AppState::message`]
//! and [`AppState::show_notice`] set it, [`AppState::end_notice`] ends it, and
//! [`AppState::screen_status`] decides what the row shows.

use super::AppState;
use crate::{
    editor::Screen,
    input::Input,
    status::{Severity, StatusMessage},
};
use crossterm::event::{KeyEventKind, MouseEventKind};

/// Whether `input` is something the user does on purpose, and so ends a
/// notice. The end of a press, a drag and a pointer movement belong to an
/// earlier input, which may just have caused the notice.
pub(super) fn is_deliberate(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.kind != KeyEventKind::Release,
        Input::Pointer(mouse) | Input::MissedPress(mouse) => !matches!(
            mouse.kind,
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) | MouseEventKind::Moved
        ),
        Input::Command(_) | Input::Text(_) | Input::PasteStarted(_) | Input::Paste(_) => true,
        Input::Notice(_)
        | Input::PasteRejected(_)
        | Input::KeyboardSupported
        | Input::FocusLost
        | Input::FocusGained
        | Input::Resize(..) => false,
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
        self.notice = Some(notice.clone());
        self.notify(notice);
    }

    /// Return the status row to the editor's message.
    pub(super) fn end_notice(&mut self) {
        if self.notice.take().is_some() {
            let status = self.screen_status(&self.screen);
            self.notify(status);
        }
    }

    /// Drop the notice if `screen`, about to replace the current one, has news.
    pub(super) fn yield_notice(&mut self, screen: &Screen) {
        if screen.has_news_after(&self.screen) {
            self.notice = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Cancellation,
        editor::{Event, StreamStatus, TabId},
        ui::LayoutSnapshot,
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
        let (mut app, _) = window("Changed on disk; refreshing");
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
        ] {
            let (mut app, layout) = window("Ready");
            app.message(NOTICE);
            let name = format!("{input:?}");
            app.input(input, &layout);
            let shown = if ends { "Ready" } else { NOTICE };
            assert_eq!(app.status.text(), shown, "{name}");
        }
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
        let busy = StatusMessage::new(Severity::Warning, "Busy: retry");
        app.show_notice(busy.clone());
        app.update(app.screen.clone(), false);
        assert_eq!(app.status, busy);
    }
}
