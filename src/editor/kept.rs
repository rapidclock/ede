//! Edits to files on servers that stay when ede is quit.
//!
//! At Quit a server can be away, so that a file there can not be saved. The user
//! can then have the edits kept: [`Coordinator::keep_edits`] stores them in the
//! profile, on the row of the tab (see [`Kept`](crate::recovery::catalog::Kept)).
//! When the tab is loaded the next time, it gets them back
//! ([`Coordinator::kept_or_fetched`]), and when the file has changed meanwhile, a
//! save asks before it replaces that ([`Coordinator::overwrite`]).
//!
//! The row has them until they are saved or discarded by a window that has them
//! in its own text ([`TabState::own_kept`]).

use super::{session::TabState, *};
use crate::{
    document::{Found, KeptTexts, OpenKept, Restored, There, Unsaved, Warning},
    recovery::{
        catalog::{
            KeptIn, TabKind,
            registry::{KeptCheckpoint, KeptId, TabAuthority, TabChange},
        },
        profile::transact_tab_made,
    },
    text::safe,
    ui::fit_cells,
};
use std::{io, time::UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

/// How long to wait before kept edits that are over are taken off their row again.
const RETRY: Duration = Duration::from_secs(1);
/// The same while they only wait for the backup of newer edits.
const SOON: Duration = Duration::from_millis(20);

/// Edits on their way into the profile. When they are there, the quit goes on.
/// Dropping it cancels the work.
pub(super) struct Keeping {
    after: After,
    sequence: u64,
    tab: TabId,
    /// The text that is kept.
    text: (DocumentId, document::Revision),
    /// The saves of the tab that waited for its server. The kept edits take their
    /// place, and until those are there they are held back.
    waited: Vec<session::SaveIntent>,
    cancel: Cancellation,
    worker: Option<JoinHandle<io::Result<KeptCheckpoint>>>,
}

/// Kept edits that this window has in its own text.
pub(super) struct OwnKept {
    pub(super) id: KeptId,
    /// The text of those that this window has stored, or tried to. A save of an
    /// older one does not end them.
    text: Option<(DocumentId, document::Revision)>,
    /// They are saved or discarded, and the row may still have them.
    pub(super) is_over: bool,
    /// They were in the text when the user was last asked about it. What a discard ends
    /// is no more than that.
    pub(super) is_asked: bool,
    pub(super) part: Part,
}

/// How kept edits are part of the text of a tab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Part {
    /// The tab got them back when it was loaded. The document knows whether its text is
    /// exactly theirs, or whether the user has undone them.
    CameBack,
    /// This window has stored them.
    Stored,
    /// The tab was opened again from its backup, which has them and more.
    InBackup,
    /// It was, and the user had undone them before. What is decided about the text counts
    /// for them too.
    Undone,
}

impl OwnKept {
    /// The same when the text of the tab is opened again from its backup, which names
    /// the kept edits `named` as part of it. It is another document then.
    pub(super) fn in_backup(self, named: &[KeptId]) -> Self {
        let part = match self.is_over || named.contains(&self.id) {
            true => Part::InBackup,
            false => Part::Undone,
        };
        Self {
            text: None,
            part,
            ..self
        }
    }

    /// Whether the text of the tab can be exactly theirs.
    pub(super) fn is_whole(&self) -> bool {
        self.part == Part::CameBack
    }

