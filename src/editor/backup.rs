//! Backing up the unsaved edits of files while ede runs, for the case that it
//! ends without asking about them.
//!
//! The texts are in the working files of the documents already. What is written
//! here is the [list](crate::recovery::catalog::backup) that says where in them. The
//! owner of the documents tells which of them have unsaved edits
//! ([`Request::Unsaved`]), and this compares that with what the list has: again and
//! again, so that nobody who changes a document has to think of it. A thread of its
//! own waits for the disk, in rounds of a few tabs, so typing never does.
//!
//! What the user decides is written at once and by the editor itself, before
//! anything else follows from it ([`Coordinator::end_backups`]).

use super::{
    kept::OwnKept,
    session::{Tab, TabState},
    *,
};
use crate::{
    document::{Backup, Folder, OpenLeft, Unsaved, is_short_of_files},
    recovery::{
        Id,
        catalog::{
            Binding, NamedVersion, SavedView, TabKind,
            backup::{Entry, List, Note, Numbered},
            registry::KeptId,
        },
    },
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    io,
    sync::mpsc::Sender,
    time::{SystemTime, UNIX_EPOCH},
};

/// How many tabs a round has. The text of a save waits for one round at most.
const ROUND: usize = 64;

/// What the list says about the tabs of this window, and what it is about to say.
#[derive(Default)]
pub(super) struct Backups {
    /// By the row of the tab, as the list has it. A tab that comes back after it was
    /// closed has the same row.
    rows: HashMap<Id, Backed>,
    /// Notes for the next round, about edits that have ended or that the row of
    /// their tab has.
    notes: Vec<Numbered>,
    /// Tabs with unsaved edits that the list does not have yet.
    queue: VecDeque<TabId>,
    /// Whether a round for these is under way.
    is_busy: bool,
    /// When to compare again.
    due: Option<Instant>,
    /// Quit has asked everything, so nothing is written any more.
    is_over: bool,
}

