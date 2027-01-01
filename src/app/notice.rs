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
use crossterm::event::{KeyEventKind, MouseButton, MouseEventKind};

/// Whether `input` is something the user does on purpose, and so ends a
/// notice. The end of a press or of a paste, a drag and a pointer movement
/// belong to an earlier input, which may just have caused the notice. So can
/// a press of the left button, as the second one of a double-click:
/// [`AppState::pointer`] ends the notice once the press acts.
pub(super) fn is_deliberate(input: &Input) -> bool {
    match input {
        Input::Key(key) => key.kind != KeyEventKind::Release,
        Input::Pointer(mouse) | Input::MissedPress(mouse, _) => !matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Up(_)
                | MouseEventKind::Drag(_)
                | MouseEventKind::Moved
        ),
        Input::Command(_) | Input::Text(_) | Input::PasteStarted(_) | Input::Secret(_) => true,
        // `AppState::for_open_question` has made something else of it by then.
        Input::ForQuestion(..)
        | Input::Paste(_)
        | Input::PasteRejected(_)
        | Input::Notice(_)
        | Input::KeyboardSupported
        | Input::FocusLost
        | Input::FocusGained
        | Input::Resize(..) => false,
    }
}

/// What the row has to tell besides the editor's current message.
#[derive(Default)]
pub(super) struct Notices {
    /// Holds the row until the user's next deliberate input, news from the
    /// editor or another notice.
    notice: Option<StatusMessage>,
    /// The notice says what became of something on a server. News of the
    /// connection does not take its place: a connection that has dropped is back
    /// after a moment, and nobody would have read it.
    is_outcome: bool,
    /// The notice is news of a connection.
    is_connection: bool,
    /// The last news of a connection that came meanwhile. The user reads it
    /// after that.
    waiting: Option<String>,
    /// What the editor said last, until a frame has shown it or, once another
    /// message has taken its place, until the user goes on from it.
    news: Option<News>,
    /// The last news of the shown tab. Saying it again is no news.
    told: String,
    /// The shown tab said its message since the user last did something.
    is_new: bool,
    /// What an event told, which the message of the shown tab can tell too. That
    /// is no news either.
    heard: String,
}

/// News of the shown tab on its way to the user.
struct News {
    status: StatusMessage,
    /// A frame has shown it before a newer message. It ends as a notice does.
    shown: bool,
}

impl Notices {
    /// Whether the window itself has something to say.
    pub(super) fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// What goes before the editor's current `message` in the row. News that
    /// still is that message stays there, with what belongs to it.
    pub(super) fn first(&self, message: &str) -> Option<&StatusMessage> {
        let current = StatusMessage::new(Severity::Info, message);
        let news = self.news.as_ref().filter(|news| news.status != current);
        self.notice.as_ref().or(news.map(|news| &news.status))
    }

    /// Whether the user has gone on since the shown tab said what it says.
    pub(super) fn is_read(&self) -> bool {
        !self.is_new
    }

    /// Take note of `next`, which is about to replace the screen `last`. News
    /// ends the notice, unless it says the same.
    ///
    /// What another tab says when it comes to the front was there before, and
    /// [routine](Screen::is_routine) messages are no news, except that a live
    /// tab has just failed.
    fn hear(&mut self, last: &Screen, next: &Screen) {
        let status = StatusMessage::new(Severity::Info, &next.message);
        if last.tab != next.tab {
            self.news = None;
            self.is_new = false;
            self.told.clone_from(&next.message);
            self.heard.clear();
            return;
        }
        if next.is_ready() {
            // Whatever it was is over.
            self.news = None;
            self.told.clear();
            self.heard.clear();
        }
        let routine = next.is_routine();
        let news = if routine {
            next.has_failed_since(last)
        } else {
            ![&self.told, &self.heard, &last.message].contains(&&next.message)
        };
        if news {
            self.heard.clear();
        }
        self.is_new = news || self.is_new && last.message == next.message;
        if news || !routine {
            self.told.clone_from(&next.message);
        }
        let same = |notice: &StatusMessage| notice.text() == status.text();
        if news && !self.notice.as_ref().is_some_and(same) {
            self.notice = None;
            self.news = Some(News {
                status,
                shown: false,
            });
        }
    }

    /// Put `notice` before everything else. News that the user has seen, or
    /// that says the same, is done.
    fn show(&mut self, notice: StatusMessage) {
        self.news
            .take_if(|news| news.shown || news.status.text() == notice.text());
        self.notice = Some(notice);
        self.is_outcome = false;
        self.is_connection = false;
    }