    /// Whether they are in the text that is described there.
    pub(super) fn is_in_text(&self, unsaved: &Unsaved) -> bool {
        match self.part {
            Part::CameBack | Part::InBackup => !unsaved.is_without_kept,
            Part::Stored => true,
            Part::Undone => false,
        }
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What a tab does whose row has other kept edits.
enum Following {
    /// Something is under way in it. It is looked at again then.
    Waits,
    /// Changes were made in it here, or it has what the row has.
    Stays,
    Reloads,
}

/// What the tab says when it has its kept edits back, or not. Those to a file on
/// this computer, which has no `server`, were never kept by the user. They come from
/// an ede that ended without a Quit.
pub(super) fn restored_message(outcome: &Restored, name: &str, server: Option<&str>) -> String {
    let Some(server) = server else {
        return recovered_message(outcome, name);
    };
    let done = format!("Restored your kept edits to {name}");
    match outcome {
        Restored::Unchanged => done,
        Restored::AlreadyThere => format!("{name} on {server} already has your kept edits"),
        Restored::Changed => format!(
            "{done}. The file changed on {server} meanwhile, Save asks before it replaces it."
        ),
        Restored::Gone => {
            format!("{done}. The file is gone from {server}, Save As writes it again.")
        }
        Restored::Unclear(reason) => format!(
            "{done}. The file on {server} could not be compared ({}), so Save will not replace it.",
            safe(reason.trim_end_matches('.'))
        ),
        Restored::Damaged => {
            format!("The kept edits to {name} could not be read and were left in the profile")
        }
    }
}

/// The first sentence of that when the edits are back.
pub(super) fn restored_alone(name: &str, server: Option<&Server>) -> String {
    let server = server.map(|server| safe(&server.name));
    restored_message(&Restored::Unchanged, name, server.as_deref())
}

fn recovered_message(outcome: &Restored, name: &str) -> String {
    let done = format!("Restored your unsaved edits to {name}");
    match outcome {
        Restored::Unchanged => done,
        Restored::AlreadyThere => format!("Your edits to {name} are already saved"),
        Restored::Changed => {
            format!("{done}. The file changed on disk meanwhile, so Save will not write over it.")
        }
        Restored::Gone => format!("{done}. The file is gone, Save As writes it again."),
        Restored::Unclear(reason) => format!(
            "{done}. The file could not be compared ({}), so Save will not write over it.",
            safe(reason.trim_end_matches('.'))
        ),
        Restored::Damaged => {
            format!("The unsaved edits to {name} could not be read and were left in the profile")
        }
    }
}

/// What a save of kept edits to a file that has changed since tells the user,
/// line by line. Only a file that is there can be overwritten.
pub(crate) fn warning_lines(warning: &Warning, name: &str, server: &str) -> Vec<String> {
    let first = match &warning.found {
        Found::File { .. } if warning.again => format!("{name} changed again on {server}."),
        Found::File { .. } => format!("{name} changed on {server} while your edits were kept."),
        Found::Gone => format!("{name} is gone from {server}."),
        Found::NotAFile => format!("{name} on {server} is not a regular file any more."),
        Found::Elsewhere => format!("The link {name} on {server} leads elsewhere now."),
        Found::Unreadable(reason) => format!(
            "{name} on {server} could not be read: {}.",
            safe(reason.trim_end_matches('.'))
        ),
    };
    let Found::File { len, modified } = warning.found else {
        let rest =
            format!("Your edits are still in this Tab. Save As writes them to a file on {server}.");
        return vec![first, rest];
    };
    let now = format!("On {server} now: {}", now(len, modified));
    let rest = "Your edits are still in this Tab. Overwrite puts your text over the file. The \
                change made meanwhile is lost.";
    vec![first, now, rest.into()]
}

/// The same where the whole of it has no room. There is none when the file can not
/// be overwritten.
#[derive(Clone, Debug)]
pub(crate) struct ShortWarning {
    name: String,
    server: String,
    /// The size and time of the file.
    now: String,
}

impl ShortWarning {
    pub(crate) fn new(warning: &Warning, name: &str, server: &str) -> Option<Self> {
        let Found::File { len, modified } = warning.found else {
            return None;
        };
        Some(Self {
            name: name.to_owned(),
            server: server.to_owned(),
            now: now(len, modified),
        })
    }

    /// The text for rows of `cells`. Its first sentence has one of them, for which
    /// long names are cut.
    pub(crate) fn text(&self, cells: u16) -> String {
        let room = cells.saturating_sub(" changed on .".len() as u16);
        let name = self.name.width().min(11) as u16;
        let server = fit_cells(&self.server, room.saturating_sub(name));
        let name = fit_cells(&self.name, room.saturating_sub(server.width() as u16));
        let now = &self.now;
        format!("{name} changed on {server}.\nOverwrite loses that change.\nNow: {now}")
    }
}

/// `1,204 bytes, changed 2026-12-24 11:02.`
fn now(len: u64, modified: i64) -> String {
    let unit = if len == 1 { "byte" } else { "bytes" };
    let mut now = format!("{} {unit}", with_commas(len));
    if let Ok(modified) = u64::try_from(modified) {
        let time = UNIX_EPOCH + Duration::from_secs(modified);
        now += &format!(", changed {}", crate::clock::date_minute(time));
    }
    now + "."
}

/// `1,204`
fn with_commas(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at != 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// What opens a file that came from its server.
pub(super) fn fetched(there: There) -> Result<Request, Error> {
    match there {
        There::File(file) => Ok(Request::OpenFetched(file)),
        There::Gone => Err(io::Error::from(io::ErrorKind::NotFound).into()),
        There::Unclear(reason) => Err(Error::Server(reason)),
    }
}

impl TabState {
    /// The tab gets another text. Kept edits that are saved or discarded are still to
    /// be taken off its row.
    pub(super) fn forget_own_kept(&mut self) {
        self.own_kept.retain(|own| own.is_over);
        self.unreadable_kept = None;
    }
}

impl Coordinator {
    /// Whether the row of tab `id` has kept edits that this window has not got in
    /// its own text.
    pub(super) fn has_other_kept(&self, id: TabId) -> bool {
        self.kept_on_row(id).is_some_and(|kept| {
            let state = self.state(id);
            state.is_none_or(|state| state.own_kept.iter().all(|own| own.id != kept))
        })
    }

    /// The user is asked about the text of tab `id`. Edits of another window that the tab
    /// gets while the question is open, or before it is closed, are not meant by the
    /// answer.
    pub(super) fn note_question(&mut self, id: TabId) {
        let own = self.state_mut(id).map(|state| &mut state.own_kept);
        for own in own.into_iter().flatten() {
            own.is_asked = true;
        }
    }

    /// Whether these kept edits of tab `id` are saved or discarded, and their row
    /// has them only because it could not be written yet.
    pub(super) fn is_over(&self, id: TabId, kept: KeptId) -> bool {
        self.state(id).is_some_and(|state| {
            let mut own = state.own_kept.iter();
            own.any(|own| own.id == kept && own.is_over)
        })
    }

    /// Which kept edits the row of tab `id` has.
    pub(super) fn kept_on_row(&self, id: TabId) -> Option<KeptId> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        Some(row.kind.kept()?.id())
    }

    /// Whether closing tab `id` would discard kept edits that the user was not
    /// asked about.
    pub(super) fn would_lose_kept(&self, id: TabId, has_discarded: bool) -> bool {
        let is_decided = |own: &OwnKept| own.is_over || has_discarded && own.is_asked;
        self.kept_on_row(id).is_some_and(|kept| {
            let mut own = self.state(id).into_iter().flat_map(|state| &state.own_kept);
            !own.any(|own| own.id == kept && is_decided(own))
        })
    }

    /// The user wants the edits of a tab kept, whose server is not connected, and
    /// then goes on quitting.
    pub(super) fn keep_edits(&mut self, after: After, sequence: u64) -> Result<(), Error> {
        let Some(id) = after.target().or(self.tab.screen.tab) else {
            self.event(Event::Proceed(sequence, after));
            return Ok(());
        };
        if self.state(id).is_none() {
            self.event(Event::Proceed(sequence, after));
            return Ok(());
        }
        // A save on a connection that has ended ends, too. Only then it is clear
        // which text the server can have.
        if self.saving_for(id) {
            self.wait_to_keep(after, id, sequence);
            return Ok(());
        }
        self.start_keeping(after, id, sequence);
        Ok(())
    }

    pub(super) fn start_keeping(&mut self, after: After, id: TabId, sequence: u64) {
        self.stop_keeping();
        match self.store_edits(after, id, sequence) {
            Ok(mut keeping) => {
                keeping.waited = self.take_waiting_saves(id);
                self.keeping = Some(keeping);
            }
            Err(error) => {
                self.not_kept(after, sequence, &error.to_string());
            }
        }
    }

    /// Ask again, with this reason. Nobody is to keep the edits of further files
    /// without a question then.
    fn not_kept(&mut self, after: After, sequence: u64, reason: &str) {
        self.keep_all = None;
        self.offer_all(after, sequence);
        self.event(Event::NotKept(sequence, after, reason.to_owned()));
    }

    /// Whether the edits of tab `id` are being stored.
    pub(super) fn is_keeping(&self, id: TabId) -> bool {
        let keeping = self.keeping.as_ref();
        keeping.is_some_and(|keeping| keeping.tab == id)
    }

    /// The edits are not to be kept after all. What waited for the server waits
    /// again.
    pub(super) fn stop_keeping(&mut self) {
        if let Some(mut keeping) = self.keeping.take() {
            self.go_on_waiting(std::mem::take(&mut keeping.waited));
        }
    }

    fn go_on_waiting(&mut self, saves: Vec<session::SaveIntent>) {
        if !saves.is_empty() {
            self.saves.extend(saves);
            self.save_retry = Some(Instant::now());
        }
    }

    /// Write the texts of tab `id` on a thread of its own.
    fn store_edits(&mut self, after: After, id: TabId, sequence: u64) -> Result<Keeping, Error> {
        let document = self.state(id).and_then(|state| state.screen.document);
        let document = document.ok_or_else(|| self.opened_again(id))?;
        self.need_newest(id)?;
        if self.state(id).and_then(|state| state.screen.document) != Some(document) {
            return Err(self.opened_again(id));
        }
        let request = Request::KeptEdits {
            document,
            cut: self.cut_off_text(id),
        };
        let Response::KeptEdits(edits) = self.call(request)? else {
            return Err(Error::CorruptStorage);
        };
        let text = (document, edits.text.revision());
        let writer = self.shared.as_ref().ok_or(Error::Closed)?;
        let writer = writer.profile().objects.clone();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        let thread = thread::Builder::new().name("ede-keep".into());
        let worker = thread.spawn(move || writer.prepare_kept(*edits, &token))?;
        Ok(Keeping {
            after,
            sequence,
            tab: id,
            text,
            waited: Vec::new(),
            cancel,
            worker: Some(worker),
        })
    }

    /// Put texts that are stored on their row, and go on with the quit.
    pub(super) fn poll_keeping(&mut self) -> bool {
        self.poll_ending_kept();
        let is_done = |keeping: &mut Keeping| {
            let worker = keeping.worker.as_ref();
            worker.is_none_or(JoinHandle::is_finished)
        };
        let Some(mut keeping) = self.keeping.take_if(is_done) else {
            return false;
        };
        let stored = keeping.worker.take().map(JoinHandle::join);
        let stored = stored.unwrap_or_else(|| Err(Box::new("no worker")));
        let stored = stored.unwrap_or_else(|_| Err(io::Error::other("the worker stopped")));
        let id = keeping.tab;
        let result = stored.and_then(|edits| self.publish_kept(id, edits, keeping.text));
        let (after, sequence) = (keeping.after, keeping.sequence);
        let waited = std::mem::take(&mut keeping.waited);
        match result {
            Ok(()) => {
                if !waited.is_empty()
                    && let Some(tab) = self.tabs.with_id(id)
                {
                    let text = format!("Your edits to {} are kept. Save to write them.", tab.label);
                    if let Some(state) = self.state_mut(id) {
                        state.screen.report_news(text);
                    }
                }
                self.leave_out_of_save_all(id);
                self.quit_decided.insert(id);
                self.event(Event::Proceed(sequence, after));
            }
            Err(error) => {
                self.go_on_waiting(waited);
                self.not_kept(after, sequence, &error.to_string());
            }
        }
        true
    }

    /// This revision of the document of tab `id` is saved, and with it the kept
    /// edits that are in it. A save that was cut off can have written an older text
    /// than the kept one.
    pub(super) fn end_saved_kept(
        &mut self,
        id: TabId,
        saved: DocumentId,
        revision: Option<document::Revision>,
    ) {
        let is_modified = self.state(id).is_some_and(|state| state.screen.modified);
        self.end_kept_that(id, |own| {
            let is_newer = own.text.is_some_and(|(document, kept)| {
                document == saved && revision.is_some_and(|revision| revision.0 < kept.0)
            });
            !(is_modified && is_newer)
        });
    }

    fn publish_kept(
        &mut self,
        id: TabId,
        edits: KeptCheckpoint,
        text: (DocumentId, document::Revision),
    ) -> io::Result<()> {
        let closed = || io::Error::other("the tab is closed");
        let at = self.kept_authority(id).ok_or_else(closed)?;
        let state = self.state(id).ok_or_else(closed)?;
        let own = state.own_kept.iter().map(|own| own.id);
        let own = own.chain(state.unreadable_kept).collect();
        let kept = edits.id();
        // After a crash between the two, the edits are not to come back twice.
        self.back_up_before_keeping(id, kept)?;
        let profile = self.shared.as_ref().ok_or_else(closed)?.profile();
        let change = TabChange::Keep {
            at,
            edits: Box::new(edits),
            own,
        };
        let made = profile.call(move |registry| transact_tab_made(registry, change));
        // After an error the row can have them nevertheless.
        if let Some(state) = self.state_mut(id) {
            if made.is_ok() {
                state.own_kept.clear();
                state.unreadable_kept = None;
            }
            state.own_kept.push(OwnKept {
                id: kept,
                text: Some(text),
                is_over: false,
                is_asked: false,
                part: Part::Stored,
            });
        }
        // A look that is under way can be older than this.
        if let Some(shared) = &mut self.shared {
            shared.refresh_after_publication();
        }
        let (row, unconfirmed) = made?;
        self.adopt_row(id, row);
        // A save that had been cut off can have written just this text by now. With
        // the mark the server has another one, whatever the user has undone.
        if self.state(id).is_some_and(|state| {
            let is_marked = |info: &DocumentInfo| info.changed_meanwhile;
            !state.screen.modified && !state.info.as_ref().is_some_and(is_marked)
        }) {
            self.end_kept(id);
        }
        // A crash of the computer could undo that. To quit now would leave them
        // nowhere else.
        unconfirmed.map_or(Ok(()), Err)
    }

    fn kept_authority(&self, id: TabId) -> Option<TabAuthority> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        matches!(row.kind, TabKind::Named { .. }).then(|| TabAuthority::from(row))
    }

    /// The edits that this window has in the text of tab `id` are saved or
    /// discarded, so the profile lets go of them.
    pub(super) fn end_kept(&mut self, id: TabId) {
        self.end_kept_that(id, |_| true);
    }

    fn end_kept_that(&mut self, id: TabId, is_over: impl Fn(&OwnKept) -> bool) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        for own in &mut state.own_kept {
            own.is_over |= is_over(own);
        }
        if state.own_kept.iter().any(|own| own.is_over) {
            self.ending_kept.push((id, Instant::now()));
            self.poll_ending_kept();
        }
    }