/// What the newest note about a tab says.
struct Backed {
    /// The number of that note.
    number: u64,
    state: State,
    /// Whether the disk has it.
    is_there: bool,
    /// Why it did not work the last time, as the user was told.
    failure: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum State {
    /// These edits to the file with this path, with the kept edits that are part of
    /// them.
    Edits(Box<(Unsaved, PathBuf, Vec<KeptId>)>),
    /// The text of these kept edits.
    Same(KeptId),
    /// None, and these kept edits have ended with them.
    Ended(Vec<KeptId>),
    /// Something failed, so the list can say anything that it said before.
    Unknown,
}

/// The list, and the thread that waits for the disk to have it.
pub(super) struct Writer {
    list: Arc<List>,
    /// `None` when it ends.
    rounds: Option<Sender<Round>>,
    done: Receiver<Done>,
    thread: Option<JoinHandle<()>>,
}

struct Round {
    notes: Vec<Numbered>,
    /// Something waits until this is dropped, whatever comes of the round.
    gate: Option<Sender<Infallible>>,
    /// It is one of those that follow each other.
    is_next: bool,
}

struct Done {
    /// By row the number of the note, and what went wrong.
    results: Vec<(Id, u64, Result<(), String>)>,
    is_next: bool,
}

impl Writer {
    pub(super) fn new(list: Arc<List>) -> io::Result<Self> {
        let (rounds, waiting) = mpsc::channel::<Round>();
        let (results, done) = mpsc::channel();
        let of_thread = list.clone();
        let thread = thread::Builder::new()
            .name("ede-backup".into())
            .spawn(move || {
                for round in waiting {
                    if results.send(write(&of_thread, round)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            list,
            rounds: Some(rounds),
            done,
            thread: Some(thread),
        })
    }

    pub(super) fn list(&self) -> &Arc<List> {
        &self.list
    }

    /// Have the disk get what is in the round. `false` when nobody will, because
    /// the thread has failed.
    fn send(&self, round: Round) -> Result<(), Round> {
        match &self.rounds {
            Some(rounds) => rounds.send(round).map_err(|failed| failed.0),
            None => Err(round),
        }
    }
}

impl Drop for Writer {
    /// Wait until all is written.
    fn drop(&mut self) {
        self.rounds = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Have the disk get the working files, and then the notes about them.
fn write(list: &List, round: Round) -> Done {
    let Round {
        notes,
        gate,
        is_next,
    } = round;
    let folders = notes.iter().filter_map(|note| note.folder.clone());
    let folders: Vec<Arc<Folder>> = folders.collect();
    let mut synced = list.sync(&folders).into_iter();
    let mut results = Vec::new();
    let mut good = Vec::new();
    for note in notes {
        match note.folder.as_ref().and_then(|_| synced.next()?.err()) {
            Some(error) => results.push((note.note.tab(), note.number, Err(error.to_string()))),
            None => good.push(note),
        }
    }
    let of_good: Vec<_> = good
        .iter()
        .map(|note| (note.note.tab(), note.number))
        .collect();
    let written = match good.is_empty() {
        true => Ok(()),
        false => list.add(good).map_err(|error| error.to_string()),
    };
    let of_good = of_good.into_iter();
    results.extend(of_good.map(|(row, number)| (row, number, written.clone())));
    drop(gate);
    Done { results, is_next }
}

impl Backups {
    /// Compare as soon as possible.
    pub(super) fn hurry(&mut self) {
        self.due = None;
    }

    /// The note about a tab has this number and is on its way.
    fn note(&mut self, row: Id, number: u64, state: State) {
        let failure = self.rows.remove(&row).map(|backed| backed.failure);
        let backed = Backed {
            number,
            state,
            is_there: false,
            failure: failure.unwrap_or_default(),
        };
        self.rows.insert(row, backed);
    }

    /// Nobody knows what the list has about this tab. Whether that is new to the
    /// user.
    fn fail(&mut self, row: Id, reason: &str) -> bool {
        let backed = self.rows.entry(row).or_insert(Backed {
            number: 0,
            state: State::Unknown,
            is_there: false,
            failure: String::new(),
        });
        backed.state = State::Unknown;
        backed.is_there = false;
        let is_new = backed.failure != reason;
        backed.failure = reason.to_owned();
        is_new
    }

    /// Whether the disk has all that was compared.
    #[cfg(test)]
    pub(super) fn is_settled(&self) -> bool {
        self.queue.is_empty()
            && self.notes.is_empty()
            && !self.is_busy
            && self.rows.values().all(|backed| backed.is_there)
    }

    /// Nobody knows what the list has about this tab, or it has to say something else
    /// now. No failure of before counts.
    fn doubt(&mut self, row: Id) {
        let backed = Backed {
            number: 0,
            state: State::Unknown,
            is_there: false,
            failure: String::new(),
        };
        self.rows.insert(row, backed);
    }

    fn state(&self, row: Id) -> Option<&State> {
        self.rows.get(&row).map(|backed| &backed.state)
    }

    /// Whether the disk has that these kept edits are part of the text of the tab.
    fn covers(&self, row: Id, kept: &[KeptId]) -> bool {
        self.rows.get(&row).is_some_and(|backed| {
            let State::Edits(edits) = &backed.state else {
                return false;
            };
            backed.is_there && kept.iter().all(|kept| edits.2.contains(kept))
        })
    }
}

/// The unsaved edits of a tab whose document is lost.
pub(super) struct Left {
    pub(super) place: Place,
    /// The user has changed the text since, and that could not be backed up any more.
    pub(super) is_older: bool,
}

/// Where they are.
pub(super) enum Place {
    /// On the row of the tab: they are its kept edits, as they came back.
    Row,
    /// In the list, with these kept edits as part of them.
    List(Vec<KeptId>),
}

fn failure_text(reason: &str) -> String {
    format!("Unsaved edits are not backed up: {reason}")
}

impl Coordinator {
    fn backup_list(&self) -> Option<Arc<List>> {
        Some(self.shared.as_ref()?.backup.list().clone())
    }

    /// Bring the list to what the documents have.
    pub(super) fn poll_backups(&mut self) -> Result<bool, Error> {
        let mut changed = self.take_backed_up();
        let Some(shared) = &self.shared else {
            return Ok(changed);
        };
        let interval = shared.backup_interval();
        if self.backups.is_over || self.backups.is_busy {
            return Ok(changed);
        }
        if self.backups.queue.is_empty() && self.backups.notes.is_empty() {
            let now = Instant::now();
            if self.backups.due.is_some_and(|due| now < due) {
                return Ok(changed);
            }
            self.backups.due = Some(now + interval);
            self.compare_backups()?;
        }
        changed |= self.next_round()?;
        Ok(changed)
    }

    /// Back up all that is unsaved, in files and scratches, and wait for that. ede
    /// ends without having asked the user. What does not work is not tried again.
    pub(super) fn last_backup(&mut self) {
        self.last_rounds();
        // What the round before had was read earlier.
        self.backups.hurry();
        self.last_rounds();
        self.last_checkpoints();
    }

    /// The tabs that are waiting, or all when none is and it is time to compare.
    fn last_rounds(&mut self) {
        while !self.stop.load(Ordering::Acquire) && self.poll_backups().is_ok() {
            let backups = &self.backups;
            let is_idle = !backups.is_busy && backups.queue.is_empty() && backups.notes.is_empty();
            if is_idle {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Take note of what the thread has done.
    fn take_backed_up(&mut self) -> bool {
        let mut changed = false;
        while let Some(shared) = &self.shared
            && let Ok(done) = shared.backup.done.try_recv()
        {
            self.backups.is_busy &= !done.is_next;
            for (row, number, result) in done.results {
                changed |= self.backed_up(row, number, result);
            }
        }
        changed
    }

    /// Have the thread write this. Whether the user was told that it can not.
    fn send_round(&mut self, round: Round) -> bool {
        let Some(shared) = &self.shared else {
            return false;
        };
        let is_next = round.is_next;
        let Err(round) = shared.backup.send(round) else {
            self.backups.is_busy |= is_next;
            return false;
        };
        let mut changed = false;
        let failed = "ede can not write them any more";
        for note in round.notes {
            changed |= self.backed_up(note.note.tab(), note.number, Err(failed.into()));
        }
        changed
    }

    fn backed_up(&mut self, row: Id, number: u64, result: Result<(), String>) -> bool {
        let Some(backed) = self.backups.rows.get_mut(&row) else {
            return false;
        };
        // Something newer has been written since, or is about to be.
        if backed.number != number || backed.state == State::Unknown {
            return false;
        }
        let has_edits = matches!(backed.state, State::Edits(_));
        match result {
            Ok(()) => {
                backed.is_there = true;
                self.forget_backup_failure(row)
            }
            Err(reason) if has_edits => self.backup_failed(row, &reason),
            // Nothing is unsaved that is not backed up. It is noted again later.
            Err(_) => {
                backed.state = State::Unknown;
                self.forget_backup_failure(row)
            }
        }
    }

    fn of_row(&mut self, row: Id) -> Option<&mut TabState> {
        let has_row = |tab: &Tab| tab.shared.as_ref().is_some_and(|tab| tab.row().id == row);
        let id = self.tabs.iter().find(|tab| has_row(tab))?.id;
        self.state_mut(id)
    }

    /// The edits of this tab could not be backed up. ede tries again.
    fn backup_failed(&mut self, row: Id, reason: &str) -> bool {
        if !self.backups.fail(row, reason) {
            return false;
        }
        if let Some(state) = self.of_row(row) {
            state.screen.report_news(failure_text(reason));
        }
        true
    }

    /// The edits are backed up again, or need not be.
    fn forget_backup_failure(&mut self, row: Id) -> bool {
        let backed = self.backups.rows.get_mut(&row);
        let failure = backed.map(|backed| std::mem::take(&mut backed.failure));
        let Some(failure) = failure.filter(|failure| !failure.is_empty()) else {
            return false;
        };
        if let Some(state) = self.of_row(row)
            && state.screen.message == failure_text(&failure)
        {
            state.screen.report_routine(READY);
        }
        true
    }

    /// What Tab details say when the edits of tab `id` are not backed up.
    pub(super) fn backup_warning(&self, id: &Tab) -> Option<String> {
        let row = id.shared.as_ref()?.row().id;
        let failure = &self.backups.rows.get(&row)?.failure;
        (!failure.is_empty()).then(|| failure_text(failure))
    }

    /// Which row the tab has, when it is a file.
    pub(super) fn file_row(&self, id: TabId) -> Option<Id> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        matches!(row.kind, TabKind::Named { .. }).then_some(row.id)
    }

    /// The kept edits that are in the text of this tab, or were.
    fn all_own_kept(&self, id: TabId) -> Vec<KeptId> {
        let state = self.state(id);
        let own = state.into_iter().flat_map(|state| &state.own_kept);
        own.map(|own| own.id).collect()
    }

    /// Those of them that are saved or discarded.
    pub(super) fn ended_kept(&self, id: TabId) -> Vec<KeptId> {
        let state = self.state(id);
        let own = state.into_iter().flat_map(|state| &state.own_kept);
        let ended = own.filter(|own| own.is_over).map(|own| own.id);
        ended.collect()
    }

    /// The kept edits that go when tab `id` is closed: those in its own text, and
    /// those on its row that the user was `asked` about.
    pub(super) fn kept_to_close(&self, id: TabId, asked: Option<KeptId>) -> Vec<KeptId> {
        let mut kept = self.all_own_kept(id);
        kept.extend(asked.filter(|asked| !kept.contains(asked)));
        kept
    }

    /// The kept edits of this tab when its text is exactly theirs.
    fn unchanged_kept(&self, id: TabId, unsaved: &Unsaved) -> Option<KeptId> {
        // The file can have the text of a save already.
        if !unsaved.is_as_kept || unsaved.writing.is_some() {
            return None;
        }
        let mut own = self.state(id)?.own_kept.iter();
        Some(own.find(|own| own.is_whole() && !own.is_over)?.id)
    }

    fn edits(&self, id: TabId, unsaved: Unsaved) -> Option<State> {
        let state = self.state(id)?;
        let path = state.screen.path.clone()?;
        // Kept edits that the user has undone are not in what was typed since. They
        // stay where they are until they are saved or discarded.
        let is_in = |own: &&OwnKept| own.is_over || own.is_in_text(&unsaved);
        let kept = state.own_kept.iter().filter(is_in);
        let kept = kept.map(|own| own.id).collect();
        Some(State::Edits(Box::new((unsaved, path, kept))))
    }

    /// The unsaved edits of tab `id` as the list has them, with their working files.
    /// `None` when these are lost, and an error when they can not be opened for the
    /// moment.
    pub(super) fn backup_of(&self, id: TabId) -> io::Result<Option<(Entry, OpenLeft)>> {
        let Some(shared) = &self.shared else {
            return Ok(None);
        };
        let entry = |row| shared.backup.list().entry(row);
        let Some(entry) = self.file_row(id).and_then(entry) else {
            return Ok(None);
        };
        match entry.texts.open(shared.work()) {
            Ok(texts) => Ok(Some((entry, texts))),
            Err(error) if is_short_of_files(&error) => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// What can be loaded in place of the lost document of tab `id`, which was asleep.
    ///
    /// The document is still there without its files. What the list needs of it is
    /// written once more, because the user can have changed the text after the last
    /// backup.
    pub(super) fn what_is_left(&mut self, id: TabId) -> Option<Left> {
        let row = self.file_row(id)?;
        let document = self.state(id)?.screen.document?;
        let unsaved = match self.call_background(Request::Unsaved) {
            Ok(Response::Unsaved(unsaved)) => unsaved,
            _ => Vec::new(),
        };
        let unsaved = unsaved.into_iter().find(|(of, _)| *of == document);
        let unsaved = unsaved.map(|(_, unsaved)| unsaved);
        let of = |unsaved: &Unsaved| self.unchanged_kept(id, unsaved);
        if unsaved.as_ref().and_then(of).is_some() {
            return Some(Left {
                place: Place::Row,
                is_older: false,
            });
        }
        // Whether the disk has everything of these files does not matter here.
        let now = unsaved.map(Unsaved::on_a_good_disk);
        let now = now.and_then(|unsaved| self.edits(id, unsaved));
        let known = self.backups.rows.get(&row);
        let has_them =
            known.is_some_and(|backed| backed.is_there && Some(&backed.state) == now.as_ref());
        let is_older = !has_them && !self.back_up_asleep(id, row);
        let shared = self.shared.as_ref()?;
        let place = match shared.backup.list().entry(row) {
            Some(entry) => match entry.texts.open(shared.work()) {
                Err(error) if !is_short_of_files(&error) => return None,
                _ => Place::List(entry.kept),
            },
            // No entry was needed before the user went on to change these.
            None => {
                let on_row = self.kept_on_row(id)?;
                let mut own = self.state(id)?.own_kept.iter();
                own.find(|own| own.id == on_row && own.is_whole() && !own.is_over)?;
                Place::Row
            }
        };
        Some(Left { place, is_older })
    }

    /// Back up what the lost document of tab `id` says of its text, if the files are
    /// there that this needs. Otherwise the list keeps what it has.
    fn back_up_asleep(&mut self, id: TabId, row: Id) -> bool {
        // Whatever is on its way for this tab is older.
        self.backups.doubt(row);
        let entries = self.entries_for(&[id]);
        let numbered = entries.ok().and_then(|(mut entries, _)| entries.pop());
        let is_done = numbered.is_some_and(|numbered| {
            let shared = self.shared.as_ref();
            let can_be_read = |entry: &Entry| {
                shared.is_some_and(|shared| entry.texts.open(shared.work()).is_ok())
            };
            matches!(&numbered.note, Note::Entry(entry) if can_be_read(entry))
                && self.write_now(numbered).is_ok()
        });
        if let Some(backed) = self.backups.rows.get_mut(&row) {
            backed.is_there = is_done;
            if !is_done {
                backed.state = State::Unknown;
            }
        }
        is_done
    }

    /// Have the disk get this before anything goes on.
    fn write_now(&self, numbered: Numbered) -> io::Result<()> {
        let list = self.backup_list();
        let list = list.ok_or_else(|| io::Error::other("there is no list"))?;
        let folders: Vec<_> = numbered.folder.clone().into_iter().collect();
        list.sync(&folders)
            .into_iter()
            .collect::<io::Result<()>>()?;
        list.add(vec![numbered])
    }

    /// Look which tabs the list does not have as they are.
    fn compare_backups(&mut self) -> Result<(), Error> {
        let Response::Unsaved(unsaved) = self.call_background(Request::Unsaved)? else {
            return Err(Error::CorruptStorage);
        };
        let mut unsaved: HashMap<DocumentId, Unsaved> = unsaved.into_iter().collect();
        let document = |tab: &Tab| self.state_of(tab)?.screen.document;
        let tabs = self.tabs.iter().map(|tab| (tab.id, document(tab)));
        let tabs: Vec<_> = tabs.collect();
        let mut here = HashSet::new();
        for (id, document) in tabs {
            let Some(row) = self.file_row(id) else {
                continue;
            };
            let unsaved = document.and_then(|document| unsaved.remove(&document));
            here.insert(row);
            if self.state(id).is_some_and(|state| state.is_in_backup) {
                continue;
            }
            let known = self.backups.state(row);
            let Some(unsaved) = unsaved else {
                let has_ended = matches!(known, None | Some(State::Ended(_)));
                if !has_ended {
                    self.note_ended(id, row);
                }
                continue;
            };
            if let Some(kept) = self.unchanged_kept(id, &unsaved) {
                if known != Some(&State::Same(kept)) {
                    self.note_next(row, Note::Same { tab: row, kept }, State::Same(kept));
                }
                continue;
            }
            let is_doubtful = unsaved.is_doubtful;
            if is_doubtful || self.edits(id, unsaved).as_ref() != known {
                self.backups.queue.push_back(id);
            }
        }
        self.end_departed(&here);
        Ok(())
    }

    /// The rows that no tab has any more: another window has closed them, which it
    /// can when nothing was changed here.
    fn end_departed(&mut self, here: &HashSet<Id>) {
        let rows = self.backups.rows.iter();
        let departed = rows.filter(|(row, backed)| {
            !here.contains(row) && !matches!(backed.state, State::Ended(_))
        });
        for tab in departed.map(|(row, _)| *row).collect::<Vec<_>>() {
            let kept = Vec::new();
            self.note_next(tab, Note::Ended { tab, kept }, State::Ended(Vec::new()));
        }
        // The list has all that there is to say about the others.
        let is_done = |backed: &Backed| backed.is_there && matches!(backed.state, State::Ended(_));
        let rows = &mut self.backups.rows;
        rows.retain(|row, backed| here.contains(row) || !is_done(backed));
    }

    /// Have the list say this about a tab in the next round.
    fn note_next(&mut self, row: Id, note: Note, state: State) {
        let Some(list) = self.backup_list() else {
            return;
        };
        let number = list.number();
        self.backups.note(row, number, state);
        self.backups.notes.push(Numbered {
            number,
            note,
            folder: None,
        });
    }

    /// Begin with the next tabs. Whether there is something new to see.
    fn next_round(&mut self) -> Result<bool, Error> {
        let count = self.backups.queue.len().min(ROUND);
        let tabs: Vec<_> = self.backups.queue.drain(..count).collect();
        let mut changed = false;
        let mut failure = None;
        match self.entries_for(&tabs) {
            Ok((entries, is_told)) => {
                self.backups.notes.extend(entries);
                changed |= is_told;
            }
            // The next comparison finds all of them again. It comes in its time: the
            // user is told each time.
            Err(error) => {
                self.backups.queue.clear();
                let interval = self.shared.as_ref().map(|shared| shared.backup_interval());
                self.backups.due = interval.map(|interval| Instant::now() + interval);
                failure = Some(error);
            }
        }
        let notes = std::mem::take(&mut self.backups.notes);
        if !notes.is_empty() {
            changed |= self.send_round(Round {
                notes,
                gate: None,
                is_next: true,
            });
        }
        failure.map_or(Ok(changed), Err)
    }

    /// Where the edits of these tabs are now, for the list. The second value says
    /// whether the user was told that some can not be backed up.
    fn entries_for(&mut self, tabs: &[TabId]) -> Result<(Vec<Numbered>, bool), Error> {
        let documents: Vec<_> = tabs
            .iter()
            .filter_map(|id| {
                let document = self.state(*id)?.screen.document?;
                Some((document, (*id, self.file_row(*id)?)))
            })
            .collect();
        let mut entries = Vec::new();
        let mut changed = false;
        if documents.is_empty() {
            return Ok((entries, changed));
        }
        let wanted = documents.iter().map(|(document, _)| *document).collect();
        let tabs: HashMap<_, _> = documents.into_iter().collect();
        let Response::BackedUp(backups) = self.call_background(Request::BackUp(wanted))? else {
            return Err(Error::CorruptStorage);
        };
        for (document, backup) in backups {
            let Some((id, row)) = tabs.get(&document).copied() else {
                continue;
            };
            match backup {
                Ok(Some(backup)) => match self.entry(id, row, backup) {
                    Ok(entry) => entries.extend(entry),
                    Err(error) => changed |= self.backup_failed(row, &error.to_string()),
                },
                // It has none any more. The next comparison says so.
                Ok(None) => {}
                Err(Error::Cancelled) => self.backups.hurry(),
                Err(error) => changed |= self.backup_failed(row, &error.to_string()),
            }
        }
        Ok((entries, changed))
    }

    /// The note about these edits, unless the list has it already.
    fn entry(&mut self, id: TabId, row: Id, backup: Backup) -> io::Result<Option<Numbered>> {
        let (Some(tab), Some(state)) = (self.tabs.with_id(id), self.edits(id, backup.of)) else {
            return Ok(None);
        };
        if self.backups.state(row) == Some(&state) {
            return Ok(None);
        }
        let (State::Edits(edits), Some(list)) = (&state, self.backup_list()) else {
            return Ok(None);
        };
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let entry = Entry {
            id: Id::fresh()?,
            tab: row,
            session: tab.scope.unwrap_or_default(),
            path: edits.1.clone(),
            server: tab.server.as_deref().cloned(),
            texts: backup.texts,
            noted: backup.noted,
            kept: edits.2.clone(),
            view: self.view_to_back_up(id),
            time: time.map_or(0, |time| time.as_millis() as u64),
        };
        // The owner of the documents has just answered, so this comes after all
        // that was noted before.
        let number = list.number();
        self.backups.note(row, number, state);
        Ok(Some(Numbered {
            number,
            note: Note::Entry(Box::new(entry)),
            folder: Some(backup.folder),
        }))
    }

    /// Where the user is in a tab with unsaved edits. It goes with its text and
    /// not with a version of the file.
    fn view_to_back_up(&self, id: TabId) -> Option<SavedView> {
        let of_text = NamedVersion {
            device: 0,
            inode: 0,
            len: 0,
            modified: (0, 0),
            changed: (0, 0),
        };
        Some(SavedView {
            binding: Binding::Named(of_text),
            view: self.view_of(id)?,
        })
    }

    /// Back tab `id` up at once, as a save of it starts. The save waits until that
    /// is done or has failed.
    pub(super) fn back_up_for_save(&mut self, id: TabId, gate: Sender<Infallible>) {
        if self.backups.is_over {
            return;
        }
        // The save does not depend on it.
        let (notes, _) = self.entries_for(&[id]).unwrap_or_default();
        let known = self
            .file_row(id)
            .and_then(|row| self.backups.rows.get(&row));
        if notes.is_empty() && known.is_none_or(|backed| backed.is_there) {
            return;
        }
        self.send_round(Round {
            notes,
            gate: Some(gate),
            is_next: false,
        });
    }

    /// Tab `id` was saved. If it has no newer edits, its backup ends without waiting for
    /// the next comparison: another program can change the file right away.
    pub(super) fn note_saved(&mut self, id: TabId) {
        let is_unsaved = self
            .state(id)
            .is_none_or(|state| state.screen.modified || state.uncertain.is_some());
        let Some(row) = self.file_row(id) else {
            return;
        };
        let is_backed_up = !matches!(self.backups.state(row), None | Some(State::Ended(_)));
        if is_backed_up && !is_unsaved && !self.backups.is_over {
            self.note_ended(id, row);
        }
    }

    /// The next round says that tab `id` has no unsaved edits any more.
    fn note_ended(&mut self, id: TabId, row: Id) {
        let kept = self.ended_kept(id);
        let note = Note::Ended {
            tab: row,
            kept: kept.clone(),
        };
        self.note_next(row, note, State::Ended(kept));
    }

    /// Back tab `id` up and wait until the disk has it. The kept edits `coming` are
    /// about to be on its row, with this text.
    pub(super) fn back_up_before_keeping(&mut self, id: TabId, coming: KeptId) -> io::Result<()> {
        let (Some(_), Some(row)) = (&self.shared, self.file_row(id)) else {
            return Ok(());
        };
        // It is another entry than the one that there is, as it names the new ones.
        self.backups.doubt(row);
        let entries = self.entries_for(&[id]);
        let (entries, _) = entries.map_err(|error| io::Error::other(error.to_string()))?;
        for mut numbered in entries {
            if let Note::Entry(entry) = &mut numbered.note {
                entry.kept.push(coming);
            }
            if let Err(error) = self.write_now(numbered) {
                self.backup_failed(row, &error.to_string());
            } else if let Some(backed) = self.backups.rows.get_mut(&row) {
                backed.is_there = true;
                if let State::Edits(edits) = &mut backed.state {
                    edits.2.push(coming);
                }
            }
        }
        match self.backups.rows.get(&row) {
            Some(failed) if failed.state == State::Unknown && !failed.failure.is_empty() => {
                Err(io::Error::other(failure_text(&failed.failure)))
            }
            _ => Ok(()),
        }
    }

    /// Note that these tabs have no unsaved edits any more, because the user has
    /// decided that or saved them, and which kept edits have ended with them. The
    /// disk has that afterwards.
    pub(super) fn end_backups(&mut self, ended: Vec<(TabId, Vec<KeptId>)>) -> io::Result<()> {
        let Some(list) = self.backup_list() else {
            return Ok(());
        };
        let mut notes = Vec::new();
        for (id, kept) in ended {
            let Some(row) = self.file_row(id) else {
                continue;
            };
            let is_said = match self.backups.rows.get(&row) {
                None => kept.is_empty(),
                Some(backed) => match &backed.state {
                    State::Ended(before) => {
                        backed.is_there && kept.iter().all(|kept| before.contains(kept))
                    }
                    _ => false,
                },
            };
            if is_said {
                continue;
            }
            let number = list.number();
            self.backups.note(row, number, State::Ended(kept.clone()));
            notes.push(Numbered {
                number,
                note: Note::Ended { tab: row, kept },
                folder: None,
            });
        }
        if notes.is_empty() {
            return Ok(());
        }
        let rows: Vec<_> = notes.iter().map(|note| note.note.tab()).collect();
        let result = list.add(notes);
        for row in rows {
            let Some(backed) = self.backups.rows.get_mut(&row) else {
                continue;
            };
            if result.is_ok() {
                backed.is_there = true;
                self.forget_backup_failure(row);
            } else {
                backed.state = State::Unknown;
            }
        }
        result
    }

    /// Quit has asked everything: note that all unsaved edits have ended. `false`
    /// when that could not be written.
    pub(super) fn end_all_backups(&mut self) -> bool {
        let Some(list) = self.backup_list() else {
            return true;
        };
        let ended = self.tabs.iter().filter_map(|tab| {
            let ended = self.ended_kept(tab.id);
            (!ended.is_empty()).then_some((self.file_row(tab.id)?, ended))
        });
        let ended = ended.collect();
        self.backups.is_over = true;
        // Nothing of what waits is written any more. When Quit is given up after all,
        // everything is compared anew.
        self.backups.queue.clear();
        self.backups.notes.clear();
        list.end_all(ended).is_ok()
    }

    /// No list is left, and with ede its working files go. That voids the list, too,
    /// when it can not be removed.
    pub(super) fn remove_backups(&mut self) {
        if let Some(list) = self.backup_list() {
            let _ = list.remove();
        }
    }

    /// Quit was given up after all, so edits can be unsaved again.
    pub(super) fn go_on_after_quit(&mut self) {
        if self.backups.is_over
            && let Some(list) = self.backup_list()
        {
            list.go_on();
            self.backups.is_over = false;
            let rows = self.backups.rows.values_mut();
            rows.for_each(|backed| backed.state = State::Unknown);
            self.backups.hurry();
        }
    }

    /// These tabs stay after all, although [`Self::end_backups`] was called for them.
    pub(super) fn go_on_backing_up(&mut self, tabs: impl IntoIterator<Item = TabId>) {
        for id in tabs {
            let row = self.file_row(id);
            if let Some(backed) = row.and_then(|row| self.backups.rows.get_mut(&row)) {
                backed.state = State::Unknown;
            }
        }
        self.backups.hurry();
    }

    /// Whether the kept edits `ended` of tab `id` may be taken off its row now. `false`
    /// while the backup of newer edits is still to come.
    pub(super) fn may_leave_row(&mut self, id: TabId, ended: &[KeptId]) -> io::Result<bool> {
        // Quit has noted for all tabs what has ended.
        if self.shared.is_none() || self.backups.is_over {
            return Ok(true);
        }
        let is_unsaved = self
            .state(id)
            .is_some_and(|state| state.screen.modified || state.uncertain.is_some());
        if !is_unsaved {
            let ended = vec![(id, ended.to_vec())];
            return self.end_backups(ended).map(|()| true);
        }
        // The user has typed since. That is what the list has to say, together with
        // the kept edits that are part of it.
        let row = self.file_row(id);
        if row.is_none_or(|row| self.backups.covers(row, ended)) {
            return Ok(true);
        }
        // One that has failed is tried again when its time comes.
        let backed = row.and_then(|row| self.backups.rows.get(&row));
        if backed.is_none_or(|backed| backed.failure.is_empty()) {
            self.backups.hurry();
        }
        Ok(false)
    }
}

#[cfg(test)]
pub(in crate::editor) mod tests;
