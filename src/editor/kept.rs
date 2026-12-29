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
//! in its own text ([`TabState::restored`]).

use super::{session::TabState, *};
use crate::{
    document::{Found, OpenKept, Restored, There, Warning},
    recovery::{
        catalog::{
            TabKind,
            registry::{KeptCheckpoint, KeptId, TabAuthority, TabChange},
        },
        profile::transact_tab_made,
    },
    text::safe,
};
use std::{io, time::UNIX_EPOCH};

/// Edits on their way into the profile. When they are there, the quit goes on.
/// Dropping it cancels the work.
pub(super) struct Keeping {
    after: After,
    sequence: u64,
    tab: TabId,
    cancel: Cancellation,
    worker: Option<JoinHandle<io::Result<KeptCheckpoint>>>,
}

impl Drop for Keeping {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What the tab says when it has its kept edits back, or not.
pub(super) fn restored_message(outcome: &Restored, name: &str, server: &str) -> String {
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
        let rest = format!(
            "Your edits are still in this tab. Save As writes them to a file on {server}."
        );
        return vec![first, rest];
    };
    let unit = if len == 1 { "byte" } else { "bytes" };
    let mut now = format!("On {server} now: {} {unit}", with_commas(len));
    if let Ok(modified) = u64::try_from(modified) {
        let time = UNIX_EPOCH + Duration::from_secs(modified);
        now += &format!(", changed {}", crate::clock::date_minute(time));
    }
    let rest = "Your edits are still in this tab. Overwrite puts your text over the file. The \
                change made meanwhile is lost.";
    vec![first, now + ".", rest.into()]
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

impl Coordinator {
    /// Whether the row of tab `id` has kept edits that this window has not got in
    /// its own text.
    fn has_other_kept(&self, id: TabId) -> bool {
        let kept = self.kept_on_row(id);
        let state = self.state(id);
        kept.is_some() && state.is_none_or(|state| state.restored != kept)
    }

    /// Which kept edits the row of tab `id` has.
    fn kept_on_row(&self, id: TabId) -> Option<KeptId> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        Some(row.kind.kept()?.id())
    }

    /// Whether closing tab `id` would discard kept edits that the user was not
    /// asked about.
    pub(super) fn would_lose_kept(&self, id: TabId, has_discarded: bool) -> bool {
        let is_over = self.state(id).is_some_and(|state| state.kept_is_over);
        if has_discarded {
            self.has_other_kept(id)
        } else {
            self.kept_on_row(id).is_some() && !is_over
        }
    }

    /// The user wants the edits of a tab kept, whose server is not connected, and
    /// then goes on quitting.
    pub(super) fn keep_edits(&mut self, after: After) -> Result<(), Error> {
        let sequence = self.active_sequence;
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
        match self.spawn_keeping(id) {
            Ok((cancel, worker)) => {
                self.keeping = Some(Keeping {
                    after,
                    sequence,
                    tab: id,
                    cancel,
                    worker: Some(worker),
                });
            }
            Err(error) => self.event(Event::NotKept(sequence, after, error.to_string())),
        }
    }

    /// Write the texts of tab `id` on a thread of its own.
    #[expect(clippy::type_complexity, reason = "taken apart at once")]
    fn spawn_keeping(
        &mut self,
        id: TabId,
    ) -> Result<(Cancellation, JoinHandle<io::Result<KeptCheckpoint>>), Error> {
        let document = self.state(id).and_then(|state| state.screen.document);
        let document = document.ok_or(Error::Busy)?;
        self.need_document(document)?;
        let request = Request::KeptEdits {
            document,
            cut: self.cut_off_text(id),
        };
        let Response::KeptEdits(edits) = self.call(request)? else {
            return Err(Error::CorruptStorage);
        };
        let writer = self.shared.as_ref().ok_or(Error::Closed)?;
        let writer = writer.profile().objects.clone();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        let thread = thread::Builder::new().name("ede-keep".into());
        let worker = thread.spawn(move || writer.prepare_kept(*edits, &token))?;
        Ok((cancel, worker))
    }

    /// Put texts that are stored on their row, and go on with the quit.
    pub(super) fn poll_keeping(&mut self) -> bool {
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
        let result = stored.and_then(|edits| self.publish_kept(keeping.tab, edits));
        let (after, sequence) = (keeping.after, keeping.sequence);
        self.event(match result {
            Ok(()) => Event::Proceed(sequence, after),
            Err(error) => Event::NotKept(sequence, after, error.to_string()),
        });
        true
    }