    /// Take kept edits that are over off their rows, and try again later when
    /// that is not possible.
    fn poll_ending_kept(&mut self) {
        let now = Instant::now();
        let mut later = Vec::new();
        for (id, due) in std::mem::take(&mut self.ending_kept) {
            if due > now {
                later.push((id, due));
                continue;
            }
            match self.try_end_kept(id) {
                Ok(true) => {}
                Ok(false) => later.push((id, now + SOON)),
                Err(error) => {
                    later.push((id, now + RETRY));
                    self.say_that_they_stay(id, &error);
                }
            }
        }
        self.ending_kept = later;
    }

    /// Kept edits come back after the next start although they are over, unless
    /// the profile can be written before. That is told once for each reason.
    fn say_that_they_stay(&mut self, id: TabId, error: &io::Error) {
        let Some(tab) = self.tabs.with_id(id) else {
            return;
        };
        let text = format!(
            "The old kept edits to {} are still in the profile: {error}. ede tries again.",
            tab.label
        );
        if let Some(state) = self.state_mut(id)
            && state.kept_told != text
        {
            state.screen.report_news(text.clone());
            state.kept_told = text;
        }
    }

    /// Quit has asked everything. Unsaved edits that were not kept are over, and so
    /// are the kept edits in these texts, as far as the user was asked about them. Newer
    /// ones, which another window has left to the tab since, stay on its row.
    ///
    /// The backup list says that first. Should ede end before the rows say it, or
    /// should they not be written, the next start completes them from there.
    pub(super) fn end_edits_at_quit(&mut self) {
        for id in std::mem::take(&mut self.quit_discarded) {
            if let Some(state) = self.state_mut(id) {
                let asked = state.own_kept.iter_mut().filter(|own| own.is_asked);
                asked.for_each(|own| own.is_over = true);
                self.ending_kept.push((id, Instant::now()));
            }
        }
        let is_noted = self.end_all_backups();
        for (_, due) in &mut self.ending_kept {
            *due = Instant::now();
        }
        self.poll_ending_kept();
        if !is_noted || self.ending_kept.is_empty() {
            self.remove_backups();
        }
    }

