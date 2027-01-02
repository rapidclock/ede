//! Tabs that are not in use: not loaded yet, or put to sleep.
//!
//! A window can have far more tabs than it has use for at one time. A tab that
//! has not been shown or needed yet is *not loaded*: it has its name, its path
//! and its place, and no document. One that was used and then left alone goes
//! to *sleep*: the files of its document are closed and stay in the window's
//! folder, and the editor keeps little more than its name, its marks and its
//! caret. [`Coordinator::need`] brings either back, and everything that shows
//! a tab or works on its text goes through it.
//!
//! The rule is short: the tabs used last stay awake, as many as
//! [`StorageLimits::awake_tabs`](document::StorageLimits) says, and every
//! other tab that can sleep does. [`Coordinator::must_stay_awake`] has the
//! reasons for which one cannot. "Used" means shown, edited, saved, or read by
//! a command. A search that needs a tab awake only borrows it
//! ([`Coordinator::borrow_tab`]).

use super::{view_file::ViewFile, *};
use crate::editor::backup::{Left, Place};

/// What a tab that rests reserves from
/// [`document::StorageLimits::tab_bytes`], together with six times the length of
/// its path: for its label, its hint, its row, and the copies that the tab, its
/// document and the list of tabs have.
/// The test `an_idle_tab_costs_what_it_reserves` measures it.
pub(in crate::editor) const IDLE_TAB_CHARGE: usize = 5 << 10;

/// How long to wait before looking again at tabs that could not be put to
/// sleep.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// How long to leave a tab alone that the storage worker has refused to put
/// to sleep. The result list of a Replace All can hold every tab it changed
/// for as long as the list is open, and each question takes a millisecond or
/// more, in which the window does nothing else.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// How many tabs at most go to sleep in one turn, for the same reason.
const AT_ONCE: usize = 8;

/// How many tabs more than usual may be awake while a search has some woken or
/// loaded.
const BORROWED: usize = 4;

/// How long a search waits for the tabs that it is done with to fall asleep. A
/// scratch does only once its new text is stored, which can fail again and
/// again, and that must not hold up the search for good.
const BORROW_WAIT: Duration = Duration::from_secs(2);

/// What a search has woken or loaded.
#[derive(Debug, Default)]
pub(in crate::editor) struct Borrowed {
    /// The tab that the search works on, which stays awake.
    now: Option<TabId>,
    /// Since when it has waited for those before it to sleep.
    waiting: Option<Instant>,
}

/// How long showing a tab waits for its file. Nearly every file has loaded by
/// then: no empty tab flashes up first, and what is typed right after goes into
/// the text.
pub(in crate::editor) const LOAD_WAIT: Duration = Duration::from_millis(100);

/// How long to wait before trying again to have the tab on screen, when there
/// was no room for it.
const SHOW_AGAIN: Duration = Duration::from_secs(1);

/// What a tab says that nobody has needed yet.
pub(in crate::editor) const WAITING: &str = "Waiting to load";

/// Whether a tab's content is at hand.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::editor) enum Rest {
    /// Its document is open or being opened, or could not be opened.
    #[default]
    Awake,
    /// Nobody has needed the content yet, or its loading was canceled.
    NotLoaded,
    /// The files of its document are closed. The tab keeps the document's ID
    /// and what the document said of itself last.
    Asleep,
}

impl TabState {
    /// Whether the tab has something that counts as being awake: open working
    /// files, or work that will open them.
    pub(super) fn in_use(&self) -> bool {
        self.rest == Rest::Awake
            && (self.screen.document.is_some() || self.screen.loading || self.live.is_some())
    }

    /// Give up what [`ViewFile`] has now, and what is made again on waking.
    fn fall_asleep(&mut self) {
        self.rest = Rest::Asleep;
        self.single();
        self.preferred_all = Vec::new();
        self.undo_views.clear();
        self.hint = super::super::carets::HintState::default();
        self.syntax_failure = None;
        self.screen.hints = Arc::default();
        self.screen.hint_next = None;
        self.screen.preview = None;
        self.screen.search = Arc::default();
        self.view_retry = None;
        self.refused = None;
        self.forget_observation();
    }
}

