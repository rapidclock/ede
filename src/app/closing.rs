//! The Close Session dialog, its Discard All confirmation and the Move All chooser.
//!
//! The dialog only reflects the coordinator's survey. Every decision is sent as
//! a [`CloseCommand`] bound to the survey's plan number, so a stale dialog can
//! never act on a different or newer plan. Unsaved files and Save Individually
//! reuse the ordinary guard and guarded Save As surfaces with
//! [`After::CloseSession`].

use super::*;
use crate::{
    editor::shared::{CloseChoice, CloseCommand, CloseFailure, CloseSummary, SessionRow},
    recovery::Id,
};

/// Which part of the close the dialog is showing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stage {
    /// Waiting for the survey.
    Loading,
    /// The first dialog: scratch choices, peer warning, or blockers.
    Review,
    /// Explicit confirmation of the destructive Discard All.
    ConfirmDiscard,
    /// The coordinator is resolving or publishing the close.
    Working,
}

/// State of the first close dialog for one surveyed session.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    pub(crate) session: Id,
    pub(crate) label: String,
    /// The name of its server, if it is on one.
    pub(crate) server: Option<String>,
    pub(crate) summary: Option<Arc<CloseSummary>>,
    pub(crate) stage: Stage,
    /// Progress shown while working, such as a sync that is being retried.
    pub(crate) note: Option<String>,
    /// Publication started. Escape no longer cancels; the reply is final.
    pub(crate) committing: bool,
}

impl Dialog {
    /// The explanatory text, most important facts first.
    ///
    /// The compact 40×8 dialog shows only about two lines, so warnings that
    /// affect other windows and files come before the scratch counts, and the
    /// session name is left to the dialog title.
    pub(crate) fn text(&self) -> String {
        let Some(summary) = &self.summary else {
            return format!("Checking {}…", self.label);
        };
        if let Some(blocker) = summary.blockers.first() {
            return format!("{} cannot close yet. {blocker}", summary.label);
        }
        let viewers = match summary.viewers {
            0 => String::new(),
            1 => "1 other window will switch to default. ".into(),
            n => format!("{n} other windows will switch to default. "),
        };
        match self.stage {
            Stage::ConfirmDiscard => format!(
                "{viewers}Named files stay on disk. Permanently discard {} in {}?",
                count(summary.scratches, "scratch", "scratches"),
                summary.label
            ),
            Stage::Working => match &self.note {
                Some(note) => format!("Closing {}… {note}", summary.label),
                None => format!("Closing {}…", summary.label),
            },
            Stage::Loading | Stage::Review => {
                let mut text = viewers;
                if summary.files > 0 {
                    text.push_str(&format!(
                        "{} will ask to save first. ",
                        count(summary.files, "unsaved file", "unsaved files")
                    ));
                }
                // The dialog is about one session, so one server has them all.
                if summary.kept > 0 {
                    let have = if summary.kept == 1 { "has" } else { "have" };
                    let place = match &self.server {
                        Some(server) => format!("on {server}"),
                        None => "saved".into(),
                    };
                    text.push_str(&format!(
                        "{} {have} kept edits that are not {place}. Closing discards them. ",
                        count(summary.kept, "Tab", "Tabs"),
                    ));
                }
                let mut details = Vec::new();
                if summary.retained > 0 {
                    details.push(format!("{} in Recovery", summary.retained));
                }
                if summary.unloadable > 0 {
                    details.push(format!("{} cannot load", summary.unloadable));
                }
                text.push_str(&count(summary.scratches, "scratch", "scratches"));
                if !details.is_empty() {
                    text.push_str(&format!(" ({})", details.join(", ")));
                }
                text.push('.');
                if summary.waits
                    && summary.scratches > 0
                    && let Some(server) = &self.server
                {
                    let them = if summary.scratches == 1 { "it" } else { "them" };
                    text.push_str(&format!(" Reconnect to {server} to save {them} there."));
                }
                text
            }
        }
    }

