//! **Save All** in the window: what it says, the list of the tabs that it could
//! not save, and the buttons that settle several files at once in the question
//! about unsaved changes.

use super::{AppState, Control, Intent, LayoutSnapshot, Modal};
use crate::{
    command::{Command, Movement},
    editor::{Action, After, Buttons, NotSaved, SaveAllReport, Screen, search::folder::plural},
    input::{CLICK_INTERVAL, Input},
    status::{Severity, StatusMessage},
    text::safe,
    ui::fit_cells,
};
use crossterm::event::{KeyCode, KeyEventKind};
use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

/// How many tabs a line names. The others are counted.
const NAMED: usize = 3;

/// What stays of a name in the list before its reason is cut.
const ROW_NAME: usize = 10;

/// How long the list takes no keys after it has come up by itself, and after a key
/// that it did not take. The user may be typing: that must not go to one of its
/// tabs.
pub(crate) const QUIET: Duration = Duration::from_millis(500);

/// The list of the tabs that still have unsaved changes.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    /// What stands above the list.
    pub(crate) text: String,
    /// What the status row says once the dialog is closed.
    outcome: String,
    pub(crate) rows: Vec<NotSaved>,
    pub(crate) highlight: usize,
    /// The first row to show, where the highlighted one is on screen then.
    pub(crate) top: usize,
    /// The first click of what can become a double-click: its row, its line on the
    /// screen and when it was.
    pub(super) click: Option<(usize, u16, Instant)>,
    /// Until when it takes no keys.
    pub(super) quiet: Option<Instant>,
}

impl Dialog {
    /// A row as it fits in `cells` cells, with the mark of the chosen one.
    pub(crate) fn row(&self, index: usize, cells: u16) -> Option<(String, bool)> {
        let row = self.rows.get(index)?;
        let is_chosen = index == self.highlight;
        let mark = if is_chosen { ">" } else { " " };
        let (name, reason) = (safe(&row.name()), safe(&row.reason));
        let room = usize::from(cells).saturating_sub(reason.width() + 5);
        let room = room.max(ROW_NAME);
        let name = match &row.folder {
            // The folder is there to tell the file from others of its name.
            Some(folder) if name.width() > room => {
                let (label, folder) = (safe(&row.label), safe(folder));
                let both = room.saturating_sub(4);
                let label_room = both.saturating_sub(folder.width()).max(both / 2);
                let label = fit_cells(&label, label_room as u16);
                let folder = fit_cells(&folder, (both - label.width()) as u16);
                format!("{label} in {folder}")
            }
            _ => fit_cells(&name, room as u16),
        };
        let text = format!("{mark} {name} — {reason}");
        Some((fit_cells(&text, cells), is_chosen))
    }

    /// Whether `input` is part of what the user was typing as this came up.
    fn ignores(&mut self, input: &Input, now: Instant) -> bool {
        let ignores = can_be_typed(input) && self.quiet.is_some_and(|until| now < until);
        if ignores {
            self.quiet = Some(now + QUIET);
        }
        ignores
    }

    /// The first row on screen in a list of `rows` lines.
    pub(crate) fn first(&self, rows: u16) -> usize {
        let rows = usize::from(rows).max(1);
        let last = self.rows.len().saturating_sub(rows);
        let shows = self.highlight.saturating_sub(rows - 1)..=self.highlight;
        self.top.clamp(*shows.start(), *shows.end()).min(last)
    }

    fn select(&mut self, row: usize, rows: u16) {
        self.highlight = row.min(self.rows.len().saturating_sub(1));
        self.top = self.first(rows);
    }
}

/// `1 file`, `12 files`.
pub(crate) fn count_of(count: usize, one: &'static str, many: &'static str) -> String {
    format!("{count} {}", plural(count as u64, one, many))
}

/// The names of these tabs, and how many more there are.
fn names(tabs: &[&NotSaved]) -> String {
    let labels: Vec<String> = tabs.iter().map(|tab| tab.name()).collect();
    match labels.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if labels.len() <= NAMED => format!("{} and {last}", first.join(", ")),
        _ => {
            let (named, more) = labels.split_at(NAMED);
            format!("{} and {} more", named.join(", "), more.len())
        }
    }
}

