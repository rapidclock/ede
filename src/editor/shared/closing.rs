//! Close a regular session after its files, streams, scratches and peers are resolved.
//!
//! The initiating coordinator keeps a single [`ClosePlan`]. A survey binds the
//! plan to the session's stable ID, membership revision, rows and warned
//! viewers without holding the registry lock while the user answers. The user's
//! choice then drives the ordinary unsaved-file and stream guards through
//! [`After::CloseSession`], and **Save Individually** drives the guarded Save As
//! picker one scratch at a time. The final step revalidates everything against
//! a fresh survey, publishes one catalog generation through
//! [`Change::Close`], and only then tears down local state. Peers learn about
//! the close by polling and fall back to `default`
//! ([`Coordinator::leave_closed_session`]).

use super::*;
use crate::recovery::{
    catalog::registry::{Approved, ChooseAgain, CloseBatch, CloseSurvey, KeptId},
    profile::transact_request,
};

/// Requests from the terminal shell for the single close plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseCommand {
    /// Inspect a session and report what closing it involves.
    Survey(Id),
    /// Start the plan with the user's choice for its scratches.
    Choose(u64, CloseChoice),
    /// The guard or Save As opened for this plan finished successfully.
    Step(u64),
    /// The user backed out before publication started. Drop the plan.
    Cancel(u64),
}

/// How the scratches of the closing session are resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseChoice {
    /// The session has no scratches.
    Close,
    /// Retire every scratch with the session.
    DiscardAll,
    /// Save each scratch to a new named file before closing.
    SaveIndividually,
    /// Move every scratch to the destination session and membership revision.
    MoveAll(Id, u64),
}

/// The facts shown in the first close dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CloseSummary {
    pub(crate) plan: u64,
    pub(crate) session: Id,
    pub(crate) label: String,
    /// All scratches, including empty, retained and unloadable ones.
    pub(crate) scratches: usize,
    /// Scratches listed in Recovery rather than as open tabs.
    pub(crate) retained: usize,
    /// Retained scratches whose contents could not be loaded.
    pub(crate) unloadable: usize,
    /// Named files with unsaved edits in this window.
    pub(crate) files: usize,
    /// Tabs with kept edits, unless these are in the text of one of `files`.
    pub(crate) kept: usize,
    /// Other windows that will switch to `default`.
    pub(crate) viewers: usize,
    /// Work that must be resolved before the session can close.
    pub(crate) blockers: Vec<String>,
    /// Nobody has connected the session to its server in this window, so that its
    /// scratches cannot be saved there one by one.
    pub(crate) waits: bool,
}

/// Why a close stopped before it was published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CloseFailure {
    pub(crate) message: String,
    /// Only the Move All destination was refused; the plan and chooser stay open.
    pub(crate) choose_again: bool,
}

/// The initiating window's state for one close, bound to the surveyed revision.
pub(super) struct ClosePlan {
    id: u64,
    survey: CloseSurvey,
    /// The session this window viewed when the close started. A close of another
    /// session shows the target only for its prompts, then returns here.
    origin: Option<Id>,
    /// Discard All: open scratch revisions when the user confirmed the discard.
    discard: HashMap<TabId, Option<document::Revision>>,
    choice: Option<CloseChoice>,
    /// The tab whose guard or Save As is currently open.
    guarding: Option<TabId>,
    /// Guarded tabs and the document revision the user approved.
    approved: HashMap<TabId, Option<document::Revision>>,
    /// A Save As target that is still loading.
    waiting: Option<TabId>,
    /// The scratch whose Save As picker is open, as the user reviewed it.
    offer: Option<CloseOffer>,
    /// Scratches converted by Save As so far.
    saved: usize,
    total: usize,
}

/// The scratch a Save Individually picker offers, bound when the picker opens.
///
/// The picker carries only a local tab id, which survives a peer's move or a
/// newer checkpoint. The save may proceed only while the row is in the same
/// session and membership with the same content and the local buffer is at
/// the same revision.
#[derive(Clone, Copy)]
struct CloseOffer {
    tab: TabId,
    at: LoadAuthority,
    revision: Option<document::Revision>,
}

impl Coordinator {
    /// Handle one close request and report failure on the close channel.
    pub(in crate::editor) fn close_command(&mut self, command: CloseCommand) {
        let plan = match command {
            CloseCommand::Survey(_) => 0,
            CloseCommand::Choose(plan, _) | CloseCommand::Step(plan) => plan,
            CloseCommand::Cancel(plan) => {
                // A cancel that arrives after publication finds no plan and does nothing.
                if let Some(shared) = &mut self.shared
                    && shared
                        .closing
                        .as_ref()
                        .is_some_and(|current| current.id == plan)
                {
                    shared.closing = None;
                    self.drop_close_guards();
                }
                return;
            }
        };
        let result = match command {
            CloseCommand::Survey(id) => self.survey_close(id),
            CloseCommand::Choose(plan, choice) => self.choose_close(plan, choice),
            CloseCommand::Step(plan) => self.step_close(plan),
            CloseCommand::Cancel(_) => unreachable!("handled above"),
        };
        if let Err(error) = result {
            self.fail_close(plan, &error);
        }
    }

    fn fail_close(&mut self, plan: u64, error: &Error) {
        let choose_again = matches!(error, Error::Io(error) if ChooseAgain::matches(error))
            && self.close_plan().is_some_and(|current| {
                current.id == plan && matches!(current.choice, Some(CloseChoice::MoveAll(..)))
            });
        if !choose_again && let Some(shared) = &mut self.shared {
            shared.closing = None;
        }
        self.event(Event::Closed(
            plan,
            Err(CloseFailure {
                message: error.to_string(),
                choose_again,
            }),
        ));
    }

    fn close_plan(&self) -> Option<&ClosePlan> {
        self.shared.as_ref()?.closing.as_ref()
    }

    fn close_plan_mut(&mut self, plan: u64) -> Result<&mut ClosePlan, Error> {
        self.shared
            .as_mut()
            .and_then(|shared| shared.closing.as_mut())
            .filter(|current| current.id == plan)
            .ok_or_else(|| io::Error::other("Close was canceled. Start Close again.").into())
    }

    fn survey_close(&mut self, id: Id) -> Result<(), Error> {
        let shared = self.shared.as_mut().ok_or(Error::InvalidRange)?;
        let survey = shared
            .profile
            .call(move |registry| registry.close_survey(id))?;
        shared.closing = None;
        let mut blockers = survey.blockers.clone();
        if self.is_saving_all_in(id) {
            blockers.push("Save All is still running in it.".into());
        }
        let mut files = 0;
        let kept = |row: &CatalogTab| Some((row.id, row.kind.kept()?.id()));
        let mut kept: HashMap<_, _> = survey.tabs.iter().filter_map(kept).collect();
        for tab in self.tabs.iter().filter(|tab| tab.scope == Some(id)) {
            let Some(state) = self.state_of(tab) else {
                continue;
            };
            let label = &tab.label;
            let before = files;
            let has_file = state.screen.path.is_some();
            let is_saving = self.saving_for(tab.id)
                || self.queued_for(tab.id)
                || state.pending_shared_save.is_some();
            // Only the next save finds out whether the server has the text of this one.
            let is_given_up =
                tab.server.is_some() && has_file && state.uncertain.is_some() && !is_saving;
            // It can wait for ever. The user decides, as for unsaved changes.
            if self.waits_for_server(tab.id) || is_given_up {
                files += usize::from(has_file);
            } else if is_saving || state.uncertain.is_some() {
                blockers.push(format!("Finish saving {label} in this window first."));
            } else if tab.shared.as_ref().is_some_and(|shared| shared.conflicted) {
                blockers.push(format!("Resolve the conflict in {label} first."));
            } else if has_file && state.screen.modified {
                files += 1;
            }
            // Those of this window are in the text that it asks about. Nobody was
            // asked about those of another one.
            let is_asked = files != before;
            let is_told = |kept: &KeptId| {
                let mut own = state.own_kept.iter();
                own.any(|own| own.id == *kept && (is_asked || own.is_over))
            };
            let row = tab.shared.as_ref().map(|shared| shared.row().id);
            if let Some(row) = row.filter(|row| kept.get(row).is_some_and(is_told)) {
                kept.remove(&row);
            }
        }
        let mut scratches = 0;
        let mut retained = 0;
        let mut unloadable = 0;
        for row in &survey.tabs {
            if let TabKind::Scratch {
                recovery,
                diagnostic,
                ..
            } = &row.kind
            {
                scratches += 1;
                retained += usize::from(*recovery);
                unloadable += usize::from(*recovery && !diagnostic.is_empty());
            }
        }
        let waits = self.waits(&survey.session);
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared.close_counter = shared.close_counter.wrapping_add(1).max(1);
        let plan = shared.close_counter;
        let summary = CloseSummary {
            plan,
            session: id,
            label: survey.session.label(),
            scratches,
            retained,
            unloadable,
            files,
            kept: kept.len(),
            viewers: survey.viewers.len(),
            blockers,
            waits,
        };
        if summary.blockers.is_empty() {
            shared.closing = Some(ClosePlan {
                id: plan,
                survey,
                origin: shared.selected.as_ref().map(|session| session.id),
                discard: HashMap::new(),
                choice: None,
                guarding: None,
                approved: HashMap::new(),
                waiting: None,
                offer: None,
                saved: 0,
                total: scratches,
            });
        }
        self.event(Event::CloseSurvey(Arc::new(summary)));
        Ok(())
    }

    fn choose_close(&mut self, plan: u64, choice: CloseChoice) -> Result<(), Error> {
        // Scratches moved into a session that cannot be entered would be
        // out of reach.
        if let CloseChoice::MoveAll(destination, _) = choice {
            self.check_session_folder(destination)?;
        }
        let session = self.close_plan_mut(plan)?.survey.session.clone();
        // They would not even load, and there is nowhere to save them to.
        if choice == CloseChoice::SaveIndividually && self.waits(&session) {
            return Err(io::Error::other("The Session is not connected.").into());
        }
        let current = self.close_plan_mut(plan)?;
        let scratches = current.total;
        let valid = match choice {
            CloseChoice::Close => scratches == 0,
            CloseChoice::MoveAll(destination, _) => {
                scratches > 0 && destination != current.survey.session.id
            }
            CloseChoice::DiscardAll | CloseChoice::SaveIndividually => scratches > 0,
        };
        if !valid {
            return Err(Error::InvalidRange);
        }
        if current.choice.is_some_and(|old| old != choice)
            && !matches!(current.choice, Some(CloseChoice::MoveAll(..)))
        {
            return Err(io::Error::other("Close is already in progress").into());
        }
        let changed = current.choice != Some(choice);
        current.choice = Some(choice);
        // Bind Discard All to the text visible when it is confirmed, including
        // after a refused Move All destination sent the user back.
        if changed && choice == CloseChoice::DiscardAll {
            let target = current.survey.session.id;
            let discard = self
                .tabs
                .iter()
                .filter(|tab| {
                    tab.scope == Some(target)
                        && tab
                            .shared
                            .as_ref()
                            .is_some_and(|shared| shared.is_scratch())
                })
                .map(|tab| {
                    let revision = self
                        .state_of(tab)
                        .and_then(|state| state.info.as_ref())
                        .map(|info| info.revision);
                    (tab.id, revision)
                })
                .collect();
            self.close_plan_mut(plan)?.discard = discard;
        }
        self.advance_close(plan)
    }