    /// Whether nothing is left to do for tab `id`. Edits that the user has made
    /// since have to be backed up first.
    fn try_end_kept(&mut self, id: TabId) -> io::Result<bool> {
        let own = self.state(id).into_iter().flat_map(|state| &state.own_kept);
        let ended = own.filter(|own| own.is_over).map(|own| own.id);
        let ended: Vec<_> = ended.collect();
        if ended.is_empty() {
            return Ok(true);
        }
        let Some(at) = self.kept_authority(id) else {
            return Ok(true);
        };
        if !self.may_leave_row(id, &ended)? {
            return Ok(false);
        }
        let Some(shared) = &mut self.shared else {
            return Ok(true);
        };
        let change = TabChange::EndKept { at, ended };
        let change = move |registry: &mut _| transact_tab_made(registry, change);
        let made = shared.profile().call(change);
        // A look that is under way can still have them on the row. The tab would take
        // them for edits that it does not have, and be opened anew for them.
        shared.refresh_after_publication();
        match made {
            Ok((row, _)) => self.adopt_row(id, row),
            // The row has none, or others.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if let Some(state) = self.state_mut(id) {
            state.own_kept.retain(|own| !own.is_over);
            state.kept_told.clear();
        }
        Ok(true)
    }

    /// The file of tab `id` as its row has it.
    fn row_path(&self, id: TabId) -> Option<PathBuf> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        match &row.kind {
            TabKind::Named { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    /// What tab `id` is opened from: its kept edits together with what is `there` on
    /// its server, or its file, which `file` asks for on this computer. The second
    /// value tells which edits.
    pub(super) fn kept_or_file(
        &mut self,
        id: TabId,
        there: Option<There>,
        file: Request,
    ) -> Result<(Request, Option<KeptId>), Error> {
        let is_in_backup = self.state(id).is_some_and(|state| state.is_in_backup);
        if is_in_backup && let Some((entry, texts)) = self.backup_of(id)? {
            let path = self.row_path(id).ok_or(Error::Closed)?;
            let request = Request::OpenKept(Box::new(OpenKept {
                noted: entry.noted_at(&path),
                path,
                texts: Ok(KeptTexts::Left(texts)),
                format: entry.texts.format,
                there,
            }));
            return Ok((request, None));
        }
        if self.kept_to_load(id).is_some() {
            let at = self.kept_authority(id).ok_or(Error::Closed)?;
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            let pinned = shared.profile().call(move |registry| registry.pin_kept(at));
            match pinned {
                Ok(pinned) => {
                    let path = self.row_path(id).ok_or(Error::Closed)?;
                    let kept = pinned.kept.id();
                    let request = Request::OpenKept(Box::new(OpenKept {
                        path,
                        texts: pinned.texts,
                        format: pinned.kept.format,
                        noted: pinned.kept.noted,
                        there,
                    }));
                    return Ok((request, Some(kept)));
                }
                // Another window has just saved or discarded them.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok((there.map_or(Ok(file), fetched)?, None))
    }

    /// Look at the tabs whose rows have other kept edits than before.
    ///
    /// A tab in which nothing was changed here follows its row: it is loaded again,
    /// with the edits from a window that has ended, or without those that another
    /// one has saved or discarded. Otherwise an older text would stay in it and
    /// come back later as a second one.
    pub(super) fn poll_following(&mut self) -> bool {
        let mut changed = false;
        for id in std::mem::take(&mut self.following) {
            match self.follow_kept(id) {
                Following::Waits => {
                    self.following.insert(id);
                }
                Following::Stays => self.tell_without(id, true),
                Following::Reloads => {
                    self.load_anew(id);
                    self.search.invalidate_documents();
                    changed = true;
                }
            }
        }
        changed
    }

    fn follow_kept(&mut self, id: TabId) -> Following {
        if self.settling(id) || self.save_in_progress(id) {
            return Following::Waits;
        }
        let Some(state) = self.state(id) else {
            return Following::Stays;
        };
        let Some(document) = state.screen.document else {
            return Following::Stays;
        };
        if state.pending_edit.is_some()
            || state.input.pending.load(Ordering::Acquire) != 0
            || self.view_cancel.receiving_for(id)
        {
            return Following::Waits;
        }
        let own = state.own_kept.iter().rfind(|own| !own.is_over);
        let own = own.map(|own| (own.id, own.part));
        let is_unsaved = state.screen.modified || state.uncertain.is_some();
        let unreadable = state.unreadable_kept;
        let is_unchanged = match own {
            // The text of its backup is not only theirs.
            Some((_, Part::InBackup | Part::Undone)) => false,
            Some((own, _)) if self.kept_on_row(id) != Some(own) => {
                match self.is_as_kept(document) {
                    Some(is_as_kept) => is_as_kept,
                    None => return Following::Waits,
                }
            }
            Some(_) => false,
            // Those that another window has kept at Quit are not taken unasked.
            None => {
                let there = self.kept_from_crash(id);
                let is_new = |kept| Some(kept) != unreadable && !self.is_over(id, kept);
                !is_unsaved && there.is_some_and(is_new)
            }
        };
        match is_unchanged {
            true => Following::Reloads,
            false => Following::Stays,
        }
    }

    /// The kept edits on the row of tab `id` if they come from an ede that ended
    /// without a Quit.
    fn kept_from_crash(&self, id: TabId) -> Option<KeptId> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        let kept = row.kind.kept()?;
        matches!(kept.texts, KeptIn::Left(_)).then(|| kept.id())
    }

    /// Whether the text of `document` is exactly that of the kept edits it came from.
    /// `None` when that can not be asked at the moment.
    fn is_as_kept(&mut self, document: DocumentId) -> Option<bool> {
        let Ok(Response::Unsaved(unsaved)) = self.call_background(Request::Unsaved) else {
            return None;
        };
        let mut unsaved = unsaved.iter();
        let of_it = unsaved.find(|(id, _)| *id == document);
        Some(of_it.is_some_and(|(_, unsaved)| unsaved.is_as_kept))
    }

    /// Whether tab `id` is to be loaded, or loaded again, and gets kept edits then.
    pub(super) fn awaits_kept(&self, id: TabId) -> bool {
        let tab = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref());
        let is_due = tab.is_some_and(|tab| tab.pending_load);
        let is_new = |state: &TabState| {
            state.reopen.is_none() && (is_due || state.screen.document.is_none())
        };
        let is_in_backup = |state: &TabState| state.is_in_backup;
        self.state(id).is_some_and(is_new)
            && (self.kept_to_load(id).is_some() || self.state(id).is_some_and(is_in_backup))
    }

    /// Whether tab `id` has no text now and gets unsaved edits with it.
    pub(super) fn gets_edits_back(&self, id: TabId) -> bool {
        let state = self.state(id);
        let is_empty = state.is_some_and(|state| state.screen.document.is_none());
        is_empty && self.awaits_kept(id)
    }

    /// The kept edits that belong to the text of tab `id` when its row is loaded.
    fn kept_to_load(&self, id: TabId) -> Option<KeptId> {
        self.kept_on_row(id).filter(|kept| !self.is_over(id, *kept))
    }

    /// Tab `id` is there with its kept edits, or without them.
    pub(super) fn kept_came_back(&mut self, id: TabId, kept: Option<KeptId>, outcome: &Restored) {
        let Some(tab) = self.tabs.with_id(id) else {
            return;
        };
        let server = tab.server.as_ref().map(|server| safe(&server.name));
        let label = tab.label.clone();
        let mut text = restored_message(outcome, &label, server.as_deref());
        // The others that came back with it are named in the same sentence.
        let alone = restored_alone(&label, tab.server.as_deref());
        match text.strip_prefix(&alone).map(str::to_owned) {
            Some(rest) => {
                if let Some(all) = self.restored_with_others(id, &label) {
                    text = all + &rest;
                }
            }
            None => self.tell_without(id, false),
        }
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.loaded_message = Some(text);
        if *outcome == Restored::Damaged {
            state.unreadable_kept = kept;
            return;
        }
        state.own_kept.extend(kept.map(|id| OwnKept {
            id,
            text: None,
            is_over: false,
            is_asked: false,
            part: Part::CameBack,
        }));
        if *outcome == Restored::AlreadyThere {
            self.end_kept(id);
        }
    }
}