/// `Saved 12 files to web1 in docs`: the session is named where another one is on
/// screen.
fn saved(report: &SaveAllReport, is_shown: bool) -> String {
    if report.saved == 0 {
        return "Nothing saved".into();
    }
    let mut text = format!("Saved {}", count_of(report.saved, "file", "files"));
    // The name of a session on a server has that of the server in it.
    if !is_shown {
        let _ = write!(text, " in {}", report.label);
    } else if let Some(server) = &report.server {
        let _ = write!(text, " to {server}");
    }
    text
}

/// What the status row says when a Save All is through.
fn outcome(report: &SaveAllReport, is_shown: bool) -> String {
    let left: Vec<_> = report.left.iter().chain(&report.unnamed).collect();
    let place = if is_shown {
        String::new()
    } else {
        format!(" in {}", report.label)
    };
    if let Some(stopped) = report.stopped {
        let missing = stopped + report.left.len();
        return format!(
            "Save All stopped{place}: {} saved, {missing} not saved",
            report.saved
        );
    }
    if !report.left.is_empty() {
        return format!(
            "Save All{place}: {} saved, {} not saved: {}",
            report.saved,
            left.len(),
            names(&left)
        );
    }
    let text = saved(report, is_shown);
    if !left.is_empty() {
        return format!("{text}. No file name yet: {}", names(&left));
    }
    match (report.saved, is_shown) {
        (0, true) => "No unsaved changes in this Session".into(),
        (0, false) => format!("No unsaved changes in {}", report.label),
        _ => text,
    }
}

impl Screen {
    /// What the status row says while a Save All goes on.
    pub(crate) fn save_all_status(&self) -> Option<String> {
        let progress = self.save_all.as_ref()?;
        let to_go = progress.total.saturating_sub(progress.saved);
        Some(match &progress.waits_for {
            Some(server) => format!(
                "Save All waits for {server}: {} to go",
                count_of(to_go, "file", "files")
            ),
            None => format!("Save All: {} of {} saved", progress.saved, progress.total),
        })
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
    /// A Save All is through. `sequence` is that of the question that goes on after
    /// it, and does not.
    pub(super) fn saved_all(
        &mut self,
        sequence: Option<u64>,
        report: &SaveAllReport,
    ) -> Option<Intent> {
        let is_guard = sequence.is_some() && sequence == self.guard_request;
        let session = self.screen.session.as_ref();
        let is_shown = session.is_none_or(|session| Some(session.id) == report.session);
        let text = outcome(report, is_shown);
        let stays = match self.guard_after.filter(|_| is_guard) {
            Some(After::CloseSession(_)) => format!("{} stays open. ", report.label),
            Some(_) => "ede stays open. ".to_owned(),
            None => String::new(),
        };
        if is_guard {
            self.stop_guard(&text);
        }
        let row = StatusMessage::new(Severity::Info, &text);
        if report.server.is_some() {
            self.show_outcome(row);
        } else {
            self.show_notice(row);
        }
        // The list comes up by itself, so it must not take the place of anything.
        let is_free = self.modal.is_none() && self.guard_request.is_none() && !self.help;
        let has_list = !report.left.is_empty() && report.stopped.is_none();
        if has_list && (is_guard || is_free) {
            let rows: Vec<_> = report.left.iter().chain(&report.unnamed).cloned().collect();
            let what = match rows.len() {
                1 => "1 Tab was not saved:".to_owned(),
                count => format!("{count} Tabs were not saved:"),
            };
            let saved = match report.saved {
                0 => String::new(),
                _ => format!("{}. ", saved(report, is_shown)),
            };
            let list = format!("{stays}{saved}{what}");
            self.opener = self.focus.filter(|_| !is_guard);
            self.help = false;
            self.modal = Some(Modal::NotSaved(Box::new(Dialog {
                text: list,
                outcome: text,
                rows,
                highlight: 0,
                top: 0,
                click: None,
                // Nobody types while a question is answered.
                quiet: (!is_guard).then(|| Instant::now() + QUIET),
            })));
            // Not on the list: the user may be typing.
            self.focus = Some(Control::NotSavedClose);
            self.capture = None;
        }
        self.dirty = true;
        is_guard.then_some(Intent::Editor(Action::CancelGuard))
    }

    /// What ends when the user cancels while a save holds it up, with a space before
    /// it. Nothing where that is no more than the closing of a tab.
    pub(crate) fn guarded_action(&self) -> &'static str {
        if self.close_plan.is_some() {
            " Close Session"
        } else if self.guard_after.is_some_and(After::quits) {
            " Quit"
        } else {
            ""
        }
    }