    /// The tabs that the user has decided on in the close under way.
    pub(in crate::editor) fn approved_in_close(&self) -> HashSet<TabId> {
        let plan = self
            .shared
            .as_ref()
            .and_then(|shared| shared.closing.as_ref());
        plan.map(|plan| plan.approved.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Record the revision a guard decision covered, when the decision is made.
    pub(in crate::editor) fn approve_close_guard(&mut self, after: After) {
        let After::CloseSession(tab) = after else {
            return;
        };
        let revision = self
            .state(tab)
            .and_then(|state| state.info.as_ref())
            .map(|info| info.revision);
        if let Some(plan) = self
            .shared
            .as_mut()
            .and_then(|shared| shared.closing.as_mut())
            .filter(|plan| plan.guarding == Some(tab))
        {
            plan.approved.insert(tab, revision);
        }
    }

    /// Advance the reviewed scratch to this window's own published checkpoint.
    ///
    /// The idle timer may checkpoint a dirty scratch while the close dialog is
    /// open. The registry accepted it only over `base`, so when the plan still
    /// holds `base` for that row, the new content is text from this window
    /// rather than a change the user has not reviewed. Discard All stays bound
    /// to the local revisions confirmed by the user. A peer's checkpoint, a
    /// promotion or any other change still requires a new review.
    pub(super) fn follow_own_checkpoint(&mut self, base: u64, row: &CatalogTab) {
        let Some(plan) = self
            .shared
            .as_mut()
            .and_then(|shared| shared.closing.as_mut())
        else {
            return;
        };
        if let Some(offer) = plan.offer.as_mut().filter(|offer| {
            offer.at.0.id == row.id && offer.at.0.session == row.session && offer.at.1 == Some(base)
        }) {
            offer.at = LoadAuthority(TabAuthority::from(row), content_of(row));
        }
        if let Some(observed) = plan.survey.tabs.iter_mut().find(|old| {
            old.id == row.id
                && old.session == row.session
                && content_of(old) == Some(base)
                && content_of(row).is_some()
        }) {
            *observed = row.clone();
        }
    }

    fn step_close(&mut self, plan: u64) -> Result<(), Error> {
        let current = self.close_plan_mut(plan)?;
        let tab = current.guarding.take();
        if let Some(tab) = tab {
            if !current.approved.contains_key(&tab) {
                return Err(io::Error::other("The close step was not completed").into());
            }
            // Only an offered scratch counts; a guarded named file was never one.
            let offered = current.offer.take().is_some_and(|offer| offer.tab == tab);
            let converted = offered
                && self
                    .tabs
                    .with_id(tab)
                    .and_then(|entry| entry.shared.as_ref())
                    .is_some_and(|shared| !shared.is_scratch());
            let current = self.close_plan_mut(plan)?;
            if current.choice == Some(CloseChoice::SaveIndividually) && converted {
                current.saved += 1;
            }
        }
        self.advance_close(plan)
    }

    /// Show the target in this window so its guards and Save As have a visible tab.
    fn show_closing(&mut self, target: Id) -> Result<(), Error> {
        if self.session_scope() != Some(target) {
            self.attach_session(Some(target))?;
        }
        Ok(())
    }

    /// Open the next required interaction, or commit when none remain.
    fn advance_close(&mut self, plan: u64) -> Result<(), Error> {
        let (target, choice, approved) = {
            let current = self.close_plan_mut(plan)?;
            (
                current.survey.session.id,
                current.choice.ok_or(Error::InvalidRange)?,
                current.approved.clone(),
            )
        };
        let guard = self
            .tabs
            .iter()
            .filter(|tab| tab.scope == Some(target) && !approved.contains_key(&tab.id))
            .find(|tab| {
                self.state_of(tab).is_some_and(|state| {
                    state
                        .screen
                        .stream
                        .as_ref()
                        .is_some_and(|status| !status.stopped || status.retained > 0)
                        || (state.screen.path.is_some()
                            && (state.screen.modified
                                || state.uncertain.is_some()
                                || self.waits_for_server(tab.id)))
                })
            })
            .map(|tab| tab.id);
        if let Some(tab) = guard {
            self.show_closing(target)?;
            self.close_plan_mut(plan)?.guarding = Some(tab);
            return self.guard(After::CloseSession(tab));
        }
        if choice == CloseChoice::SaveIndividually {
            self.show_closing(target)?;
            let next = self.next_close_scratch(target)?;
            if let Some(tab) = next {
                let current = self.close_plan_mut(plan)?;
                current.guarding = Some(tab);
                current.waiting = Some(tab);
                // Showing a parked or restored scratch starts its load.
                self.switch_tab(tab)?;
                return self.offer_close_save(plan);
            }
        }
        self.commit_close(plan)
    }

    /// The first scratch the session shows, or else a retained one, which is
    /// restored as its last tab.
    fn next_close_scratch(&mut self, target: Id) -> Result<Option<TabId>, Error> {
        let open = self
            .tabs
            .iter()
            .filter(|tab| tab.scope == Some(target))
            .find(|tab| tab.shared.as_ref().is_some_and(AttachedTab::is_scratch));
        if let Some(tab) = open {
            return Ok(Some(tab.id));
        }
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        let retained = shared
            .profile
            .call(move |registry| registry.recovery_page(target, None, false))?
            .into_iter()
            .min_by_key(|row| row.order);
        let Some(row) = retained else {
            return Ok(None);
        };
        let at = TabAuthority::from(&row);
        let label = format!("Scratch {}", row.order.saturating_add(1));
        let local = self.admit_tab(None)?;
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let restored = shared.profile.call(move |registry| {
            let content = content_of(&row).ok_or_else(|| io::Error::other("Expected scratch"))?;
            let _pinned = registry.pin_scratch(at, content)?;
            transact_tab_made(registry, TabChange::RestoreRetained(at))
        });
        match restored {
            // The close that follows confirms it, or says what is wrong.
            Ok((row, _)) => {
                shared.refresh_after_publication();
                self.configure_shared_row(local, row, true)?;
                Ok(Some(local))
            }
            Err(error) => {
                self.remove_tab(local)?;
                Err(io::Error::other(format!(
                    "{label} cannot be prepared for Save As: {error}. Choose Discard All or Move All instead."
                ))
                .into())
            }
        }
    }

    /// Ask for a path once the scratch's document has loaded its current row.
    fn offer_close_save(&mut self, plan: u64) -> Result<(), Error> {
        let Some(current) = self.close_plan().filter(|current| current.id == plan) else {
            return Ok(());
        };
        let Some(tab) = current.waiting else {
            return Ok(());
        };
        let progress = format!("{} of {}", current.saved + 1, current.total.max(1));
        let Some(state) = self.state(tab) else {
            return Err(Error::Closed);
        };
        let attached = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab && entry.scope == Some(current.survey.session.id))
            .and_then(|entry| entry.shared.as_ref())
            .filter(|attached| attached.is_scratch())
            .ok_or_else(|| io::Error::other("Session changed. Review Close again."))?;
        if attached.conflicted {
            return Err(io::Error::other(
                "A scratch has a conflict with another window. Resolve it, then Close again.",
            )
            .into());
        }
        // A scratch refreshing to a peer's checkpoint still shows its old
        // text. Offer it once the text the user will save is on screen.
        let at = attached.authority();
        let refreshing = attached.loaded != Some(at);
        if state.screen.document.is_none() || state.screen.loading || refreshing {
            if state.attention {
                return Err(io::Error::other(format!(
                    "A scratch cannot be loaded: {}. Choose Discard All or Move All instead.",
                    state.screen.message
                ))
                .into());
            }
            return Ok(());
        }
        let revision = state.info.as_ref().map(|info| info.revision);
        let current = self.close_plan_mut(plan)?;
        current.waiting = None;
        current.offer = Some(CloseOffer { tab, at, revision });
        self.switch_tab(tab)?;
        self.event(Event::CloseSaveAs(plan, tab, progress));
        Ok(())
    }

    /// Stop a Save Individually save whose scratch changed after its picker opened.
    ///
    /// Called when the picker's path arrives and again when the queued save is
    /// admitted, before any file is created or row converted. A peer may have
    /// moved the scratch to another session or replaced its content, or the
    /// local buffer may have changed. Any of these fails the close so the user
    /// reviews it again. Returns whether the save was stopped.
    pub(in crate::editor) fn refuse_changed_close_save(&mut self, tab: TabId) -> bool {
        let Some(plan) = self.close_plan() else {
            return false;
        };
        let Some(offer) = plan.offer.filter(|offer| offer.tab == tab) else {
            return false;
        };
        let target = plan.survey.session.id;
        let id = plan.id;
        let current = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab && entry.scope == Some(target))
            .and_then(|entry| entry.shared.as_ref())
            .is_some_and(|attached| {
                attached.authority() == offer.at && attached.loaded == Some(offer.at)
            })
            && self.state(tab).is_some_and(|state| {
                state.info.as_ref().map(|info| info.revision) == offer.revision
            });
        if current {
            return false;
        }
        self.drop_close_guards();
        let error =
            io::Error::other("A scratch changed while Save As was open. Review Close again.");
        self.fail_close(id, &error.into());
        true
    }

    /// Resume a Save Individually step whose scratch finished loading.
    pub(super) fn poll_close(&mut self) -> Result<bool, Error> {
        let Some(plan) = self
            .close_plan()
            .filter(|current| current.waiting.is_some())
            .map(|current| current.id)
        else {
            return Ok(false);
        };
        if let Err(error) = self.offer_close_save(plan) {
            self.fail_close(plan, &error);
        }
        Ok(true)
    }

