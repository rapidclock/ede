//! **Save All**: save every tab of one session that has unsaved changes.
//!
//! A save that waits in the queue keeps its tab awake, and a session can have
//! thousands of tabs. So a [`SaveAll`] takes one tab after the other
//! ([`Coordinator::poll_save_all`]): it has the tab woken or loaded, queues an
//! ordinary save, and goes on once that has ended. What could not be saved stays
//! as it is, and the user reads why when all had their turn
//! ([`SaveAllReport`]).
//!
//! The question about unsaved changes, at Quit and when a session is closed, can
//! start one, too ([`Coordinator::save_all_for_guard`]). It then goes on when
//! nothing is left, and otherwise ends with the report.
//!
//! **Keep All** is the counterpart for a server that is not connected: the answer
//! Keep Edits for the other files of the session, too
//! ([`Coordinator::keep_all_edits`]).

use super::{session::Tab, *};
use crate::{
    document::{Found, Warning},
    recovery::Id,
    text::safe,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
};

/// How long it goes on before the window tells how far it is.
const TELL_AFTER: Duration = Duration::from_millis(200);

/// How long it waits for the tabs that it is done with to fall asleep. That must
/// not hold it up for good: what reads a tab can keep it awake for long.
const SLEEP_WAIT: Duration = Duration::from_secs(2);

/// How many tabs more than usual may be awake meanwhile.
const WOKEN: usize = 1;

/// One Save All under way.
pub(super) struct SaveAll {
    /// The session whose tabs it saves.
    session: Option<Id>,
    /// The tab that goes first: the one the user looks at.
    first: Option<TabId>,
    /// Tabs that had their turn, and those that it must not save.
    done: HashSet<TabId>,
    now: Option<Turn>,
    saved: HashSet<TabId>,
    pub(super) left: Vec<NotSaved>,
    /// Tabs whose kept edits could not be read. They have no text to save, and the
    /// user is told of them nevertheless.
    unread: HashSet<TabId>,
    /// The question that goes on when this has ended.
    guard: Option<(After, u64)>,
    /// That question started it, so it ends with it.
    is_for_guard: bool,
    /// Whether it loads and saves kept edits, too. Quit keeps those, and a close has
    /// told that they go, so a question never means them.
    takes_kept: bool,
    /// The user wants no more tabs saved.
    is_stopping: bool,
    started: Instant,
    /// Since when it has waited for tabs to fall asleep.
    crowded: Option<Instant>,
    /// Whether the user can see that it waits for a server.
    tells_that_it_waits: bool,
}

/// The tab whose turn it is.
struct Turn {
    tab: TabId,
    /// It was loaded for this.
    loads: bool,
    /// Its save is queued. Before that the tab can have to load, or a save that the
    /// user asked for has to end.
    is_queued: bool,
    /// What came of its last save: nothing when it is saved, or why not.
    ended: Option<Option<String>>,
    /// The user has given up the text, or has it kept.
    is_given_up: bool,
}

/// A tab that still has unsaved changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NotSaved {
    pub(crate) tab: TabId,
    pub(crate) label: Arc<str>,
    /// Its folder, where another one has the same name.
    pub(crate) folder: Option<String>,
    pub(crate) reason: String,
}

impl NotSaved {
    /// `main.rs`, or `main.rs in src` where another one has the same name.
    pub(crate) fn name(&self) -> String {
        match &self.folder {
            Some(folder) => format!("{} in {folder}", self.label),
            None => self.label.to_string(),
        }
    }
}

/// What came of a Save All.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaveAllReport {
    pub(crate) session: Option<Id>,
    /// The name of the session.
    pub(crate) label: String,
    /// The name of the server that it is on.
    pub(crate) server: Option<String>,
    pub(crate) saved: usize,
    /// Tabs whose save failed or met another version of the file.
    pub(crate) left: Vec<NotSaved>,
    /// Tabs with a text that has no file name yet.
    pub(crate) unnamed: Vec<NotSaved>,
    /// How many files had no turn because the user stopped it.
    pub(crate) stopped: Option<usize>,
}

/// How far a Save All is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SaveAllProgress {
    pub(crate) saved: usize,
    /// How many there are, with those that had their turn.
    pub(crate) total: usize,
    /// The server that it waits for.
    pub(crate) waits_for: Option<Arc<str>>,
}

/// The files with unsaved changes that a question could settle at once: that of
/// the question and the others of its session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Unsaved {
    /// None when the question is not about such a file.
    pub(crate) files: usize,
    /// The name of the session.
    pub(crate) label: String,
    pub(crate) buttons: Buttons,
}