    /// The controls of the current stage in focus order. Cancel comes first.
    pub(crate) fn controls(&self) -> &'static [Control] {
        let Some(summary) = &self.summary else {
            return &[Control::CloseCancel];
        };
        match self.stage {
            Stage::Loading | Stage::Working => &[],
            _ if !summary.blockers.is_empty() => &[Control::CloseCancel],
            Stage::ConfirmDiscard => &[Control::CloseConfirm, Control::CloseCancel],
            Stage::Review if summary.scratches == 0 => {
                &[Control::CloseConfirm, Control::CloseCancel]
            }
            Stage::Review if summary.waits => &[
                Control::CloseDiscardAll,
                Control::CloseMoveAll,
                Control::CloseCancel,
            ],
            Stage::Review => &[
                Control::CloseDiscardAll,
                Control::CloseMoveAll,
                Control::CloseSaveEach,
                Control::CloseCancel,
            ],
        }
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl AppState {
    /// Survey the highlighted regular session. `default` is permanent.
    pub(super) fn open_close(&mut self, row: &SessionRow) -> Option<Intent> {
        if row.default {
            return None;
        }
        self.modal = Some(Modal::CloseSession(Box::new(Dialog {
            session: row.id,
            label: row.label.clone(),
            server: row.server.as_ref().map(|server| server.name.clone()),
            summary: None,
            stage: Stage::Loading,
            note: None,
            committing: false,
        })));
        self.close_plan = None;
        self.close_progress = None;
        self.focus = Some(Control::CloseCancel);
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::CloseSession(CloseCommand::Survey(
            row.id,
        ))))
    }

    pub(super) fn close_survey(&mut self, summary: Arc<CloseSummary>) {
        let Some(Modal::CloseSession(dialog)) = &mut self.modal else {
            return;
        };
        if dialog.session != summary.session || dialog.stage != Stage::Loading {
            return;
        }
        dialog.label = summary.label.clone();
        dialog.summary = Some(summary);
        dialog.stage = Stage::Review;
        self.focus = Some(Control::CloseCancel);
        self.capture = None;
        self.dirty = true;
    }

    /// Keyboard handling. Cancel stays the initial focus of every stage.
    pub(super) fn close_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        if matches!(
            command,
            Command::Tab | Command::FocusNext | Command::FocusPrevious | Command::Move(..)
        ) {
            self.focus = layout.next(
                self.focus,
                matches!(
                    command,
                    Command::FocusPrevious | Command::Move(Movement::Left | Movement::Up, _)
                ),
            );
            self.dirty = true;
            return None;
        }
        if !matches!(command, Command::Activate | Command::Newline) {
            return None;
        }
        let Some(Modal::CloseSession(dialog)) = &mut self.modal else {
            return None;
        };
        let control = self
            .focus
            .filter(|focus| dialog.controls().contains(focus))?;
        let summary = dialog.summary.clone()?;
        let choose = |app: &mut Self, choice| {
            if let Some(Modal::CloseSession(dialog)) = &mut app.modal {
                dialog.stage = Stage::Working;
            }
            app.close_plan = Some(summary.plan);
            app.focus = None;
            app.dirty = true;
            app.close_search();
            app.revoke_clipboard_target();
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(
                summary.plan,
                choice,
            ))))
        };
        match control {
            Control::CloseCancel => {
                self.modal = None;
                self.close_plan = None;
                self.focus = Some(Control::Content);
                self.message(&format!("{} stays open", summary.label));
                self.dirty = true;
                None
            }
            Control::CloseDiscardAll => {
                dialog.stage = Stage::ConfirmDiscard;
                self.focus = Some(Control::CloseCancel);
                self.dirty = true;
                None
            }
            Control::CloseConfirm if dialog.stage == Stage::ConfirmDiscard => {
                choose(self, CloseChoice::DiscardAll)
            }
            Control::CloseConfirm => choose(self, CloseChoice::Close),
            Control::CloseSaveEach => choose(self, CloseChoice::SaveIndividually),
            Control::CloseMoveAll => {
                let parent = self.modal.take().and_then(|modal| match modal {
                    Modal::CloseSession(dialog) => Some(dialog),
                    _ => None,
                });
                self.modal = Some(Modal::Sessions(Box::new(sessions::Dialog {
                    closing: parent,
                    loading: true,
                    ..Default::default()
                })));
                self.close_plan = Some(summary.plan);
                self.focus = Some(Control::SessionList);
                self.capture = None;
                self.dirty = true;
                Some(Intent::Editor(Action::ListSessions(None)))
            }
            _ => None,
        }
    }

    /// Submit Move All for the chosen destination. The chooser stays for retries.
    pub(super) fn close_move_to(&mut self, row: &SessionRow) -> Option<Intent> {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        let parent = dialog.closing.as_ref()?;
        let plan = parent.summary.as_ref()?.plan;
        dialog.close_busy = true;
        dialog.error = None;
        dialog.click = None;
        self.close_plan = Some(plan);
        self.capture = None;
        self.dirty = true;
        self.close_search();
        self.revoke_clipboard_target();
        Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(
            plan,
            CloseChoice::MoveAll(row.id, row.membership),
        ))))
    }

    /// Back, Escape or an outside click returns to the close dialog.
    pub(super) fn close_chooser_back(&mut self) -> Option<Intent> {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.close_busy {
            return None;
        }
        let mut parent = dialog.closing.take()?;
        parent.stage = Stage::Review;
        self.modal = Some(Modal::CloseSession(parent));
        self.focus = Some(Control::CloseMoveAll);
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::DismissSessions))
    }

    /// A guarded step finished; let the coordinator open the next one or commit.
    pub(super) fn close_step(&mut self) -> Option<Intent> {
        let plan = self.close_plan?;
        self.close_progress = None;
        Some(Intent::Editor(Action::CloseSession(CloseCommand::Step(
            plan,
        ))))
    }

    /// Open guarded Save As for the next scratch, showing its position in the set.
    pub(super) fn close_save_as(
        &mut self,
        plan: u64,
        tab: TabId,
        progress: String,
    ) -> Option<Intent> {
        if self.close_plan != Some(plan) {
            return None;
        }
        self.close_progress = Some(progress);
        self.modal = None;
        self.open_picker(
            picker::Mode::Save,
            Some(tab),
            Some(After::CloseSession(tab)),
        )
    }

    /// Publication started: the close can no longer be canceled.
    pub(super) fn close_committing(&mut self, plan: u64) {
        if self.close_plan != Some(plan) {
            return;
        }
        if let Some(Modal::CloseSession(dialog)) = &mut self.modal {
            dialog.committing = true;
        }
    }

    /// Escape while the coordinator works before publication drops the plan.
    pub(super) fn cancel_working_close(&mut self) -> Option<Intent> {
        let Some(Modal::CloseSession(dialog)) = self.modal.take() else {
            return None;
        };
        let plan = self.close_plan;
        self.abort_guard();
        self.focus = Some(Control::Content);
        self.capture = None;
        self.dirty = true;
        self.message(&format!("{} stays open", dialog.label));
        plan.map(|plan| Intent::Editor(Action::CloseSession(CloseCommand::Cancel(plan))))
    }

    /// Show that a published close is still waiting for its sync.
    pub(super) fn close_waiting(&mut self, plan: u64, note: String) {
        if self.close_plan != Some(plan) {
            return;
        }
        match &mut self.modal {
            Some(Modal::CloseSession(dialog)) if dialog.stage == Stage::Working => {
                dialog.note = Some(note);
            }
            Some(Modal::Sessions(dialog)) if dialog.closing.is_some() => {
                dialog.error = Some(note);
            }
            _ => self.message(&note),
        }
        self.dirty = true;
    }

    pub(super) fn close_reply(&mut self, plan: u64, result: Result<String, CloseFailure>) {
        let ours = self.close_plan == Some(plan)
            || matches!(&self.modal, Some(Modal::CloseSession(d)) if d.summary.is_none());
        if !ours {
            // A close that was already publishing completes even if its
            // surface went away; never let the user believe it was canceled.
            if let Ok(outcome) = result {
                self.message(&outcome);
                self.dirty = true;
            }
            return;
        }
        self.dirty = true;
        self.capture = None;
        match result {
            Ok(outcome) => {
                self.abort_guard();
                self.close_plan = None;
                self.close_progress = None;
                self.modal = None;
                self.focus = Some(Control::Content);
                self.message(&outcome);
            }
            Err(CloseFailure {
                message: error,
                choose_again,
            }) => {
                if let Some(Modal::Sessions(dialog)) = &mut self.modal
                    && dialog.closing.is_some()
                    && choose_again
                {
                    dialog.close_busy = false;
                    dialog.error = Some(error);
                    self.focus = Some(Control::SessionList);
                    return;
                }
                self.abort_guard();
                self.close_plan = None;
                self.close_progress = None;
                self.modal = Some(Modal::Details(error, None));
                self.focus = Some(Control::DetailsClose);
                self.help_scroll = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::shared::CloseSummary;
    use ratatui::layout::Rect;

    const COMPACT: Rect = Rect::new(0, 0, 40, 8);

    fn row(name: &str, default: bool) -> SessionRow {
        SessionRow {
            id: Id::fresh().unwrap(),
            membership: 3,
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

    fn sessions_app(rows: Vec<SessionRow>) -> AppState {
        let mut app = AppState::new();
        app.screen.session = Some(rows[0].clone());
        app.modal = Some(Modal::Sessions(Box::default()));
        app.sessions_reply(rows.into(), None);
        app.focus = Some(Control::SessionList);
        app
    }

    fn summary(session: Id, scratches: usize, viewers: usize) -> Arc<CloseSummary> {
        Arc::new(CloseSummary {
            plan: 9,
            session,
            label: "Work".into(),
            scratches,
            retained: 1,
            unloadable: 1,
            files: 0,
            kept: 0,
            viewers,
            blockers: Vec::new(),
            waits: false,
        })
    }

    fn activate(app: &mut AppState, control: Control, generation: u64) -> Option<Intent> {
        let layout = LayoutSnapshot::for_app(COMPACT, app, generation);
        assert!(layout.contains(control), "{control:?} is reachable at 40×8");
        app.focus = Some(control);
        app.command(Command::Activate, &layout)
    }

    /// Q1, Q2. Default cannot close; choices fit at 40×8 with Cancel focused first.
    #[test]
    fn close_dialog_offers_choices_and_requires_explicit_discard() {
        let default = row("default", true);
        let work = row("Work", false);
        let mut app = sessions_app(vec![default.clone(), work.clone()]);
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 1);
        assert!(
            !layout.contains(Control::SessionClose),
            "default is permanent"
        );
        app.session_click(work.id, 3);
        let Some(Intent::Editor(Action::CloseSession(CloseCommand::Survey(id)))) =
            activate(&mut app, Control::SessionClose, 2)
        else {
            panic!("Close surveys the highlighted session")
        };
        assert_eq!(id, work.id);
        app.close_survey(summary(work.id, 3, 1));
        assert_eq!(app.focus, Some(Control::CloseCancel));
        let Some(Modal::CloseSession(dialog)) = &app.modal else {
            panic!()
        };
        let text = dialog.text();
        assert!(
            text.contains("3 scratches (1 in Recovery, 1 cannot load)"),
            "{text}"
        );
        assert!(
            text.contains("1 other window will switch to default"),
            "{text}"
        );
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 3);
        for control in dialog.controls() {
            assert!(layout.contains(*control), "{control:?} at 40×8");
        }
        assert!(
            app.dismissible_bounds(&layout).is_none(),
            "explicit dismissal"
        );
        assert!(activate(&mut app, Control::CloseDiscardAll, 4).is_none());
        assert_eq!(app.focus, Some(Control::CloseCancel), "Cancel focused");
        let Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(9, choice)))) =
            activate(&mut app, Control::CloseConfirm, 5)
        else {
            panic!("Discard All needs explicit confirmation")
        };
        assert_eq!(choice, CloseChoice::DiscardAll);
        app.close_reply(9, Ok("Work".into()));
        assert!(app.modal.is_none());
        assert_eq!(app.close_plan, None);
    }

    /// Q2. Move All chooser excludes the target, returns on Back, and retries after a full destination.
    #[test]
    fn move_all_chooser_returns_and_retries() {
        let default = row("default", true);
        let work = row("Work", false);
        let other = row("Other", false);
        let mut app = sessions_app(vec![default.clone(), work.clone(), other.clone()]);
        app.session_click(work.id, 3);
        activate(&mut app, Control::SessionClose, 1);
        app.close_survey(summary(work.id, 2, 0));
        let Some(Intent::Editor(Action::ListSessions(None))) =
            activate(&mut app, Control::CloseMoveAll, 2)
        else {
            panic!("Move All lists destinations")
        };
        app.sessions_reply(
            vec![default.clone(), work.clone(), other.clone()].into(),
            None,
        );
        let Some(Modal::Sessions(dialog)) = &app.modal else {
            panic!()
        };
        assert!(dialog.rows.iter().all(|row| row.id != work.id));
        assert!(matches!(
            activate(&mut app, Control::TabListBack, 3),
            Some(Intent::Editor(Action::DismissSessions))
        ));
        assert!(matches!(app.modal, Some(Modal::CloseSession(_))));
        assert_eq!(app.focus, Some(Control::CloseMoveAll));
        activate(&mut app, Control::CloseMoveAll, 4);
        app.sessions_reply(
            vec![default.clone(), work.clone(), other.clone()].into(),
            None,
        );
        assert!(app.session_click(other.id, 3).is_none());
        let Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(9, choice)))) =
            app.session_click(other.id, 3)
        else {
            panic!("double-click chooses the destination")
        };
        assert_eq!(choice, CloseChoice::MoveAll(other.id, other.membership));
        app.close_reply(
            9,
            Err(CloseFailure {
                message: "Other has room for 1 more tabs; 2 scratches need to move".into(),
                choose_again: true,
            }),
        );
        let Some(Modal::Sessions(dialog)) = &app.modal else {
            panic!("a full destination keeps the chooser")
        };
        assert!(!dialog.close_busy && dialog.error.is_some());
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 5);
        assert!(matches!(
            app.command(Command::Cancel, &layout),
            Some(Intent::Editor(Action::DismissSessions))
        ));
        assert!(
            matches!(app.modal, Some(Modal::CloseSession(_))),
            "Escape returns"
        );
    }

    fn rendered(app: &mut AppState) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let layout = LayoutSnapshot::for_app(COMPACT, app, 7);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(COMPACT.width, COMPACT.height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..COMPACT.height)
            .map(|y| {
                (0..COMPACT.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .replace(['│', '─'], " ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The scratches of a session on a server that nobody has connected can not be
    /// saved one by one, which is said instead of a button that does nothing.
    #[test]
    fn a_session_that_is_not_connected_offers_no_save_individually() {
        let session = Id::fresh().unwrap();
        for (waits, scratches) in [(false, 2), (true, 2), (true, 1), (true, 0)] {
            let mut summary = Arc::unwrap_or_clone(summary(session, scratches, 0));
            summary.waits = waits;
            let mut app = AppState::new();
            app.modal = Some(Modal::CloseSession(Box::new(Dialog {
                session,
                label: "Work @ web1".into(),
                server: Some("web1".into()),
                summary: Some(Arc::new(summary)),
                stage: Stage::Review,
                note: None,
                committing: false,
            })));
            let layout = LayoutSnapshot::for_app(COMPACT, &app, 1);
            let has = |control| layout.contains(control);
            assert_eq!(has(Control::CloseSaveEach), !waits);
            assert_eq!(has(Control::CloseMoveAll), scratches > 0);
            assert!(has(Control::CloseCancel));
            let them = if scratches == 1 { "it" } else { "them" };
            let hint = format!("Reconnect to web1 to save {them} there.");
            let says = rendered(&mut app).contains(&hint);
            assert_eq!(says, waits && scratches > 0);
        }
    }

    /// U3. Cancel sits at the left; the choices are right-aligned with Discard
    /// All at the edge, wrapping above Cancel at 40×8.
    #[test]
    fn close_dialog_buttons_put_cancel_left() {
        let mut app = AppState::new();
        let session = Id::fresh().unwrap();
        app.modal = Some(Modal::CloseSession(Box::new(Dialog {
            session,
            label: "Work".into(),
            server: None,
            summary: Some(summary(session, 2, 0)),
            stage: Stage::Review,
            note: None,
            committing: false,
        })));
        app.focus = Some(Control::CloseCancel);
        let wide = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let overlay = wide.overlay.unwrap();
        let bottom = overlay.bottom() - 2;
        let mut x = overlay.right() - 1 - 44;
        assert_eq!(
            wide.target_area(Control::CloseCancel),
            Some(Rect::new(overlay.x + 1, bottom, 8, 1))
        );
        for (control, width) in [
            (Control::CloseSaveEach, 19),
            (Control::CloseMoveAll, 10),
            (Control::CloseDiscardAll, 13),
        ] {
            assert_eq!(
                wide.target_area(control),
                Some(Rect::new(x, bottom, width, 1))
            );
            x += width + 1;
        }
        for pair in [
            Control::CloseCancel,
            Control::CloseSaveEach,
            Control::CloseMoveAll,
            Control::CloseDiscardAll,
        ]
        .windows(2)
        {
            assert_eq!(wide.next(Some(pair[0]), false), Some(pair[1]));
        }

        let compact = LayoutSnapshot::for_app(COMPACT, &app, 2);
        let overlay = compact.overlay.unwrap();
        let bottom = overlay.bottom() - 2;
        let right = overlay.right() - 1;
        assert_eq!(compact.target_area(Control::CloseCancel).unwrap().y, bottom);
        assert_eq!(
            compact.target_area(Control::CloseDiscardAll),
            Some(Rect::new(right - 13, bottom, 13, 1))
        );
        assert_eq!(
            compact.target_area(Control::CloseSaveEach),
            Some(Rect::new(right - 19, bottom - 1, 19, 1))
        );
        let text = rendered(&mut app);
        assert!(text.contains("2 scratches"), "{text}");
    }

    /// U3. With no scratches, at the Discard All confirmation, and when
    /// blocked, Cancel stays at the left and Confirm, red, at the right.
    #[test]
    fn close_dialog_other_stages_keep_cancel_left() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        let session = Id::fresh().unwrap();
        let blocked = Arc::new(CloseSummary {
            blockers: vec!["Another window has unsaved work.".into()],
            ..(*summary(session, 2, 0)).clone()
        });
        for (summary, stage, confirm) in [
            (summary(session, 0, 0), Stage::Review, true),
            (summary(session, 2, 0), Stage::ConfirmDiscard, true),
            (blocked, Stage::Review, false),
        ] {
            let mut app = AppState::new();
            app.modal = Some(Modal::CloseSession(Box::new(Dialog {
                session,
                label: "Work".into(),
                server: None,
                summary: Some(summary),
                stage,
                note: None,
                committing: false,
            })));
            app.focus = Some(Control::CloseCancel);
            for area in [Rect::new(0, 0, 80, 24), COMPACT] {
                let layout = LayoutSnapshot::for_app(area, &app, 1);
                let overlay = layout.overlay.unwrap();
                let bottom = overlay.bottom() - 2;
                assert_eq!(
                    layout.target_area(Control::CloseCancel),
                    Some(Rect::new(overlay.x + 1, bottom, 8, 1)),
                    "{stage:?}"
                );
                assert_eq!(
                    layout.target_area(Control::CloseConfirm),
                    confirm.then(|| Rect::new(overlay.right() - 10, bottom, 9, 1)),
                    "{stage:?}"
                );
                let mut terminal =
                    Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::render(frame, &app, &layout))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                assert_eq!(
                    buffer[(overlay.x, overlay.y)].fg,
                    crate::ui::ACCENT_ORANGE,
                    "border"
                );
                if confirm {
                    assert_eq!(buffer[(overlay.right() - 9, bottom)].fg, Color::Red);
                }
            }
        }
    }

    /// A double-click asks no more than one question. Confirm is where Discard
    /// All was, and Discard All can be where Close Session was, but only a
    /// later click presses them.
    #[test]
    fn a_double_click_does_not_confirm_discard_all() {
        use crate::{
            app::{
                clicks::tests::age_last_click,
                groups::tests::{click_in, layout, missed_click_in},
            },
            input::CLICK_INTERVAL,
        };
        let stage = |app: &AppState| match &app.modal {
            Some(Modal::CloseSession(dialog)) => dialog.stage,
            modal => panic!("the dialog closed: {modal:?}"),
        };
        for area in [COMPACT, Rect::new(0, 0, 80, 24)] {
            let work = row("Work", false);
            let mut app = sessions_app(vec![row("default", true), work.clone()]);
            app.session_click(work.id, 3);
            let place = layout(&mut app, area).target_area(Control::SessionClose);
            let at = place.unwrap();
            let x = at.right() - 1;
            assert!(click_in(&mut app, area, x, at.y).is_some());
            app.close_survey(summary(work.id, 3, 0));
            assert!(click_in(&mut app, area, x, at.y).is_none());
            assert_eq!(stage(&app), Stage::Review, "{area}");
            age_last_click(&mut app, CLICK_INTERVAL * 2);
            let place = layout(&mut app, area).target_area(Control::CloseDiscardAll);
            let at = place.unwrap();
            let x = at.right() - 1;
            assert!(click_in(&mut app, area, x, at.y).is_none());
            assert_eq!(stage(&app), Stage::ConfirmDiscard);
            let confirm = layout(&mut app, area).hit(x, at.y);
            assert_eq!(confirm, Some(Control::CloseConfirm), "{area}");
            for _ in 0..3 {
                assert!(click_in(&mut app, area, x, at.y).is_none());
            }
            // One whose press the terminal left out is as quick, although it is
            // known only from its release.
            age_last_click(&mut app, CLICK_INTERVAL * 2);
            assert!(missed_click_in(&mut app, area, x, at.y).is_none());
            assert_eq!(stage(&app), Stage::ConfirmDiscard);
            age_last_click(&mut app, CLICK_INTERVAL * 2);
            assert!(matches!(
                click_in(&mut app, area, x, at.y),
                Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(
                    9,
                    CloseChoice::DiscardAll
                ))))
            ));
        }
    }

    /// Q1. At 40×8 the peer and unsaved-file warnings stay visible in every consent stage.
    #[test]
    fn compact_close_dialog_keeps_warnings_visible() {
        let mut app = AppState::new();
        let session = Id::fresh().unwrap();
        app.modal = Some(Modal::CloseSession(Box::new(Dialog {
            session,
            label: "Quarterly planning".into(),
            server: None,
            summary: Some(Arc::new(CloseSummary {
                plan: 9,
                session,
                label: "Quarterly planning".into(),
                scratches: 3,
                retained: 1,
                unloadable: 1,
                files: 1,
                kept: 0,
                viewers: 2,
                blockers: Vec::new(),
                waits: false,
            })),
            stage: Stage::Review,
            note: None,
            committing: false,
        })));
        let text = rendered(&mut app);
        assert!(
            text.contains("2 other windows will switch to default"),
            "{text}"
        );
        assert!(
            text.contains("1 unsaved file will ask to save first"),
            "{text}"
        );
        assert!(
            text.contains("[Discard All]") && text.contains("Cancel<"),
            "{text}"
        );
        if let Some(Modal::CloseSession(dialog)) = &mut app.modal {
            dialog.stage = Stage::ConfirmDiscard;
        }
        let text = rendered(&mut app);
        assert!(
            text.contains("2 other windows will switch to default"),
            "{text}"
        );
        assert!(text.contains("Named files stay on disk"), "{text}");
    }

    /// Q2. Escape cannot abandon a close that is publishing, and its outcome is always shown.
    #[test]
    fn working_close_ignores_escape_and_reports_waiting() {
        let work = row("Work", false);
        let mut app = sessions_app(vec![row("default", true), work.clone()]);
        app.session_click(work.id, 3);
        activate(&mut app, Control::SessionClose, 1);
        app.close_survey(summary(work.id, 0, 0));
        assert!(matches!(
            activate(&mut app, Control::CloseConfirm, 2),
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(
                9,
                CloseChoice::Close
            ))))
        ));
        app.event(Event::CloseCommitting(9));
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 3);
        assert!(app.command(Command::Cancel, &layout).is_none());
        assert!(
            matches!(&app.modal, Some(Modal::CloseSession(d)) if d.stage == Stage::Working),
            "Escape is inert while publishing"
        );
        app.event(Event::CloseWaiting(9, "Retrying close sync: disk".into()));
        let text = rendered(&mut app);
        assert!(text.contains("Retrying close sync"), "{text}");
        app.event(Event::Closed(9, Ok("Closed Work".into())));
        assert!(app.modal.is_none());
        // A late success for a surface that is gone is still reported.
        app.event(Event::Closed(4, Ok("Closed Other".into())));
        assert!(
            app.status.text().contains("Closed Other"),
            "{:?}",
            app.status
        );
    }

    /// Q2. Before publication starts, Escape drops the plan and a late picker never opens.
    #[test]
    fn working_close_can_be_canceled_before_publication() {
        let work = row("Work", false);
        let mut app = sessions_app(vec![row("default", true), work.clone()]);
        app.session_click(work.id, 3);
        activate(&mut app, Control::SessionClose, 1);
        app.close_survey(summary(work.id, 2, 0));
        activate(&mut app, Control::CloseSaveEach, 2);
        app.expect_guard(40);
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 3);
        assert!(matches!(
            app.command(Command::Cancel, &layout),
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Cancel(
                9
            ))))
        ));
        assert!(app.modal.is_none());
        assert_eq!(app.close_plan, None);
        assert!(app.guard_request.is_none());
        assert!(
            app.event(Event::CloseSaveAs(9, TabId(5), "1 of 2".into()))
                .is_none()
        );
        assert!(app.modal.is_none(), "a late Save As is ignored");
    }

    /// Q2. Guard steps continue the same plan and Save As shows `k of n`.
    #[test]
    fn guarded_steps_continue_the_plan_and_show_progress() {
        let work = row("Work", false);
        let mut app = sessions_app(vec![row("default", true), work.clone()]);
        app.session_click(work.id, 3);
        activate(&mut app, Control::SessionClose, 1);
        app.close_survey(summary(work.id, 2, 0));
        assert!(matches!(
            activate(&mut app, Control::CloseSaveEach, 2),
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Choose(
                9,
                CloseChoice::SaveIndividually
            ))))
        ));
        app.expect_guard(40);
        let tab = TabId(5);
        assert!(
            app.event(Event::CloseSaveAs(3, tab, "1 of 2".into()))
                .is_none()
        );
        app.event(Event::CloseSaveAs(9, tab, "1 of 2".into()));
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.mode == picker::Mode::Save)
        );
        assert_eq!(app.close_progress.as_deref(), Some("1 of 2"));
        app.expect_guard_for(41, After::CloseSession(tab));
        assert!(matches!(
            app.event(Event::Guard(41, After::CloseSession(tab), false)),
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Step(9))))
        ));
        // Canceling the next picker abandons the plan; the session stays open.
        app.event(Event::CloseSaveAs(9, tab, "2 of 2".into()));
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 3);
        app.command(Command::Cancel, &layout);
        assert_eq!(app.close_plan, None);
        assert_eq!(app.close_progress, None);
    }

    /// The Close Session choices are reachable by keyboard alone: Tab and
    /// the arrows cycle through every choice from Cancel, and Discard All
    /// chosen by keyboard still asks again with Cancel focused.
    #[test]
    fn close_session_keyboard_cycles_from_cancel() {
        let default = row("default", true);
        let work = row("Work", false);
        let mut app = sessions_app(vec![default, work.clone()]);
        app.session_click(work.id, 3);
        activate(&mut app, Control::SessionClose, 1);
        app.close_survey(summary(work.id, 2, 0));
        assert_eq!(app.focus, Some(Control::CloseCancel));
        let layout = LayoutSnapshot::for_app(COMPACT, &app, 2);
        let mut visited = vec![app.focus.unwrap()];
        for _ in 0..4 {
            assert!(app.close_command(Command::Tab, &layout).is_none());
            visited.push(app.focus.unwrap());
        }
        assert_eq!(visited.first(), visited.last(), "Tab returns to Cancel");
        let mut cycle = visited[..4].to_vec();
        cycle.sort_by_key(|control| format!("{control:?}"));
        let mut expected = vec![
            Control::CloseDiscardAll,
            Control::CloseMoveAll,
            Control::CloseSaveEach,
            Control::CloseCancel,
        ];
        expected.sort_by_key(|control| format!("{control:?}"));
        assert_eq!(cycle, expected, "{visited:?}");
        // Backwards by Shift+Tab, Left and Up, forwards by Right and Down.
        let forward = visited[1];
        let back = visited[3];
        for command in [
            Command::FocusPrevious,
            Command::Move(Movement::Left, false),
            Command::Move(Movement::Up, false),
        ] {
            app.focus = Some(Control::CloseCancel);
            app.close_command(command, &layout);
            assert_eq!(app.focus, Some(back), "{command:?}");
        }
        for command in [
            Command::FocusNext,
            Command::Move(Movement::Right, false),
            Command::Move(Movement::Down, false),
        ] {
            app.focus = Some(Control::CloseCancel);
            app.close_command(command, &layout);
            assert_eq!(app.focus, Some(forward), "{command:?}");
        }
        // Keys other than movement and Activate do nothing.
        app.focus = Some(Control::CloseDiscardAll);
        assert!(app.close_command(Command::Backspace, &layout).is_none());
        assert_eq!(app.focus, Some(Control::CloseDiscardAll));
        assert!(app.close_command(Command::Activate, &layout).is_none());
        assert_eq!(app.focus, Some(Control::CloseCancel), "asks again");
        let Some(Modal::CloseSession(dialog)) = &app.modal else {
            panic!("the dialog stays open")
        };
        assert_eq!(dialog.stage, Stage::ConfirmDiscard);
    }
    /// A close that fails without offering another destination stops the
    /// close and shows why; so does one whose chooser is no longer open.
    #[test]
    fn close_failure_without_choose_again_shows_details() {
        for choose_again in [false, true] {
            let default = row("default", true);
            let work = row("Work", false);
            let other = row("Other", false);
            let mut app = sessions_app(vec![default.clone(), work.clone(), other.clone()]);
            app.session_click(work.id, 3);
            activate(&mut app, Control::SessionClose, 1);
            app.close_survey(summary(work.id, 2, 0));
            if choose_again {
                // Save Each keeps the close dialog open, not the chooser,
                // so there is nothing to choose again in.
                assert!(activate(&mut app, Control::CloseSaveEach, 2).is_some());
            } else {
                activate(&mut app, Control::CloseMoveAll, 2);
                app.sessions_reply(vec![default, work, other.clone()].into(), None);
                app.session_click(other.id, 3);
                assert!(app.session_click(other.id, 3).is_some());
            }
            assert_eq!(app.close_plan, Some(9));
            app.close_reply(
                9,
                Err(CloseFailure {
                    message: "Could not close Work".into(),
                    choose_again,
                }),
            );
            assert!(
                matches!(&app.modal, Some(Modal::Details(message, None)) if message == "Could not close Work"),
                "choose_again={choose_again}: {:?}",
                app.modal
            );
            assert_eq!(app.focus, Some(Control::DetailsClose));
            assert!(app.close_plan.is_none());
        }
    }
    /// A save that has to wait for its server ends the close, and the editor
    /// hears of that.
    #[test]
    fn a_save_that_stops_the_close_gives_up_its_plan() {
        let mut app = sessions_app(vec![row("default", true)]);
        app.modal = None;
        app.guard_request = Some(10);
        app.close_plan = Some(9);
        assert!(app.event(Event::GuardSaveStopped(8)).is_none());
        assert_eq!(app.close_plan, Some(9), "that is another question");
        assert!(matches!(
            app.event(Event::GuardSaveStopped(10)),
            Some(Intent::Editor(Action::CloseSession(CloseCommand::Cancel(
                9
            ))))
        ));
        assert!(app.close_plan.is_none() && app.guard_request.is_none());
    }
}