    fn publish_kept(&mut self, id: TabId, edits: KeptCheckpoint) -> io::Result<()> {
        let closed = || io::Error::other("the tab is closed");
        let at = self.kept_authority(id).ok_or_else(closed)?;
        let restored = self.state(id).ok_or_else(closed)?.restored;
        let profile = self.shared.as_ref().ok_or_else(closed)?.profile();
        let change = TabChange::Keep {
            at,
            edits: Box::new(edits),
            restored,
        };
        let (row, unconfirmed) =
            profile.call(move |registry| transact_tab_made(registry, change))?;
        let kept = row.kind.kept().map(|kept| kept.id());
        self.adopt_row(id, row);
        if let Some(state) = self.state_mut(id) {
            state.restored = kept;
            state.kept_is_over = false;
        }
        // The row has them, but a crash of the computer could undo that. To quit
        // now would leave them nowhere else.
        unconfirmed.map_or(Ok(()), Err)
    }

    fn kept_authority(&self, id: TabId) -> Option<TabAuthority> {
        let row = self.tabs.with_id(id)?.shared.as_ref()?.row();
        matches!(row.kind, TabKind::Named { .. }).then(|| TabAuthority::from(row))
    }

    /// The edits that this window had brought back into tab `id` are saved or
    /// discarded, so the profile lets go of them.
    pub(super) fn end_kept(&mut self, id: TabId) {
        if let Some(state) = self.state_mut(id)
            && state.restored.is_some()
        {
            state.kept_is_over = true;
            self.retry_end_kept(id);
        }
    }

    /// The same, when the row could not be changed before.
    pub(super) fn retry_end_kept(&mut self, id: TabId) {
        let state = self.state(id).filter(|state| state.kept_is_over);
        let Some(ended) = state.and_then(|state| state.restored) else {
            return;
        };
        if self.kept_on_row(id) == Some(ended) {
            let (Some(at), Some(shared)) = (self.kept_authority(id), self.shared.as_ref()) else {
                return;
            };
            let change = TabChange::EndKept { at, ended };
            let result = shared
                .profile()
                .call(move |registry| transact_tab_made(registry, change));
            match result {
                Ok((row, _)) => self.adopt_row(id, row),
                // Another window has ended them, or the tab is elsewhere now. The
                // row that comes tells.
                Err(_) => return,
            }
        }
        if let Some(state) = self.state_mut(id) {
            state.restored = None;
            state.kept_is_over = false;
        }
    }

    /// What tab `id` is opened from: the file that came from its server, or its
    /// kept edits together with that. The second value tells which edits.
    pub(super) fn kept_or_fetched(
        &mut self,
        id: TabId,
        there: There,
    ) -> Result<(Request, Option<KeptId>), Error> {
        if self.awaits_kept(id) {
            let at = self.kept_authority(id).ok_or(Error::Closed)?;
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            let pinned = shared
                .profile()
                .call(move |registry| registry.pin_kept(at));
            match pinned {
                Ok(pinned) => {
                    let row = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref());
                    let path = match row.map(|tab| &tab.row().kind) {
                        Some(TabKind::Named { path, .. }) => path.clone(),
                        _ => return Err(Error::Closed),
                    };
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
        match there {
            There::File(file) => Ok((Request::OpenFetched(file), None)),
            There::Gone => Err(io::Error::from(io::ErrorKind::NotFound).into()),
            There::Unclear(reason) => Err(Error::Server(reason)),
        }
    }

    /// Whether tab `id` gets kept edits when it is loaded.
    pub(super) fn awaits_kept(&self, id: TabId) -> bool {
        let state = self.state(id);
        let is_new = |state: &TabState| state.reopen.is_none() && state.screen.document.is_none();
        state.is_some_and(is_new) && self.kept_on_row(id).is_some()
    }

    /// Tab `id` is there with its kept edits, or without them.
    pub(super) fn kept_came_back(&mut self, id: TabId, kept: Option<KeptId>, outcome: &Restored) {
        let Some(tab) = self.tabs.with_id(id) else {
            return;
        };
        let server = tab.server.as_ref().map(|server| safe(&server.name));
        let text = restored_message(outcome, &tab.label, &server.unwrap_or_default());
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.loaded_message = Some(text);
        if *outcome == Restored::Damaged {
            return;
        }
        state.restored = kept;
        state.kept_is_over = false;
        if *outcome == Restored::AlreadyThere {
            self.end_kept(id);
        }
    }
}