    /// What the question about unsaved changes says while its Save All goes on.
    pub(crate) fn saving_all(&self) -> Option<String> {
        let progress = self.screen.save_all.as_ref().filter(|_| self.guard_busy)?;
        let now = (progress.saved + 1).min(progress.total);
        Some(format!("Saving {now} of {}…", progress.total))
    }

    /// Escape ends a Save All, but not its waiting for a server.
    pub(super) fn stop_save_all(&self) -> Option<Intent> {
        let progress = self.screen.save_all.as_ref()?;
        let stops = self.focus == Some(Control::Content) && progress.waits_for.is_none();
        stops.then_some(Intent::Editor(Action::StopSaveAll))
    }

    /// The files that the question about `after` could settle at once.
    pub(crate) fn unsaved_files(&self, after: After) -> Option<&crate::editor::Unsaved> {
        let (asked, unsaved) = self.unsaved.as_ref()?;
        let is_asked = *asked == after && self.stream_confirmation.is_none();
        (is_asked && unsaved.files > 0 && unsaved.buttons.for_all).then_some(unsaved)
    }

    /// The buttons that this question has room for.
    pub(crate) fn question_buttons(&self, after: After) -> Buttons {
        let asked = self.unsaved.as_ref().filter(|(asked, _)| *asked == after);
        let mut buttons = asked.map_or_else(Buttons::default, |(_, unsaved)| unsaved.buttons);
        buttons.to_keep |= self.could_keep(after);
        buttons
    }

    /// The answer to the question that settles all of them.
    pub(super) fn settle_all(&mut self, after: After, keeps: bool) -> Option<Intent> {
        if self.guard_busy || self.unsaved_files(after).is_none() {
            return None;
        }
        self.guard_busy = true;
        self.keep_failed = None;
        self.dirty = true;
        Some(Intent::Editor(if keeps {
            Action::KeepAllEdits(after)
        } else {
            Action::SaveAllGuard(after)
        }))
    }

    /// Whether the list has just come up while the user was typing `input`.
    pub(super) fn is_typed_before(&mut self, input: &Input) -> bool {
        let now = Instant::now();
        let is_covered = self.question().is_some();
        let Some(Modal::NotSaved(dialog)) = &mut self.modal else {
            return false;
        };
        if is_covered {
            // The list comes into sight once that is answered.
            dialog.quiet = dialog.quiet.map(|_| now + QUIET);
            return false;
        }
        dialog.ignores(input, now)
    }