/// What the questions of one quit or close have in common, so that no button takes
/// the place of another one from one question to the next: a user who answers many
/// of them presses the same place, or the same keys, each time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Buttons {
    /// Some of them settle several files at once. All of them have that button then,
    /// also for the last file.
    pub(crate) for_all: bool,
    /// Some of them can offer Keep Edits, which is wider than Save.
    pub(crate) to_keep: bool,
    /// Some of them offer Save, and so begin with the focus on Cancel. All of them
    /// do then: keys that are Save in one question must not be Discard in another.
    pub(crate) from_cancel: bool,
}

/// Names for folders whose own names are the same: what they do not have in common,
/// as `api/…` and `web/…` for `shop/api/src` and `shop/web/src`.
fn names_apart(folders: &[PathBuf]) -> Vec<String> {
    let parts = |folder: &PathBuf| -> Vec<_> {
        let parts = folder.components();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let parts: Vec<_> = folders.iter().map(parts).collect();
    let shortest = parts.iter().map(Vec::len).min().unwrap_or(0);
    let is_common = |at: usize, from_end: bool| {
        let of = |parts: &Vec<_>| {
            let at = if from_end { parts.len() - 1 - at } else { at };
            OsString::clone(&parts[at])
        };
        parts.iter().all(|other| of(other) == of(&parts[0]))
    };
    let common = |most: usize, from_end: bool| {
        let places = 0..most;
        places.take_while(|at| is_common(*at, from_end)).count()
    };
    let mut start = common(shortest, false);
    let mut end = common(shortest - start, true);
    // Something is left of each.
    if end > 0 && start + end == shortest {
        end -= 1;
    } else if start == shortest {
        start = start.saturating_sub(1);
    }
    let more = if end > 0 { "/…" } else { "" };
    let name = |parts: &Vec<OsString>| {
        let name: PathBuf = parts[start..parts.len() - end].iter().collect();
        format!("{}{more}", name.display())
    };
    parts.iter().map(name).collect()
}

/// Why tab was not saved, for a list that has its name beside it.
fn reason(result: &SaveResult, message: &str, server: Option<&str>) -> Option<String> {
    let there = server.map_or("on disk".into(), |server| format!("on {server}"));
    Some(match result {
        SaveResult::Saved => return None,
        SaveResult::Conflict(_) => format!("changed {there}"),
        SaveResult::ChangedMeanwhile(_, warning) => found_meanwhile(warning, &there),
        SaveResult::Cancelled | SaveResult::Failed | SaveResult::Uncertain => {
            let text = message.strip_prefix("Save failed: ").unwrap_or(message);
            let text = text.strip_suffix(" Use Save As (F4).").unwrap_or(text);
            // What a dialog says besides, for one tab.
            let text = text
                .split_once(" Your edits are still in this Tab.")
                .map_or(text, |(text, _)| text);
            if text.ends_with(" is gone from the disk.") {
                return Some("gone from disk".into());
            }
            // That of the new file which was to take the place of this one.
            let text = text
                .split_once(" at path \"")
                .map_or(text, |(text, _)| text);
            text.trim_end_matches('.').to_owned()
        }
    })
}

/// The same for kept edits to a file that is another one now.
fn found_meanwhile(warning: &Warning, there: &str) -> String {
    match &warning.found {
        Found::File { .. } => format!("changed {there}"),
        Found::Gone => format!("gone from {}", there.trim_start_matches("on ")),
        Found::NotAFile => "not a regular file any more".into(),
        Found::Elsewhere => "its link leads elsewhere now".into(),
        Found::Unreadable(reason) => {
            format!("could not be read: {}", safe(reason.trim_end_matches('.')))
        }
    }
}

impl SaveAll {
    fn new(session: Option<Id>, first: Option<TabId>) -> Self {
        Self {
            session,
            first,
            done: HashSet::new(),
            now: None,
            saved: HashSet::new(),
            left: Vec::new(),
            unread: HashSet::new(),
            guard: None,
            is_for_guard: false,
            takes_kept: false,
            is_stopping: false,
            started: Instant::now(),
            crowded: None,
            tells_that_it_waits: false,
        }
    }
}

impl Coordinator {
    /// Whether `tab` has a file with changes that are not in it.
    fn is_unsaved_file(&self, tab: &Tab) -> bool {
        let Some(state) = self.state_of(tab) else {
            return false;
        };
        state.screen.path.is_some()
            && state.live.is_none()
            && state.capability == crate::search::Capability::Editable
            && (state.screen.modified || state.uncertain.is_some() || self.queued_for(tab.id))
    }

    /// Whether `tab` has kept edits that are not in its text because nobody has
    /// loaded it yet.
    fn has_kept_file(&self, tab: &Tab) -> bool {
        let state = self.state_of(tab);
        state.is_some_and(|state| state.screen.document.is_none() && state.live.is_none())
            && tab.shared.as_ref().is_some_and(|shared| shared.is_kept())
    }

    /// The tabs that `run` still has to save, in display order.
    fn unsaved_of<'a>(&'a self, run: &'a SaveAll) -> impl Iterator<Item = &'a Tab> {
        self.tabs.iter().filter(|tab| self.is_ahead_in(run, tab))
    }

    /// Whether `run` still has to save `tab`, and its turn has not come.
    fn is_ahead_in(&self, run: &SaveAll, tab: &Tab) -> bool {
        tab.scope == run.session
            && !run.done.contains(&tab.id)
            && (self.is_unsaved_file(tab)
                || self.is_getting_a_file(tab.id)
                || run.takes_kept && self.has_kept_file(tab))
    }

    /// Whether a Save All has still to save `tab`, or is at it. That can be so without an
    /// unsaved text: restored edits are loaded only when the tab has its turn. A Save All
    /// that waits for its server does not count, since that can take for ever.
    pub(super) fn is_to_be_saved(&self, tab: &Tab) -> bool {
        self.save_all.iter().any(|run| {
            let has_turn = |turn: &Turn| turn.tab == tab.id && !self.turn_is_over(turn);
            !run.is_stopping
                && (self.is_ahead_in(run, tab) || run.now.as_ref().is_some_and(has_turn))
                && self.awaited_by(run).is_none()
        })
    }

    /// Whether a Save All waits until everything is replaced.
    pub(super) fn awaits_replacement(&self) -> bool {
        self.search.is_replacing() && self.save_all.iter().any(|run| !run.is_stopping)
    }

    /// How many tabs `run` still has to save, with the one whose turn it is.
    fn ahead_of(&self, run: &SaveAll) -> usize {
        let now = run.now.as_ref().map(|turn| turn.tab);
        let others = self.unsaved_of(run).filter(|tab| Some(tab.id) != now);
        others.count() + usize::from(now.is_some())
    }

    /// Tabs with a text that has no name. The user has to say where it goes.
    fn unnamed_in(&self, session: Option<Id>) -> Vec<NotSaved> {
        let is_unnamed = |tab: &&Tab| {
            let Some(state) = self.state_of(tab) else {
                return false;
            };
            // ede stores such a text every few seconds, and the tab has no mark then.
            let stored = tab.shared.as_ref().and_then(|shared| shared.scratch_len());
            let is_scratch = stored.is_some() || state.scratch.is_some();
            let len = state.info.as_ref().map(|info| info.len);
            let has_text = len.or(stored).is_some_and(|len| len > 0);
            state.screen.path.is_none()
                && state.live.is_none()
                && (state.screen.modified || is_scratch && has_text)
                && !self.queued_for(tab.id)
                && !self.saving_for(tab.id)
        };
        let tabs = self.tabs.iter().filter(|tab| tab.scope == session);
        tabs.filter(is_unnamed)
            .map(|tab| NotSaved {
                tab: tab.id,
                label: tab.label.clone(),
                folder: None,
                reason: "no file name yet".into(),
            })
            .collect()
    }

    /// The name of a session of this window.
    fn session_label(&self, session: Option<Id>) -> String {
        let shown = self.session_row().filter(|row| Some(row.id) == session);
        if let Some(row) = shown {
            return row.label;
        }
        let named = self.shared.as_ref().zip(session).and_then(|(shared, id)| {
            let session = shared.profile().call(move |registry| registry.session(id));
            session.ok()
        });
        // Without a profile there is one set of tabs.
        named.map_or_else(|| "this Session".into(), |session| session.label())
    }

    /// Save every tab of the session on screen that has unsaved changes. When that
    /// is under way, those that had their turn get another one.
    pub(super) fn save_all(&mut self) {
        let session = self.session_scope();
        let shown = self.tab.screen.tab;
        let mut runs = self.save_all.iter_mut();
        if let Some(run) = runs.find(|run| run.session == session) {
            run.done.clear();
            // They get no other turn.
            let unread = &run.unread;
            run.left.retain(|left| unread.contains(&left.tab));
            run.first = shown;
            run.is_stopping = false;
            run.is_for_guard = false;
            run.takes_kept = true;
        } else {
            let mut run = SaveAll::new(session, shown);
            run.takes_kept = true;
            self.save_all.push(run);
        }
    }

    /// Let the Save All of the session on screen end after the save that runs.
    /// One that waits for a server goes on, as a single save does.
    pub(super) fn stop_save_all(&mut self) {
        let session = self.session_scope();
        let mut runs = self.save_all.iter();
        if let Some(place) = runs.position(|run| run.session == session)
            && self.awaited_by(&self.save_all[place]).is_none()
        {
            self.save_all[place].is_stopping = true;
        }
    }

    /// The answer Save All to the question about a tab: save the unsaved files of
    /// its session, but not those that the user has decided on before.
    pub(super) fn save_all_for_guard(&mut self, after: After) -> Result<(), Error> {
        let sequence = self.active_sequence;
        let target = after.target().or(self.tab.screen.tab);
        let Some((id, session)) = target
            .and_then(|id| self.tabs.with_id(id))
            .map(|tab| (tab.id, tab.scope))
        else {
            // There is nothing to save any more.
            self.event(Event::Proceed(sequence, after));
            return Ok(());
        };
        self.waiting_guard = None;
        let decided = self.decided_for(after);
        let mut runs = self.save_all.iter();
        let place = runs.position(|run| run.session == session);
        let place = place.unwrap_or_else(|| {
            let mut run = SaveAll::new(session, Some(id));
            run.is_for_guard = true;
            self.save_all.push(run);
            self.save_all.len() - 1
        });
        let run = &mut self.save_all[place];
        // What was typed since the turn of a tab is to be saved now.
        run.done = decided;
        run.left.clear();
        run.first = Some(id);
        run.is_stopping = false;
        run.guard = Some((after, sequence));
        Ok(())
    }

    /// The tabs that the user has decided on in this quit or close.
    fn decided_for(&self, after: After) -> HashSet<TabId> {
        match after {
            After::Quit | After::QuitTab(_) => self.quit_decided.clone(),
            After::CloseSession(_) => self.approved_in_close(),
            After::Close(_) => HashSet::new(),
        }
    }

    /// A quit or close asks about its first tab.
    pub(super) fn begin_questions(&mut self, after: After) {
        match after {
            After::Quit => self.quit_buttons = Buttons::default(),
            After::CloseSession(_) if self.approved_in_close().is_empty() => {
                self.close_buttons = Buttons::default();
            }
            _ => {}
        }
    }

    /// Tell how many files the question that comes next could settle at once.
    pub(super) fn offer_all(&mut self, after: After, sequence: u64) {
        if let Some(unsaved) = self.unsaved_beside(after) {
            self.event(Event::Unsaved(sequence, after, unsaved));
        }
    }

    fn unsaved_beside(&mut self, after: After) -> Option<Unsaved> {
        let id = after.target().or(self.tab.screen.tab)?;
        let decided = self.decided_for(after);
        let mut buttons = match after {
            After::Close(_) => return None,
            After::Quit | After::QuitTab(_) => self.quit_buttons,
            After::CloseSession(_) => self.close_buttons,
        };
        let tab = self.tabs.with_id(id)?;
        let is_undecided = |tab: &&Tab| !decided.contains(&tab.id) && self.is_unsaved_file(tab);
        let mut in_session = HashMap::new();
        for other in self.tabs.iter().filter(is_undecided) {
            if after.quits() || other.scope == tab.scope {
                *in_session.entry(other.scope).or_insert(0) += 1;
                let server = other.server.as_ref();
                buttons.to_keep |= after.quits() && server.is_some();
                buttons.from_cancel |= !server.is_some_and(|server| self.is_away(server));
            }
        }
        buttons.for_all |= in_session.values().any(|files| *files > 1);
        let files = in_session.get(&tab.scope).copied();
        let files = files.filter(|_| self.is_unsaved_file(tab)).unwrap_or(0);
        let label = self.session_label(tab.scope);
        if after.quits() {
            self.quit_buttons = buttons;
        } else {
            self.close_buttons = buttons;
        }
        // Most questions are about one file here, and need nothing of this.
        (buttons.for_all || buttons.to_keep).then_some(Unsaved {
            files,
            label,
            buttons,
        })
    }

    /// The user has given up the text of tab `id`, or has it kept: no Save All
    /// writes it.
    pub(super) fn leave_out_of_save_all(&mut self, id: TabId) {
        for run in &mut self.save_all {
            run.done.insert(id);
            run.left.retain(|left| left.tab != id);
            if let Some(turn) = run.now.as_mut().filter(|turn| turn.tab == id) {
                turn.is_given_up = true;
            }
        }
    }

    /// The user has given up the text of tab `id`. When a Save All was to save it, the
    /// tab says so: the user can still go back to it.
    pub(super) fn give_up_in_save_all(&mut self, id: TabId) {
        // The one whose save is in the queue already has been told of.
        let is_next = |run: &SaveAll| {
            let turn = run.now.as_ref().filter(|turn| turn.tab == id);
            turn.is_some_and(|turn| !turn.is_queued && !self.turn_is_over(turn))
        };
        let mut runs = self.save_all.iter();
        let is_awaited =
            runs.any(|run| is_next(run) || self.unsaved_of(run).any(|tab| tab.id == id));
        self.leave_out_of_save_all(id);
        let label = self.tabs.with_id(id).map(|tab| tab.label.clone());
        if let Some(label) = label.filter(|_| is_awaited)
            && let Some(state) = self.state_mut(id)
        {
            let text = format!("Save of {} was given up", safe(&label));
            state.screen.report_news(text);
        }
    }

    /// These quits or closes are over: no Save All goes on with them. One that their
    /// question has started ends.
    pub(super) fn drop_save_all_guards(&mut self, is_over: impl Fn(After) -> bool) {
        for run in &mut self.save_all {
            let guard = run.guard.take_if(|(after, _)| is_over(*after));
            if guard.is_some() && run.is_for_guard {
                run.is_stopping = true;
            }
        }
    }

    /// ede is about to end: no tab gets a turn any more. What is not saved by now has
    /// been decided on, or is in the profile.
    pub(super) fn end_save_all(&mut self) {
        for run in &mut self.save_all {
            run.is_stopping = true;
        }
    }

    /// The session is closed, and nothing of it is left to save.
    pub(super) fn end_save_all_in(&mut self, session: Id) {
        self.save_all.retain(|run| run.session != Some(session));
    }

    /// Whether a Save All of `session` is under way that is not waiting for a
    /// server. The session can not be closed then.
    pub(super) fn is_saving_all_in(&self, session: Id) -> bool {
        let mut runs = self.save_all.iter();
        runs.any(|run| run.session == Some(session) && self.awaited_by(run).is_none())
    }

    /// Have the question about tab `id` wait for the Save All that runs in its
    /// session. Returns whether there is one.
    pub(super) fn waits_for_save_all(&mut self, after: After, id: TabId, sequence: u64) -> bool {
        if matches!(after, After::Close(_)) {
            return false;
        }
        let Some(session) = self.tabs.with_id(id).map(|tab| tab.scope) else {
            return false;
        };
        // Also when this tab had its turn: what is left is listed at the end.
        let covers = |run: &SaveAll| {
            run.session == session
                && !run.is_stopping
                && self.awaited_by(run).is_none()
                // One that is about to end has nothing more to settle for the user.
                && !(self.is_between_turns(run) && self.unsaved_of(run).next().is_none())
        };
        let Some(place) = self.save_all.iter().position(covers) else {
            return false;
        };
        self.save_all[place].guard = Some((after, sequence));
        true
    }

    /// Whether nothing of `turn` is left to do. A save that waited for its tab before, or
    /// that the user has asked for since, can still be in the queue.
    fn turn_is_over(&self, turn: &Turn) -> bool {
        let has_ended = match &turn.ended {
            Some(None) => turn.is_queued,
            Some(Some(_)) => true,
            None => false,
        };
        (turn.is_given_up || has_ended) && !(turn.is_queued && self.queued_for(turn.tab))
    }

    /// Whether the next tab of `run` only has to be picked, if there is one.
    fn is_between_turns(&self, run: &SaveAll) -> bool {
        run.now.as_ref().is_none_or(|turn| self.turn_is_over(turn))
    }

    /// The server that `run` waits for, which can take for ever.
    fn awaited_by(&self, run: &SaveAll) -> Option<Arc<Server>> {
        let Some(turn) = run.now.as_ref().filter(|turn| !self.turn_is_over(turn)) else {
            // The next tab will wait for it.
            let next = self.unsaved_of(run).next()?;
            let is_away = |server: &Arc<Server>| self.is_away(server);
            return next.server.clone().filter(is_away);
        };
        let server = self.tabs.with_id(turn.tab)?.server.clone()?;
        let waits = self.waits_for_server(turn.tab)
            || self.is_keeping(turn.tab)
            // Its save will be queued, and wait.
            || !turn.is_queued && self.is_away(&server);
        waits.then_some(server)
    }

    /// Whether it is the turn of tab `id`.
    pub(super) fn has_save_all_turn(&self, id: TabId) -> bool {
        let mut turns = self.save_all.iter().filter_map(|run| run.now.as_ref());
        turns.any(|turn| turn.tab == id)
    }

    /// A save of tab `id` has ended. Returns whether a Save All tells the user of
    /// it when it is through.
    pub(super) fn note_for_save_all(
        &mut self,
        id: TabId,
        result: &SaveResult,
        message: &str,
    ) -> bool {
        let server = self.tabs.with_id(id).and_then(|tab| tab.server.clone());
        let server = server.as_deref().map(|server| server.name.as_str());
        let mut is_told = false;
        for turn in self.save_all.iter_mut().filter_map(|run| run.now.as_mut()) {
            // Nobody hears from the run of a text that was given up or is kept.
            if turn.tab == id && !turn.is_given_up {
                turn.ended = Some(reason(result, message, server));
                is_told = true;
            }
        }
        // A question that waits for this save has to hear of it now.
        is_told
            && self
                .waiting_guard
                .as_ref()
                .is_none_or(|guard| !guard.is_for(id))
    }

    /// How far the Save All is that the user waits for: that of the question, or
    /// else that of the session on screen.
    pub(super) fn save_all_progress(&self) -> Option<SaveAllProgress> {
        let session = self.session_scope();
        let mut runs = self.save_all.iter();
        let run = runs.find(|run| run.guard.is_some());
        let run = run.or_else(|| self.save_all.iter().find(|run| run.session == session))?;
        let awaited = self.awaited_by(run);
        if run.guard.is_none() && awaited.is_none() && run.started.elapsed() < TELL_AFTER {
            return None;
        }
        Some(SaveAllProgress {
            saved: run.saved.len(),
            total: run.saved.len() + run.left.len() + self.ahead_of(run),
            waits_for: awaited.map(|server| server.name.as_str().into()),
        })
    }

    /// Whether some Save All has something to do now.
    pub(super) fn is_saving_all(&self) -> bool {
        let mut runs = self.save_all.iter();
        runs.any(|run| self.is_between_turns(run) || self.awaited_by(run).is_none())
    }

    /// Go on with every Save All. Returns whether anything changed.
    pub(super) fn poll_save_all(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        let mut place = 0;
        while place < self.save_all.len() {
            match self.go_on_saving(place)? {
                Step::End => {
                    let run = self.save_all.remove(place);
                    self.report_save_all(run)?;
                    changed = true;
                    continue;
                }
                Step::Next => changed = true,
                Step::Wait => {}
            }
            changed |= self.let_go_of_save_all(place)?;
            place += 1;
        }
        Ok(changed)
    }

    fn go_on_saving(&mut self, place: usize) -> Result<Step, Error> {
        if let Some(turn) = &self.save_all[place].now {
            let id = turn.tab;
            let outcome = match self.go_on_with_turn(place, id) {
                Ok(Some(outcome)) => outcome,
                Ok(None) => {
                    let run = &self.save_all[place];
                    // The save that waits for the server is one like any other now.
                    let ends = run.is_stopping && self.awaited_by(run).is_some();
                    return Ok(if ends { Step::End } else { Step::Wait });
                }
                Err(Error::Closed) => return Err(Error::Closed),
                Err(error) => Outcome::Left(error.to_string().trim_end_matches('.').to_owned()),
            };
            let label = self.tabs.with_id(id).map(|tab| tab.label.clone());
            let run = &mut self.save_all[place];
            run.now = None;
            if matches!(outcome, Outcome::Unread(_)) {
                run.unread.insert(id);
            }
            match (outcome, label) {
                (Outcome::Saved, _) => {
                    run.saved.insert(id);
                    // It can have been left in an earlier turn.
                    run.unread.remove(&id);
                    run.left.retain(|left| left.tab != id);
                }
                (Outcome::Left(reason) | Outcome::Unread(reason), Some(label)) => {
                    // It can have been saved in an earlier turn.
                    run.saved.remove(&id);
                    run.left.push(NotSaved {
                        tab: id,
                        label,
                        folder: None,
                        reason,
                    });
                }
                (Outcome::Nothing | Outcome::Left(_) | Outcome::Unread(_), _) => {}
            }
            return Ok(Step::Next);
        }
        let run = &self.save_all[place];
        if run.is_stopping {
            return Ok(Step::End);
        }
        // It would miss what is replaced after a tab had its turn.
        if self.search.is_replacing() {
            return Ok(Step::Wait);
        }
        // Whether these edits are kept or are to be saved is known soon.
        if self.keeping.is_some() {
            return Ok(Step::Wait);
        }
        let Some(next) = self.next_of(run) else {
            return Ok(Step::End);
        };
        if !self.has_room_for(place, next) {
            return Ok(Step::Wait);
        }
        let run = &mut self.save_all[place];
        run.done.insert(next);
        run.now = Some(Turn {
            tab: next,
            loads: false,
            is_queued: false,
            ended: None,
            is_given_up: false,
        });
        Ok(Step::Next)
    }

    /// The tab that comes next in `run`.
    fn next_of(&self, run: &SaveAll) -> Option<TabId> {
        let mut next = None;
        for tab in self.unsaved_of(run) {
            if Some(tab.id) == run.first {
                return run.first;
            }
            next = next.or(Some(tab.id));
        }
        next
    }

    /// Whether tab `id` can be woken now. The tabs that had their turn go to sleep
    /// first.
    fn has_room_for(&mut self, place: usize, id: TabId) -> bool {
        let is_crowded = |this: &Self| this.awake.len() >= this.awake_limit + WOKEN;
        if !self.awake_tabs().any(|tab| tab == id) && is_crowded(self) {
            self.rest_due = None;
            self.rest_unused();
            let since = self.save_all[place].crowded;
            let since = since.unwrap_or_else(Instant::now);
            if is_crowded(self) && since.elapsed() < SLEEP_WAIT {
                self.save_all[place].crowded = Some(since);
                return false;
            }
        }
        self.save_all[place].crowded = None;
        true
    }

    /// Have tab `id` saved, whose turn it is. Nothing as long as that goes on.
    fn go_on_with_turn(&mut self, place: usize, id: TabId) -> Result<Option<Outcome>, Error> {
        let Some(tab) = self.tabs.with_id(id) else {
            return Ok(Some(Outcome::Nothing));
        };
        let is_unsaved = self.is_unsaved_file(tab) || self.is_getting_a_file(id);
        let is_kept = self.has_kept_file(tab);
        let is_there = tab.scope == self.save_all[place].session;
        let (is_saving, is_waiting) = (self.saving_for(id), self.queued_for(id));
        let is_keeping = self.is_keeping(id);
        let is_copying = self.is_copying(id);
        let run = &mut self.save_all[place];
        let Some(turn) = &mut run.now else {
            return Ok(Some(Outcome::Nothing));
        };
        if is_saving || is_keeping || turn.is_queued && is_waiting {
            return Ok(None);
        }
        if turn.is_given_up {
            return Ok(Some(Outcome::Nothing));
        }
        if run.is_stopping && !turn.is_queued {
            // It had no turn after all.
            run.done.remove(&id);
            return Ok(Some(Outcome::Nothing));
        }
        if is_copying {
            return Ok(None);
        }
        match turn.ended.take() {
            Some(Some(reason)) => return Ok(Some(Outcome::Left(reason))),
            // What was typed since is not part of it.
            Some(None) if turn.is_queued || !is_unsaved => return Ok(Some(Outcome::Saved)),
            None if turn.is_queued && is_unsaved => {
                return Ok(Some(Outcome::Left("the save did not start".into())));
            }
            None if turn.is_queued => return Ok(Some(Outcome::Nothing)),
            Some(None) | None => {}
        }
        if !is_there {
            return Ok(Some(Outcome::Nothing));
        }
        if is_unsaved {
            turn.is_queued = true;
            self.queue_save(id, None)?;
            return Ok(None);
        }
        if !turn.loads {
            if !is_kept {
                return Ok(Some(Outcome::Nothing));
            }
            // Its kept edits are in its text once it has loaded.
            turn.loads = true;
            self.need(id)?;
            return Ok(None);
        }
        if self.settling(id) {
            return Ok(None);
        }
        let state = self.state(id);
        let is_damaged = state.is_some_and(|state| state.unreadable_kept.is_some());
        let reason = if is_damaged {
            "its kept edits could not be read".into()
        } else if is_kept {
            let message = state.map(|state| state.screen.message.clone());
            message.unwrap_or_default().trim_end_matches('.').to_owned()
        } else {
            return Ok(Some(Outcome::Nothing));
        };
        Ok(Some(Outcome::Unread(reason)))
    }

    /// Nobody waits for a server that is away in order to quit or to close a
    /// session: the user decides anew, and this Save All goes on by itself.
    /// Returns whether anything changed.
    fn let_go_of_save_all(&mut self, place: usize) -> Result<bool, Error> {
        let run = &self.save_all[place];
        let waits = self.awaited_by(run).is_some();
        let changed = run.tells_that_it_waits != waits;
        let run = &mut self.save_all[place];
        run.tells_that_it_waits = waits;
        if !waits {
            return Ok(changed);
        }
        let Some((after, sequence)) = run.guard.take() else {
            return Ok(changed);
        };
        run.is_for_guard = false;
        if matches!(after, After::CloseSession(_)) {
            self.event(Event::GuardSaveStopped(sequence));
        } else {
            self.check_guard(after, sequence)?;
        }
        Ok(true)
    }

    /// A Save All is through: go on with the question that waits for it, or tell
    /// what came of it.
    fn report_save_all(&mut self, mut run: SaveAll) -> Result<(), Error> {
        // In display order. The user can have closed or saved some of them meanwhile.
        let mut left: HashMap<_, _> = run.left.drain(..).map(|left| (left.tab, left)).collect();
        let is_left = |tab: &Tab| {
            let is_unread = run.unread.contains(&tab.id);
            // After a Save As that failed there is no file.
            let has_no_file = || self.tab_path(tab.id).is_none();
            is_unread || self.is_unsaved_file(tab) || self.has_kept_file(tab) || has_no_file()
        };
        let tabs = self.tabs.iter();
        let tabs = tabs.filter_map(|tab| left.remove(&tab.id).filter(|_| is_left(tab)));
        run.left = tabs.collect();
        if let Some((after, sequence)) = run.guard
            && run.left.is_empty()
        {
            return self.check_guard(after, sequence);
        }
        let mut tabs = self.tabs.iter().filter(|tab| tab.scope == run.session);
        let server = tabs.find_map(|tab| tab.server.as_ref());
        let server = server.map(|server| server.name.clone());
        let stopped = run.is_stopping.then(|| self.ahead_of(&run));
        // Quit keeps such a text, and a close has asked about it before.
        let is_command = run.guard.is_none() && !run.is_for_guard;
        let unnamed = if is_command {
            let listed: HashSet<_> = run.left.iter().map(|left| left.tab).collect();
            let mut unnamed = self.unnamed_in(run.session);
            unnamed.retain(|row| !listed.contains(&row.tab));
            unnamed
        } else {
            Vec::new()
        };
        let mut report = SaveAllReport {
            session: run.session,
            label: self.session_label(run.session),
            server,
            saved: run.saved.len(),
            left: run.left,
            unnamed,
            stopped,
        };
        self.tell_apart([&mut report.left, &mut report.unnamed]);
        let sequence = run.guard.map(|(_, sequence)| sequence);
        self.event(Event::SavedAll(sequence, Arc::new(report)));
        Ok(())
    }

    /// Name the folder of files whose names are the same.
    fn tell_apart(&self, lists: [&mut Vec<NotSaved>; 2]) {
        let mut labels: HashMap<_, usize> = HashMap::new();
        for row in lists.iter().flat_map(|list| list.iter()) {
            *labels.entry(row.label.clone()).or_insert(0) += 1;
        }
        let mut alike: HashMap<_, Vec<_>> = HashMap::new();
        for row in lists.into_iter().flatten() {
            let path = self.tab_path(row.tab);
            let path = path.filter(|_| labels[&row.label] > 1);
            if let Some(folder) = path.as_deref().and_then(Path::parent) {
                let name = folder.file_name().unwrap_or(folder.as_os_str());
                let alike = alike.entry((row.label.clone(), name.to_owned()));
                alike.or_default().push((folder.to_owned(), row));
            }
        }
        for ((_, name), group) in alike {
            let (folders, rows): (Vec<_>, Vec<_>) = group.into_iter().unzip();
            let names = if rows.len() > 1 {
                names_apart(&folders)
            } else {
                vec![name.display().to_string()]
            };
            for (row, name) in rows.into_iter().zip(names) {
                row.folder = Some(name);
            }
        }
    }

    /// The answer Keep All to the question about a tab whose server is not
    /// connected: keep its edits, and those of the other files of its session when
    /// their turn comes.
    pub(super) fn keep_all_edits(&mut self, after: After) -> Result<(), Error> {
        let id = after.target().or(self.tab.screen.tab);
        let tab = id.and_then(|id| self.tabs.with_id(id));
        self.keep_all = tab.map(|tab| tab.scope);
        self.keep_edits(after, self.active_sequence)
    }

    fn is_away(&self, server: &Arc<Server>) -> bool {
        let state = self.servers.state(server);
        !matches!(state, crate::ssh::connections::State::LoggedIn(..))
    }

    /// Whether the user has already said that the edits of tab `id` are to be kept.
    /// With its server connected, or after one could not be kept, they decide anew.
    pub(super) fn is_to_be_kept(&mut self, after: After, id: TabId) -> bool {
        let quits = after.quits();
        let is_away = |server: Arc<Server>| self.is_away(&server);
        let tab = self.tabs.with_id(id);
        let is_meant = tab.is_some_and(|tab| {
            quits && self.keep_all == Some(tab.scope) && self.is_unsaved_file(tab)
        }) && self.file_server(id).is_some_and(is_away);
        if !is_meant {
            self.keep_all = None;
        }
        is_meant
    }
}

/// How one look at a Save All has ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    /// It goes on when something else has.
    Wait,
    Next,
    End,
}

/// What came of the turn of a tab.
enum Outcome {
    Saved,
    /// There was nothing to save after all.
    Nothing,
    /// It still has unsaved changes, for this reason.
    Left(String),
    /// Its kept edits could not be read.
    Unread(String),
}

#[cfg(test)]
pub(super) mod tests;