    /// Recheck the plan against a fresh survey and publish the close.
    fn commit_close(&mut self, plan: u64) -> Result<(), Error> {
        let (target, label, choice, warned, observed, approved, discard, origin) = {
            let current = self.close_plan_mut(plan)?;
            (
                current.survey.session.id,
                current.survey.session.label(),
                current.choice.ok_or(Error::InvalidRange)?,
                current.survey.viewers.clone(),
                current.survey.tabs.clone(),
                current.approved.clone(),
                current.discard.clone(),
                current.origin,
            )
        };
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        let survey = shared
            .profile
            .call(move |registry| registry.close_survey(target))?;
        if let Some(blocker) = survey.blockers.first() {
            return Err(io::Error::other(blocker.clone()).into());
        }
        if survey.viewers.iter().any(|viewer| !warned.contains(viewer)) {
            return Err(io::Error::other(
                "Another window started viewing this session. Review Close again.",
            )
            .into());
        }
        // Pinning or grouping a tab reorders the rows, which changes nothing
        // the user approved.
        let scratches = |rows: &[CatalogTab]| -> HashMap<Id, Option<u64>> {
            rows.iter()
                .filter(|row| matches!(row.kind, TabKind::Scratch { .. }))
                .map(|row| (row.id, content_of(row)))
                .collect()
        };
        // The user knows of every tab, and of the kept edits that go with it.
        // Those can have been saved since.
        let kept = |row: &CatalogTab| row.kind.kept().map(|kept| kept.id());
        let known: HashMap<Id, _> = observed.iter().map(|row| (row.id, kept(row))).collect();
        let is_known = |row: &CatalogTab| {
            let before = known.get(&row.id);
            before.is_some_and(|before| kept(row).is_none() || kept(row) == *before)
        };
        let unchanged = match choice {
            CloseChoice::Close | CloseChoice::SaveIndividually => {
                scratches(&survey.tabs).is_empty()
            }
            CloseChoice::DiscardAll | CloseChoice::MoveAll(..) => {
                scratches(&survey.tabs) == scratches(&observed)
            }
        } && survey.tabs.iter().all(is_known);
        if !unchanged {
            return Err(io::Error::other("Session changed. Review Close again.").into());
        }
        // Every text has been decided on, and with it the saves that wait.
        let tabs = self.tabs.iter().filter(|tab| tab.scope == Some(target));
        let waiting = tabs.filter(|tab| self.waits_for_server(tab.id));
        for id in waiting.map(|tab| tab.id).collect::<Vec<_>>() {
            self.drop_waiting_saves(id)?;
        }
        let surveyed: HashMap<Id, Option<u64>> = scratches(&survey.tabs);
        let mut captures = Vec::new();
        let mut pending = Vec::new();
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        for tab in self.tabs.iter().filter(|tab| tab.scope == Some(target)) {
            let state = self.state_of(tab).ok_or(Error::Closed)?;
            if self.saving_for(tab.id)
                || self.queued_for(tab.id)
                || state.uncertain.is_some()
                || state.pending_edit.is_some()
                || state.pending_shared_save.is_some()
                || shared.checkpoint.as_ref().is_some_and(|c| c.tab == tab.id)
                || shared.checkpoint_ack.is_some_and(|c| c.tab == tab.id)
            {
                return Err(
                    io::Error::other("A tab is busy. Retry Close when it is ready.").into(),
                );
            }
            let revision = state.info.as_ref().map(|info| info.revision);
            let active_stream = state
                .screen
                .stream
                .as_ref()
                .is_some_and(|status| !status.stopped || status.retained > 0);
            let dirty_file = state.screen.path.is_some() && state.screen.modified;
            if (dirty_file && approved.get(&tab.id) != Some(&revision))
                || (active_stream && !approved.contains_key(&tab.id))
            {
                return Err(io::Error::other("Session changed. Review Close again.").into());
            }
            let Some(attached) = tab.shared.as_ref().filter(|shared| shared.is_scratch()) else {
                continue;
            };
            let edited = || {
                attached.loaded == Some(attached.authority())
                    && self.shared_mark(tab.id).is_some_and(|mark| {
                        attached
                            .acknowledged
                            .is_none_or(|ack| !ack.same_content(mark))
                    })
            };
            if choice == CloseChoice::DiscardAll {
                // Discard only the text the user saw when confirming it.
                let changed = match discard.get(&tab.id) {
                    Some(Some(confirmed)) => revision != Some(*confirmed),
                    Some(None) | None => edited(),
                };
                if changed {
                    return Err(io::Error::other(
                        "A scratch was edited after Discard All. Review Close again.",
                    )
                    .into());
                }
                continue;
            }
            if !matches!(choice, CloseChoice::MoveAll(..)) {
                continue;
            }
            if attached.loaded != Some(attached.authority()) {
                // One that is asleep has no text that the catalog does not have.
                if state.screen.document.is_some()
                    && state.rest == crate::editor::session::Rest::Awake
                {
                    return Err(io::Error::other("A scratch is refreshing. Retry Close.").into());
                }
                continue;
            }
            let Some(mark) = self.shared_mark(tab.id) else {
                continue;
            };
            let clean = attached
                .acknowledged
                .is_some_and(|ack| ack.same_content(mark));
            // A parked buffer can predate a peer's checkpoint. Move the peer's
            // newer text; never publish edits made on the replaced revision.
            let surveyed = surveyed.get(&attached.row.id).copied().flatten();
            if attached.content() != surveyed && !clean {
                return Err(io::Error::other(
                    "A scratch changed in another window. Open the session to review it, then Close again.",
                )
                .into());
            }
            if clean {
                continue;
            }
            pending.push((attached.row.id, mark));
        }
        for (id, mark) in pending {
            let snapshot = self.snapshot_of(mark.document)?;
            if snapshot.revision() != mark.revision {
                return Err(Error::StaleRevision);
            }
            captures.push((id, snapshot, mark.view));
        }
        let batch_tabs = survey.tabs.iter().map(Approved::of).collect();
        let mut batch = CloseBatch {
            session: (target, survey.session.membership),
            viewers: warned,
            tabs: batch_tabs,
            destination: match choice {
                CloseChoice::MoveAll(id, membership) => Some((id, membership)),
                _ => None,
            },
            checkpoints: Vec::with_capacity(captures.len()),
        };
        let captured: Vec<Id> = captures.iter().map(|(id, ..)| *id).collect();
        // All questions are answered. The backups of these tabs are void before
        // anything goes from the profile.
        let asked: HashMap<Id, _> = survey.tabs.iter().map(|row| (row.id, kept(row))).collect();
        let ended = self.tabs.iter().filter_map(|tab| {
            let row = tab.shared.as_ref()?.row.id;
            let asked = asked.get(&row).copied()?;
            Some((tab.id, self.kept_to_close(tab.id, asked)))
        });
        let ended: Vec<_> = ended.collect();
        let closing: Vec<_> = ended.iter().map(|(id, _)| *id).collect();
        if let Err(error) = self.end_backups(ended) {
            self.go_on_backing_up(closing);
            return Err(error.into());
        }
        self.event(Event::CloseCommitting(plan));
        let stop = self.stop.clone();
        let cancel = self.cancel.clone();
        let events = self.events.clone();
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let result = shared.profile.call(move |registry| {
            let writer = registry.writer();
            for (id, snapshot, view) in captures {
                batch
                    .checkpoints
                    .push((id, writer.prepare(Some(&snapshot), &cancel)?, view));
            }
            let request = Id::fresh()?;
            if let Err(error) = transact_request(registry, request, Change::Close(batch))
                && registry.pending() != Some(request)
            {
                return Err(error);
            }
            // A published close is never replayed; wait for its receipt.
            let mut notified = false;
            loop {
                let result = if registry.pending() == Some(request) {
                    registry.resolve(request).map(|_| ())
                } else {
                    Ok(())
                };
                // The disk may not have kept it either, and then it was not made.
                let open = registry.pending() == Some(request);
                if !open || stop.load(Ordering::Acquire) {
                    result?;
                    break;
                }
                if !notified && let Err(error) = &result {
                    notified = events
                        .try_send(Event::CloseWaiting(
                            plan,
                            format!("Retrying close sync: {error}"),
                        ))
                        .is_ok();
                }
                thread::sleep(Duration::from_millis(250));
            }
            // The session is gone from here on: report later trouble without
            // calling the close a failure. Claims of removed rows block no one.
            let mut note = registry.finish_close(target).err();
            let moved = match registry.published_rows(request) {
                Ok(rows) => rows.to_vec(),
                Err(error) => {
                    // Moved text is already in the destination's catalog rows.
                    note.get_or_insert(error);
                    Vec::new()
                }
            };
            Ok((moved, note))
        });
        shared.refresh_after_publication();
        let (moved, note) = match result {
            Ok(closed) => closed,
            Err(error) => {
                self.go_on_backing_up(closing);
                return Err(error.into());
            }
        };
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared.closing = None;
        shared.sessions_page = None;
        shared.focus.remove(&target);
        shared.groups.remove(&target);
        self.end_save_all_in(target);
        let mut viewing = self.session_scope() == Some(target);
        if viewing {
            self.shared.as_mut().ok_or(Error::Closed)?.selected = None;
        }
        self.release_closed_tabs(target, &moved, &captured)?;
        if viewing {
            // Return to where the close started; `default` when that is gone too.
            let back = origin.filter(|origin| *origin != target);
            if back.is_some() && self.attach_session(back).is_ok() {
                viewing = false;
            }
        }
        let notice = match note {
            None => format!("Closed {label}"),
            Some(error) => format!("Closed {label}. Cleanup will finish later: {error}"),
        };
        if viewing {
            self.shared.as_mut().ok_or(Error::Closed)?.fallback = Some(notice);
            self.fall_back_to_default()?;
        } else {
            self.tab.screen.message = notice;
        }
        self.search.invalidate_documents();
        // Say the same as the row does: the outcome, or that `default` is late.
        let outcome = self.tab.screen.message.clone();
        self.event(Event::Closed(plan, Ok(outcome)));
        Ok(())
    }

    /// Rebind moved scratches and drop every other local view of the closed session.
    ///
    /// `captured` names the rows whose text this window published in the
    /// close, so its buffer is current. Any other moved row reloads when its
    /// content differs from the loaded buffer, because it holds a peer's newer
    /// checkpoint, or when its load had not finished.
    ///
    /// The moved tabs take the place in their new session that their rows have.
    fn release_closed_tabs(
        &mut self,
        target: Id,
        moved: &[CatalogTab],
        captured: &[Id],
    ) -> Result<(), Error> {
        let destination = moved.first().map(|row| row.session);
        let standing = destination.map(|session| self.standing(session, &[]));
        let local: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.scope == Some(target))
            .map(|tab| tab.id)
            .collect();
        let moved: HashMap<Id, &CatalogTab> = moved.iter().map(|row| (row.id, row)).collect();
        let captured: HashSet<&Id> = captured.iter().collect();
        for id in local.into_iter().rev() {
            let mark = self.shared_mark(id);
            let entry = self.tabs.with_id_mut(id).ok_or(Error::Closed)?;
            if let Some(attached) = entry.shared.as_mut()
                && let Some(&row) = moved.get(&attached.row.id)
            {
                entry.scope = Some(row.session);
                // An unfinished load answers to the old row and would be refused.
                let loaded = attached.loaded == Some(attached.authority());
                if !captured.contains(&row.id) && (!loaded || attached.content() != content_of(row))
                {
                    self.configure_shared_row(id, row.clone(), false)?;
                    continue;
                }
                attached.row = row.clone();
                attached.loaded = Some(attached.authority());
                attached.acknowledged = mark;
                attached.claim = false;
                if let Some(state) = self.state_mut(id) {
                    state.screen.modified = false;
                }
                continue;
            }
            self.remove_tab(id)?;
        }
        if let Some((session, standing)) = destination.zip(standing) {
            self.arrange(session, &standing);
        }
        Ok(())
    }

    /// A peer closed the session this window was viewing. Fall back to `default`.
    pub(super) fn leave_closed_session(&mut self) -> Result<(), Error> {
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let Some(id) = shared.selected.as_ref().map(|session| session.id) else {
            return Ok(());
        };
        #[cfg(test)]
        if let Some(kind) = shared.leave_fault.take() {
            return Err(Error::Io(kind.into()));
        }
        // Keep the current view until the catalog confirms the session is gone.
        shared
            .profile
            .call(move |registry| registry.forget_session(id))?;
        let Some(closed) = shared.selected.take() else {
            return Ok(());
        };
        shared.closing = None;
        shared.focus.remove(&closed.id);
        shared.groups.remove(&closed.id);
        shared.sessions_page = None;
        let label = closed.label();
        // A claim blocks every close under the registry lock, so a claimed view
        // here is unexpected; keep it parked rather than drop its text.
        let local: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| {
                tab.scope == Some(id) && tab.shared.as_ref().is_none_or(|shared| !shared.claim)
            })
            .map(|tab| tab.id)
            .collect();
        self.show_nothing();
        for tab in local.into_iter().rev() {
            self.remove_tab(tab)?;
        }
        self.search.invalidate_documents();
        self.shared.as_mut().ok_or(Error::Closed)?.fallback =
            Some(format!("{label} was closed. Switched to default."));
        self.fall_back_to_default()
    }

    /// Attach `default` after the viewed session was closed. A failure keeps the
    /// window without a session and retries with the refresh backoff, so a
    /// transient error never leaves it stranded.
    pub(super) fn fall_back_to_default(&mut self) -> Result<(), Error> {
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let notice = shared.fallback.take();
        #[cfg(test)]
        let fault = shared
            .switch_fault
            .take()
            .map(|kind| Error::Io(kind.into()));
        #[cfg(not(test))]
        let fault = None;
        match fault.map_or_else(|| self.attach_session(None), Err) {
            Ok(()) => {
                if let Some(notice) = notice {
                    self.tell(notice);
                }
            }
            Err(error) => {
                let shared = self.shared.as_mut().ok_or(Error::Closed)?;
                shared.fallback = notice;
                shared.failures = shared.failures.saturating_add(1);
                shared.due = Instant::now() + Duration::from_millis(250 << shared.failures.min(6));
                let message = format!("Switching to default failed: {error}. Retrying.");
                // A retry that fails like the one before says nothing new.
                if self.tab.screen.message != message {
                    self.tell(message);
                }
            }
        }
        Ok(())
    }

    /// Say `message` in the row, and to the window as a notice: it is about the
    /// window, not about the tab that shows now, which may still say the same
    /// from the time before.
    fn tell(&mut self, message: String) {
        self.tab.screen.message.clone_from(&message);
        self.event(Event::Notice(message));
    }
}

#[cfg(test)]
pub(in crate::editor) mod tests {
    use super::*;
    use crate::editor::tests::{contents, coordinator, stream};
    use crate::test_support::ForgetfulDisk;
    use std::{
        fs,
        sync::mpsc::{Receiver, sync_channel},
    };

    /// A coordinator attached to the shared profile at `options`, with its own event inbox.
    pub(in crate::editor) fn window(
        options: &Options,
        explicit: bool,
    ) -> (Coordinator, Receiver<Event>) {
        let mut local = coordinator(OpenOptions::default());
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(explicit, None).unwrap();
        (local, inbox)
    }

    /// Shared recovery profile options rooted in a test directory.
    pub(in crate::editor) fn profile(root: &tempfile::TempDir) -> Options {
        Options {
            root: root.path().join("state"),
            ..Default::default()
        }
    }