impl Coordinator {
    fn entry_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.with_id_mut(id)
    }

    /// What a tab for `path` reserves while it rests.
    pub(in crate::editor) fn idle_charge(path: Option<&Path>) -> usize {
        IDLE_TAB_CHARGE + 6 * path.map_or(0, |path| path.as_os_str().len())
    }

    /// Reserve for tab `id` what a tab in use needs. Nothing changes when
    /// there is no room for it.
    pub(in crate::editor) fn charge_in_use(&mut self, id: TabId) -> Result<(), Error> {
        let path = self
            .state(id)
            .and_then(|state| state.screen.path.as_deref());
        let path = path.map(|path| self.reserve_path(path)).transpose()?;
        let tab = self.entry_mut(id).ok_or(Error::Closed)?;
        tab.charge.grow(TAB_CHARGE)?;
        tab.path_charge = path;
        Ok(())
    }

    /// Tab `id` is not in use, or has another path while it is not: reserve
    /// what it needs while it rests, and give back the rest.
    pub(in crate::editor) fn charge_at_rest(&mut self, id: TabId) {
        let path = self
            .state(id)
            .and_then(|state| state.screen.path.as_deref());
        let charge = Self::idle_charge(path);
        self.awake.retain(|tab| *tab != id);
        if let Some(tab) = self.entry_mut(id) {
            tab.path_charge = None;
            if tab.charge.grow(charge).is_ok() {
                tab.charge.shrink(charge);
            }
        }
    }

    /// Run `attempt`, and once more after putting every tab that can sleep to
    /// sleep when there is no room for it or too many files are open.
    fn with_room<T>(
        &mut self,
        attempt: impl Fn(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        match attempt(self) {
            Err(error) if self.made_room(&error) => attempt(self),
            result => result,
        }
    }

    /// Whether `error` says that memory or files ran out, and a tab was put to
    /// sleep to have some again.
    pub(in crate::editor) fn made_room(&mut self, error: &Error) -> bool {
        let full = match error {
            Error::ResourceLimit(_) => true,
            Error::Io(error) => document::is_short_of_files(error),
            _ => false,
        };
        full && self.put_to_sleep(&self.awake.clone()) != 0
    }

    /// The tabs in use, in display order. Work that comes up again and again
    /// looks at these, and not at every tab that is open.
    pub(in crate::editor) fn tabs_in_use(&self) -> Vec<TabId> {
        let place = |id: &TabId| Some((self.tabs.place(*id)?, *id));
        let mut places: Vec<_> = self.awake.iter().filter_map(place).collect();
        places.sort_unstable_by_key(|(place, _)| *place);
        places.into_iter().map(|(_, id)| id).collect()
    }

    /// Note that tab `id` is used now. Tabs that rest or have failed to open
    /// are not among those that count.
    pub(in crate::editor) fn used(&mut self, id: TabId) {
        if self.awake.last() == Some(&id) || !self.state(id).is_some_and(TabState::in_use) {
            return;
        }
        // What a search or Save All has woken is as if nobody had used it for the
        // longest time, so it is the first to sleep again.
        let is_borrowed = self.borrowed.now == Some(id) || self.has_save_all_turn(id);
        if is_borrowed && self.tab.screen.tab != Some(id) {
            if !self.awake.contains(&id) {
                self.awake.insert(0, id);
            }
            return;
        }
        self.awake.retain(|tab| *tab != id);
        self.awake.push(id);
    }

    /// The tabs that are awake, in no order that matters.
    pub(in crate::editor) fn awake_tabs(&self) -> impl Iterator<Item = TabId> {
        self.awake.iter().copied()
    }

    pub(in crate::editor) fn is_asleep(&self, id: TabId) -> bool {
        self.state(id)
            .is_some_and(|state| state.rest == Rest::Asleep)
    }

    /// Whether a search can have tab `id` woken or loaded now. Otherwise the
    /// tabs that it had before have to fall asleep first.
    pub(in crate::editor) fn may_borrow(&mut self, id: TabId) -> bool {
        // The one before is done with.
        self.borrowed.now = None;
        let rests = self
            .state(id)
            .is_some_and(|state| state.rest != Rest::Awake);
        if !rests || self.awake.len() < self.awake_limit + BORROWED {
            self.borrowed.waiting = None;
            return true;
        }
        if self.borrowed.waiting.is_none() {
            // Once in each wait, so that a disk that fails is not asked without
            // a pause.
            self.hasten_checkpoints();
        }
        let since = *self.borrowed.waiting.get_or_insert_with(Instant::now);
        let room = since.elapsed() > BORROW_WAIT;
        if room {
            self.borrowed.waiting = None;
        } else {
            self.rest_due = None;
        }
        room
    }

    /// Like [`Self::need`], for a search, which has one tab at a time. This is
    /// no use of the tab: it sleeps again soon after the search asks for the
    /// next one, or calls [`Self::give_back_tab`].
    pub(in crate::editor) fn borrow_tab(&mut self, id: TabId) -> Result<(), Error> {
        self.borrowed.now = Some(id);
        if self.state(id).is_none_or(|state| state.rest == Rest::Awake) {
            return Ok(());
        }
        // A search does not wait for a server, which can be away for long.
        self.held_up(id)
            .map_or(Ok(()), |reason| Err(Error::Server(reason)))?;
        self.need(id)
    }

    /// The search is done with the tab that it borrowed last.
    pub(in crate::editor) fn give_back_tab(&mut self) {
        self.borrowed.now = None;
    }

    /// Have the content of tab `id` at hand: wake the tab, or start to load it.
    ///
    /// A tab that is asleep is awake when this returns. One that was not
    /// loaded is `loading` then, like a file that was just opened, and so is one
    /// whose working files are damaged but whose edits are in its backup. Nothing
    /// changes when this fails, except that a tab whose edits are lost
    /// ([`Error::WorkingCopyLost`]) has become a failed tab, and the user was told, and
    /// that one whose newest edits are lost ([`Error::NewestEditsLost`]) is loading.
    pub(in crate::editor) fn need(&mut self, id: TabId) -> Result<(), Error> {
        match self.state(id).map(|state| state.rest) {
            Some(Rest::NotLoaded) => match self.is_unconnected(id) {
                Some(server) => Err(Error::Server(servers::not_connected(&server))),
                None => self.load(id),
            },
            Some(Rest::Asleep) => self.wake(id),
            Some(Rest::Awake) => {
                self.used(id);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Like [`Self::need`], for the tab that has `document` open. It fails when that
    /// tab gets another one now.
    pub(in crate::editor) fn need_document(&mut self, document: DocumentId) -> Result<(), Error> {
        let has = |state: &TabState| state.screen.document == Some(document);
        let id = if has(&self.tab) {
            self.tab.screen.tab
        } else {
            let mut tabs = self.tabs.iter();
            tabs.find(|tab| tab.state.as_deref().is_some_and(has))
                .map(|tab| tab.id)
        };
        let Some(id) = id else {
            return Ok(());
        };
        self.need(id)?;
        match self.state(id).is_some_and(has) {
            true => Ok(()),
            false => Err(self.opened_again(id)),
        }
    }

    /// Queue tab `id` for loading, also again after it failed.
    pub(in crate::editor) fn load(&mut self, id: TabId) -> Result<(), Error> {
        self.with_room(|this| this.charge_in_use(id))?;
        if let Some(attached) = self.entry_mut(id).and_then(|tab| tab.shared.as_mut()) {
            attached.pending_load = true;
        }
        if let Some(state) = self.state_mut(id) {
            state.rest = Rest::Awake;
            state.screen.loading = state.screen.document.is_none();
        }
        self.used(id);
        Ok(())
    }

    /// Whether the file or scratch of tab `id` is still being read for the
    /// first time. Input that arrives over time does not count.
    pub(in crate::editor) fn loads_file(&self, id: TabId) -> bool {
        let state = self.state(id);
        state.is_some_and(|state| state.screen.loading && state.live.is_none())
    }

    /// Whether the file or scratch of tab `id` is being read now, and wanted.
    pub(in crate::editor) fn is_opening(&self, id: TabId) -> bool {
        let opening = self.opening.as_ref();
        opening.is_some_and(|job| job.tab == id && !job.abandoned)
    }

    /// Whether the text of tab `id` is on its way: its first load, or the newer
    /// text of a scratch that another window has changed.
    pub(in crate::editor) fn settling(&self, id: TabId) -> bool {
        let state = self.state(id);
        state.is_some_and(|state| state.screen.loading)
            || self.opening.as_ref().is_some_and(|job| job.tab == id)
            || self.awaits_refresh(id)
    }

    /// Stop loading tab `id`, which goes back to being not loaded.
    pub(in crate::editor) fn unload(&mut self, id: TabId) {
        if let Some(opening) = self.opening.as_mut().filter(|job| job.tab == id) {
            opening.job.cancel();
            opening.abandoned = true;
        }
        if let Some(attached) = self.entry_mut(id).and_then(|tab| tab.shared.as_mut()) {
            attached.pending_load = true;
        }
        if let Some(state) = self.state_mut(id) {
            state.rest = Rest::NotLoaded;
            state.screen.loading = false;
            state.screen.preview = None;
            state.screen.message = "Loading canceled".into();
        }
        self.charge_at_rest(id);
    }

    fn wake(&mut self, id: TabId) -> Result<(), Error> {
        let document = self
            .state(id)
            .and_then(|state| state.screen.document)
            .ok_or(Error::Closed)?;
        let woken = self.with_room(|this| {
            this.charge_in_use(id)?;
            match this.call_background(Request::Wake(document))? {
                Response::Awake { view, .. } => Ok(view),
                _ => Err(Error::CorruptStorage),
            }
        });
        let view = match woken {
            Ok(view) => view,
            Err(Error::WorkingCopyLost) => return self.lose_working_copy(id),
            Err(error) => {
                self.charge_at_rest(id);
                return Err(error);
            }
        };
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        state.rest = Rest::Awake;
        state.note_waking();
        let len = state.info.as_ref().map_or(0, |info| info.len);
        let restored = view.and_then(|view| ViewFile::decode(&view, len));
        let complete = restored.is_some();
        if let Some(view) = restored {
            view.restore(state);
        }
        self.used(id);
        self.look_at_file_now();
        if !complete {
            let name = self.shared_name(id);
            self.event(Event::Notice(format!(
                "Restored {name}. Undo no longer knows where the carets were."
            )));
        }
        Ok(())
    }

    /// The working files of the sleeping tab `id` are gone or damaged: it has
    /// failed to open now. Retry loads its file, or the last checkpoint of a
    /// scratch.
    ///
    /// A backup does not need all of these files. When those that it needs are there,
    /// the tab is loaded again from it, with its unsaved edits, and so is one that has
    /// the kept edits on its row. This is no failure then.
    fn lose_working_copy(&mut self, id: TabId) -> Result<(), Error> {
        let is_modified = |state: &TabState| state.screen.modified;
        let left = self.state(id).is_some_and(is_modified);
        let Some(Left { place, is_older }) = left.then(|| self.what_is_left(id)).flatten() else {
            self.give_up_document(id);
            self.charge_at_rest(id);
            self.shared_open_failed(id, &Error::WorkingCopyLost);
            return Err(Error::WorkingCopyLost);
        };
        match place {
            Place::Row => self.load_anew(id),
            Place::List(kept) => {
                let own = self
                    .state_mut(id)
                    .map(|state| std::mem::take(&mut state.own_kept));
                self.give_up_document(id);
                let state = self.state_mut(id).ok_or(Error::Closed)?;
                state.is_in_backup = true;
                // Nobody has decided about them, so every question comes as before.
                state.screen.modified = true;
                let own = own.into_iter().flatten();
                state.own_kept = own.map(|own| own.in_backup(&kept)).collect();
                state.rest = Rest::NotLoaded;
                self.charge_at_rest(id);
            }
        }
        if let Some(state) = self.state_mut(id) {
            state.lacks_newest = is_older;
            state.is_loss_untold = is_older;
        }
        // Without room for it now it is tried again while it is on screen.
        let loaded = self.load(id);
        if loaded.is_err() && self.tab.screen.tab == Some(id) {
            self.show_due = Some(Instant::now());
        }
        // Whoever wants to save the text has to know that first.
        match is_older {
            true => loaded.and(Err(Error::NewestEditsLost)),
            false => loaded,
        }
    }

    /// The tab on screen tells the user what is lost, if its status text says so.
    pub(in crate::editor) fn has_told_loss(&mut self) {
        if self
            .tab
            .screen
            .message
            .ends_with(document::NEWER_EDITS_LOST)
        {
            self.tab.is_loss_untold = false;
        }
    }

    /// Like [`Self::need`], to save the text of tab `id` or to keep it. When the newest
    /// edits are lost, and only the storage or a search has noticed that, this fails once
    /// with [`Error::NewestEditsLost`]. The user decides then.
    pub(in crate::editor) fn need_newest(&mut self, id: TabId) -> Result<(), Error> {
        let needed = match self.state(id).map(|state| state.rest) {
            Some(Rest::Awake) | None => Ok(()),
            Some(_) => self.need(id),
        };
        let state = self.state_mut(id);
        let is_untold = state.is_some_and(|state| std::mem::take(&mut state.is_loss_untold));
        match is_untold {
            true => Err(Error::NewestEditsLost),
            false => needed,
        }
    }

    /// Why nothing can be done yet with the text of tab `id`, which is opened again.
    pub(in crate::editor) fn opened_again(&self, id: TabId) -> Error {
        let name = self.shared_name(id);
        let server = self.file_server(id).filter(|_| self.held_up(id).is_some());
        match server {
            _ if !self.gets_edits_back(id) => Error::Busy,
            Some(server) => Error::Server(format!(
                "{name} is opened again with its edits when {} is back",
                crate::text::safe(&server.name)
            )),
            None => Error::Server(format!("{name} is opened again with its edits")),
        }
    }

    /// Close the document of tab `id`, and load what its row says once somebody
    /// needs it, as after a start.
    pub(in crate::editor) fn load_anew(&mut self, id: TabId) {
        self.give_up_document(id);
        if let Some(state) = self.state_mut(id) {
            state.rest = Rest::NotLoaded;
            state.screen.message = WAITING.into();
        }
        if let Some(attached) = self.entry_mut(id).and_then(|tab| tab.shared.as_mut()) {
            attached.pending_load = true;
        }
        self.charge_at_rest(id);
        if self.tab.screen.tab == Some(id) {
            self.show_due = Some(Instant::now());
        }
    }

    /// Tab `id` has nothing from its document any more.
    fn give_up_document(&mut self, id: TabId) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let document = state.screen.document;
        let input = state.input.clone();
        // Revoke work started for the old document, as a reload does.
        input.value.fetch_add(2, Ordering::AcqRel);
        *state = TabState {
            input,
            capability: state.capability,
            screen: Screen {
                tab: Some(id),
                path: state.screen.path.take(),
                syntax_language: state.screen.syntax_language,
                loading: false,
                ..Screen::default()
            },
            ..TabState::default()
        };
        if let Some(document) = document {
            self.service.close(document);
        }
        if self.tab.screen.tab == Some(id) {
            self.cache = Checkpoints::default();
        }
        self.forget_loaded(id);
    }

    /// What tab `id` has reserved from the tab allowance.
    #[cfg(test)]
    pub(in crate::editor) fn tab_charge(&self, id: TabId) -> usize {
        let mut tabs = self.tabs.iter();
        tabs.find(|tab| tab.id == id).unwrap().charge.bytes()
    }

    /// Every tab that holds files open, or is about to, is counted and has
    /// reserved what it needs. No other tab has.
    #[cfg(test)]
    pub(in crate::editor) fn check_awake(&self) {
        for tab in self.tabs.iter() {
            let state = tab.state.as_deref().unwrap_or(&self.tab);
            let (id, label) = (tab.id, &tab.label);
            let counted = self.awake.iter().filter(|awake| **awake == id).count();
            assert_eq!(counted, state.in_use().into(), "{label} is counted");
            let whole = tab.charge.bytes() >= TAB_CHARGE;
            assert_eq!(
                whole,
                state.in_use(),
                "{label} has {:?}",
                tab.charge.bytes()
            );
            if state.rest == Rest::Asleep {
                assert!(state.screen.document.is_some(), "{label} has no document");
            }
            if state.rest == Rest::NotLoaded {
                assert!(state.screen.document.is_none(), "{label} has a document");
                assert!(!state.screen.loading, "{label} is loading");
            }
        }
        assert_eq!(self.service.asleep_requests(), 0, "a sleeping tab was read");
    }

    /// Put tabs that are not in use to sleep, those used longest ago first.
    pub(in crate::editor) fn rest_unused(&mut self) {
        if self.awake.len() <= self.awake_limit
            || self.rest_due.is_some_and(|due| Instant::now() < due)
        {
            return;
        }
        // The tab on screen is in use, whatever was read or stored since it
        // was shown.
        if let Some(shown) = self.tab.screen.tab {
            self.used(shown);
        }
        let mut awake = std::mem::take(&mut self.awake);
        awake.retain(|id| self.state(*id).is_some_and(TabState::in_use));
        let extra = awake.len().saturating_sub(self.awake_limit);
        let alone = |id: &TabId| {
            let refused = self.state(*id).and_then(|state| state.refused);
            refused.is_some_and(|refused| refused.elapsed() < ASK_AGAIN)
        };
        let unused = awake[..extra].iter().copied();
        let mut unused: Vec<_> = unused
            .filter(|id| !alone(id) && self.can_sleep(*id))
            .collect();
        unused.truncate(AT_ONCE);
        self.awake = awake;
        let asleep = self.put_to_sleep(&unused);
        self.rest_due = (asleep < extra).then(|| Instant::now() + LOOK_AGAIN);
    }

    /// Put those of `tabs` to sleep that can sleep now. Returns how many did.
    pub(in crate::editor) fn put_to_sleep(&mut self, tabs: &[TabId]) -> usize {
        let mut asleep = 0;
        for &id in tabs {
            if !self.can_sleep(id) {
                continue;
            }
            if self.sleep(id).is_ok() {
                asleep += 1;
            } else if let Some(state) = self.state_mut(id) {
                state.refused = Some(Instant::now());
            }
        }
        asleep
    }

    /// Whether the window has no reason of its own to keep tab `id` awake.
    fn can_sleep(&self, id: TabId) -> bool {
        let entry = self.tabs.with_id(id);
        entry.is_some_and(|tab| !self.must_stay_awake(tab))
    }

    /// Whether `tab` is on screen, or something is under way with it that
    /// needs its content or would be lost if the window ended now.
    ///
    /// The storage worker refuses besides while anything reads the document
    /// (a search, highlighting, a checkpoint) or prepares an edit of it.
    fn must_stay_awake(&self, tab: &Tab) -> bool {
        // The state of the tab on screen is not in its entry.
        let Some(state) = &tab.state else {
            return true;
        };
        let id = tab.id;
        state.screen.document.is_none()
            || state.screen.loading
            || state.live.is_some()
            || state.reopen.is_some()
            || self.opening.as_ref().is_some_and(|job| job.tab == id)
            || state.pending_edit.is_some()
            || state.uncertain.is_some()
            // Its text is known only as long as the document is open.
            || self.given_up_text(id).is_some()
            || self.borrowed.now == Some(id)
            // A comparison is not in the catalog: only this window has it.
            || tab.comparison_of.is_some()
            || self.saving_for(id)
            || self.queued_for(id)
            || self.view_cancel.receiving_for(id)
            || self.refreshing(id)
            || self.awaits_checkpoint(id)
    }

    /// Close the working files of tab `id`. Nothing changes when the storage
    /// worker refuses.
    fn sleep(&mut self, id: TabId) -> Result<(), Error> {
        let state = self.state(id).ok_or(Error::Closed)?;
        let document = state.screen.document.ok_or(Error::Closed)?;
        let view = ViewFile::of(state).encode();
        match self.call_background(Request::Sleep { document, view })? {
            Response::Asleep => {}
            _ => return Err(Error::CorruptStorage),
        }
        if let Some(state) = self.state_mut(id) {
            state.fall_asleep();
        }
        self.charge_at_rest(id);
        Ok(())
    }

    /// Have the content of the tab that was just shown, and draw it. A failure
    /// is that tab's own: it stays on screen with the reason, and
    /// [`Self::poll_shown`] tries again.
    pub(in crate::editor) fn show_content(&mut self) -> Result<(), Error> {
        self.show_due = None;
        let Some(id) = self.tab.screen.tab else {
            return Ok(());
        };
        if let Some(server) = self.is_unconnected(id) {
            // The user connects it. A login that failed has said why.
            if self.tab.screen.message == WAITING {
                self.tab.screen.message = format!("Not connected to {}", server.name);
            }
            return Ok(());
        }
        match self.need(id) {
            Ok(()) => {}
            // The user was told, and the tab offers Retry.
            Err(Error::WorkingCopyLost) => return Ok(()),
            // It says so when it has the others.
            Err(Error::NewestEditsLost) => {}
            Err(error) => {
                self.tab.screen.message = error.to_string();
                self.show_due = Some(Instant::now() + SHOW_AGAIN);
                return Err(error);
            }
        }
        self.finish_quick_load(id)?;
        self.has_told_loss();
        if self.tab.screen.document.is_some() {
            self.layout(false)?;
        }
        Ok(())
    }

    /// Wait a moment for the file of tab `id`, which is on screen.
    ///
    /// When that can not be opened, the next tab comes on screen, from in here. Nothing
    /// waits for its file then: it arrives like any other. A launch can have hundreds of
    /// files that are not text, and one inside the other they would fill the stack.
    fn finish_quick_load(&mut self, id: TabId) -> Result<(), Error> {
        if std::mem::replace(&mut self.awaits_load, true) {
            return Ok(());
        }
        let result = self.await_load(id);
        self.awaits_load = false;
        result
    }

    fn await_load(&mut self, id: TabId) -> Result<(), Error> {
        let deadline = Instant::now() + self.load_wait;
        while self.tab.screen.tab == Some(id)
            && self.loads_file(id)
            && Instant::now() < deadline
            && !self.stop.load(Ordering::Acquire)
            && !self.cancel.is_cancelled()
        {
            self.poll_opens()?;
            self.settle_completions()?;
            if !self.receive()? {
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Try again to have the content of the tab on screen, after there was no
    /// room for it. Returns whether anything changed.
    pub(in crate::editor) fn poll_shown(&mut self) -> bool {
        self.show_due.is_some_and(|due| Instant::now() >= due) && self.show_again().is_ok()
    }

    /// Have the text of the tab on screen for an action that works on it. The
    /// tab still sleeps when there was no room for it as it was shown. Returns
    /// whether the text is there; when it is lost, the user was told.
    pub(in crate::editor) fn need_shown(&mut self) -> Result<bool, Error> {
        if self.tab.rest == Rest::Asleep {
            self.show_again()?;
            return Ok(self.tab.screen.document.is_some());
        }
        Ok(true)
    }

    /// [`Self::show_content`] for a tab that shows why it has none.
    fn show_again(&mut self) -> Result<(), Error> {
        let reason = self.tab.screen.message.clone();
        self.show_content()?;
        // The tab can say something about its text by now.
        if !self.tab.screen.loading
            && self.tab.screen.document.is_some()
            && self.tab.screen.message == reason
        {
            self.tab.screen.message = READY.into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