    /// The user has gone on from what the row showed.
    fn end(&mut self) {
        self.is_new = false;
        if self.notice.take().is_none() {
            self.news.take_if(|news| news.shown);
        }
        if let Some(text) = self.waiting.take() {
            self.show(StatusMessage::new(Severity::Info, &text));
            self.is_connection = true;
        }
    }

    /// Whether the row tells of a connection, or of something on a server.
    fn is_about_server(&self) -> bool {
        self.notice.is_some() && (self.is_outcome || self.is_connection)
    }

    /// A frame has shown the row, with the editor's `message` last in it.
    fn drawn(&mut self, message: &str) {
        if self.notice.is_none() {
            let current = StatusMessage::new(Severity::Info, message);
            self.news.take_if(|news| news.status == current);
            if let Some(news) = &mut self.news {
                news.shown = true;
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
        self.notices.show(notice);
        self.refresh_status();
    }

    /// Show what became of something on a server that the user asked for.
    pub(super) fn show_outcome(&mut self, notice: StatusMessage) {
        self.show_notice(notice);
        self.notices.is_outcome = true;
    }

    /// Show news of a connection. While the row tells of something that was done
    /// with it, they wait until the user goes on.
    pub(super) fn connection_message(&mut self, text: &str) {
        if self.notices.notice.is_some() && self.notices.is_outcome {
            self.notices.waiting = Some(text.into());
        } else {
            self.notices.waiting = None;
            self.message(text);
            self.notices.is_connection = true;
        }
    }

    /// Show `text` unless the row tells what happened on a server. That says more.
    pub(super) fn minor_message(&mut self, text: &str) {
        if !self.notices.is_about_server() {
            self.message(text);
        }
    }

    /// Whether the window's own notice is `text`.
    pub(super) fn is_notice(&self, text: &str) -> bool {
        let text = StatusMessage::new(Severity::Info, text);
        let notice = self.notices.notice.as_ref();
        notice.is_some_and(|notice| notice.text() == text.text())
    }

    /// Take the window's own notice back if it is `text`, which is over.
    pub(super) fn withdraw_notice(&mut self, text: &str) {
        if self.is_notice(text) {
            self.notices.end();
            self.refresh_status();
        }
    }

    /// The editor told `message` by an event. A screen that tells it too is no
    /// news.
    pub(super) fn heard(&mut self, message: &str) {
        self.notices.heard = message.into();
    }

    /// Replace the notice that began with `start`. Once the user has gone on
    /// from it, or something newer has the row, `text` stays unsaid.
    pub(super) fn continue_notice(&mut self, start: &str, text: &str) {
        let start = StatusMessage::new(Severity::Info, start);
        let notice = self.notices.notice.as_ref();
        if notice.is_some_and(|notice| notice.text().starts_with(start.text())) {
            self.message(text);
        }
    }

    /// Deliberate input ends the notice that the row shows. One that waits
    /// behind something else is kept.
    pub(super) fn end_notice(&mut self) {
        if self.status_free() {
            self.notices.end();
            self.refresh_status();
        }
    }

    /// Whether notices and the editor's messages have the row: no paste is
    /// being received, nothing waits for a save, and no name edit warns that
    /// it acts outside the folder.
    fn status_free(&self) -> bool {
        self.paste.is_none() && !self.guard_waiting() && self.folder_warning().is_none()
    }

    /// Keep export completion pending until it can be painted in the status row.
    pub(crate) fn present_export_feedback(&mut self) {
        if self.status_free()
            && let Some(feedback) = self.export_feedback.take()
        {
            self.show_notice(feedback);
        }
    }

    /// A frame has shown the status row.
    pub(crate) fn status_drawn(&mut self) {
        if self.status_free() {
            self.notices.drawn(&self.screen.message);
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
        app::{
            Modal,
            groups::tests::{click_in, layout, session},
            menu,
        },
        command::Command,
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

    /// While Save All runs, the row tells how far it is. What the tab says then for
    /// the first time comes before that until the user goes on.
    #[test]
    fn news_come_before_save_all() {
        const NEWS: &str = "a.txt changed on disk";
        let (mut app, layout) = window("Saved a.txt");
        let mut screen = app.screen.clone();
        screen.save_all = Some(crate::editor::SaveAllProgress {
            saved: 3,
            total: 10,
            waits_for: None,
        });
        app.input(Input::Text("x".into()), &layout);
        app.update(screen.clone(), false);
        assert_eq!(app.status.text(), "Save All: 3 of 10 saved");
        screen.message = NEWS.into();
        for _ in 0..2 {
            app.update(screen.clone(), false);
            assert_eq!(app.status.text(), NEWS);
        }
        app.input(Input::Text("x".into()), &layout);
        app.update(screen, false);
        assert_eq!(app.status.text(), "Save All: 3 of 10 saved");
    }

    /// What became of something on a server stays while the connection drops
    /// and comes back, until the user goes on.
    #[test]
    fn an_outcome_outlasts_news_of_the_connection() {
        let (mut app, layout) = window("Ready");
        app.message("Opened site in a new Session on web1");
        app.connection_message("Connection to web1 lost");
        assert_eq!(app.status.text(), "Connection to web1 lost");
        app.show_outcome(StatusMessage::new(Severity::Warning, NOTICE));
        for text in ["Connection to web1 lost", "Reconnected to web1"] {
            app.connection_message(text);
            assert_eq!(app.status.text(), NOTICE);
        }
        // The last of them follows, and then nothing.
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), "Reconnected to web1");
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), "Ready");
        app.connection_message("Reconnected to web1");
        assert_eq!(app.status.text(), "Reconnected to web1");
        // Everything else takes its place at once.
        app.show_outcome(StatusMessage::new(Severity::Warning, NOTICE));
        app.message("Saved notes.txt to web1");
        app.connection_message("Reconnected to web1");
        assert_eq!(app.status.text(), "Reconnected to web1");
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

    /// N3: what an event told is no news on the next screen. After other news it
    /// is news again.
    #[test]
    fn what_an_event_told_is_news_after_other_news() {
        const FAILED: &str = "Scratch persistence failed: No space left";
        const OTHER: &str = "Changed on disk; local edits preserved";
        let (mut app, _) = window("Ready");
        app.message(NOTICE);
        app.heard(FAILED);
        for (message, shown) in [(FAILED, NOTICE), (OTHER, OTHER), (FAILED, FAILED)] {
            let mut screen = app.screen.clone();
            screen.message = message.into();
            app.update(screen, false);
            assert_eq!(app.status.text(), shown);
            app.message(NOTICE);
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

    /// N3: screens are read before events. News that no frame has shown when a
    /// notice comes on top of it follows the notice, also after the next key
    /// was refused as well, and then stays as a notice does.
    #[test]
    fn unseen_news_follows_the_notice() {
        const NEWS: &str = "Scratch persistence failed: No space left";
        const RETAINED: &str = "Scratch checkpoint retained";
        for (drawn, refused) in [(false, false), (false, true), (true, false)] {
            let (mut app, layout) = window("Ready");
            let key = |app: &mut AppState| {
                app.input(Input::Text("x".into()), &layout);
            };
            let mut screen = app.screen.clone();
            screen.message = NEWS.into();
            app.update(screen.clone(), false);
            if drawn {
                app.status_drawn();
            }
            app.message(NOTICE);
            app.status_drawn();
            assert_eq!(app.status.text(), NOTICE);
            screen.report_routine(RETAINED);
            app.update(screen.clone(), false);
            assert_eq!(app.status.text(), NOTICE);
            key(&mut app);
            if refused {
                app.message("Wait for the delete to finish.");
                app.status_drawn();
                key(&mut app);
            }
            let expected = if drawn { RETAINED } else { NEWS };
            for _ in 0..2 {
                assert_eq!(app.status.text(), expected, "drawn {drawn}");
                app.status_drawn();
                app.update(screen.clone(), false);
            }
            key(&mut app);
            assert_eq!(app.status.text(), RETAINED);
            // Seen once, it does not follow another notice.
            app.message(NOTICE);
            key(&mut app);
            assert_eq!(app.status.text(), RETAINED);
        }
    }

    /// N3, N5: news that no frame could show, because a paste or a wait for a
    /// save had the row or because a routine message came right after it,
    /// shows as soon as it can, and then stays as a notice does.
    #[test]
    fn news_without_a_frame_is_shown_after_all() {
        const NEWS: &str = "Scratch persistence failed: No space left";
        const RETAINED: &str = "Scratch checkpoint retained";
        for cover in ["paste", "wait", "nothing"] {
            let (mut app, layout) = window("Ready");
            app.focus = Some(Control::Content);
            app.screen.document = Some(crate::document::DocumentId(1));
            match cover {
                "paste" => {
                    app.input(Input::PasteStarted(Cancellation::default()), &layout);
                    assert!(app.receiving_paste_status().is_some());
                }
                "wait" => app.expect_guard(1),
                _ => {}
            }
            let mut screen = app.screen.clone();
            screen.message = NEWS.into();
            for step in 0..2 {
                app.update(screen.clone(), false);
                if cover != "nothing" {
                    app.status_drawn();
                }
                if step == 0 {
                    screen.report_routine(RETAINED);
                }
            }
            if cover == "paste" {
                let spool = crate::spool::Spool::temporary();
                app.input(Input::Paste(spool.into()), &layout);
            }
            app.guard_request = None;
            app.update(screen.clone(), false);
            // A key before the first frame with it is no answer to it.
            app.input(Input::Text("x".into()), &layout);
            for _ in 0..2 {
                assert_eq!(app.status.text(), NEWS, "{cover}");
                app.status_drawn();
                app.update(screen.clone(), false);
            }
            // It was read by now, and does not come back after a notice.
            if cover == "wait" {
                app.message(NOTICE);
            }
            app.input(Input::Text("x".into()), &layout);
            assert_eq!(app.status.text(), RETAINED, "{cover}");
        }
    }

    /// N3: news that a frame has shown is done, and holds up nothing: the
    /// editor's next message takes the row.
    #[test]
    fn news_that_was_shown_gives_way() {
        let (mut app, _) = window("Ready");
        let mut screen = app.screen.clone();
        screen.message = "Changed on disk; local edits preserved".into();
        app.update(screen.clone(), false);
        app.status_drawn();
        screen.report_routine("Scratch checkpoint retained");
        app.update(screen, false);
        assert_eq!(app.status.text(), "Scratch checkpoint retained");
    }

    /// N3: covered news does not outlive `Ready`, which says that it is over,
    /// nor its tab.
    #[test]
    fn covered_news_can_be_over() {
        for (tab, message) in [(1, "Ready"), (2, "Refreshed from disk")] {
            for shown in [false, true] {
                let (mut app, _) = window("Ready");
                let mut screen = app.screen.clone();
                screen.message = "File refresh unavailable: gone".into();
                app.update(screen.clone(), false);
                app.message(NOTICE);
                if shown {
                    screen.report_routine("Refresh import 1/2 bytes");
                    app.update(screen.clone(), false);
                    app.end_notice();
                    app.status_drawn();
                    assert_eq!(app.status.text(), "File refresh unavailable: gone");
                }
                screen.tab = Some(TabId(tab));
                screen.message = message.into();
                app.update(screen, false);
                app.end_notice();
                assert_eq!(app.status.text(), message);
            }
        }
    }

    /// N2, N5: a key does not end a notice that something else covers: here a
    /// wait for the tab's state before it closes.
    #[test]
    fn a_covered_notice_is_not_ended() {
        let (mut app, layout) = window("Ready");
        app.expect_guard(1);
        assert!(app.guard_waiting());
        app.message(NOTICE);
        app.status_drawn();
        app.input(Input::Text("x".into()), &layout);
        app.guard_request = None;
        app.update(app.screen.clone(), false);
        assert_eq!(app.status.text(), NOTICE);
        app.input(Input::Text("x".into()), &layout);
        assert_eq!(app.status.text(), "Ready");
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
        // No frame has shown it when the next notice comes.
        app.message(NOTICE);
        assert_eq!(report(&mut app, "Paused | 3 bytes", None), NOTICE);
        app.end_notice();
        assert_eq!(app.status.text(), other);
        // The answer to a copy goes before it, also one that was given before
        // the failure.
        let mut copied = app.screen.clone();
        for failed in ["gone", "denied"] {
            copied.message = "Copied internally".into();
            app.update(copied.clone(), false);
            assert_eq!(app.status.text(), "Copied internally");
            report(&mut app, failed, Some(failed));
            app.message(NOTICE);
            assert_eq!(report(&mut app, "Paused | 3 bytes", None), NOTICE);
            app.end_notice();
            assert_eq!(app.status.text(), failed);
        }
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

    /// N2: the second click of a double-click on a menu item acts on nothing, so
    /// what the first one had to say stays. The next click ends it.
    #[test]
    fn a_double_click_keeps_the_notice_of_the_first_click() {
        let area = Rect::new(0, 0, 80, 24);
        let mut app = session("a b", "b");
        let mut menu = menu::Menu::default();
        let tabs = menu::GROUPS.iter().position(|(name, _)| *name == "Tabs");
        menu.select(tabs.unwrap());
        let commands = menu.commands();
        let right = |row: &Command| *row == Command::CloseTabsToRight;
        let item = Control::MenuItem(commands.iter().position(right).unwrap());
        app.modal = Some(Modal::Menu(menu));
        let place = layout(&mut app, area).target_area(item).unwrap();
        for _ in 0..2 {
            assert!(click_in(&mut app, area, place.x + 1, place.y).is_none());
            assert!(app.modal.is_none());
            assert_eq!(app.status.text(), "No tabs to close on the right.");
        }
        app.forget_click();
        click_in(&mut app, area, place.x + 1, place.y);
        assert_eq!(app.status.text(), app.screen.message);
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
        let spool = crate::spool::Spool::temporary();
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