    /// Run background work until an event matches, returning it.
    fn wait<T>(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        mut found: impl FnMut(Event) -> Option<T>,
    ) -> T {
        let deadline = crate::test_support::deadline();
        loop {
            while let Ok(event) = inbox.try_recv() {
                if let Event::Failure(message) = &event {
                    panic!("unexpected failure: {message}");
                }
                if let Some(value) = found(event) {
                    return value;
                }
            }
            assert!(Instant::now() < deadline, "event did not arrive");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(in crate::editor::shared) fn survey(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        id: Id,
    ) -> Arc<CloseSummary> {
        local.close_command(CloseCommand::Survey(id));
        wait(local, inbox, |event| match event {
            Event::CloseSurvey(summary) => Some(summary),
            Event::Closed(_, Err(error)) => panic!("{}", error.message),
            _ => None,
        })
    }

    pub(in crate::editor::shared) fn closed(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
    ) -> Result<String, String> {
        wait(local, inbox, |event| match event {
            Event::Closed(_, result) => Some(result.map_err(|error| error.message)),
            _ => None,
        })
    }

    /// What the editor gave the window as notices so far.
    fn notices(inbox: &Receiver<Event>) -> Vec<String> {
        let events = inbox.try_iter();
        let notices = events.filter_map(|event| match event {
            Event::Notice(message) => Some(message),
            _ => None,
        });
        notices.collect()
    }

    pub(in crate::editor::shared) fn sessions(local: &Coordinator) -> Vec<Session> {
        let profile = &local.shared.as_ref().unwrap().profile;
        profile.call(|registry| registry.page(None)).unwrap()
    }

    /// The disk refuses twice in a row to confirm what becomes of a session. It is
    /// made all the same, and once: the window goes on with it, and the user hears
    /// what is open, except when it is only where the caret was.
    #[test]
    fn a_session_change_that_stays_uncertain_is_made() {
        use crate::editor::shared::tests::FailSync;
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        // `ede FILE` starts in a session of its own. Attaching to a new session
        // reads the catalog, which confirms it.
        let mut local = coordinator(OpenOptions::default());
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.shared = Some(Shared::new(options).unwrap());
        fail.arm();
        local.attach_startup(true, None).unwrap();
        assert!(fail.is_over());
        assert_eq!(notices(&inbox), [""; 0]);
        let labels = |local: &Coordinator| {
            let labels: Vec<_> = sessions(local).iter().map(Session::label).collect();
            labels
        };
        let shown = |local: &Coordinator| local.session_row().unwrap().label.clone();
        let first = local.session_scope().unwrap();
        assert_eq!(labels(&local), ["default", &shown(&local)]);

        fail.arm();
        local.action(Action::NewSession("Work".into())).unwrap();
        assert!(fail.is_over());
        assert_eq!(notices(&inbox), [""; 0]);
        assert_eq!(shown(&local), "Work");
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        fail.arm();
        local.action(Action::OpenFolder(folder)).unwrap();
        assert!(fail.is_over());
        assert_eq!(notices(&inbox), [""; 0]);
        assert_eq!(shown(&local), "project");
        assert_eq!(sessions(&local).len(), 4);

        fail.arm();
        let id = local.session_scope().unwrap();
        let name = Some("project".into());
        local
            .action(Action::RenameSession(id, name, "Docs".into()))
            .unwrap();
        assert!(fail.is_over());
        let renamed = format!("Renamed the session. {}", FailSync::OPEN);
        assert_eq!(notices(&inbox), [&*renamed]);
        assert_eq!(labels(&local)[3], "Docs");

        // Leaving a session stores where its tabs were.
        let path = root.path().join("a");
        fs::write(&path, "a\n").unwrap();
        local.action(Action::Open(path)).unwrap();
        fail.arm();
        local.action(Action::SelectSession(first)).unwrap();
        assert!(fail.is_over());
        assert_eq!(local.session_scope(), Some(first));
        assert_eq!(notices(&inbox), [""; 0]);
    }

    /// F12. A catalog view whose reconcile meets a busy profile worker
    /// (WouldBlock) is observed again at once instead of after the poll
    /// interval, and the retry shows the peer's new tab.
    #[test]
    fn a_busy_reconcile_is_observed_again_at_once() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, _inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        local.shared.as_mut().unwrap().reconcile_fault = Some(io::ErrorKind::WouldBlock);
        peer.action(Action::New).unwrap();
        let tabs = local.tabs.len();
        let deadline = crate::test_support::deadline();
        while local.shared.as_ref().unwrap().reconcile_fault.is_some() {
            assert!(Instant::now() < deadline, "no view was reconciled");
            local.poll_shared().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        let shared = local.shared.as_ref().unwrap();
        assert!(
            shared.observation.is_none() && shared.due <= Instant::now(),
            "the retry waits for the poll interval"
        );
        assert_eq!(
            local.tabs.len(),
            tabs,
            "the failed reconcile changed nothing"
        );
        assert_eq!(local.session_scope(), Some(target));
        settle(&mut local, |local| local.tabs.len() == tabs + 1);
    }

    /// F12. When a window cannot leave a session another window closed, it
    /// keeps its view, reports the failure and backs off before retrying,
    /// and the retry lands it in `default`.
    #[test]
    fn a_failed_leave_of_a_closed_session_backs_off_and_retries() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("discarded".into())).unwrap();
        let target = local.session_scope().unwrap();
        let default = sessions(&local)[0].id;
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        peer.shared.as_mut().unwrap().leave_fault = Some(io::ErrorKind::PermissionDenied);
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
        let deadline = crate::test_support::deadline();
        while peer.shared.as_ref().unwrap().leave_fault.is_some() {
            assert!(Instant::now() < deadline, "the peer never tried to leave");
            peer.shared.as_mut().unwrap().due = Instant::now();
            peer.poll_shared().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        let failed = Instant::now();
        let shared = peer.shared.as_ref().unwrap();
        assert_eq!(shared.failures, 1);
        assert!(
            shared.due > failed + Duration::from_millis(400),
            "no backoff before the retry"
        );
        assert_eq!(peer.session_scope(), Some(target), "the view is kept");
        assert!(
            peer.tab
                .screen
                .message
                .starts_with("Session refresh failed:"),
            "{}",
            peer.tab.screen.message
        );
        settle(&mut peer, |peer| peer.session_scope() == Some(default));
        assert!(Instant::now() >= failed + Duration::from_millis(400));
        assert_eq!(
            peer.tab.screen.message,
            "Session 1 was closed. Switched to default."
        );
    }

    /// Q1. A viewing peer keeps its view until the close commits, then lands in default.
    #[test]
    fn close_warns_viewers_and_switches_them_only_after_commit() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("discarded".into())).unwrap();
        let target = local.session_scope().unwrap();
        let default = sessions(&local)[0].id;
        let (mut peer, peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!((summary.scratches, summary.viewers), (1, 1));
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        assert!(!peer.poll_shared().unwrap() || peer.session_scope() == Some(target));
        assert_eq!(peer.session_scope(), Some(target), "survey changes nothing");

        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
        assert_eq!(local.session_scope(), Some(default));
        assert_eq!(sessions(&local).len(), 1);
        let deadline = crate::test_support::deadline();
        while peer.session_scope() != Some(default) {
            assert!(
                Instant::now() < deadline,
                "peer did not leave the closed session"
            );
            peer.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        let left = "Session 1 was closed. Switched to default.";
        assert_eq!(peer.tab.screen.message, left);
        assert_eq!(notices(&peer_inbox), [left]);
        assert!(peer.tabs.iter().all(|tab| tab.scope != Some(target)));
        drop(peer_inbox);
        // A stale step from the finished plan cannot act again.
        local.close_command(CloseCommand::Step(summary.plan));
        assert!(closed(&mut local, &inbox).is_err());
    }

    /// Q1, Q3. A viewer that joins after the warning requires a fresh review.
    #[test]
    fn close_rejects_an_unwarned_viewer_and_keeps_the_session() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.attach_session(None).unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!((summary.scratches, summary.viewers), (0, 0));
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("started viewing"), "{error}");
        assert_eq!(sessions(&local).len(), 2);
        assert_eq!(peer.session_scope(), Some(target));
    }

    /// Q2. Save one of three scratches, cancel, then close with the remaining two discarded.
    #[test]
    fn save_individually_keeps_earlier_saves_after_cancel() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        for text in ["one\r\n", "", "three"] {
            local.action(Action::New).unwrap();
            local.action(Action::Insert(text.into())).unwrap();
        }
        local.attach_session(None).unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!(summary.scratches, 3);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let (tab, progress) = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, progress) => Some((tab, progress)),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(progress, "1 of 3");
        assert_eq!(
            local.session_scope(),
            Some(target),
            "Save As shows the target"
        );
        let path = root.path().join("notes.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), false) if id == tab)
                .then_some(())
        });
        assert_eq!(fs::read(&path).unwrap(), b"one\r\n");
        local.close_command(CloseCommand::Step(summary.plan));
        let progress = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, _, progress) => Some(progress),
            _ => None,
        });
        assert_eq!(progress, "2 of 3");
        // The user cancels the second picker. The coordinator plan is simply abandoned.
        local.action(Action::CancelGuard).unwrap();
        let again = survey(&mut local, &inbox, target);
        assert_eq!(again.scratches, 2, "remaining scratches stay recoverable");
        let view = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(move |registry| registry.snapshot(Some(target), None))
            .unwrap()
            .unwrap();
        assert!(
            view.tabs.iter().any(
                |tab| matches!(&tab.kind, TabKind::Named { path: saved, .. } if *saved == path)
            )
        );
        local.close_command(CloseCommand::Choose(again.plan, CloseChoice::DiscardAll));
        assert!(closed(&mut local, &inbox).is_ok());
        assert_eq!(fs::read(&path).unwrap(), b"one\r\n", "saved file survives");
    }

    /// F4. A folder session whose folder is gone can still be closed, including
    /// Save Individually, which shows the session to offer Save As.
    #[test]
    fn a_folder_session_with_a_missing_folder_can_be_closed() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        let (mut local, inbox) = window(&options, false);
        local.action(Action::OpenFolder(folder.clone())).unwrap();
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        local.attach_session(None).unwrap();
        fs::remove_dir(&folder).unwrap();
        assert!(local.action(Action::SelectSession(target)).is_err());

        let summary = survey(&mut local, &inbox, target);
        assert_eq!(summary.scratches, 1);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(local.session_scope(), Some(target));
        let path = root.path().join("kept.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), false) if id == tab)
                .then_some(())
        });
        local.close_command(CloseCommand::Step(summary.plan));
        assert!(closed(&mut local, &inbox).is_ok());
        assert_eq!(fs::read(&path).unwrap(), b"kept");
        assert!(sessions(&local).iter().all(|session| session.id != target));
    }

    /// Closing a folder session discards its saved panel state: a late save
    /// for it is ignored and reopening the folder starts with defaults.
    #[test]
    fn closing_a_folder_session_discards_its_panel_state() {
        use crate::recovery::catalog::FolderPanel;
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        let (mut local, inbox) = window(&options, false);
        local.action(Action::OpenFolder(folder.clone())).unwrap();
        let target = local.session_scope().unwrap();
        let saved = FolderPanel {
            width: 25,
            expanded: vec!["src".into()],
            ..FolderPanel::default()
        };
        local
            .action(Action::SaveFolderPanel(target, saved.clone()))
            .unwrap();
        local.attach_session(None).unwrap();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        assert!(closed(&mut local, &inbox).is_ok());
        assert!(sessions(&local).iter().all(|session| session.id != target));

        local
            .action(Action::SaveFolderPanel(target, saved))
            .unwrap();
        assert!(sessions(&local).iter().all(|session| session.id != target));
        local.action(Action::OpenFolder(folder)).unwrap();
        let reopened = local.session_row().unwrap();
        assert_ne!(reopened.id, target);
        assert_eq!(reopened.panel, Some(FolderPanel::default()));
    }

    /// Q2. Move All captures unsaved scratch text and appends it to the destination in order.
    #[test]
    fn move_all_carries_unsaved_scratch_text_and_history() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("first".into())).unwrap();
        let first = local.tab.screen.tab.unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("second".into())).unwrap();
        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        // A pin made since the survey reorders the rows. That is no reason to
        // review Close again.
        let pin = PlacementRequest::TogglePin(first);
        local.action(Action::Placement(pin)).unwrap();
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        assert!(closed(&mut local, &inbox).is_ok());
        assert_eq!(local.session_scope(), Some(default.id));
        let rows: Vec<_> = local
            .tabs
            .iter()
            .filter(|tab| tab.scope == Some(default.id))
            .map(|tab| tab.id)
            .collect();
        assert_eq!(rows.len(), 2);
        local.switch_tab(first).unwrap();
        assert_eq!(contents(&mut local), "first");
        local.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut local), "", "local history moved with the tab");
        drop(local);
        let (mut relaunched, _inbox) = window(&options, false);
        assert_eq!(sessions(&relaunched).len(), 1);
        let view = relaunched
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.snapshot(None, None))
            .unwrap()
            .unwrap();
        assert_eq!(view.tabs.len(), 2);
        relaunched.poll_background();
    }

    /// A sleeping scratch that another window has changed does not hold up Move
    /// All: the newer text moves, and is there when the tab is shown.
    #[test]
    fn move_all_takes_a_sleeping_scratch_that_changed() {
        use crate::editor::{session::Rest, shared::tests::settle};
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("mine".into())).unwrap();
        let scratch = local.tab.screen.tab.unwrap();
        local.action(Action::New).unwrap();
        local.awake_limit = 1;
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
        let rest = |local: &Coordinator| local.state(scratch).unwrap().rest;
        settle(&mut local, |local| rest(local) == Rest::Asleep);

        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        let row = |local: &Coordinator, id| {
            let tab = local.tabs.with_id(id).unwrap();
            tab.shared.as_ref().map(|shared| shared.row.id)
        };
        let same = peer.tabs.iter().map(|tab| tab.id);
        let same: Vec<_> = same
            .filter(|id| row(&peer, *id) == row(&local, scratch))
            .collect();
        let same = same[0];
        peer.switch_tab(same).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        peer.action(Action::Command(Command::SelectAll)).unwrap();
        peer.action(Action::Insert("theirs".into())).unwrap();
        peer.shared.as_mut().unwrap().checkpoint_due = Instant::now();
        settle(&mut peer, |peer| !peer.awaits_checkpoint(same));
        settle(&mut local, |local| local.awaits_refresh(scratch));
        drop(peer);

        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        closed(&mut local, &inbox).unwrap();
        local.switch_tab(scratch).unwrap();
        settle(&mut local, |local| {
            local.tab.info.as_ref().unwrap().len == 6
        });
        assert_eq!(contents(&mut local), "theirs");
    }

    /// Tabs that Move All brings into the session on the screen are at once where
    /// every other window sees them: behind its pins, its groups and its tabs.
    #[test]
    fn move_all_into_the_shown_session_keeps_its_order() {
        use crate::editor::shared::placement::tests::{new_group, open, pin, shown};
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        // This tab comes before all the others in the window's own list.
        local.action(Action::New).unwrap();
        local.action(Action::Insert("moved".into())).unwrap();
        local.attach_session(None).unwrap();
        open(&mut local, &root, "abc");
        pin(&mut local, "b");
        new_group(&mut local, "c", "Docs");
        assert_eq!(shown(&mut local), "*b Docs:c a");
        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        closed(&mut local, &inbox).unwrap();
        assert_eq!(shown(&mut local), "*b Docs:c a Untitled 2");
    }

    /// F13: Move All refuses a folder session whose folder is missing, which
    /// cannot be switched to; the scratch stays in the session being closed.
    #[test]
    fn move_all_refuses_a_folder_session_whose_folder_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        local.open_folder(&project).unwrap();
        let folder = local.session_row().unwrap();
        local.attach_session(Some(target)).unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        std::fs::remove_dir(&project).unwrap();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(folder.id, folder.membership),
        ));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Folder not found"), "{error}");
        assert!(sessions(&local).iter().any(|session| session.id == target));
        assert_eq!(local.session_scope(), Some(target));
        assert_eq!(contents(&mut local), "kept");
    }

    /// A peer showing no tab selects the first row that Move All brings in.
    #[test]
    fn an_empty_peer_selects_a_tab_that_arrives() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("moved".into())).unwrap();
        let default = sessions(&local)[0].clone();
        let (mut peer, _peer_inbox) = window(&options, false);
        assert_eq!(peer.session_scope(), Some(default.id));
        let in_default = |peer: &Coordinator| {
            peer.tabs
                .iter()
                .filter(|tab| tab.scope == Some(default.id))
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        };
        assert!(in_default(&peer).is_empty() && peer.tab.screen.tab.is_none());
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        assert!(closed(&mut local, &inbox).is_ok());
        let deadline = crate::test_support::deadline();
        while in_default(&peer).is_empty() {
            assert!(Instant::now() < deadline, "the moved row did not arrive");
            peer.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        let arrived = in_default(&peer)[0];
        assert_eq!(peer.tab.screen.tab, Some(arrived), "the arrival is shown");
        while peer.tab.screen.loading {
            assert!(Instant::now() < deadline, "the arrival did not load");
            peer.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(contents(&mut peer), "moved");
    }

    /// Q1. A dirty named file uses the normal guard; Discard leaves the disk file intact.
    #[test]
    fn close_guards_a_dirty_named_file_before_publishing() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let path = root.path().join("file.txt");
        fs::write(&path, b"disk").unwrap();
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::Open(path.clone())).unwrap();
        let tab = local.tab.screen.tab.unwrap();
        let deadline = crate::test_support::deadline();
        while local.tab.screen.loading {
            assert!(Instant::now() < deadline);
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        local.action(Action::Insert("unsaved ".into())).unwrap();
        local.attach_session(None).unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!((summary.files, summary.scratches), (1, 0));
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), true) if id == tab)
                .then_some(())
        });
        assert_eq!(
            local.session_scope(),
            Some(target),
            "the guard shows its file"
        );
        // A new edit after approval would need a fresh decision; Discard approves this one.
        local
            .action(Action::Discard(After::CloseSession(tab), None))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        // An edit after the approval is new work that the decision did not cover.
        local.action(Action::Insert("later ".into())).unwrap();
        local.close_command(CloseCommand::Step(summary.plan));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Review Close"), "{error}");
        assert_eq!(sessions(&local).len(), 2);
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(_), true)).then_some(())
        });
        local
            .action(Action::Discard(After::CloseSession(tab), None))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        local.close_command(CloseCommand::Step(summary.plan));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
        assert_eq!(fs::read(&path).unwrap(), b"disk");
        assert!(local.tabs.iter().all(|entry| entry.id != tab));
    }

    /// Wait until the active tab's document is loaded.
    fn loaded(local: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while local.tab.screen.loading || local.tab.screen.document.is_none() {
            assert!(Instant::now() < deadline, "document did not load");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Choose, answer the named-file guard with Discard, and return the plan.
    fn discard_guarded(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        target: Id,
        file: TabId,
    ) -> u64 {
        let summary = survey(local, inbox, target);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        wait(local, inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), true) if id == file)
                .then_some(())
        });
        local
            .action(Action::Discard(After::CloseSession(file), None))
            .unwrap();
        wait(local, inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        summary.plan
    }

    /// Q1, Q3. Discard All covers only the scratch text seen at confirmation, and a
    /// close started from another session returns there afterwards.
    #[test]
    fn discard_all_rechecks_scratch_edits_and_returns_to_the_origin() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let path = root.path().join("file.txt");
        fs::write(&path, b"disk").unwrap();
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("seen".into())).unwrap();
        let scratch = local.tab.screen.tab.unwrap();
        local.action(Action::Open(path.clone())).unwrap();
        let file = local.tab.screen.tab.unwrap();
        loaded(&mut local);
        local.action(Action::Insert("unsaved ".into())).unwrap();
        local.action(Action::NewSession("Origin".into())).unwrap();
        let origin = local.session_scope().unwrap();

        let plan = discard_guarded(&mut local, &inbox, target, file);
        assert_eq!(
            local.session_scope(),
            Some(target),
            "the guard shows its file"
        );
        local.switch_tab(scratch).unwrap();
        local.action(Action::Insert(" LATE".into())).unwrap();
        local.close_command(CloseCommand::Step(plan));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("edited after Discard All"), "{error}");
        assert_eq!(sessions(&local).len(), 3, "the session stays");

        local.attach_session(Some(origin)).unwrap();
        let plan = discard_guarded(&mut local, &inbox, target, file);
        local.close_command(CloseCommand::Step(plan));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
        assert_eq!(
            local.session_scope(),
            Some(origin),
            "back where Close started"
        );
        assert_eq!(fs::read(&path).unwrap(), b"disk");
    }

    /// Q3. Work still in flight in this window refuses the commit without publishing.
    #[test]
    fn close_refuses_a_busy_tab_at_commit() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let path = root.path().join("file.txt");
        fs::write(&path, b"disk").unwrap();
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        let scratch = local.tab.screen.tab.unwrap();
        local.action(Action::Open(path)).unwrap();
        let file = local.tab.screen.tab.unwrap();
        loaded(&mut local);
        local.action(Action::Insert("unsaved ".into())).unwrap();
        local.attach_session(None).unwrap();
        let plan = discard_guarded(&mut local, &inbox, target, file);
        local.state_mut(scratch).unwrap().uncertain = Some(JobId(7));
        local.close_command(CloseCommand::Step(plan));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("busy"), "{error}");
        assert_eq!(sessions(&local).len(), 2);
    }

    /// Q2. A changed or full destination keeps the plan so another destination can be chosen.
    #[test]
    fn move_all_can_choose_again_after_the_destination_changes() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("moving".into())).unwrap();
        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership + 1),
        ));
        let failure = wait(&mut local, &inbox, |event| match event {
            Event::Closed(_, Err(failure)) => Some(failure),
            Event::Closed(_, Ok(label)) => panic!("closed {label}"),
            _ => None,
        });
        assert!(failure.choose_again, "{}", failure.message);
        assert!(failure.message.contains("Destination changed"));
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
        assert_eq!(local.session_scope(), Some(default.id));
    }

    /// Q2. After a refused destination the user may back out to Discard All on the same plan.
    #[test]
    fn discard_all_after_a_refused_destination_binds_the_current_text() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("unsaved".into())).unwrap();
        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership + 1),
        ));
        assert!(closed(&mut local, &inbox).is_err());
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
    }

    /// Q2. Canceling before publication drops the plan; a stale step cannot resume it.
    #[test]
    fn cancel_drops_the_plan_before_publication() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.attach_session(None).unwrap();
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Cancel(summary.plan));
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("canceled"), "{error}");
        assert_eq!(sessions(&local).len(), 2);
    }

    /// Open a file with unsaved edits in the active session.
    fn dirty_file(local: &mut Coordinator, root: &tempfile::TempDir) -> TabId {
        let path = root.path().join("file.txt");
        fs::write(&path, b"disk").unwrap();
        local.action(Action::Open(path)).unwrap();
        let file = local.tab.screen.tab.unwrap();
        loaded(local);
        local.action(Action::Insert("unsaved ".into())).unwrap();
        file
    }

    /// Q3. A stream started after the choice gets its own guard; it never closes unasked.
    #[test]
    fn a_stream_started_during_the_plan_is_guarded_before_commit() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        let file = dirty_file(&mut local, &root);
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), true) if id == file)
                .then_some(())
        });
        local
            .action(Action::Discard(After::CloseSession(file), None))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        // New live work appears after the decision on the file.
        let (live, writer) = stream(&mut local);
        local.close_command(CloseCommand::Step(summary.plan));
        let guarded = wait(&mut local, &inbox, |event| match event {
            Event::StreamGuard(_, After::CloseSession(id), _) => Some(id),
            Event::Guard(_, After::CloseSession(id), _) => Some(id),
            Event::Closed(_, result) => panic!("closed past a live stream: {result:?}"),
            _ => None,
        });
        assert_eq!(guarded, live);
        assert_eq!(sessions(&local).len(), 2, "the session stays");
        drop(writer);
    }

    /// Q3. A stream that promotes to a scratch during the plan forces a fresh review.
    #[test]
    fn stream_promotion_during_the_plan_requires_a_new_review() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        let file = dirty_file(&mut local, &root);
        let (live, writer) = stream(&mut local);
        let summary = survey(&mut local, &inbox, target);
        assert_eq!(summary.scratches, 0, "a stream is not a scratch yet");
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), true) if id == file)
                .then_some(())
        });
        local
            .action(Action::Discard(After::CloseSession(file), None))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        // End of input promotes the stream to an editable scratch.
        drop(writer);
        let deadline = crate::test_support::deadline();
        while local.tabs.iter().any(|tab| {
            tab.id == live
                && tab
                    .shared
                    .as_ref()
                    .is_none_or(|shared| !shared.is_scratch() || shared.claim)
        }) || local.state(live).is_some_and(|state| state.live.is_some())
        {
            assert!(Instant::now() < deadline, "stream did not promote");
            local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        local.close_command(CloseCommand::Step(summary.plan));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Review Close"), "{error}");
        assert_eq!(sessions(&local).len(), 2, "the session stays");
        let again = survey(&mut local, &inbox, target);
        assert_eq!(
            again.scratches, 1,
            "the new review offers the scratch choices"
        );
    }

    /// Q3. A failed switch to `default` after a close is retried, never left stranded.
    #[test]
    fn falling_back_to_default_retries_after_a_failure() {
        use std::sync::atomic::AtomicBool;

        /// The disk confirms no change of the catalog while set.
        #[derive(Debug, Default)]
        struct FailSyncs(AtomicBool);
        impl crate::document::FaultInjector for FailSyncs {
            fn check(&self, point: document::IoPoint) -> io::Result<()> {
                if point.confirms_catalog() && self.0.load(Ordering::Acquire) {
                    return Err(io::Error::other("injected directory sync failure"));
                }
                Ok(())
            }
        }

        let root = tempfile::tempdir().unwrap();
        let fault = Arc::new(FailSyncs::default());
        let options = Options {
            faults: Some(fault.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let default = sessions(&local)[0].id;
        let shared = local.shared.as_mut().unwrap();
        shared.selected = None;
        shared.fallback = Some("Work was closed. Switched to default.".into());
        fault.0.store(true, Ordering::Release);
        // Another window's change, which has to be confirmed first.
        crate::editor::shared::tests::create_elsewhere(&root, "Other");
        // A second failure of the same kind is not told again.
        local.fall_back_to_default().unwrap();
        local.shared.as_mut().unwrap().due = Instant::now();
        local.fall_back_to_default().unwrap();
        assert_eq!(local.session_scope(), None);
        assert!(
            local.tab.screen.message.contains("Retrying"),
            "{}",
            local.tab.screen.message
        );
        assert_eq!(notices(&inbox), [local.tab.screen.message.as_str()]);
        // Without a session nothing would protect new text: refuse it.
        let tabs = local.tabs.len();
        assert!(matches!(local.action(Action::New), Err(Error::Busy)));
        let _ = local.action(Action::Insert("typed while stranded".into()));
        assert_eq!(local.tabs.len(), tabs, "no unprotected tab was created");
        fault.0.store(false, Ordering::Release);
        let deadline = crate::test_support::deadline();
        while local.session_scope() != Some(default) {
            assert!(Instant::now() < deadline, "default was never attached");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        let closed = "Work was closed. Switched to default.";
        assert_eq!(local.tab.screen.message, closed);
        assert_eq!(notices(&inbox), [closed]);
        // A second session of that name: the tab that comes to the front still
        // says it from the first time, and the window is told again.
        local.action(Action::New).unwrap();
        local.tab.screen.message = closed.into();
        let shared = local.shared.as_mut().unwrap();
        shared.selected = None;
        shared.fallback = Some(closed.into());
        local.fall_back_to_default().unwrap();
        assert!(local.tab.screen.tab.is_some());
        assert_eq!(notices(&inbox), [closed]);
    }

    /// A close tells the window what the row says, so that the order in which it
    /// reads the two does not matter: that all is done, or that the switch to
    /// `default` is late, and then its end.
    #[test]
    fn a_close_reports_what_the_row_says() {
        for late in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = profile(&root);
            let (mut local, inbox) = window(&options, true);
            let target = local.session_scope().unwrap();
            let summary = survey(&mut local, &inbox, target);
            let fault = late.then_some(io::ErrorKind::PermissionDenied);
            local.shared.as_mut().unwrap().switch_fault = fault;
            local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::Close));
            let mut told = Vec::new();
            let outcome = wait(&mut local, &inbox, |event| match event {
                Event::Notice(message) => {
                    told.push(message);
                    None
                }
                Event::Closed(_, result) => Some(result.unwrap()),
                _ => None,
            });
            let done = "Closed Session 1";
            let retrying = "Switching to default failed: permission denied. Retrying.";
            assert_eq!(outcome, if late { retrying } else { done });
            assert_eq!(told[0], outcome);
            settle(&mut local, |local| local.session_scope().is_some());
            told.extend(notices(&inbox));
            assert_eq!(told.last().unwrap(), done);
            assert_eq!(local.tab.screen.message, done);
        }
    }

    /// Q3. A peer polling between a catalog change and a failing sync keeps its view,
    /// then switches exactly once after the sync succeeds.
    #[test]
    fn peer_keeps_its_view_until_a_failing_close_sync_is_confirmed() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        /// Let the disk confirm nothing after the armed catalog change until released.
        #[derive(Debug, Default)]
        struct SyncGate {
            armed: AtomicBool,
            renamed: AtomicBool,
            release: AtomicBool,
            failures: AtomicUsize,
        }
        impl crate::document::FaultInjector for SyncGate {
            fn check(&self, point: document::IoPoint) -> io::Result<()> {
                match point {
                    document::IoPoint::Publish if self.armed.load(Ordering::Acquire) => {
                        self.renamed.store(true, Ordering::Release);
                    }
                    _ if point.confirms_catalog()
                        && self.renamed.load(Ordering::Acquire)
                        && !self.release.load(Ordering::Acquire) =>
                    {
                        self.failures.fetch_add(1, Ordering::AcqRel);
                        return Err(io::Error::other("injected directory sync failure"));
                    }
                    _ => {}
                }
                Ok(())
            }
        }

        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(SyncGate::default());
        let options = Options {
            faults: Some(gate.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        let default = sessions(&local)[0].id;
        local.action(Action::New).unwrap();
        local.action(Action::Insert("gone".into())).unwrap();

        // The peer runs on its own thread while the initiator waits on its receipt.
        let (ready, attached) = std::sync::mpsc::channel();
        let peer_gate = gate.clone();
        let peer_options = options.clone();
        let peer = thread::spawn(move || {
            let (mut peer, _inbox) = window(&peer_options, false);
            peer.attach_session(Some(target)).unwrap();
            ready.send(()).unwrap();
            let mut early = 0usize;
            let mut switches = 0usize;
            let mut scope = peer.session_scope();
            let deadline = crate::test_support::deadline();
            while peer.session_scope() != Some(default) || switches == 0 {
                assert!(Instant::now() < deadline, "peer did not switch");
                let released = peer_gate.release.load(Ordering::Acquire);
                peer.poll_background();
                if peer.session_scope() != scope {
                    switches += 1;
                    scope = peer.session_scope();
                    early += usize::from(!released);
                }
                if peer_gate.renamed.load(Ordering::Acquire) {
                    // Give the peer a fresh observation during the gated window.
                    peer.shared.as_mut().unwrap().due = Instant::now();
                }
                thread::sleep(Duration::from_millis(5));
            }
            // Keep polling briefly: the peer must not switch again.
            for _ in 0..40 {
                peer.poll_background();
                assert_eq!(peer.session_scope(), Some(default));
                thread::sleep(Duration::from_millis(5));
            }
            (early, switches, peer.tab.screen.message.clone())
        });
        attached.recv().unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!(summary.viewers, 1);

        // Release the sync only after the peer has polled across the gate.
        let releaser_gate = gate.clone();
        let releaser = thread::spawn(move || {
            let deadline = crate::test_support::deadline();
            while releaser_gate.failures.load(Ordering::Acquire) < 6 {
                assert!(Instant::now() < deadline, "sync gate was never reached");
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(300));
            releaser_gate.release.store(true, Ordering::Release);
        });
        gate.armed.store(true, Ordering::Release);
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        gate.armed.store(false, Ordering::Release);
        releaser.join().unwrap();
        let mut waiting = false;
        let mut committing = false;
        let result = wait(&mut local, &inbox, |event| match event {
            Event::CloseCommitting(_) => {
                committing = true;
                None
            }
            Event::CloseWaiting(_, note) => {
                assert!(note.contains("Retrying close sync"), "{note}");
                waiting = true;
                None
            }
            Event::Closed(_, result) => Some(result.map_err(|error| error.message)),
            _ => None,
        });
        assert_eq!(result, Ok("Closed Session 1".into()));
        assert!(committing && waiting, "the user saw the retry");
        assert_eq!(sessions(&local).len(), 1, "published exactly once");
        let (early, switches, message) = peer.join().unwrap();
        assert_eq!(early, 0, "the peer switched before the sync was confirmed");
        assert_eq!(switches, 1);
        assert_eq!(message, "Session 1 was closed. Switched to default.");
    }

    /// Q3. A close that the disk did not keep was not made: the session is
    /// there with its text, the user is told, and can close it again.
    #[test]
    fn a_close_that_the_disk_did_not_keep_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let disk = Arc::new(ForgetfulDisk::new(profile(&root).root.join("catalog")));
        let options = Options {
            faults: Some(disk.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let close = |local: &mut Coordinator, fails: bool| {
            let summary = survey(local, &inbox, target);
            disk.armed.store(fails, Ordering::Release);
            local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
            let mut waited = false;
            let result = wait(local, &inbox, |event| match event {
                Event::CloseWaiting(..) => {
                    waited = true;
                    None
                }
                Event::Closed(_, result) => Some(result.map_err(|error| error.message)),
                _ => None,
            });
            assert!(disk.forgot());
            (result, waited)
        };
        let lost = Err("The disk did not keep the change".into());
        assert_eq!(close(&mut local, true), (lost, true));
        assert_eq!(sessions(&local).len(), 2);
        assert_eq!(local.session_scope(), Some(target));
        assert_eq!(contents(&mut local), "kept");
        let done = Ok("Closed Session 1".into());
        assert_eq!(close(&mut local, false), (done, false));
        assert_eq!(sessions(&local).len(), 1);
    }

    /// Q3. Peer edits block the close, and a late checkpoint invalidates Discard All.
    #[test]
    fn peer_work_and_late_checkpoints_refuse_discard() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.poll_checkpoints().unwrap();
        local.attach_session(None).unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        let deadline = crate::test_support::deadline();
        while peer.tab.screen.loading || peer.tab.screen.document.is_none() {
            assert!(Instant::now() < deadline);
            peer.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        peer.action(Action::Insert("peer".into())).unwrap();
        let blocked = survey(&mut local, &inbox, target);
        assert!(
            blocked
                .blockers
                .iter()
                .any(|b| b.contains("unsaved changes")),
            "{:?}",
            blocked.blockers
        );
        // Parked work still blocks: the peer looking elsewhere does not release it.
        peer.attach_session(None).unwrap();
        assert!(!survey(&mut local, &inbox, target).blockers.is_empty());
        let checkpoint = |peer: &mut Coordinator| {
            let deadline = crate::test_support::deadline();
            while peer
                .tabs
                .iter()
                .any(|tab| tab.shared.as_ref().is_some_and(|s| s.claim))
            {
                assert!(Instant::now() < deadline, "peer checkpoint did not publish");
                peer.shared.as_mut().unwrap().checkpoint_due = Instant::now();
                peer.poll_background();
                thread::sleep(Duration::from_millis(5));
            }
        };
        checkpoint(&mut peer);
        let summary = survey(&mut local, &inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        // A newer checkpoint after the review must not be discarded by the old plan.
        peer.attach_session(Some(target)).unwrap();
        peer.action(Action::Insert(" newer".into())).unwrap();
        checkpoint(&mut peer);
        peer.attach_session(None).unwrap();
        local.close_command(CloseCommand::Choose(summary.plan, CloseChoice::DiscardAll));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Review Close"), "{error}");
        assert_eq!(
            sessions(&local).len(),
            2,
            "the newer scratch was not discarded"
        );
    }

    /// Publish this window's dirty scratch checkpoints, as the idle timer would.
    fn own_checkpoint(local: &mut Coordinator) {
        let deadline = crate::test_support::deadline();
        while local
            .tabs
            .iter()
            .any(|tab| tab.shared.as_ref().is_some_and(|s| s.claim))
        {
            assert!(Instant::now() < deadline, "checkpoint did not publish");
            local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Q2. This window's own idle checkpoint while the dialog is open is not a
    /// change by someone else, so Move All and Discard All still commit.
    #[test]
    fn own_checkpoint_during_the_plan_keeps_the_review() {
        for discard in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = profile(&root);
            let (mut local, inbox) = window(&options, true);
            let target = local.session_scope().unwrap();
            local.action(Action::New).unwrap();
            local.action(Action::Insert("typed".into())).unwrap();
            let default = sessions(&local)[0].clone();
            let summary = survey(&mut local, &inbox, target);
            own_checkpoint(&mut local);
            let choice = if discard {
                CloseChoice::DiscardAll
            } else {
                CloseChoice::MoveAll(default.id, default.membership)
            };
            local.close_command(CloseCommand::Choose(summary.plan, choice));
            assert_eq!(closed(&mut local, &inbox), Ok("Closed Session 1".into()));
            assert_eq!(sessions(&local).len(), 1);
            let view = local
                .shared
                .as_ref()
                .unwrap()
                .profile
                .call(|registry| registry.snapshot(None, None))
                .unwrap()
                .unwrap();
            assert_eq!(view.tabs.len(), usize::from(!discard));
            if !discard {
                assert_eq!(contents(&mut local), "typed");
            }
        }
    }

    /// Q2. A retained scratch is restored for Save As, also when the disk does
    /// not confirm that. One that cannot load is reported.
    #[test]
    fn save_individually_restores_retained_and_reports_unloadable() {
        for uncertain in [false, true] {
            restore_retained_for_save_as(uncertain);
        }
    }

    fn restore_retained_for_save_as(uncertain: bool) {
        use crate::{editor::shared::tests::FailSync, recovery::catalog::registry::Registry};
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        if !uncertain {
            local.attach_session(None).unwrap();
        }
        let mut registry = Registry::open(options.clone()).unwrap();
        let object = registry
            .writer()
            .prepare(None, &Cancellation::default())
            .unwrap();
        let row = transact_tab(
            &mut registry,
            TabChange::Add {
                session: target,
                id: Id::fresh().unwrap(),
                kind: NewTab::Scratch(object, SavedView::default()),
            },
        )
        .unwrap();
        drop(registry);
        crate::recovery::catalog::retain_for_test(&options, row.id, "");
        let summary = survey(&mut local, &inbox, target);
        assert_eq!((summary.scratches, summary.retained), (1, 1));
        if uncertain {
            fail.arm();
        }
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, progress) => {
                assert_eq!(progress, "1 of 1");
                Some(tab)
            }
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert!(fail.is_over());
        let path = root.path().join("retained.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(_), false)).then_some(())
        });
        local.close_command(CloseCommand::Step(summary.plan));
        assert!(closed(&mut local, &inbox).is_ok());
        assert_eq!(fs::read(&path).unwrap(), b"");

        let (mut other, other_inbox) = window(&options, true);
        let broken = other.session_scope().unwrap();
        other.attach_session(None).unwrap();
        let mut registry = Registry::open(options.clone()).unwrap();
        let object = registry
            .writer()
            .prepare(None, &Cancellation::default())
            .unwrap();
        let row = transact_tab(
            &mut registry,
            TabChange::Add {
                session: broken,
                id: Id::fresh().unwrap(),
                kind: NewTab::Scratch(object, SavedView::default()),
            },
        )
        .unwrap();
        drop(registry);
        crate::recovery::catalog::retain_for_test(&options, row.id, "Scratch object is missing");
        if let TabKind::Scratch {
            creator, object, ..
        } = row.kind
        {
            fs::remove_file(options.object_path(creator, object)).unwrap();
        }
        let summary = survey(&mut other, &other_inbox, broken);
        assert_eq!(summary.unloadable, 1);
        other.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let error = closed(&mut other, &other_inbox).unwrap_err();
        assert!(error.contains("cannot be prepared"), "{error}");
        assert_eq!(sessions(&other).len(), 2, "the session stays open");
    }

    /// Poll `local` until `done` holds, failing after ten seconds.
    fn settle(local: &mut Coordinator, mut done: impl FnMut(&Coordinator) -> bool) {
        let deadline = crate::test_support::deadline();
        while !done(local) {
            assert!(Instant::now() < deadline, "the window did not settle");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Visit `target`, then park it by switching to `default`.
    fn park(peer: &mut Coordinator, target: Id) {
        peer.attach_session(Some(target)).unwrap();
        settle(peer, |peer| !peer.tab.screen.loading);
        peer.attach_session(None).unwrap();
        assert!(peer.shared.as_ref().unwrap().focus.contains_key(&target));
    }

    /// Close `target` from `local`, which is not viewing it.
    fn close_elsewhere(local: &mut Coordinator, inbox: &Receiver<Event>, choice: CloseChoice) {
        let target = sessions(local)
            .into_iter()
            .find(|session| session.ordinal == 1)
            .unwrap()
            .id;
        let summary = survey(local, inbox, target);
        assert_eq!(summary.viewers, 0, "a parked session has no viewer");
        local.close_command(CloseCommand::Choose(summary.plan, choice));
        assert!(closed(local, inbox).is_ok());
    }

    /// Quit finishes when another window closed a parked session after this
    /// window's last observation, so no refresh could release it first.
    #[test]
    fn quit_skips_a_parked_session_closed_after_the_last_observation() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.attach_session(None).unwrap();
        let (mut peer, peer_inbox) = window(&options, false);
        park(&mut peer, target);
        // Hold back the peer's background observation so Quit meets the close first.
        let shared = peer.shared.as_mut().unwrap();
        shared.observation = None;
        shared.due = Instant::now() + Duration::from_secs(3600);

        close_elsewhere(&mut local, &inbox, CloseChoice::Close);
        peer.action(Action::FinishQuit).unwrap();
        let sequence = peer.active_sequence;
        wait(&mut peer, &peer_inbox, |event| {
            matches!(event, Event::QuitReady(ready) if ready == sequence).then_some(())
        });
        assert!(peer.quit_ready);
        assert!(!peer.shared.as_ref().unwrap().focus.contains_key(&target));
    }

    /// A window releases the tabs and focus of a parked session that another
    /// window closed, and then quits normally.
    #[test]
    fn a_parked_session_closed_elsewhere_releases_its_tabs() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let path = root.path().join("file.txt");
        fs::write(&path, b"disk").unwrap();
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.attach_session(None).unwrap();
        let (mut peer, peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        peer.action(Action::Open(path)).unwrap();
        park(&mut peer, target);
        assert_eq!(
            peer.tabs
                .iter()
                .filter(|tab| tab.scope == Some(target))
                .count(),
            1
        );

        close_elsewhere(&mut local, &inbox, CloseChoice::Close);
        settle(&mut peer, |peer| {
            peer.tabs.iter().all(|tab| tab.scope != Some(target))
        });
        assert!(!peer.shared.as_ref().unwrap().focus.contains_key(&target));
        assert_eq!(fs::read(root.path().join("file.txt")).unwrap(), b"disk");
        peer.action(Action::FinishQuit).unwrap();
        let sequence = peer.active_sequence;
        wait(&mut peer, &peer_inbox, |event| {
            matches!(event, Event::QuitReady(ready) if ready == sequence).then_some(())
        });
    }

    /// A parked scratch that Move All sends to a session this window never
    /// visited keeps its local tab, bound to the destination.
    #[test]
    fn a_parked_scratch_moved_elsewhere_follows_its_row() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("moved".into())).unwrap();
        local.attach_session(None).unwrap();
        let (destination_window, _destination_inbox) = window(&options, true);
        let destination = destination_window.session_scope().unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        park(&mut peer, target);
        let parked: Vec<_> = peer
            .tabs
            .iter()
            .filter(|tab| tab.scope == Some(target))
            .map(|tab| tab.id)
            .collect();
        assert_eq!(parked.len(), 1);

        let membership = sessions(&local)
            .into_iter()
            .find(|session| session.id == destination)
            .unwrap()
            .membership;
        close_elsewhere(
            &mut local,
            &inbox,
            CloseChoice::MoveAll(destination, membership),
        );
        settle(&mut peer, |peer| {
            peer.tabs.iter().all(|tab| tab.scope != Some(target))
        });
        assert!(!peer.shared.as_ref().unwrap().focus.contains_key(&target));
        let kept = peer.tabs.iter().find(|tab| tab.id == parked[0]).unwrap();
        assert_eq!(kept.scope, Some(destination));
        peer.attach_session(Some(destination)).unwrap();
        assert_eq!(peer.tab.screen.tab, Some(parked[0]));
        // A rebound scratch reloads its new content in the background.
        settle(&mut peer, |peer| {
            peer.tabs
                .iter()
                .find(|tab| tab.id == parked[0])
                .and_then(|tab| tab.shared.as_ref())
                .is_some_and(|attached| {
                    !attached.pending_load && attached.loaded == Some(attached.authority())
                })
        });
        assert_eq!(contents(&mut peer), "moved");
        drop(destination_window);
    }

    /// Load the active tab in `peer` and publish `text` as its checkpoint.
    fn peer_checkpoints(peer: &mut Coordinator, target: Id, text: &str) {
        peer.attach_session(Some(target)).unwrap();
        settle(peer, |peer| {
            !peer.tab.screen.loading && peer.tab.screen.document.is_some()
        });
        peer.action(Action::Insert(text.into())).unwrap();
        own_checkpoint(peer);
        peer.attach_session(None).unwrap();
    }

    /// The content revision the catalog holds for the only scratch in `session`.
    fn catalog_content(local: &Coordinator, session: Id) -> Option<u64> {
        let view = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(move |registry| registry.snapshot(Some(session), None))
            .unwrap()
            .unwrap();
        let scratches: Vec<_> = view
            .tabs
            .iter()
            .filter(|row| matches!(row.kind, TabKind::Scratch { .. }))
            .collect();
        assert_eq!(scratches.len(), 1);
        content_of(scratches[0])
    }

    /// Move All of a parked scratch that a peer checkpointed since this window
    /// loaded it keeps the peer's text, and the moved tab shows that text.
    #[test]
    fn move_all_keeps_a_peer_checkpoint_newer_than_the_parked_buffer() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        let moved = local.tab.screen.tab.unwrap();
        local.poll_checkpoints().unwrap();
        local.attach_session(None).unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        peer_checkpoints(&mut peer, target, "peer");
        let published = catalog_content(&local, target);

        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        assert!(closed(&mut local, &inbox).is_ok());
        assert_eq!(catalog_content(&local, default.id), published);
        local.switch_tab(moved).unwrap();
        settle(&mut local, |local| {
            local
                .tabs
                .with_id(moved)
                .and_then(|tab| tab.shared.as_ref())
                .is_some_and(|attached| {
                    !attached.pending_load && attached.loaded == Some(attached.authority())
                })
                && !local.tab.screen.loading
        });
        assert_eq!(
            contents(&mut local),
            "peer",
            "the moved tab shows the peer's text"
        );
        local.action(Action::Insert("!".into())).unwrap();
        own_checkpoint(&mut local);
        assert_ne!(catalog_content(&local, default.id), published);
        // A reloaded scratch opens with the caret at the start.
        assert_eq!(contents(&mut local), "!peer");
    }

    /// Move All refuses to publish local edits made on a scratch revision that a
    /// peer has since replaced, so the peer's checkpoint survives.
    #[test]
    fn move_all_refuses_local_edits_on_a_replaced_scratch() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.poll_checkpoints().unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        peer.attach_session(None).unwrap();
        // Hold this window's checkpoint back so only Move All could publish its text.
        local.action(Action::Insert("local".into())).unwrap();
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);
        peer_checkpoints(&mut peer, target, "peer");
        let published = catalog_content(&local, target);
        local.attach_session(None).unwrap();
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);

        let default = sessions(&local)[0].clone();
        let summary = survey(&mut local, &inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("changed in another window"), "{error}");
        assert_eq!(sessions(&local).len(), 2, "the session stays open");
        assert_eq!(catalog_content(&local, target), published);
    }

    /// Save Individually counts only converted scratches, so a named file
    /// guarded first does not advance the progress shown for the scratches.
    #[test]
    fn save_individually_progress_skips_a_guarded_named_file() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let path = root.path().join("named.txt");
        fs::write(&path, b"disk").unwrap();
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("scratch".into())).unwrap();
        local.action(Action::Open(path.clone())).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        local.action(Action::Insert("edit ".into())).unwrap();
        let file = local.tab.screen.tab.unwrap();
        let summary = survey(&mut local, &inbox, target);
        assert_eq!((summary.scratches, summary.files), (1, 1));
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Guard(_, After::CloseSession(id), true) if id == file)
                .then_some(())
        });
        local
            .action(Action::Discard(After::CloseSession(file), None))
            .unwrap();
        wait(&mut local, &inbox, |event| {
            matches!(event, Event::Proceed(_, After::CloseSession(_))).then_some(())
        });
        local.close_command(CloseCommand::Step(summary.plan));
        let progress = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, _, progress) => Some(progress),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(progress, "1 of 1");
        assert_eq!(
            fs::read(&path).unwrap(),
            b"disk",
            "the discarded edit stays unsaved"
        );
    }

    /// Move All of a scratch whose first load is still running in the closing
    /// window reloads it in the destination, so it shows the moved text.
    #[test]
    fn move_all_reloads_a_scratch_whose_load_was_in_flight() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, _inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        own_checkpoint(&mut local);
        local.attach_session(None).unwrap();
        let (mut peer, peer_inbox) = window(&options, false);
        let default = sessions(&peer)[0].clone();
        assert_ne!(peer.session_scope(), Some(target));
        let summary = survey(&mut peer, &peer_inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        // The load starts here and completes only after the close commits.
        peer.load_wait = Duration::ZERO;
        peer.attach_session(Some(target)).unwrap();
        let moved = peer.tab.screen.tab.unwrap();
        peer.poll_opens().unwrap();
        assert!(
            peer.tab.screen.loading
                && peer
                    .tabs
                    .with_id(moved)
                    .and_then(|tab| tab.shared.as_ref())
                    .is_some_and(|attached| !attached.pending_load),
            "the first load is in flight"
        );
        peer.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::MoveAll(default.id, default.membership),
        ));
        assert!(closed(&mut peer, &peer_inbox).is_ok());
        assert_eq!(peer.tabs.with_id(moved).unwrap().scope, Some(default.id));
        peer.switch_tab(moved).unwrap();
        settle(&mut peer, |peer| {
            !peer.tab.screen.loading && peer.tab.screen.document.is_some()
        });
        assert_eq!(contents(&mut peer), "base");
    }

    /// Open Save Individually in `local` for the single checkpointed scratch
    /// of a session that `peer` also views. Returns the plan, target and tab.
    fn picker_with_viewer(
        options: &Options,
    ) -> (
        Coordinator,
        Receiver<Event>,
        Coordinator,
        Receiver<Event>,
        u64,
        Id,
        TabId,
    ) {
        let (mut local, inbox) = window(options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        own_checkpoint(&mut local);
        let (mut peer, peer_inbox) = window(options, false);
        peer.attach_session(Some(target)).unwrap();
        settle(&mut peer, |peer| {
            !peer.tab.screen.loading && peer.tab.screen.document.is_some()
        });
        let summary = survey(&mut local, &inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        (local, inbox, peer, peer_inbox, summary.plan, target, tab)
    }

    /// Submit the picker's path, then return the close result, if any.
    fn submit_picker(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        tab: TabId,
        path: &Path,
    ) -> Result<String, String> {
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.to_path_buf()),
            ))
            .unwrap();
        closed(local, inbox)
    }

    /// The Save Individually picker refuses to save or convert a scratch that
    /// another window moved out of the closing session while it was open.
    #[test]
    fn save_individually_refuses_a_scratch_moved_while_the_picker_is_open() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox, mut peer, _peer_inbox, _plan, target, tab) =
            picker_with_viewer(&options);
        let all = sessions(&peer);
        let source = all.iter().find(|session| session.id == target).unwrap();
        let default = all.iter().find(|session| session.id != target).unwrap();
        let moving = peer.tab.screen.tab.unwrap();
        peer.move_tabs(&MoveRequest {
            source: (source.id, source.membership),
            destination: (default.id, default.membership),
            tabs: vec![moving],
            group: None,
            gate: Arc::default(),
        })
        .unwrap();
        settle(&mut peer, |peer| {
            peer.tabs
                .with_id(moving)
                .is_some_and(|tab| tab.scope == Some(default.id))
        });
        settle(&mut local, |local| {
            local
                .tabs
                .with_id(tab)
                .is_some_and(|entry| entry.scope == Some(default.id))
        });

        let path = root.path().join("moved.txt");
        let error = submit_picker(&mut local, &inbox, tab, &path).unwrap_err();
        assert!(error.contains("Review Close again"), "{error}");
        assert!(!path.exists(), "no file is created");
        assert!(
            catalog_scratch(&local, default.id),
            "the moved row stays a scratch"
        );
        assert_eq!(sessions(&local).len(), 2, "the session stays open");
    }

    /// The Save Individually picker refuses to save a scratch revision that
    /// arrived from another window after the picker opened.
    #[test]
    fn save_individually_refuses_a_scratch_changed_while_the_picker_is_open() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox, mut peer, _peer_inbox, _plan, target, tab) =
            picker_with_viewer(&options);
        peer.action(Action::Insert("peer ".into())).unwrap();
        own_checkpoint(&mut peer);
        let published = catalog_content(&local, target);
        settle(&mut local, |local| {
            local
                .tabs
                .with_id(tab)
                .and_then(|entry| entry.shared.as_ref())
                .is_some_and(|attached| {
                    attached.content() == published && attached.loaded == Some(attached.authority())
                })
        });
        assert_eq!(
            contents(&mut local),
            "basepeer ",
            "the new revision arrived"
        );

        let path = root.path().join("changed.txt");
        let error = submit_picker(&mut local, &inbox, tab, &path).unwrap_err();
        assert!(error.contains("Review Close again"), "{error}");
        assert!(!path.exists(), "no file is created");
        assert!(catalog_scratch(&local, target), "the row stays a scratch");
        assert_eq!(sessions(&local).len(), 2, "the session stays open");
    }

    /// Whether `session` still holds a scratch row.
    fn catalog_scratch(local: &Coordinator, session: Id) -> bool {
        local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(move |registry| registry.snapshot(Some(session), None))
            .unwrap()
            .unwrap()
            .tabs
            .iter()
            .any(|row| matches!(row.kind, TabKind::Scratch { .. }))
    }

    /// This window's own idle checkpoint while the picker is open publishes
    /// the text the user is saving, so the save still proceeds.
    #[test]
    fn save_individually_follows_its_own_checkpoint_while_the_picker_is_open() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("draft".into())).unwrap();
        local.shared.as_mut().unwrap().checkpoint_due = Instant::now() + Duration::from_secs(3600);
        let before = catalog_content(&local, target);
        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        own_checkpoint(&mut local);
        assert_ne!(
            catalog_content(&local, target),
            before,
            "the checkpoint published"
        );

        let path = root.path().join("draft.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        wait(&mut local, &inbox, |event| match event {
            Event::Guard(_, After::CloseSession(id), false) if id == tab => Some(()),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(fs::read(&path).unwrap(), b"draft");
        local.close_command(CloseCommand::Step(summary.plan));
        assert!(closed(&mut local, &inbox).is_ok());
    }

    /// A Save Individually save queued behind another save rechecks its
    /// scratch at admission, so a move after the path was chosen still stops it.
    #[test]
    fn save_individually_rechecks_a_queued_save_at_admission() {
        use crate::editor::tests::{SaveGate, saved};

        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let gate = SaveGate::pause_publication();
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        own_checkpoint(&mut local);
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        settle(&mut peer, |peer| {
            !peer.tab.screen.loading && peer.tab.screen.document.is_some()
        });
        // Hold a save of a file in `default` so the picker's save queues.
        local.attach_session(None).unwrap();
        let named = root.path().join("named.txt");
        fs::write(&named, b"named").unwrap();
        local.open_and_switch(&named).unwrap();
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();

        let summary = survey(&mut local, &inbox, target);
        assert!(summary.blockers.is_empty(), "{:?}", summary.blockers);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        let path = root.path().join("queued.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        assert!(local.queued_for(tab), "the save waits behind the held save");

        let all = sessions(&peer);
        let source = all.iter().find(|session| session.id == target).unwrap();
        let default = all.iter().find(|session| session.id != target).unwrap();
        let moving = peer.tab.screen.tab.unwrap();
        peer.move_tabs(&MoveRequest {
            source: (source.id, source.membership),
            destination: (default.id, default.membership),
            tabs: vec![moving],
            group: None,
            gate: Arc::default(),
        })
        .unwrap();
        let observation = crate::test_support::deadline();
        while local
            .tabs
            .with_id(tab)
            .is_none_or(|entry| entry.scope != Some(default.id))
        {
            assert!(Instant::now() < observation, "the move was not observed");
            local.poll_shared().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(local.queued_for(tab), "the save is still queued");

        gate.release();
        saved(&mut local);
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Review Close again"), "{error}");
        assert!(!path.exists(), "no file is created");
        assert!(
            catalog_scratch(&local, default.id),
            "the moved row stays a scratch"
        );
        assert_eq!(fs::read(&named).unwrap(), b"edited named");
    }

    /// A scratch that is refreshing to a peer's checkpoint when Save
    /// Individually reaches it is offered once the new text has loaded, and
    /// that text is saved.
    #[test]
    fn save_individually_offers_a_refreshing_scratch_after_it_loads() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        own_checkpoint(&mut local);
        let tab = local.tab.screen.tab.unwrap();
        let (mut peer, _peer_inbox) = window(&options, false);
        peer.attach_session(Some(target)).unwrap();
        settle(&mut peer, |peer| {
            !peer.tab.screen.loading && peer.tab.screen.document.is_some()
        });
        let summary = survey(&mut local, &inbox, target);
        peer.action(Action::Insert("peer ".into())).unwrap();
        own_checkpoint(&mut peer);
        // Observe the checkpoint without letting the refresh finish.
        let deadline = crate::test_support::deadline();
        while local
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .is_some_and(|attached| attached.loaded == Some(attached.authority()))
        {
            assert!(Instant::now() < deadline, "the checkpoint was not observed");
            local.poll_shared().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!local.tab.screen.loading, "the old text stays visible");
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let offered = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(offered, tab);
        assert_eq!(
            contents(&mut local),
            "basepeer ",
            "the picker shows the new text"
        );

        let path = root.path().join("refreshed.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        wait(&mut local, &inbox, |event| match event {
            Event::Guard(_, After::CloseSession(id), false) if id == tab => Some(()),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        assert_eq!(fs::read(&path).unwrap(), b"basepeer ");
    }

    /// A local edit made while the picker's save waits in the queue stops it.
    #[test]
    fn save_individually_refuses_a_local_edit_while_the_save_is_queued() {
        use crate::editor::tests::SaveGate;

        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let gate = SaveGate::pause_publication();
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        let (events, inbox) = sync_channel(256);
        local.events = events;
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(true, None).unwrap();
        let target = local.session_scope().unwrap();
        local.action(Action::New).unwrap();
        local.action(Action::Insert("base".into())).unwrap();
        own_checkpoint(&mut local);
        local.attach_session(None).unwrap();
        let named = root.path().join("named.txt");
        fs::write(&named, b"named").unwrap();
        local.open_and_switch(&named).unwrap();
        local.action(Action::Insert("edited ".into())).unwrap();
        local.action(Action::Save(None)).unwrap();
        gate.wait_until_blocked();

        let summary = survey(&mut local, &inbox, target);
        local.close_command(CloseCommand::Choose(
            summary.plan,
            CloseChoice::SaveIndividually,
        ));
        let tab = wait(&mut local, &inbox, |event| match event {
            Event::CloseSaveAs(_, tab, _) => Some(tab),
            Event::Closed(_, result) => panic!("{result:?}"),
            _ => None,
        });
        let path = root.path().join("queued.txt");
        local
            .action(Action::SaveGuard(
                After::CloseSession(tab),
                Some(path.clone()),
            ))
            .unwrap();
        assert!(local.queued_for(tab), "the save waits behind the held save");
        assert_eq!(local.tab.screen.tab, Some(tab));
        local.action(Action::Insert("late ".into())).unwrap();

        gate.release();
        let error = closed(&mut local, &inbox).unwrap_err();
        assert!(error.contains("Review Close again"), "{error}");
        assert!(!path.exists(), "no file is created");
        assert!(catalog_scratch(&local, target), "the row stays a scratch");
    }
}