    pub(super) fn not_saved_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let rows = layout.list_rows();
        let Some(Modal::NotSaved(dialog)) = &mut self.modal else {
            return None;
        };
        dialog.click = None;
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Move(movement @ (Movement::Left | Movement::Right), _) => {
                self.focus = layout.next(self.focus, movement == Movement::Left);
                self.dirty = true;
            }
            Command::Move(movement, _) => {
                let page = usize::from(rows.max(1));
                let row = dialog.highlight;
                let row = match movement {
                    Movement::Up => row.saturating_sub(1),
                    Movement::Down => row + 1,
                    Movement::PageUp => row.saturating_sub(page),
                    Movement::PageDown => row + page,
                    Movement::Home | Movement::Start => 0,
                    Movement::End | Movement::Finish => dialog.rows.len(),
                    _ => return None,
                };
                dialog.select(row, rows);
                self.focus = Some(Control::NotSavedList);
                self.dirty = true;
            }
            Command::Activate | Command::Newline => {
                return match self.focus {
                    Some(Control::NotSavedList | Control::ShowTab) => self.show_not_saved(),
                    _ => self.command(Command::Cancel, layout),
                };
            }
            _ => {}
        }
        None
    }

    /// Close the list. The user can have pressed Enter for something else as it came
    /// up, so the status row goes on telling what it was about.
    pub(super) fn close_not_saved(&mut self) -> bool {
        let Some(Modal::NotSaved(dialog)) = &self.modal else {
            return false;
        };
        let outcome = dialog.outcome.clone();
        self.modal = None;
        self.focus = self.opener.take().or(Some(Control::Content));
        self.capture = None;
        self.message(&outcome);
        self.dirty = true;
        self.show_open_error();
        true
    }

    /// Close the list and show the tab that is chosen in it.
    fn show_not_saved(&mut self) -> Option<Intent> {
        let Some(Modal::NotSaved(dialog)) = &self.modal else {
            return None;
        };
        let tab = dialog.rows.get(dialog.highlight)?.tab;
        self.modal = None;
        self.opener = None;
        self.error_return = None;
        self.focus = Some(Control::Content);
        self.capture = None;
        self.dirty = true;
        self.tab_change(Action::FocusConflictTab(tab))
    }

    /// A click on a row of the list chooses it, and a second one shows the tab.
    pub(super) fn not_saved_click(
        &mut self,
        row: usize,
        line: u16,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        let now = Instant::now();
        let Some(Modal::NotSaved(dialog)) = &mut self.modal else {
            return None;
        };
        let is_second = dialog
            .click
            .take()
            .is_some_and(|(at, y, when)| (at, y) == (row, line) && when + CLICK_INTERVAL >= now);
        dialog.select(row, layout.list_rows());
        if is_second {
            return self.show_not_saved();
        }
        dialog.click = Some((row, line, now));
        self.focus = Some(Control::NotSavedList);
        self.dirty = true;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{SaveAllProgress, TabId};

    fn left(count: usize) -> Vec<NotSaved> {
        let tabs = (1..=count as u64).map(|id| NotSaved {
            tab: TabId(id),
            label: format!("{id}.txt").into(),
            folder: None,
            reason: "changed on disk".into(),
        });
        tabs.collect()
    }

    fn report(saved: usize) -> SaveAllReport {
        SaveAllReport {
            session: None,
            label: "docs".into(),
            server: None,
            saved,
            left: Vec::new(),
            unnamed: Vec::new(),
            stopped: None,
        }
    }

    #[test]
    fn the_status_row_tells_the_result() {
        let told = |report: &SaveAllReport| [outcome(report, true), outcome(report, false)];
        assert_eq!(
            told(&report(0)),
            [
                "No unsaved changes in this Session",
                "No unsaved changes in docs"
            ]
        );
        assert_eq!(told(&report(1)), ["Saved 1 file", "Saved 1 file in docs"]);
        let mut some = report(12);
        some.unnamed = left(3);
        assert_eq!(
            told(&some),
            [
                "Saved 12 files. No file name yet: 1.txt, 2.txt and 3.txt",
                "Saved 12 files in docs. No file name yet: 1.txt, 2.txt and 3.txt"
            ]
        );
        some.left = left(2);
        assert_eq!(
            told(&some),
            [
                "Save All: 12 saved, 5 not saved: 1.txt, 2.txt, 1.txt and 2 more",
                "Save All in docs: 12 saved, 5 not saved: 1.txt, 2.txt, 1.txt and 2 more"
            ]
        );
        // Tabs without a name would not have been saved anyway.
        some.stopped = Some(286);
        assert_eq!(
            told(&some),
            [
                "Save All stopped: 12 saved, 288 not saved",
                "Save All stopped in docs: 12 saved, 288 not saved"
            ]
        );
    }

    #[test]
    fn the_status_row_tells_how_far_it_is() {
        let mut screen = Screen::default();
        assert_eq!(screen.save_all_status(), None);
        let mut progress = SaveAllProgress {
            saved: 12,
            total: 300,
            waits_for: None,
        };
        let mut told = |progress: &SaveAllProgress| {
            screen.save_all = Some(progress.clone());
            screen.save_all_status().unwrap()
        };
        assert_eq!(told(&progress), "Save All: 12 of 300 saved");
        progress.waits_for = Some("web1".into());
        assert_eq!(told(&progress), "Save All waits for web1: 288 files to go");
        progress.saved = 299;
        assert_eq!(told(&progress), "Save All waits for web1: 1 file to go");
    }

    #[test]
    fn a_list_keeps_the_chosen_row_on_screen() {
        let mut dialog = Dialog {
            text: String::new(),
            outcome: String::new(),
            rows: left(10),
            highlight: 0,
            top: 0,
            click: None,
            quiet: None,
        };
        let mut firsts = Vec::new();
        for row in [0, 3, 4, 9, 12, 7, 6, 5, 0] {
            dialog.select(row, 4);
            firsts.push(dialog.first(4));
        }
        assert_eq!(firsts, [0, 0, 1, 6, 6, 6, 6, 5, 0]);
        // A window that gets smaller, larger, and has no room for a row.
        dialog.select(7, 4);
        assert_eq!([2, 6, 20, 0].map(|rows| dialog.first(rows)), [6, 4, 0, 7]);
    }

    /// The list came up while the user typed. It takes keys once they paused.
    #[test]
    fn a_list_takes_keys_after_a_pause() {
        let shown = Instant::now();
        let mut dialog = Dialog {
            text: String::new(),
            outcome: String::new(),
            rows: left(1),
            highlight: 0,
            top: 0,
            click: None,
            quiet: Some(shown + QUIET),
        };
        let mut ignores =
            |input: Input, after: u64| dialog.ignores(&input, shown + Duration::from_millis(after));
        let text = || Input::Text("x".into());
        let enter = Input::Command(Command::Activate);
        assert!(ignores(text(), 400));
        assert!(!ignores(Input::Command(Command::Cancel), 500));
        assert!(ignores(text(), 850));
        assert!(ignores(enter, 1_300));
        assert!(!ignores(text(), 1_801));
    }

    /// What Cancel ends while the window waits: closing one tab is no Quit.
    #[test]
    fn what_waits_is_named() {
        let mut app = AppState::new();
        assert_eq!(app.guarded_action(), "");
        app.expect_guard_for(1, After::Close(TabId(1)));
        assert_eq!(app.guarded_action(), "");
        app.expect_guard_for(1, After::Quit);
        assert_eq!(app.guarded_action(), " Quit");
        app.abort_guard();
        app.close_plan = Some(1);
        assert_eq!(app.guarded_action(), " Close Session");
    }

    /// The reason is more important than the end of a name.
    #[test]
    fn a_name_gives_way_to_its_reason() {
        let mut dialog = Dialog {
            text: String::new(),
            outcome: String::new(),
            rows: left(2),
            highlight: 0,
            top: 0,
            click: None,
            quiet: None,
        };
        dialog.rows[1].label = "a_module_with_a_long_name.rs".into();
        let mut row = |reason: &str, cells| {
            dialog.rows[1].reason = reason.into();
            dialog.row(1, cells).unwrap().0
        };
        assert_eq!(
            row("changed on disk", 60),
            "  a_module_with_a_long_name.rs — changed on disk"
        );
        assert_eq!(
            row("changed on disk", 38),
            "  a_module_with_a_l… — changed on disk"
        );
        assert_eq!(
            row("its link leads elsewhere now", 38),
            "  a_module_… — its link leads elsewhe…"
        );
        assert_eq!(dialog.row(0, 38).unwrap().0, "> 1.txt — changed on disk");
        // The folder tells it from others of its name.
        dialog.rows[0].label = "config.toml".into();
        dialog.rows[0].folder = Some("old/alpha/…".into());
        for (cells, name) in [
            (60, "config.toml in old/alpha/…"),
            (40, "config.… in old/alp…"),
            (34, "conf… in old/…"),
        ] {
            let row = format!("> {name} — changed on disk");
            assert_eq!(dialog.row(0, cells).unwrap().0, row);
        }
    }

    #[test]
    fn a_server_is_named() {
        let mut report = report(2);
        report.server = Some("web1".into());
        assert_eq!(outcome(&report, true), "Saved 2 files to web1");
        report.label = "docs @ web1".into();
        assert_eq!(outcome(&report, false), "Saved 2 files in docs @ web1");
    }
}
