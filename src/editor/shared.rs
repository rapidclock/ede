//! Process-local views of the durable Sessions catalog.

use super::{
    backup::Writer,
    session::{Rest, Tab},
    *,
};
use crate::recovery::{
    Id, Options, View as SavedView,
    catalog::{
        Binding, FolderPanel, Kept, Placement, SavedView as BoundView, Session, StreamSource,
        Tab as CatalogTab, TabKind, folder,
        registry::{
            CatalogView, Change, CloseBatch, FileBatch, KeptId, NewTab, OtherKept, Recovered,
            TabAuthority, TabChange, ViewBatch, Work,
        },
    },
    profile::{
        Profile, create_session, reap_streams, settle, transact_files, transact_made,
        transact_tab_made,
    },
};
use crate::{
    document::{NEWER_EDITS_LOST, Restored},
    ssh::address::Server,
};
use std::{
    collections::{HashMap, HashSet},
    io,
    time::Instant,
};

#[cfg(test)]
use crate::recovery::profile::{transact, transact_tab};

mod checkpoint;
pub(in crate::editor) mod delete;
pub(super) use delete::failed_message;
pub(crate) use delete::{
    Confirmed, Count, DeleteReply, DeleteRequest, Deletion, Identity, ROOT_NOT_DELETED,
    Target as DeleteTarget, UNSAVED_SHOWN, UnsavedFile, count, deleted_message, identify,
};
mod entries;
pub(crate) use entries::{EntryKind, EntryRequest, MOVED, ServerAnswer, holds_root};
pub(super) use entries::{
    ROOT_STAYS, leads_back, left_behind, not_followed, shown, single_component, wait_for_save,
};
mod closing;
pub(crate) use closing::{CloseChoice, CloseCommand, CloseFailure, CloseSummary};
mod movement;
pub(crate) use movement::{MoveRequest, RequestGate};
mod placement;
pub(crate) use placement::{NEEDS_SESSION, NotPlaced, PlacementRequest};
mod refresh_scratch;
pub(super) mod remote_cache;
mod retained;
mod save;
mod shown;
pub(super) use save::{PendingSave, SaveReservation, SaveSettlement};

const POLL: Duration = Duration::from_millis(250);
/// How often to look whether another ede has ended and left unsaved edits.
const TAKE_OVER: Duration = Duration::from_secs(2);

/// User-visible identity of a session without transferring its tabs into the terminal loop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionRow {
    pub(crate) id: Id,
    pub(crate) membership: u64,
    pub(crate) label: String,
    pub(crate) name: Option<String>,
    pub(crate) default: bool,
    /// The folder of a folder session.
    pub(crate) folder: Option<PathBuf>,
    /// Why the folder cannot be used, as of the last listing. Such a row can
    /// be renamed or closed but not switched to.
    pub(crate) folder_error: Option<String>,
    /// The server of a session on one. The label ends with it.
    pub(crate) server: Option<Server>,
    /// Whether that waits for the user to connect it in this window.
    pub(crate) waits: bool,
    /// How many of its tabs have edits that were kept when ede was quit.
    pub(crate) kept: usize,
    /// A folder session's saved side panel state, as of the last snapshot.
    pub(crate) panel: Option<FolderPanel>,
}

/// Live state for one stable row. A dirty buffer keeps the revision it first edited.
pub(super) struct AttachedTab {
    row: CatalogTab,
    pub(super) claim: bool,
    acknowledged: Option<ContentMark>,
    pub(super) pending_load: bool,
    loaded: Option<LoadAuthority>,
    pub(super) conflicted: bool,
}

#[derive(Clone, Copy)]
struct ContentMark {
    document: DocumentId,
    content_id: u64,
    revision: document::Revision,
    view: SavedView,
}

impl ContentMark {
    /// A descriptor index can be reused when compaction renumbers an edited Undo branch.
    fn same_content(self, other: Self) -> bool {
        self.document == other.document && self.content_id == other.content_id
    }
}

/// A prepared document can only install if the exact row is still current.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct LoadAuthority(TabAuthority, Option<u64>);

impl AttachedTab {
    fn new(row: CatalogTab, pending_load: bool) -> Self {
        Self {
            row,
            claim: false,
            acknowledged: None,
            pending_load,
            loaded: None,
            conflicted: false,
        }
    }

    /// What the row's own texts take in memory.
    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        match &self.row.kind {
            TabKind::Named {
                path,
                diagnostic,
                kept,
            } => {
                let kept = kept.as_ref();
                let kept = kept.map_or(0, |kept| size_of_val(&**kept) + kept.noted.heap_bytes());
                path.capacity() + diagnostic.capacity() + kept
            }
            _ => 0,
        }
    }

    /// The catalog row as this window last saw it.
    pub(super) fn row(&self) -> &CatalogTab {
        &self.row
    }

    /// Whether the row has edits that were kept when ede was quit.
    pub(super) fn is_kept(&self) -> bool {
        self.row.kind.kept().is_some()
    }

    pub(super) fn is_scratch(&self) -> bool {
        matches!(self.row.kind, TabKind::Scratch { .. })
    }

    /// The length of its stored text, when it is a scratch.
    pub(super) fn scratch_len(&self) -> Option<u64> {
        match self.row.kind {
            TabKind::Scratch { len, .. } => Some(len),
            _ => None,
        }
    }

    fn content(&self) -> Option<u64> {
        match self.row.kind {
            TabKind::Scratch { content, .. } => Some(content),
            _ => None,
        }
    }

    /// Take over where the catalog has the tab, and nothing else. Content,
    /// claims and pending loads do not depend on it.
    ///
    /// A row with another membership is left to reconcile, which replaces the
    /// whole row.
    fn adopt_placement(&mut self, row: &CatalogTab) {
        if self.row.membership == row.membership {
            self.row.order = row.order;
            self.row.placement = row.placement;
        }
    }

    fn authority(&self) -> LoadAuthority {
        LoadAuthority(TabAuthority::from(&self.row), self.content())
    }
}

/// The tab a pending close is about, as it was when the close was asked for.
#[derive(Clone, Copy)]
struct CloseGuard {
    tab: TabId,
    authority: LoadAuthority,
    /// The section the tab has to stay in for the close to go on.
    section: Option<Placement>,
    /// The kept edits on its row that the user was asked about.
    asked: Option<KeptId>,
}

/// A remote copy's catalog claim on its destination path, held from before
/// the file is written until the tab has converted or the copy failed.
pub(super) struct CopyReservation {
    at: TabAuthority,
    request: Id,
}

/// Local intent to publish a stable membership before exposing a newly opened tab.
pub(super) enum NewMembership {
    Named(PathBuf),
    EmptyScratch,
    Stream(StreamSource, String),
    /// A remote tab's label and requested URL.
    Remote(String, String),
}

/// What the user is told when something that was done, and only had to be
/// confirmed by the disk, is not in the catalog any more. It may be something
/// that ede saves without a word, like where the carets are.
const NOT_KEPT: &str = "The disk did not keep the last change to Tabs or Sessions";

/// The sessions that are on servers, and the generation of the catalog that says
/// so.
type OnServers = (Vec<(Id, Server)>, Option<u64>);

/// One background refresh of the catalog.
struct Observation {
    /// The viewed session when the catalog changed since the last observation.
    view: Option<CatalogView>,
    /// Parked sessions that no longer exist, and the current rows of their
    /// local tabs. Only checked when the catalog changed.
    departed: (Vec<Id>, Vec<CatalogTab>),
    /// The rows of their local tabs that no longer exist.
    gone: Vec<Id>,
    /// Only read when the catalog is another one than the last time, and this
    /// window uses a server.
    servers: Option<OnServers>,
}

/// The startup refusal for a recovery profile. It names the root, since
/// the OS error alone (such as "Not a directory") does not say which state
/// directory needs attention.
pub(super) fn unusable(root: &Path, error: impl std::fmt::Display) -> String {
    format!(
        "Recovery profile at {} is unusable: {error}",
        root.display()
    )
}

/// One pending asynchronous catalog observation and local focus for each visited session.
pub(super) struct Shared {
    profile: Profile,
    /// Writes down which unsaved edits are where.
    pub(super) backup: Writer,
    /// The profile directory, for the lock that file saves publish under.
    root: PathBuf,
    selected: Option<Session>,
    generation: Option<u64>,
    /// The generation that the servers were read from. What this window has
    /// published itself is no change for `generation`.
    servers_at: Option<u64>,
    focus: HashMap<Id, Option<TabId>>,
    /// Groups of each visited session, with this window's collapsed state.
    groups: HashMap<Id, placement::SessionGroups>,
    observation: Option<Receiver<io::Result<Observation>>>,
    due: Instant,
    /// When to look for another ede that has ended and left unsaved edits.
    take_over_due: Instant,
    /// The unsaved edits that were found. They wait here until they are told,
    /// whatever becomes of the observation that has found them.
    recovered: (mpsc::Sender<Recovered>, Receiver<Recovered>),
    failures: u8,
    quitting: Option<u64>,
    checkpoint_due: Instant,
    checkpoint_interval: Duration,
    /// The last checkpoint failed, and the next one waits for its time.
    checkpoint_waits: bool,
    checkpoint: Option<Checkpoint>,
    checkpoint_ack: Option<checkpoint::PendingAcknowledgement>,
    /// The scratch whose checkpoint started last. The tabs after it are next, so
    /// that one that fails again and again does not hold up the others.
    checkpoint_turn: Option<TabId>,
    recovery_page: Option<(u64, Id, Vec<CatalogTab>)>,
    scratch_refresh: Option<refresh_scratch::ScratchRefresh>,
    close_guard: Option<CloseGuard>,
    sessions_page: Option<Option<crate::recovery::catalog::registry::Cursor>>,
    closing: Option<closing::ClosePlan>,
    close_counter: u64,
    /// Notice to show once a window that lost its closed session attaches `default`.
    /// Set while that attach is being retried with backoff.
    fallback: Option<String>,
    /// A tab of the viewed session that this window had no room for, by its path
    /// if it has one. Of several it is the one that needs the least room. The
    /// user has been told then.
    crowded: Option<Option<PathBuf>>,
    /// Tests only: an error the next reconcile of an observed catalog view
    /// returns before it changes anything.
    #[cfg(test)]
    reconcile_fault: Option<io::ErrorKind>,
    /// Tests only: an error the next attempt to leave a closed session
    /// returns before it forgets the session.
    #[cfg(test)]
    leave_fault: Option<io::ErrorKind>,
    /// Tests only: an error the next switch to `default` after a close meets.
    #[cfg(test)]
    switch_fault: Option<io::ErrorKind>,
    /// Tests only: the answer of a look at the catalog waits.
    #[cfg(test)]
    holds_look: bool,
}

struct Checkpoint {
    tab: TabId,
    authority: TabAuthority,
    base: u64,
    mark: ContentMark,
    worker: JoinHandle<io::Result<crate::recovery::catalog::registry::ScratchCheckpoint>>,
    cancel: Cancellation,
    kind: checkpoint::CheckpointKind,
}

impl Shared {
    /// The folder of the profile.
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// The thread that reads and writes the catalog.
    pub(super) fn profile(&self) -> &Profile {
        &self.profile
    }

    /// The profile is left as after `kill -9`.
    #[cfg(test)]
    pub(super) fn kill(&mut self) {
        self.profile.kill();
    }

    /// The page of sessions that the open Sessions pane shows.
    pub(super) fn listed_page(&self) -> Option<Option<crate::recovery::catalog::registry::Cursor>> {
        self.sessions_page
    }

    pub(super) fn new(options: Options) -> io::Result<Self> {
        let checkpoint_interval = options.interval;
        let root = options.root.clone();
        let profile = Profile::new(options)?;
        Ok(Self {
            root,
            backup: Writer::new(profile.backup.clone())?,
            profile,
            selected: None,
            generation: None,
            servers_at: None,
            focus: HashMap::new(),
            groups: HashMap::new(),
            observation: None,
            due: Instant::now(),
            take_over_due: Instant::now(),
            recovered: mpsc::channel(),
            failures: 0,
            quitting: None,
            checkpoint_due: Instant::now() + checkpoint_interval,
            checkpoint_interval,
            checkpoint_waits: false,
            checkpoint: None,
            checkpoint_ack: None,
            checkpoint_turn: None,
            recovery_page: None,
            scratch_refresh: None,
            close_guard: None,
            sessions_page: None,
            closing: None,
            close_counter: 0,
            fallback: None,
            crowded: None,
            #[cfg(test)]
            reconcile_fault: None,
            #[cfg(test)]
            leave_fault: None,
            #[cfg(test)]
            switch_fault: None,
            #[cfg(test)]
            holds_look: false,
        })
    }

    /// The server that the session on screen is on.
    pub(super) fn server(&self) -> Option<&Server> {
        self.selected.as_ref()?.server.as_ref()
    }

    /// Where this Instance keeps its working files.
    pub(super) fn work(&self) -> &Path {
        &self.profile.work
    }

    pub(super) fn shutdown(mut self) {
        if let Some(refresh) = self.scratch_refresh.take() {
            refresh.shutdown();
        }
        if let Some(checkpoint) = self.checkpoint.take() {
            checkpoint.cancel.cancel();
            let _ = checkpoint.worker.join();
        }
        drop(self.backup);
        self.profile.shutdown();
    }

    /// How often unsaved edits are backed up. It is what scratches have, too.
    pub(super) fn backup_interval(&self) -> Duration {
        self.checkpoint_interval
    }

    /// Whether another ede has ended is looked for at once.
    #[cfg(test)]
    pub(super) fn look_for_ended_now(&mut self) {
        self.take_over_due = Instant::now();
        self.due = Instant::now();
    }

    /// It is not looked for in the time of a test.
    #[cfg(test)]
    pub(super) fn look_for_ended_late(&mut self) {
        self.take_over_due = Instant::now() + Duration::from_secs(3600);
    }

    /// Observe the catalog again soon, and follow all of it even if its
    /// generation was seen before: the row a publication returned is as old as
    /// that publication, and a peer may have placed the tab elsewhere since.
    pub(super) fn refresh_after_publication(&mut self) {
        self.observation = None;
        self.generation = None;
        self.due = Instant::now();
    }
}

impl Coordinator {
    /// The viewed session was closed and attaching `default` is still being retried.
    pub(super) fn stranded(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.selected.is_none() && shared.fallback.is_some())
    }

    /// Look at all rows, as after a change by another window, and keep the answer back.
    #[cfg(test)]
    pub(super) fn hold_look(&mut self) {
        self.shared.as_mut().unwrap().refresh_after_publication();
        self.poll_shared().unwrap();
        let shared = self.shared.as_mut().unwrap();
        // The profile does one thing after the other, so the look is over then.
        shared.profile.call(|_| Ok(())).unwrap();
        assert!(shared.observation.is_some());
        shared.holds_look = true;
    }

    #[cfg(test)]
    pub(super) fn release_look(&mut self) {
        self.shared.as_mut().unwrap().holds_look = false;
    }

    pub(super) fn session_scope(&self) -> Option<Id> {
        self.shared
            .as_ref()?
            .selected
            .as_ref()
            .map(|session| session.id)
    }

    pub(super) fn focus_conflict_tab(&mut self, tab: TabId) -> Result<(), Error> {
        let scope = self.tabs.with_id(tab).ok_or(Error::StaleRevision)?.scope;
        if scope != self.session_scope() && scope.is_some() {
            self.attach_session(scope)?;
        }
        self.switch_tab(tab)
    }

    pub(super) fn session_row(&self) -> Option<SessionRow> {
        let session = self.shared.as_ref()?.selected.as_ref()?;
        Some(SessionRow {
            waits: self.waits(session),
            ..session_row(session)
        })
    }

    /// Whether this session is on a server and nobody has connected it in this
    /// window.
    pub(super) fn waits(&self, session: &Session) -> bool {
        session.server.is_some() && !self.servers.has_joined(session.id)
    }

    /// List the sessions again if the pane with them is open.
    pub(super) fn list_sessions_again(&mut self) -> Result<(), Error> {
        let page = self.shared.as_ref().and_then(Shared::listed_page);
        page.map_or(Ok(()), |after| self.list_sessions(after))
    }

    /// Attach the window's first session. An explicit launch (files, stdin,
    /// Follow or URLs) creates a new session; `ede DIR` passes `folder` and
    /// creates a folder session for it. A plain launch attaches `default`.
    pub(super) fn attach_startup(
        &mut self,
        explicit: bool,
        folder: Option<PathBuf>,
    ) -> Result<(), Error> {
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let root = shared.root.clone();
        self.attach_startup_session(explicit, folder)
            .map_err(|error| io::Error::other(unusable(&root, error)).into())
    }

    /// [`Self::attach_startup`] without naming the root in its error.
    fn attach_startup_session(
        &mut self,
        explicit: bool,
        folder: Option<PathBuf>,
    ) -> Result<(), Error> {
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let target = if explicit || folder.is_some() {
            let create =
                move |registry: &mut _| create_session(registry, String::new(), folder, None);
            Some(shared.profile.call(create)?)
        } else {
            None
        };
        self.attach_retrying(target)
    }

    pub(super) fn list_sessions(
        &mut self,
        after: Option<crate::recovery::catalog::registry::Cursor>,
    ) -> Result<(), Error> {
        let Some(shared) = &mut self.shared else {
            return Ok(());
        };
        let scope = shared.selected.as_ref().map(|s| s.id);
        let (page, session, kept) = shared.profile.call(move |registry| {
            let session = registry.snapshot(scope, None)?.map(|v| v.session);
            let page = registry.page(after)?;
            let ids: Vec<_> = page.iter().map(|session| session.id).collect();
            let kept = registry.kept_in(&ids)?;
            Ok((page, session, kept))
        })?;
        shared.selected = session;
        let next = (page.len() == crate::recovery::PAGE_ENTRIES)
            .then(|| page.last().expect("full page").cursor());
        shared.sessions_page = Some(after);
        shared.due = Instant::now();
        let rows = page.iter().zip(kept);
        let rows: Arc<_> = rows
            .map(|(session, kept)| SessionRow {
                waits: self.waits(session),
                kept,
                ..listed_row(session)
            })
            .collect();
        self.event(Event::Sessions(rows, next));
        Ok(())
    }

    pub(super) fn dismiss_sessions(&mut self) {
        if let Some(shared) = &mut self.shared {
            shared.sessions_page = None;
        }
    }

    /// Switch this window to a session the user chose in Sessions.
    ///
    /// A folder session is usable only while its folder can be listed, so a
    /// missing folder refuses the switch, unless the session has kept edits:
    /// the user must be able to save those elsewhere. Internal attachments, such as
    /// showing a session that is being closed, skip this check so a session
    /// whose folder is gone can still be closed.
    pub(super) fn select_session(&mut self, id: Id) -> Result<(), Error> {
        if let Err(error) = self.check_session_folder(id) {
            let shared = self.shared.as_ref().ok_or(Error::InvalidRange)?;
            let kept = shared
                .profile
                .call(move |registry| registry.kept_in(&[id]))?;
            if kept == [0] {
                return Err(error);
            }
        }
        self.attach_session(Some(id))
    }

    /// Refuse a folder session whose folder cannot be listed now, naming
    /// the session and the reason (`project: Folder not found`). Switching
    /// to a session and moving tabs into one both need its folder: tabs
    /// moved into a session that cannot be entered would be out of reach.
    pub(super) fn check_session_folder(&self, id: Id) -> Result<(), Error> {
        let shared = self.shared.as_ref().ok_or(Error::InvalidRange)?;
        let session = shared
            .profile
            .call(move |registry| Ok(registry.snapshot(Some(id), None)?.map(|v| v.session)))?;
        if let Some(session) = session
            && let Some(folder) = &session.folder
            // The session of a folder on a server shows when that is gone, and
            // can be used until then.
            && session.server.is_none()
        {
            folder::check_root(&folder.root)
                .map_err(|reason| io::Error::other(format!("{}: {reason}", session.label())))?;
        }
        Ok(())
    }

    pub(super) fn create_session(&mut self, name: String) -> Result<(), Error> {
        self.create_and_attach(name, None, None)
    }

    /// Open `path` as a new folder session and switch this window to it.
    ///
    /// The path is made absolute against the launch directory and checked
    /// before anything is created. Every call creates a new session, so the
    /// same folder can be open in several sessions (`src`, `src (2)`, …).
    pub(super) fn open_folder(&mut self, path: &Path) -> Result<(), Error> {
        let root = folder::normalize_root(path, &self.launch_directory);
        folder::check_root(&root)
            .map_err(|reason| io::Error::other(format!("{}: {reason}", root.display())))?;
        self.create_and_attach(String::new(), Some(root), None)
    }

    /// Create a session and switch this window to it.
    ///
    /// The session is created in one catalog commit and attached in a
    /// second step. A request already cancelled creates nothing. An attach
    /// that only lost a race with a peer's commit is retried, as at
    /// startup. If the attach still fails, the new session is taken back
    /// (see [`Self::discard_created`]) so a failed New session or Open
    /// Folder leaves nothing behind.
    pub(super) fn create_and_attach(
        &mut self,
        name: String,
        folder: Option<PathBuf>,
        server: Option<Server>,
    ) -> Result<(), Error> {
        self.cancel.check()?;
        let shared = self.shared.as_ref().ok_or(Error::InvalidRange)?;
        let is_on_server = server.is_some();
        let id = shared
            .profile
            .call(move |registry| create_session(registry, name, folder, server))?;
        if is_on_server {
            // The user has asked for something on that server.
            self.servers.join(id);
        }
        let result = self.attach_retrying(Some(id));
        if result.is_err() {
            self.discard_created(id);
        }
        result
    }

    /// Attach to `target`, retrying while a peer's commit between the
    /// snapshot and the attach makes the catalog answer `WouldBlock`.
    pub(super) fn attach_retrying(&mut self, target: Option<Id>) -> Result<(), Error> {
        for _ in 0..4 {
            match self.attach_session(target) {
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
        self.attach_session(target)
    }

    /// Best-effort removal of a session this window just created and could
    /// not attach to.
    ///
    /// Only a session that is still empty, unviewed and unblocked is
    /// closed; the catalog also refuses the close if its membership moved
    /// since the survey. Anything else keeps the session, which is then
    /// visible in the Sessions pane.
    pub(super) fn discard_created(&mut self, id: Id) {
        let Some(shared) = self.shared.as_ref() else {
            return;
        };
        let _ = shared.profile.call(move |registry| {
            let survey = registry.close_survey(id)?;
            if !(survey.tabs.is_empty() && survey.viewers.is_empty() && survey.blockers.is_empty())
            {
                return Ok(());
            }
            let change = Change::Close(CloseBatch {
                session: (survey.session.id, survey.session.membership),
                viewers: Vec::new(),
                tabs: Vec::new(),
                destination: None,
                checkpoints: Vec::new(),
            });
            transact_made(registry, Id::fresh()?, change).map(drop)
        });
    }

    pub(super) fn rename_session(
        &mut self,
        id: Id,
        expected_name: Option<String>,
        name: String,
    ) -> Result<(), Error> {
        let shared = self.shared.as_mut().ok_or(Error::InvalidRange)?;
        let change = Change::Rename {
            id,
            expected_name,
            name,
        };
        let (_, unconfirmed) = shared
            .profile
            .call(move |registry| transact_made(registry, Id::fresh()?, change))?;
        shared.sessions_page = None;
        shared.refresh_after_publication();
        self.tell_unconfirmed("Renamed the session", unconfirmed);
        Ok(())
    }

    /// Save a folder session's side panel state for later attachments and
    /// launches. The last write wins.
    ///
    /// A session that no longer exists (closed by this or another window)
    /// is ignored: its state is discarded with it.
    pub(super) fn save_folder_panel(&mut self, id: Id, panel: FolderPanel) -> Result<(), Error> {
        let Some(shared) = self.shared.as_mut() else {
            return Ok(());
        };
        let change = Change::FolderPanel { id, panel };
        match shared
            .profile
            .call(move |registry| transact_made(registry, Id::fresh()?, change))
        {
            Ok(_) => {
                shared.refresh_after_publication();
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                self.event(Event::FolderPanelUnsaved(id));
                Err(error.into())
            }
        }
    }

    pub(super) fn attach_session(&mut self, target: Option<Id>) -> Result<(), Error> {
        let previous = self.session_scope();
        let previous_tab = self.tab.screen.tab;
        if let Some(previous) = previous.filter(|previous| target != Some(*previous)) {
            self.publish_session_view(previous, previous_tab)?;
            self.save_collapsed(previous);
        }
        let shared = self.shared.as_mut().ok_or(Error::InvalidRange)?;
        let view = shared.profile.call(move |registry| {
            let mut view = registry
                .snapshot(target, None)?
                .ok_or_else(|| io::Error::other("Missing session snapshot"))?;
            reap_streams(registry, view.session.id)?;
            if let Some(newer) = registry.snapshot(Some(view.session.id), Some(view.generation))? {
                view = newer;
            }
            registry.presence(previous, Some(view.session.id))?;
            Ok(view)
        })?;
        let id = view.session.id;
        let server = view.session.server.clone().map(Arc::new);
        let shared_focus = view.session.focus;
        let generation = view.generation;
        let mut staged = Vec::new();
        let admission = (|| {
            // Preserve the old viewport and its work until capacity and authority both hold.
            if previous != Some(id) {
                self.reconcile_departures(&view)?;
                let here = self.tabs.by_row();
                for row in view.tabs.iter().filter(|row| !here.contains_key(&row.id)) {
                    let path = match &row.kind {
                        TabKind::Named { path, .. } => Some(path.clone()),
                        _ => None,
                    };
                    let local = self.admit_tab_in_scope(path, Some(id), server.clone())?;
                    staged.push(local);
                    self.configure_shared_row(local, row.clone(), true)?;
                }
            }
            self.cancel.check()?;
            self.shared
                .as_ref()
                .ok_or(Error::Closed)?
                .profile
                .call(move |registry| registry.attach(previous, id, generation))?;
            Ok::<_, Error>(())
        })();
        if let Err(error) = admission {
            for local in staged {
                self.remove_tab(local)?;
            }
            let _ = self
                .shared
                .as_ref()
                .ok_or(Error::Closed)?
                .profile
                .call(move |registry| registry.presence(previous, None));
            return Err(error);
        }
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        if let Some(previous) = previous {
            shared.focus.insert(previous, previous_tab);
        }
        let saved_focus = shared.focus.get(&id).copied();
        shared.selected = Some(view.session.clone());
        shared.sessions_page = None;
        shared.generation = None;
        shared.refresh_after_publication();
        if previous != Some(id) {
            self.show_nothing();
            self.search.invalidate_documents();
        }
        self.reconcile_shared(view, &staged)?;
        if previous != Some(id) {
            if let Some(server) = server.filter(|_| self.servers.has_joined(id)) {
                self.servers.try_again(&server, Cause::Session);
            }
            // A focus tab is shown even when its group was saved as collapsed.
            let mut tabs = self.tabs.iter().filter(|tab| tab.scope == Some(id));
            let fallback = tabs
                .find(|tab| {
                    tab.shared
                        .as_ref()
                        .is_some_and(|tab| Some(tab.row.id) == shared_focus)
                })
                .map(|tab| tab.id)
                .or_else(|| self.first_visible());
            let target = match saved_focus {
                Some(Some(local))
                    if self
                        .tabs
                        .with_id(local)
                        .is_some_and(|tab| tab.scope == Some(id)) =>
                {
                    Some(local)
                }
                _ => fallback,
            };
            // The session is attached, whether or not its tab can be shown.
            if let Some(tab) = target
                && let Err(error) = self.switch_tab(tab)
            {
                self.event(Event::Failure(error.to_string()));
            }
            self.settle_shown()?;
        }
        // Any successful attach ends a pending fallback and its backoff.
        if let Some(shared) = &mut self.shared {
            shared.fallback = None;
            shared.failures = 0;
        }
        Ok(())
    }

    /// Publish a row first, then associate it with the visible local entry.
    pub(super) fn publish_shared_tab(
        &mut self,
        tab: TabId,
        membership: NewMembership,
    ) -> Result<(), Error> {
        let Some(session) = self.tabs.with_id(tab).and_then(|entry| entry.scope) else {
            return Ok(());
        };
        let shared = self
            .shared
            .as_mut()
            .expect("selected session belongs to a profile");
        let id = Id::fresh()?;
        let (row, unconfirmed) = shared.profile.call(move |registry| {
            reap_streams(registry, session)?;
            let kind = match membership {
                NewMembership::Named(path) => NewTab::Named(path),
                NewMembership::EmptyScratch => NewTab::Scratch(
                    registry.writer().prepare(None, &Cancellation::default())?,
                    Default::default(),
                ),
                NewMembership::Stream(source, label) => NewTab::Stream(source, label),
                NewMembership::Remote(label, url) => NewTab::Remote(label, url),
            };
            transact_tab_made(registry, TabChange::Add { session, id, kind })
        })?;
        if let Some(tab) = self.tabs.with_id_mut(tab) {
            let needs_open = matches!(row.kind, TabKind::Named { .. });
            tab.shared = Some(AttachedTab::new(row, needs_open));
        }
        shared.refresh_after_publication();
        self.tell_unconfirmed("Opened a tab", unconfirmed);
        Ok(())
    }

    /// Publish the rows of tabs that were admitted for `files`, all of the same
    /// session, in one change. Returns those whose file is refused.
    pub(super) fn publish_files(
        &mut self,
        files: &[(TabId, PathBuf)],
    ) -> Result<Vec<(TabId, Error)>, Error> {
        let session = files.first().and_then(|(tab, _)| self.tabs.with_id(*tab));
        let Some(session) = session.and_then(|tab| tab.scope) else {
            return Ok(Vec::new());
        };
        let mut tabs = HashMap::with_capacity(files.len());
        let mut batch = FileBatch {
            session,
            files: Vec::with_capacity(files.len()),
        };
        for (tab, path) in files {
            let id = Id::fresh()?;
            tabs.insert(id, *tab);
            batch.files.push((id, path.clone()));
        }
        let shared = self
            .shared
            .as_mut()
            .expect("selected session belongs to a profile");
        let (opened, unconfirmed) = shared.profile.call(move |registry| {
            reap_streams(registry, session)?;
            transact_files(registry, batch)
        })?;
        for row in opened.tabs {
            let tab = tabs
                .get(&row.id)
                .and_then(|tab| self.tabs.with_id_mut(*tab));
            if let Some(tab) = tab {
                tab.shared = Some(AttachedTab::new(row, true));
            }
        }
        shared.refresh_after_publication();
        self.tell_unconfirmed("Opened the files", unconfirmed);
        let refused = opened.refused.into_iter();
        Ok(refused
            .map(|(id, error)| (tabs[&id], error.into()))
            .collect())
    }

    /// The name that the window which keeps a tab has for it, too: a stream that
    /// another window reads has a longer label in this one.
    pub(super) fn shared_name(&self, tab: TabId) -> String {
        let Some(entry) = self.tabs.with_id(tab) else {
            return String::new();
        };
        match entry.shared.as_ref().map(|attached| &attached.row.kind) {
            Some(TabKind::Stream { label, .. }) => label.clone(),
            _ => entry.label.to_string(),
        }
    }

    /// Tell the user when something is `done` and only the disk's confirmation
    /// of it is open.
    fn tell_unconfirmed(&self, done: &str, error: Option<io::Error>) {
        if let Some(error) = error {
            self.event(Event::Notice(unconfirmed_text(done, &error)));
        }
    }

    /// Reserve `path` in the catalog for a remote copy of tab `tab`, as Save
    /// As does: refused when another tab of the session has the path or a
    /// peer window reserved it, and peers cannot take it until released.
    /// Returns `None` for a tab without a row (no session).
    pub(super) fn reserve_shared_copy(
        &mut self,
        tab: TabId,
        path: &Path,
    ) -> Result<Option<CopyReservation>, Error> {
        let Some(at) = self
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .map(|attached| TabAuthority::from(&attached.row))
        else {
            return Ok(None);
        };
        let request = Id::fresh()?;
        let destination = path.to_owned();
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        shared
            .profile
            .call(move |registry| registry.reserve_save_as(at, None, request, destination))?;
        Ok(Some(CopyReservation { at, request }))
    }

    /// Release a reservation from [`Self::reserve_shared_copy`], whether or
    /// not the row has since been converted.
    pub(super) fn release_shared_copy(&self, reservation: CopyReservation) -> Result<(), Error> {
        let CopyReservation { at, request } = reservation;
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        shared
            .profile
            .call(move |registry| registry.release(at, Work::Transition(request)))?;
        Ok(())
    }

    /// Point tab `tab`'s catalog row at the file `path`, keeping its place in
    /// the session, and mark the file for loading. Used when Save As turns a
    /// remote tab into its local copy; the old row's cached body is reclaimed
    /// by the catalog. A tab without a row (no session) has nothing to do.
    pub(super) fn convert_shared_to_named(&mut self, tab: TabId, path: &Path) -> Result<(), Error> {
        let Some(at) = self
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .map(|attached| TabAuthority::from(&attached.row))
        else {
            return Ok(());
        };
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let destination = path.to_owned();
        let (row, unconfirmed) = shared.profile.call(move |registry| {
            transact_tab_made(
                registry,
                TabChange::Convert {
                    at,
                    kind: NewTab::Named(destination),
                },
            )
        })?;
        shared.refresh_after_publication();
        self.adopt_own_row(tab, |attached| *attached = AttachedTab::new(row, true));
        self.tell_unconfirmed("The tab shows the local copy", unconfirmed);
        Ok(())
    }

    /// Remove shared membership only after the normal close guard has accepted it.
    ///
    /// A row that is gone while the disk has not confirmed it is gone for every
    /// window: the tab goes with it. One that stayed could be neither stored nor
    /// closed again, and every later checkpoint and Quit would wait for it.
    /// Should the disk not keep the change, the row comes back like one that
    /// another window has opened.
    pub(super) fn retire_shared_tab(&mut self, id: TabId) -> Result<(), Error> {
        let Some((entry, tab)) = self
            .tabs
            .with_id(id)
            .and_then(|tab| Some((tab, tab.shared.as_ref()?)))
        else {
            return Ok(());
        };
        let (label, current) = (entry.label.clone(), tab.authority());
        let shared = self.shared.as_mut().expect("attached tab has a profile");
        let guard = shared.close_guard.take_if(|guard| guard.tab == id);
        let LoadAuthority(at, content) = guard.map_or(current, |guard| guard.authority);
        let asked = guard.and_then(|guard| guard.asked);
        let kept = self.kept_to_close(id, asked);
        // The backup is to be void before anything goes from the profile.
        if let Err(error) = self.end_backups(vec![(id, kept.clone())]) {
            self.go_on_backing_up([id]);
            return Err(error.into());
        }
        let result = self.remove_row(at, content, kept);
        if let Err(error) = &result {
            self.go_on_backing_up([id]);
            // The user is asked about those on this row next.
            if let Some(row) = OtherKept::row(error) {
                self.adopt_row(id, row.clone());
            }
        }
        self.tell_unconfirmed(&format!("Closed {label}"), result?);
        Ok(())
    }

    fn remove_row(
        &mut self,
        at: TabAuthority,
        content: Option<u64>,
        kept: Vec<KeptId>,
    ) -> io::Result<Option<io::Error>> {
        let shared = self.shared.as_mut().expect("attached tab has a profile");
        let result = shared.profile.call(move |registry| {
            let change = Change::Tab(TabChange::Remove { at, content, kept });
            let (_, unconfirmed) = transact_made(registry, Id::fresh()?, change)?;
            // Peers look at the claims of rows only. One that cannot be taken
            // back now protects nothing, and is no reason to keep the tab.
            let _ = registry.release(at, Work::Dirty);
            Ok(unconfirmed)
        });
        shared.refresh_after_publication();
        result
    }

    /// The user is asked whether the kept edits of tab `id` go with it.
    pub(super) fn ask_about_kept(&mut self, id: TabId, after: After, sequence: u64) {
        let asked = self.kept_on_row(id);
        if let Some(shared) = &mut self.shared
            && let Some(guard) = shared.close_guard.as_mut().filter(|guard| guard.tab == id)
        {
            guard.asked = asked;
        }
        self.event(Event::KeptGuard(sequence, after));
    }

    pub(super) fn capture_shared_close(&mut self, after: Option<After>) -> Result<(), Error> {
        let guard = if let Some(After::Close(id)) = after
            && let Some(tab) = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref())
        {
            let behind = tab.is_scratch() && !tab.claim && tab.loaded != Some(tab.authority());
            let state = self.state(id);
            // One that sleeps gets the newer text when a choice needs it.
            if behind
                && state.is_some_and(|state| {
                    state.screen.document.is_some() && state.rest == Rest::Awake
                })
            {
                return Err(Error::Busy);
            }
            let guard = CloseGuard {
                tab: id,
                authority: tab.authority(),
                section: None,
                asked: None,
            };
            Some(guard)
        } else {
            None
        };
        if let Some(shared) = &mut self.shared {
            shared.close_guard = guard;
        }
        Ok(())
    }

    /// Keep pending decisions bound to the source membership, even if the
    /// window follows the tab to its destination or the tab moves back. A
    /// close that is about the tab's section also ends when the tab leaves it.
    pub(super) fn close_target_present(&self, id: TabId) -> bool {
        self.close_target_in_scope(id)
            && self.captured_close(id).is_none_or(|guard| {
                let LoadAuthority(at, _) = guard.authority;
                self.tab_has_membership(id, at)
                    && guard
                        .section
                        .is_none_or(|section| self.row_placement(id) == Some(section))
            })
    }

    pub(super) fn captured_close_membership(&self, id: TabId) -> Option<TabAuthority> {
        self.captured_close(id)
            .map(|CloseGuard { authority, .. }| authority.0)
    }

    fn captured_close(&self, id: TabId) -> Option<CloseGuard> {
        self.shared
            .as_ref()?
            .close_guard
            .filter(|guard| guard.tab == id)
    }

    pub(super) fn tab_has_membership(&self, id: TabId, at: TabAuthority) -> bool {
        self.tab_membership(id) == Some(at)
    }

    /// Identify the currently loaded shared row independently of any guard.
    pub(super) fn tab_membership(&self, id: TabId) -> Option<TabAuthority> {
        self.tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref())
            .map(|attached| TabAuthority::from(&attached.row))
    }

    /// What loads the content of the tab's row: its file, or the stored body of
    /// a scratch, pinned before the independent document-open worker gets it.
    ///
    /// The row alone names the file. A tab goes on showing its old document until
    /// the new one is ready, and any command about that one puts its path back:
    /// none, when another window has just saved a scratch as a file.
    pub(super) fn shared_load(&mut self, id: TabId) -> Result<Request, Error> {
        let row = self
            .tabs
            .with_id(id)
            .and_then(|tab| tab.shared.as_ref())
            .map(|tab| tab.row.clone())
            .ok_or(Error::Closed)?;
        match row.kind {
            TabKind::Named { path, .. } => {
                if let Some(state) = self.state_mut(id) {
                    state.screen.path = Some(path.clone());
                }
                Ok(Request::Open(path))
            }
            TabKind::Scratch {
                content,
                format,
                len,
                ..
            } => {
                let at = TabAuthority::from(&row);
                let profile = &self.shared.as_ref().ok_or(Error::Closed)?.profile;
                let (file, _) = profile.call(move |registry| registry.pin_scratch(at, content))?;
                Ok(Request::RestorePinned { file, format, len })
            }
            // The window that reads a stream has its content.
            TabKind::Stream { .. } => Err(Error::Busy),
        }
    }

    /// Where the texts of `tabs`, which are not loaded, would be loaded from. A
    /// tab that has to be loaded to know has none.
    pub(super) fn unread_sources(
        &self,
        tabs: &[TabId],
    ) -> Result<Vec<Option<super::search::unread::Source>>, Error> {
        use super::search::unread::Source;
        let mut stored = Vec::new();
        let mut sources = Vec::with_capacity(tabs.len());
        for id in tabs {
            let entry = self.tabs.with_id(*id);
            let row = entry
                .and_then(|entry| entry.shared.as_ref())
                .map(|tab| tab.row());
            sources.push(match row.map(|row| (row, &row.kind)) {
                // It comes from the server first.
                _ if entry.is_some_and(|tab| self.file_on_server(tab).is_some()) => None,
                // The text is that of the kept edits.
                Some((_, TabKind::Named { kept: Some(_), .. })) => None,
                Some((_, TabKind::Named { path, .. })) => Some(Source::File(path.clone())),
                Some((row, TabKind::Scratch { content, .. })) => {
                    stored.push((sources.len(), TabAuthority::from(row), *content));
                    None
                }
                Some((_, TabKind::Stream { .. })) => None,
                None => self.state(*id).and_then(|state| match &state.scratch {
                    Some(scratch) => scratch.restore.as_ref().map(|(_, path)| Source::Stored {
                        path: path.clone(),
                        content: None,
                    }),
                    None => state.screen.path.clone().map(Source::File),
                }),
            });
        }
        if let Some(shared) = self.shared.as_ref().filter(|_| !stored.is_empty()) {
            let wanted: Vec<_> = stored
                .iter()
                .map(|(_, at, content)| (*at, *content))
                .collect();
            let paths = shared
                .profile
                .call(move |registry| registry.scratch_objects(&wanted))?;
            for ((place, _, content), path) in stored.into_iter().zip(paths) {
                sources[place] = path.map(|path| Source::Stored {
                    path,
                    content: Some(content),
                });
            }
        }
        Ok(sources)
    }

    /// How many more tabs can have unsaved changes, where there is a bound.
    pub(super) fn room_for_unsaved(&self) -> Result<Option<usize>, Error> {
        let Some(shared) = &self.shared else {
            return Ok(None);
        };
        let left = shared.profile.call(|registry| Ok(registry.claims_left()))?;
        Ok(Some(left))
    }

    /// Leave room for only `left` more tabs with unsaved changes, next to `id`.
    #[cfg(test)]
    pub(super) fn fill_claims(&self, id: TabId, left: usize) {
        let tab = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref());
        let at = TabAuthority::from(&tab.unwrap().row);
        let fill = move |registry: &mut crate::recovery::catalog::registry::Registry| {
            registry.fill_claims(at, left);
            Ok(())
        };
        self.shared.as_ref().unwrap().profile.call(fill).unwrap();
    }

    /// The number of the stored text that tab `id` has been loaded from.
    pub(super) fn loaded_content(&self, id: TabId) -> Option<u64> {
        let tab = self.tabs.with_id(id)?.shared.as_ref()?;
        tab.loaded.and_then(|LoadAuthority(_, content)| content)
    }

    /// The row whose content `entry` still has to load, if any. Polling asks
    /// this of every tab, so it takes the entry instead of looking it up.
    pub(super) fn pending_shared_load(&self, entry: &super::session::Tab) -> Option<LoadAuthority> {
        let tab = entry.shared.as_ref()?;
        if tab.is_scratch()
            && entry
                .state
                .as_deref()
                .unwrap_or(&self.tab)
                .screen
                .document
                .is_some()
            && self.shared.as_ref()?.scratch_refresh.is_some()
        {
            return None;
        }
        tab.pending_load.then(|| tab.authority())
    }

    pub(super) fn clear_shared_load(&mut self, id: TabId) {
        if let Some(tab) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        {
            tab.pending_load = false;
        }
    }

    pub(super) fn retry_shared_open(&mut self, id: TabId) -> bool {
        let is_opening = self.is_opening(id);
        let Some(attached) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        else {
            return false;
        };
        if attached.loaded == Some(attached.authority())
            || matches!(attached.row.kind, TabKind::Stream { .. })
        {
            return false;
        }
        // Its text is on the way.
        if is_opening && !attached.pending_load {
            return true;
        }
        attached.pending_load = true;
        let state = self.state(id);
        if state.is_some_and(|state| state.screen.document.is_none())
            && let Err(error) = self.load(id)
            && let Some(state) = self.state_mut(id)
        {
            state.screen.message = error.to_string();
        }
        true
    }

    /// Whether tab `id` still has the text from before another window changed
    /// it.
    pub(super) fn awaits_refresh(&self, id: TabId) -> bool {
        let mut tabs = self.tabs.iter();
        let refresh = self
            .shared
            .as_ref()
            .and_then(|s| s.scratch_refresh.as_ref());
        refresh.is_some_and(|refresh| refresh.tab == id)
            || tabs.any(|tab| {
                tab.id == id
                    && tab
                        .shared
                        .as_ref()
                        .is_some_and(|attached| attached.pending_load)
            })
    }

    /// Tab `id` has lost its document, with every edit that was not saved.
    pub(super) fn forget_loaded(&mut self, id: TabId) {
        let Some(attached) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        else {
            return;
        };
        attached.loaded = None;
        attached.acknowledged = None;
        attached.conflicted = false;
        // The claim protected those edits. Others look at the claims of rows
        // only, so one that cannot be taken back now is nothing to tell.
        if std::mem::take(&mut attached.claim) {
            let at = TabAuthority::from(&attached.row);
            let _ = self.release_shared_dirty(id, at);
        }
    }

    pub(super) fn acknowledge_shared_open(&mut self, id: TabId) {
        let mark = self.shared_mark(id);
        if let Some(tab) = self
            .tabs
            .with_id_mut(id)
            .and_then(|tab| tab.shared.as_mut())
        {
            tab.acknowledged = mark;
            tab.loaded = Some(tab.authority());
        }
        if let Some(state) = self.state_mut(id)
            && state.screen.path.is_none()
        {
            state.screen.modified = false;
        }
    }

    /// Where the user is in the text of tab `id`.
    pub(super) fn view_of(&self, id: TabId) -> Option<SavedView> {
        Some(self.shared_mark(id)?.view)
    }

    fn shared_mark(&self, id: TabId) -> Option<ContentMark> {
        let state = self.state(id)?;
        let info = state.info.as_ref()?;
        Some(ContentMark {
            document: state.screen.document?,
            content_id: info.content_id,
            revision: info.revision,
            view: SavedView {
                caret: state.screen.position.caret,
                anchor: state.screen.position.anchor,
                top: state.top,
                left: state.left,
                preferred: state.preferred,
                ..SavedView::default()
            },
        })
    }

    pub(super) fn shared_open_failed(&mut self, id: TabId, error: &Error) {
        self.tell_without(id, false);
        match self.give_up_new(id, error) {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => self.event(Event::Failure(error.to_string())),
        }
        let path = if let Some(state) = self.state_mut(id) {
            state.screen.loading = false;
            // A report left for this load (a remote copy's) no longer applies.
            state.loaded_message = None;
            // Only a tab that never loaded failed to open; a failed refresh
            // keeps the document it has.
            state.open_failed = state.info.is_none();
            if state.open_failed {
                state.rest = Rest::Awake;
            }
            state.screen.preview = None;
            state.attention = true;
            state.screen.message = format!("Could not open shared tab: {error}");
            state.screen.path.clone()
        } else {
            None
        };
        if self
            .state(id)
            .is_some_and(|state| state.screen.document.is_none())
        {
            // It is loaded again when the user asks for it.
            self.clear_shared_load(id);
            self.charge_at_rest(id);
        }
        if matches!(error, Error::WorkingCopyLost) {
            let message = format!("{}: {error}", self.shared_name(id));
            if let Some(state) = self.state_mut(id) {
                state.screen.message.clone_from(&message);
            }
            self.event(Event::TabOpenFailed(id, message));
        } else if !matches!(error, Error::Cancelled) {
            if let Some(path) = path {
                // The tab stays, marked `!`: name it so the alert can close it.
                self.event(Event::TabOpenFailed(
                    id,
                    super::session::open_error_message(&path, error),
                ));
            } else {
                self.event(Event::OpenFailed(format!(
                    "Could not open shared tab: {error}"
                )));
            }
        }
        // At launch another file that was named is shown instead.
        if self.startup_tab(id)
            && self.tab.screen.tab == Some(id)
            && self.tab.screen.document.is_none()
        {
            let next = self
                .tabs
                .iter()
                .find(|tab| {
                    self.visible(tab)
                        && tab.id != id
                        && self.state_of(tab).is_some_and(|state| {
                            state.rest != Rest::Awake
                                || state.screen.loading
                                || state.screen.document.is_some()
                        })
                })
                .map(|tab| tab.id);
            if let Some(next) = next {
                let _ = self.switch_tab(next);
            }
        }
    }

    pub(super) fn finish_shared_load(
        &mut self,
        id: TabId,
        authority: LoadAuthority,
        kept: Option<KeptId>,
        completion: document::Completion,
    ) -> Result<(), Error> {
        let document = completion.document;
        let mut outcome = None;
        let Some(tab) = self.tabs.with_id(id).and_then(|tab| tab.shared.as_ref()) else {
            self.service.close(document);
            return Ok(());
        };
        if authority != tab.authority() || tab.claim {
            self.service.close(document);
            return Ok(());
        }
        let saved = tab.row.view;
        let changed_since = tab.pending_load;
        let old = self.state(id).and_then(|state| state.screen.document);
        let prepared = completion.result.and_then(|response| match response {
            Response::Ready {
                document: ready, ..
            } if ready == document => self.read_info(document),
            Response::Restored {
                document: ready,
                outcome: restored,
                ..
            } if ready == document => {
                outcome = Some(restored);
                self.read_info(document)
            }
            _ => Err(Error::CorruptStorage),
        });
        let info = match prepared {
            Ok(info) => info,
            Err(error) => {
                self.service.close(document);
                // One whose row has changed since is loaded again: its file may
                // have a new name.
                if changed_since {
                    return Ok(());
                }
                if self.made_room(&error) && self.load(id).is_ok() {
                    return Ok(());
                }
                self.shared_open_failed(id, &error);
                return Ok(());
            }
        };
        if authority.1.is_some()
            && let Some(old) = old
        {
            return self.prepare_scratch_refresh(id, authority, old, document);
        }
        let mut view = match (old, saved) {
            (Some(_), _) => self
                .shared_mark(id)
                .map_or_else(SavedView::default, |mark| mark.view),
            (None, Some(view))
                if match view.binding {
                    Binding::Scratch(_) => true,
                    Binding::Named(version) => info
                        .file_observation
                        .as_ref()
                        .is_some_and(|observation| observation.session_version() == version),
                } =>
            {
                view.view
            }
            // It was noted together with these edits.
            (None, Some(view)) if outcome.as_ref().is_some_and(|it| *it != Restored::Damaged) => {
                view.view
            }
            _ => Default::default(),
        };
        let mapped = (|| {
            let replacement = self.snapshot_of(document)?;
            let cancel = self.cancel.clone();
            let mut next = Text::new(&replacement, &cancel);
            if let Some(old) = old {
                let prior = self.snapshot_of(old)?;
                let mut prior = Text::new(&prior, &cancel);
                let caret = prior.grapheme_coordinates(view.caret)?;
                let anchor = prior.grapheme_coordinates(view.anchor)?;
                view.caret = next.at_grapheme(caret.0.min(info.lines - 1), caret.1)?;
                view.anchor = next.at_grapheme(anchor.0.min(info.lines - 1), anchor.1)?;
            } else {
                view.caret = next.ceil(
                    replacement
                        .floor_scalar(ByteOffset(view.caret.min(info.len)))?
                        .0,
                )?;
                view.anchor = next.ceil(
                    replacement
                        .floor_scalar(ByteOffset(view.anchor.min(info.len)))?
                        .0,
                )?;
            }
            view.top = view.top.min(info.lines - 1);
            Ok::<_, Error>(())
        })();
        if let Err(error) = mapped {
            self.service.close(document);
            self.shared_open_failed(id, &error);
            return Ok(());
        }
        if old.is_some()
            && self
                .state(id)
                .is_some_and(|state| state.input.pending.load(Ordering::Acquire) != 0)
        {
            self.service.close(document);
            if let Some(tab) = self
                .tabs
                .with_id_mut(id)
                .and_then(|tab| tab.shared.as_mut())
            {
                tab.pending_load = true;
            }
            return Ok(());
        }
        if let Some(old) = old {
            self.service.close(old);
        }
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        state.input.value.fetch_add(2, Ordering::AcqRel);
        state.screen.document = Some(document);
        state.screen.loading = false;
        state.screen.preview = None;
        state.screen.view = None;
        state.screen.pointer_press = None;
        state.single();
        state.screen.position = Position {
            caret: view.caret,
            anchor: view.anchor,
        };
        state.top = view.top;
        state.left = view.left;
        state.preferred = view.preferred;
        state.attention = false;
        state.undo_views.clear();
        state.apply_info(info);
        // Those that it had before are not in this text, unless it is from the backup of
        // the one that had them.
        let was_in_backup = std::mem::take(&mut state.is_in_backup);
        let lacks_newest = std::mem::take(&mut state.lacks_newest);
        let is_damaged = outcome == Some(Restored::Damaged);
        if !was_in_backup || is_damaged {
            state.forget_own_kept();
        }
        // One file is shown, so a later failure moves nobody away.
        for tab in self.tabs.iter_mut() {
            tab.startup = false;
        }
        if let Some(outcome) = &outcome {
            self.kept_came_back(id, kept, outcome);
        }
        let restored = self
            .state(id)
            .and_then(|state| state.loaded_message.as_deref());
        let lost = if was_in_backup && is_damaged {
            let name = self.shared_name(id);
            Some(format!("{name}: {}", Error::WorkingCopyLost))
        } else if lacks_newest {
            let with = |restored: &str| {
                let restored = restored.trim_end_matches('.');
                format!("{restored}. {NEWER_EDITS_LOST}")
            };
            Some(restored.map_or_else(|| NEWER_EDITS_LOST.to_owned(), with))
        } else {
            None
        };
        if lost.is_some() {
            self.state_mut(id).ok_or(Error::Closed)?.loaded_message = lost;
        }
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        match state.loaded_message.take() {
            Some(message) => state.screen.report_news(message),
            None if old.is_some() => state.screen.report_routine("Refreshed from session"),
            None => state.screen.message = READY.into(),
        }
        self.has_told_loss();
        self.acknowledge_shared_open(id);
        // A rename this window observed while the open was under way: the
        // open read the file at its old path, and the row names the new
        // one. It is the same file, so the tab follows the row as a loaded
        // tab does, instead of going back to a path that no longer exists.
        let loaded = self.state(id).and_then(|state| state.screen.path.clone());
        if let (Some(loaded), Some(TabKind::Named { path: current, .. })) = (
            loaded,
            self.tabs
                .with_id(id)
                .and_then(|tab| tab.shared.as_ref())
                .map(|attached| attached.row.kind.clone()),
        ) && loaded != current
        {
            self.retarget_tab(id, &loaded, &current);
        }
        if old.is_some() {
            self.search.invalidate_documents();
        }
        if self.tab.screen.tab == Some(id) {
            self.cache = Checkpoints::default();
            self.render_refreshed();
        }
        Ok(())
    }

    /// Retire closed rows and park relocated documents before reserving new slots.
    fn reconcile_departures(&mut self, view: &CatalogView) -> Result<(), Error> {
        let session = view.session.id;
        let rows: HashSet<Id> = view.tabs.iter().map(|row| row.id).collect();
        let removed: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let shared = tab.shared.as_ref()?;
                (tab.scope == Some(session) && !shared.claim && !rows.contains(&shared.row.id))
                    .then_some((tab.id, shared.row.id))
            })
            .collect();
        if !removed.is_empty() {
            let ids: Vec<_> = removed.iter().map(|(_, id)| *id).collect();
            let generation = view.generation;
            let relocated = self
                .shared
                .as_ref()
                .ok_or(Error::Closed)?
                .profile
                .call(move |r| r.relocated(generation, &ids))?;
            let active = self.tab.screen.tab;
            let local: Vec<_> = self
                .tabs
                .iter()
                .filter(|t| t.scope == Some(session))
                .map(|t| t.id)
                .collect();
            if active.is_some_and(|id| removed.iter().any(|(t, _)| *t == id)) {
                let departing: Vec<_> = removed.iter().map(|(t, _)| *t).collect();
                // The view may also collapse a tab away or bring one back.
                let visible = self.visible_after(view);
                self.park_departing(&local, &departing, &visible);
            }
            let mut relocated: HashMap<_, _> =
                relocated.into_iter().map(|row| (row.id, row)).collect();
            for (id, stable) in removed.into_iter().rev() {
                if let Some(row) = relocated.remove(&stable) {
                    self.reconcile_existing(id, row)?;
                } else {
                    self.remove_tab(id)?;
                }
            }
            self.search.invalidate_documents();
        }
        Ok(())
    }

    /// Follow the catalog's rows, groups and display order. `staged` are the
    /// tabs an attach has just admitted for rows of this view.
    ///
    /// When this window has no memory left for a tab that another one opened,
    /// the user hears that once, and everything else goes on following the
    /// catalog. The tab comes as soon as there is room.
    fn reconcile_shared(&mut self, view: CatalogView, staged: &[TabId]) -> Result<(), Error> {
        #[cfg(test)]
        if let Some(kind) = self
            .shared
            .as_mut()
            .and_then(|shared| shared.reconcile_fault.take())
        {
            return Err(Error::Io(kind.into()));
        }
        let session = view.session.id;
        let server = view.session.server.clone().map(Arc::new);
        self.reconcile_departures(&view)?;
        let mut refused = Vec::new();
        let standing = self.standing(session, staged);
        let here = self.tabs.by_row();
        for row in view.tabs {
            if let Some(&id) = here.get(&row.id) {
                self.reconcile_existing(id, row)?;
                continue;
            }
            let path = match &row.kind {
                TabKind::Named { path, .. } => Some(path.clone()),
                _ => None,
            };
            match self.admit_tab_in_scope(path.clone(), Some(session), server.clone()) {
                Ok(id) => self.configure_shared_row(id, row, true)?,
                Err(error @ Error::ResourceLimit(_)) => refused.push((path, error)),
                Err(error) => return Err(error),
            }
        }
        // Arrival order can differ from catalog order when a peer moves a parked
        // tab, and a peer may have pinned or grouped any of them.
        self.adopt_groups(session, &view.groups);
        self.arrange(session, &standing);
        // One without a file can have come from a session on another computer.
        for tab in self
            .tabs
            .iter_mut()
            .filter(|tab| tab.scope == Some(session))
        {
            tab.server.clone_from(&server);
        }
        if let Some(shared) = &mut self.shared {
            shared.generation = Some(view.generation);
            shared.selected = Some(view.session);
            let told = shared.crowded.take().is_some();
            // The one with the shortest path, if any, is the first to fit.
            let next = refused
                .into_iter()
                .min_by_key(|(path, _)| path.as_ref().map(|path| path.as_os_str().len()));
            if let Some((path, error)) = next {
                shared.crowded = Some(path);
                if !told {
                    self.event(Event::Notice(format!(
                        "Not every tab of this session fits in this window: {error}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Follow the session again once there is room for a tab that had none. The
    /// catalog does not tell that, and reading it again and again only to find
    /// out would keep the disk busy for as long as the window is full.
    fn retry_crowded(&mut self) {
        let Some(shared) = &self.shared else {
            return;
        };
        if let Some(path) = &shared.crowded
            && shared.generation.is_some()
            && self.reserve_room(path.as_deref()).is_ok()
            && let Some(shared) = &mut self.shared
        {
            shared.refresh_after_publication();
        }
    }

    /// Keep the peer's private caret and history on a pure membership change.
    fn reconcile_existing(&mut self, id: TabId, row: CatalogTab) -> Result<(), Error> {
        let entry = self.tabs.with_id_mut(id).ok_or(Error::Closed)?;
        let current = entry.shared.as_mut().ok_or(Error::Closed)?;
        current.adopt_placement(&row);
        // Another window has kept edits there, or has ended them, or has ended itself.
        let is_other =
            current.row.kind.kept().map(|kept| kept.id()) != row.kind.kept().map(|kept| kept.id());
        if let (TabKind::Named { kept: old, .. }, TabKind::Named { kept: new, .. }) =
            (&mut current.row.kind, &row.kind)
            && is_other
        {
            old.clone_from(new);
            self.following.insert(id);
        }
        // Another window renamed this tab's file or a folder containing it:
        // the row keeps its membership and only its path changes. Follow it
        // in place, keeping unsaved edits, even while this window has a claim.
        if current.row.membership == row.membership
            && let (TabKind::Named { path: old, .. }, TabKind::Named { path: new, .. }) =
                (&current.row.kind, &row.kind)
            && old != new
        {
            let (old, new) = (old.clone(), new.clone());
            if current.loaded == Some(current.authority()) {
                self.retarget_tab(id, &old, &new);
                return Ok(());
            }
            return self.configure_shared_row(id, row, false);
        }
        if current.claim {
            return Ok(());
        }
        let content_changed = current.is_scratch() && current.content() != content_of(&row);
        let moved = current.row.membership != row.membership;
        if moved || content_changed {
            entry.scope = Some(row.session);
            if current.loaded == Some(current.authority()) && current.row.kind == row.kind {
                current.row = row;
                current.loaded = Some(current.authority());
            } else {
                self.configure_shared_row(id, row, false)?;
            }
        }
        Ok(())
    }

    fn configure_shared_row(
        &mut self,
        id: TabId,
        row: CatalogTab,
        initial: bool,
    ) -> Result<(), Error> {
        let own_instance = self.shared.as_ref().ok_or(Error::Closed)?.profile.instance;
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        let mut loading = true;
        let mut label = None;
        let mut path_hint = None;
        let mut restore = None;
        match &row.kind {
            TabKind::Named { path, .. } => {
                state.screen.path = Some(path.clone());
                state.capability = crate::search::Capability::Editable;
                state.input.read_only.store(false, Ordering::Release);
                label = Some(super::session::path_label(path));
                // Close and Quit prompts name the file from this hint.
                path_hint = Some(super::session::tab_path_hint(path));
            }
            TabKind::Scratch { .. } => {
                state.screen.path = None;
                state.capability = crate::search::Capability::Editable;
                state.input.read_only.store(false, Ordering::Release);
            }
            TabKind::Stream {
                owner,
                label: source,
                ..
            } if *owner != own_instance => {
                loading = false;
                state.capability = crate::search::Capability::ReadOnly;
                state.input.read_only.store(true, Ordering::Release);
                state.screen.message = "This read-only stream is open in another window".into();
                label = Some(Arc::from(format!("{source} (another window)")));
            }
            // An own remote row this window has no source for was adopted
            // from a window that exited: show its cached body.
            TabKind::Stream {
                remote: Some(remote),
                ..
            } if remote.cache.is_some() && state.live.is_none() => {
                loading = false;
                restore = Some(remote.clone());
            }
            TabKind::Stream { .. } => return Ok(()),
        }
        if !loading {
            state.rest = Rest::Awake;
            state.screen.loading = false;
        } else if !initial && state.screen.document.is_none() && !state.screen.loading {
            // It could not be opened as it was. Its new row may fare better.
            state.rest = Rest::NotLoaded;
            state.open_failed = false;
            state.screen.message = super::session::WAITING.into();
            if self.tab.screen.tab == Some(id) {
                self.show_due = Some(Instant::now());
            }
        }
        if let Some(tab) = self.tabs.with_id_mut(id) {
            if let Some(label) = label {
                tab.label = label;
            }
            if path_hint.is_some() {
                tab.path_hint = path_hint;
            }
            tab.shared = Some(AttachedTab::new(row, loading));
        }
        let rests = |state: &TabState| state.rest != super::session::Rest::Awake;
        if self.state(id).is_some_and(rests) {
            // Its path may be another one.
            self.charge_at_rest(id);
        }
        if let Some(remote) = restore
            && let Err(error) = self
                .charge_in_use(id)
                .and_then(|()| self.restore_remote(id, &remote))
            && let Some(state) = self.state_mut(id)
        {
            state.screen.loading = false;
            state.screen.message = format!("Cached copy unavailable: {error}");
        }
        self.used(id);
        Ok(())
    }

    pub(super) fn poll_shared(&mut self) -> Result<bool, Error> {
        let Some(shared) = &mut self.shared else {
            return Ok(false);
        };
        #[cfg(test)]
        if shared.holds_look {
            return Ok(false);
        }
        let mut changed = false;
        if let Some(pending) = &shared.observation
            && let Ok(result) = pending.try_recv()
        {
            shared.observation = None;
            match result {
                Ok(Observation {
                    view,
                    departed: (absent, rows),
                    gone,
                    servers,
                }) => {
                    shared.failures = 0;
                    changed |= self.follow_parked(&rows)?;
                    changed |= self.release_departed(&absent, rows)?;
                    changed |= self.close_parked(&gone)?;
                    // The tabs of a session that is gone need no server.
                    if let Some((servers, at)) = servers {
                        if let Some(shared) = &mut self.shared {
                            shared.servers_at = at;
                        }
                        self.keep_servers(servers);
                    }
                    if let Some(view) = view
                        && Some(view.session.id) == self.session_scope()
                    {
                        match self.reconcile_shared(view, &[]) {
                            Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                                self.shared
                                    .as_mut()
                                    .expect("observed profile")
                                    .refresh_after_publication();
                                return Ok(true);
                            }
                            result => result?,
                        }
                        self.list_sessions_again()?;
                        changed = true;
                    }
                    // The tabs have what the profile has by now.
                    while let Some(shared) = &self.shared
                        && let Ok(recovered) = shared.recovered.1.try_recv()
                    {
                        self.tell_recovered(recovered, None);
                        changed = true;
                    }
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound && shared.selected.is_some() =>
                {
                    match self.leave_closed_session() {
                        Ok(()) => return Ok(true),
                        // The session may still exist: keep the view and retry later.
                        Err(error) => {
                            let shared = self.shared.as_mut().expect("the profile remains loaded");
                            shared.failures = shared.failures.saturating_add(1);
                            shared.due = Instant::now()
                                + Duration::from_millis(250 << shared.failures.min(6));
                            self.tab.screen.message = format!("Session refresh failed: {error}");
                            changed = true;
                        }
                    }
                }
                Err(error) => {
                    shared.failures = shared.failures.saturating_add(1);
                    shared.due =
                        Instant::now() + Duration::from_millis(250 << shared.failures.min(6));
                    self.tab.screen.message = format!("Session refresh failed: {error}");
                    changed = true;
                }
            }
        }
        // A window whose session was closed keeps retrying `default` until it attaches.
        if let Some(shared) = &self.shared
            && shared.fallback.is_some()
            && shared.selected.is_none()
            && shared.observation.is_none()
            && Instant::now() >= shared.due
        {
            self.fall_back_to_default()?;
            changed = true;
        }
        self.poll_collapsed();
        self.retry_crowded();
        let scope = self.session_scope();
        if scope.is_some()
            && let Some(shared) = &self.shared
            && shared.observation.is_none()
            && Instant::now() >= shared.due
        {
            let has_streams = self.tabs.iter().any(|tab| {
                tab.scope == scope
                    && tab
                        .shared
                        .as_ref()
                        .is_some_and(|attached| matches!(attached.row.kind, TabKind::Stream { .. }))
            });
            let (parked, rows) = self.parked_rows();
            let shared = self.shared.as_mut().expect("the profile remains loaded");
            let mut generation = shared.generation;
            let uses_servers = self.servers.are_used();
            let is_other = generation != shared.servers_at;
            let events = self.events.clone();
            let now = Instant::now();
            let looks_for_ended = now >= shared.take_over_due;
            if looks_for_ended {
                shared.take_over_due = now + TAKE_OVER;
            }
            let recovered = shared.recovered.0.clone();
            shared.observation = Some(shared.profile.submit(move |registry| {
                if !settle(registry)? {
                    let _ = events.try_send(Event::Notice(NOT_KEPT.into()));
                    // Show what there is, whatever was shown before.
                    generation = None;
                }
                if has_streams && let Some(session) = scope {
                    reap_streams(registry, session)?;
                }
                if looks_for_ended {
                    // It is tried again, and what fails is told with the rest.
                    let _ = registry.take_over();
                }
                let view = registry.snapshot(scope, generation)?;
                let departed = if view.is_some() && !parked.is_empty() {
                    registry.departed(&parked, &rows)?
                } else {
                    Default::default()
                };
                let mut gone = Vec::new();
                if view.is_some() && !parked.is_empty() {
                    let there: HashSet<_> = departed.1.iter().map(|row| row.id).collect();
                    gone.extend(rows.into_iter().filter(|row| !there.contains(row)));
                }
                let read = uses_servers && (view.is_some() || is_other);
                let at = view
                    .as_ref()
                    .map_or(generation, |view| Some(view.generation));
                if let Some(news) = registry.recovered() {
                    let _ = recovered.send(news);
                }
                Ok(Observation {
                    view,
                    departed,
                    gone,
                    servers: if read {
                        Some((registry.servers()?, at))
                    } else {
                        None
                    },
                })
            })?);
            shared.due = Instant::now() + POLL;
        }
        Ok(
            changed
                | self.poll_scratch_refresh()?
                | self.poll_checkpoints()?
                | self.poll_close()?,
        )
    }

    /// Sessions this window keeps parked, through a focus entry or local tabs,
    /// and the catalog rows of those tabs.
    fn parked_rows(&self) -> (Vec<Id>, Vec<Id>) {
        let current = self.session_scope();
        let Some(shared) = &self.shared else {
            return Default::default();
        };
        let mut parked: Vec<_> = shared.focus.keys().copied().collect();
        parked.extend(self.tabs.iter().filter_map(|tab| tab.scope));
        parked.retain(|id| Some(*id) != current);
        parked.sort_unstable();
        parked.dedup();
        let rows = self
            .tabs
            .iter()
            .filter(|tab| tab.scope.is_some_and(|scope| parked.contains(&scope)))
            .filter_map(|tab| Some(tab.shared.as_ref()?.row.id))
            .collect();
        (parked, rows)
    }

    /// Follow what another window did to files open in sessions this window has
    /// parked: renames, and kept edits that came or went. `rows` are the current
    /// catalog rows of its parked tabs.
    ///
    /// Only the viewed session is reconciled on a poll, so without this a
    /// parked tab would keep its old path until its session is viewed
    /// again, and a Save of it meanwhile (Quit saves parked tabs without
    /// attaching their sessions) would be refused as renamed every time. Edits
    /// that another window has discarded would be saved after all. A row whose
    /// membership changed is left for the next attach, as before. Returns
    /// whether any tab changed.
    fn follow_parked(&mut self, rows: &[CatalogTab]) -> Result<bool, Error> {
        if rows.is_empty() {
            return Ok(false);
        }
        let mut changed = false;
        let here = self.tabs.by_row();
        let id_of = |kept: &Option<Box<Kept>>| kept.as_ref().map(|kept| kept.id());
        for row in rows {
            let changed_there = here.get(&row.id).and_then(|id| {
                let tab = self.tabs.with_id(*id)?;
                let current = &tab.shared.as_ref()?.row;
                (current.membership == row.membership
                    && matches!(
                        (&current.kind, &row.kind),
                        (
                            TabKind::Named { path: old, kept: had, .. },
                            TabKind::Named { path: new, kept: has, .. },
                        ) if old != new || id_of(had) != id_of(has)
                    ))
                .then_some(tab.id)
            });
            if let Some(id) = changed_there {
                self.reconcile_existing(id, row.clone())?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Remove the tabs in parked sessions that another window has closed. It can do
    /// that when nothing was changed here since their edits came back from the profile.
    fn close_parked(&mut self, gone: &[Id]) -> Result<bool, Error> {
        let current = self.session_scope();
        let is_gone = |tab: &&Tab| {
            let row = tab.shared.as_ref();
            tab.scope.is_some()
                && tab.scope != current
                && row.is_some_and(|tab| !tab.claim && gone.contains(&tab.row.id))
        };
        let tabs: Vec<_> = self.tabs.iter().filter(is_gone).map(|tab| tab.id).collect();
        let mut changed = false;
        for id in tabs {
            if !self.save_in_progress(id) {
                self.remove_tab(id)?;
                changed = true;
            }
        }
        if changed {
            self.search.invalidate_documents();
        }
        Ok(changed)
    }

    /// Release what this window kept of parked sessions another window closed.
    ///
    /// A close needs no warning for a session this window only parked, so the
    /// window learns of it here. Its focus entry and local tabs go, except
    /// that a row Move All carried elsewhere follows its new session, and a
    /// claimed or saving tab stays until a later observation. Returns whether
    /// anything changed.
    pub(super) fn release_departed(
        &mut self,
        absent: &[Id],
        rows: Vec<CatalogTab>,
    ) -> Result<bool, Error> {
        let current = self.session_scope();
        let gone =
            |scope: Option<Id>| scope.is_some_and(|id| Some(id) != current && absent.contains(&id));
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared.groups.retain(|id, _| !gone(Some(*id)));
        let before = shared.focus.len();
        shared.focus.retain(|id, _| !gone(Some(*id)));
        let mut changed = shared.focus.len() != before;
        let local: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| gone(tab.scope))
            .map(|tab| {
                (
                    tab.id,
                    tab.shared
                        .as_ref()
                        .map(|shared| (shared.row.id, shared.claim)),
                )
            })
            .collect();
        let rows: HashMap<_, _> = rows.into_iter().map(|row| (row.id, row)).collect();
        for (id, attached) in local.into_iter().rev() {
            match attached {
                // A claim blocks every close, so this is unexpected; keep the text.
                Some((_, true)) => continue,
                Some((row, false)) => {
                    if let Some(row) = rows.get(&row) {
                        let session = row.session;
                        self.reconcile_existing(id, row.clone())?;
                        if let Some(entry) = self.tabs.with_id_mut(id) {
                            entry.scope = Some(session);
                        }
                        changed = true;
                        continue;
                    }
                }
                None => {}
            }
            if self.saving_for(id) || self.queued_for(id) {
                continue;
            }
            self.remove_tab(id)?;
            changed = true;
        }
        if changed {
            self.search.invalidate_documents();
        }
        Ok(changed)
    }

    fn publish_session_view(&mut self, session: Id, active: Option<TabId>) -> Result<(), Error> {
        let focus = active
            .and_then(|id| self.tabs.with_id(id))
            .and_then(|tab| tab.shared.as_ref())
            .map(|tab| tab.row.id);
        let views: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                if tab.scope != Some(session) {
                    return None;
                }
                let attached = tab.shared.as_ref()?;
                let state = self.state_of(tab)?;
                if attached.loaded != Some(attached.authority())
                    || state.screen.loading
                    || attached.claim
                {
                    return None;
                }
                let mark = self.shared_mark(tab.id)?;
                let binding = if let Some(content) = attached.content() {
                    Binding::Scratch(content)
                } else {
                    Binding::Named(
                        state
                            .info
                            .as_ref()?
                            .file_observation
                            .as_ref()?
                            .session_version(),
                    )
                };
                let view = BoundView {
                    binding,
                    view: mark.view,
                };
                (attached.row.view != Some(view))
                    .then_some((TabAuthority::from(&attached.row), view))
            })
            .collect();
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let batch = ViewBatch {
            session,
            focus,
            views,
        };
        // The next publication confirms it, should the disk refuse to now.
        shared
            .profile
            .call(move |registry| transact_made(registry, Id::fresh()?, Change::Views(batch)))?;
        shared.refresh_after_publication();
        Ok(())
    }
}

/// What to say when a change is made, and only the disk's confirmation is open.
fn unconfirmed_text(done: &str, error: &io::Error) -> String {
    format!("{done}. Not confirmed on disk yet: {error}")
}

impl SessionRow {
    /// Whether the user can switch to this session: not as long as its folder is gone,
    /// unless it has kept edits, to which there is no other way.
    pub(crate) fn can_be_shown(&self) -> bool {
        self.folder_error.is_none() || self.kept != 0
    }
}

fn session_row(session: &Session) -> SessionRow {
    SessionRow {
        id: session.id,
        membership: session.membership,
        label: session.label(),
        name: session.name.clone(),
        default: session.ordinal == 0,
        folder: session.folder.as_ref().map(|folder| folder.root.clone()),
        folder_error: None,
        server: session.server.clone(),
        waits: false,
        kept: 0,
        panel: session.folder.as_ref().map(|folder| folder.panel.clone()),
    }
}

/// A Sessions pane row, with its folder checked when the pane lists it. A
/// server is not asked for that.
fn listed_row(session: &Session) -> SessionRow {
    SessionRow {
        folder_error: session
            .folder
            .as_ref()
            .filter(|_| session.server.is_none())
            .and_then(|folder| folder::check_root(&folder.root).err()),
        ..session_row(session)
    }
}

fn content_of(tab: &CatalogTab) -> Option<u64> {
    match tab.kind {
        TabKind::Scratch { content, .. } => Some(content),
        _ => None,
    }
}

#[cfg(test)]
mod discard_tests;
#[cfg(test)]
mod gone_tests;
#[cfg(test)]
mod many_tests;

#[cfg(test)]
mod resting_tests;

#[cfg(test)]
pub(in crate::editor) mod tests {
    pub(in crate::editor) use super::placement::tests::FailSync;
    use super::*;
    use crate::editor::tests::{coordinator, saved};
    use std::{fs, thread};

    /// A window attached to `default` on the profile at `options`.
    pub(in crate::editor) fn window(options: &Options) -> Coordinator {
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local
    }

    /// Poll `local` until `done` holds, failing after ten seconds.
    #[track_caller]
    pub(in crate::editor) fn settle(
        local: &mut Coordinator,
        mut done: impl FnMut(&Coordinator) -> bool,
    ) {
        let deadline = crate::test_support::deadline();
        while !done(local) {
            assert!(Instant::now() < deadline, "the window did not settle");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// N-3: a profile that becomes unusable between opening and attaching
    /// is refused with an error that names its root, as one that cannot be
    /// opened at all is.
    #[test]
    fn a_failed_startup_attach_names_the_profile_root() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        let catalog = options.root.join("catalog");
        fs::remove_file(&catalog).unwrap();
        fs::create_dir(&catalog).unwrap();
        let error = local.attach_startup(true, None).unwrap_err().to_string();
        let expected = format!(
            "Recovery profile at {} is unusable: ",
            options.root.display()
        );
        assert!(error.starts_with(&expected), "{error}");
        assert!(catalog.is_dir());
    }

    /// A shared tab that fails to load stays, marked `!`, and its alert
    /// names it (`Event::TabOpenFailed`) so the alert can offer Close Tab.
    #[test]
    fn a_failed_shared_load_names_its_tab() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let path = root.path().join("blob.bin");
        fs::write(&path, b"\0\x01binary\0").unwrap();
        let mut local = window(&options);
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        local.events = events;
        local.open_and_switch(&path).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        let named: Vec<TabId> = inbox
            .try_iter()
            .filter_map(|event| match event {
                Event::TabOpenFailed(id, message) if message.contains("binary") => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(named, [tab]);
    }

    /// A failed load drops the report a remote copy left for its load, so a
    /// later successful load shows its own status instead of the old report.
    #[test]
    fn a_failed_load_drops_the_pending_load_report() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let path = root.path().join("a.txt");
        fs::write(&path, "a").unwrap();
        let mut local = window(&options);
        local.open_and_switch(&path).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        let tab = local.tab.screen.tab.unwrap();
        local.state_mut(tab).unwrap().loaded_message = Some("Saved local copy as a.txt".into());
        local.shared_open_failed(tab, &Error::Binary);
        assert_eq!(local.state_mut(tab).unwrap().loaded_message, None);
    }

    /// A peer's Save As retargets this window's tab, and the path that Close
    /// and Quit prompts show follows it with the label.
    #[test]
    fn peer_save_as_updates_the_prompt_path() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let original = root.path().join("original.txt");
        let renamed = root.path().join("renamed.txt");
        fs::write(&original, b"base").unwrap();
        let mut peer = window(&options);
        peer.open_and_switch(&original).unwrap();
        settle(&mut peer, |peer| !peer.tab.screen.loading);
        let mut local = window(&options);
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(original.as_path())
                && !local.tab.screen.loading
        });
        let tab = local.tab.screen.tab.unwrap();

        peer.action(Action::Save(Some(renamed.clone()))).unwrap();
        saved(&mut peer);
        settle(&mut local, |local| {
            local.tab.screen.path.as_deref() == Some(renamed.as_path())
        });
        let entry = local.tabs.with_id(tab).unwrap();
        assert_eq!(&*entry.label, "renamed.txt");
        assert_eq!(
            entry.path_hint.as_deref(),
            Some(renamed.to_string_lossy().as_ref()),
            "Close and Quit prompts name the file the tab now saves to"
        );
    }

    /// Another window saves a scratch that this one shows as a file. This tab
    /// shows the scratch until it has the file, and a command that reads about the
    /// scratch meanwhile, which has no path, does not lead the load astray.
    #[test]
    fn a_scratch_that_a_peer_saves_loads_its_file() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            interval: Duration::from_millis(50),
            ..Default::default()
        };
        let mut peer = window(&options);
        peer.action(Action::New).unwrap();
        peer.action(Action::Insert("text".into())).unwrap();
        let has_text = |window: &Coordinator| {
            let info = window.tab.info.as_ref();
            info.is_some_and(|info| info.len == 4) && !window.tab.screen.loading
        };
        let mut local = window(&options);
        settle(&mut local, |local| {
            peer.poll_background();
            has_text(local)
        });
        let tab = local.tab.screen.tab.unwrap();
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        local.events = events;

        let path = root.path().join("saved.txt");
        peer.action(Action::Save(Some(path.clone()))).unwrap();
        saved(&mut peer);
        let deadline = crate::test_support::deadline();
        while local.tab.screen.path.is_none() {
            assert!(Instant::now() < deadline, "the row did not change");
            local.poll_shared().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        local.refresh().unwrap();
        assert_eq!(local.tab.screen.path, None, "the scratch is still shown");
        local.poll_opens().unwrap();
        assert_eq!(local.tab.screen.path.as_ref(), Some(&path));
        settle(&mut local, |local| {
            let attached = local.tabs.with_id(tab).unwrap();
            let attached = attached.shared.as_ref().unwrap();
            attached.loaded == Some(attached.authority())
        });
        assert_eq!(local.tab.screen.path, Some(path));
        assert_eq!(local.tab.info.as_ref().unwrap().len, 4);
        assert!(!local.tab.attention && !local.tab.open_failed);
        assert!(inbox.try_iter().all(|event| !matches!(
            event,
            Event::OpenFailed(_) | Event::TabOpenFailed(..) | Event::Failure(_)
        )));
    }

    /// The disk refuses twice in a row to confirm a new tab. The catalog has it
    /// all the same, so the tab opens, once, and the user hears what is open.
    #[test]
    fn a_tab_that_stays_uncertain_opens_once() {
        type Open = fn(&mut Coordinator, &tempfile::TempDir) -> Option<fs::File>;
        let open: [Open; 3] = [
            |local, _| {
                local.action(Action::New).unwrap();
                None
            },
            |local, root| {
                let path = root.path().join("file");
                fs::write(&path, "text").unwrap();
                local.open_and_switch(&path).unwrap();
                None
            },
            |local, _| Some(crate::editor::tests::stream(local).1),
        ];
        for open in open {
            let root = tempfile::tempdir().unwrap();
            let fail = Arc::new(FailSync::default());
            let options = Options {
                root: root.path().join("state"),
                faults: Some(fail.clone()),
                ..Default::default()
            };
            let mut local = window(&options);
            let (events, inbox) = std::sync::mpsc::sync_channel(256);
            local.events = events;
            fail.arm();
            let _writer = open(&mut local, &root);
            assert!(fail.is_over());
            settle(&mut local, |local| local.tab.info.is_some());
            let told = inbox.try_iter().filter_map(|event| match event {
                Event::Notice(message) | Event::Failure(message) => Some(message),
                _ => None,
            });
            let told: Vec<_> = told.collect();
            assert_eq!(told, [format!("Opened a tab. {}", FailSync::OPEN)]);
            // The window looks at the catalog again after each of these.
            for more in 2..5 {
                local.action(Action::New).unwrap();
                settle(&mut local, |local| {
                    let shared = local.shared.as_ref().unwrap();
                    shared.generation.is_some()
                });
                let scope = local.session_scope();
                let tabs = local.tabs.iter().filter(|tab| tab.scope == scope);
                assert_eq!(tabs.clone().count(), more);
                assert!(tabs.clone().all(|tab| tab.shared.is_some()));
                assert_eq!(local.catalog_rows().len(), more);
            }
        }
    }

    /// Create the session `name` from another window, whose disk works.
    pub(super) fn create_elsewhere(root: &tempfile::TempDir, name: &str) {
        let options = super::placement::tests::options(root);
        let mut peer = crate::recovery::catalog::registry::Registry::open(options).unwrap();
        let create = Change::Create {
            name: name.into(),
            folder: None,
            server: None,
        };
        transact(&mut peer, create).unwrap();
    }

    /// Counts how often the catalog is looked at for more than its generation.
    #[derive(Debug, Default)]
    struct CountLooks(std::sync::atomic::AtomicUsize);

    impl crate::document::FaultInjector for CountLooks {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            if point == crate::document::IoPoint::CatalogLook {
                self.0.fetch_add(1, Ordering::AcqRel);
            }
            Ok(())
        }
    }

    /// Run `local` until it shows the tabs `expected`.
    fn follow(local: &mut Coordinator, expected: &str) {
        let deadline = crate::test_support::deadline();
        loop {
            let now = super::placement::tests::shown(local);
            if now == expected {
                break;
            }
            assert!(Instant::now() < deadline, "{now}");
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reserve what is left for open tabs, but for `spare` bytes.
    pub(super) fn take_places(local: &Coordinator, spare: usize) -> crate::document::Permit {
        let (_, free) = local.service.headroom();
        local.service.reserve_tab(free - spare).unwrap()
    }

    /// A window that has no room for a tab another one opened says so once, and
    /// goes on following the rest. The tab comes as soon as there is room.
    #[test]
    fn a_window_without_room_says_so_once_and_follows_the_rest() {
        use super::placement::tests::{load_all, open, options, pin};
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let looks = Arc::new(CountLooks::default());
        let mut local = window(&Options {
            faults: Some(looks.clone()),
            ..options.clone()
        });
        open(&mut local, &root, "ab");
        let mut peer = window(&options);
        load_all(&mut peer);
        let (events, inbox) = std::sync::mpsc::sync_channel(256);
        local.events = events;
        // Like a comparison, this tab has no row.
        let private = local.admit_tab(None).unwrap();
        let held = take_places(&local, 0);
        let told = || {
            inbox
                .try_iter()
                .filter_map(|event| match event {
                    Event::Notice(message) | Event::Failure(message) => Some(message),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let notice = "Not every tab of this session fits in this window: \
                      Storage resource limit: memory for open tabs";

        open(&mut peer, &root, "c");
        pin(&mut peer, "b");
        follow(&mut local, "*b a Untitled 2");
        pin(&mut peer, "a");
        follow(&mut local, "*b *a Untitled 2");
        assert_eq!(told(), [notice]);

        // It is replaced by exactly the room that one tab needs.
        let place = Coordinator::idle_charge(Some(&root.path().join("c")));
        local.remove_tab(private).unwrap();
        let held = [held, take_places(&local, place)];
        follow(&mut local, "*b *a c");
        assert_eq!(told(), [""; 0]);

        open(&mut peer, &root, "d");
        pin(&mut peer, "c");
        follow(&mut local, "*b *a *c");
        assert_eq!(told(), [notice], "it is full again");
        // While nothing changes it reads nothing, also with the list of
        // sessions open, which follows every look at the catalog.
        local.action(Action::ListSessions(None)).unwrap();
        let before = looks.0.load(Ordering::Acquire);
        let start = Instant::now();
        while start.elapsed() < 2 * POLL {
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(looks.0.load(Ordering::Acquire), before);
        // Nothing in the session tells that there is room now.
        drop(held);
        follow(&mut local, "*b *a *c d");
        assert_eq!(told(), [""; 0]);
    }

    /// Of several tabs that a window has no room for, each comes as soon as there
    /// is enough for it, whatever the others need.
    #[test]
    fn the_smallest_missing_tab_comes_first() {
        use super::placement::tests::{load_all, open, options, shown};
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "a");
        let mut peer = window(&options);
        load_all(&mut peer);
        let places = take_places(&local, 0);

        // The last one has a path that needs more room than the first. macOS
        // takes no path of 1,024 bytes or more.
        open(&mut peer, &root, "b");
        let mut long = root.path().to_owned();
        long.extend(vec!["x".repeat(200); 3]);
        fs::create_dir_all(&long).unwrap();
        long.push("c");
        fs::write(&long, "c\n").unwrap();
        peer.open_and_switch(&long).unwrap();
        load_all(&mut peer);
        settle(&mut local, |local| {
            local.shared.as_ref().unwrap().crowded.is_some()
        });
        assert_eq!(shown(&mut local), "a");

        // Now there is room for the tab with the short path alone.
        let short = Coordinator::idle_charge(Some(&root.path().join("b")));
        drop(places);
        let places = take_places(&local, short);
        follow(&mut local, "a b");
        drop(places);
        follow(&mut local, "a b c");
    }

    /// Only the window that reads a stream has its text, so no other window can
    /// close the tab while it runs.
    #[test]
    fn a_live_stream_is_closed_in_its_own_window() {
        use super::placement::tests::{open, options, shown, tab};
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut owner = window(&options);
        open(&mut owner, &root, "a");
        let (stream, _writer) = crate::editor::tests::stream(&mut owner);
        let mut peer = window(&options);
        let there = tab(&peer, "Stdin (another window)");
        let refused = peer.action(Action::RemoveTab(there)).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "Another window has the text of Stdin. Close it in that window."
        );
        assert_eq!(shown(&mut peer), "a Stdin (another window)");
        owner.shared.as_mut().unwrap().refresh_after_publication();
        settle(&mut owner, |owner| {
            owner.shared.as_ref().unwrap().generation.is_some()
        });
        let info = owner.state(stream).unwrap().info.as_ref();
        assert_eq!(info.unwrap().len, 4, "its text is still there");

        owner.action(Action::RemoveTab(stream)).unwrap();
        settle(&mut peer, |peer| {
            peer.tabs.iter().all(|tab| tab.id != there)
        });
        assert_eq!(shown(&mut peer), "a");
    }

    /// Open Folder creates a new named folder session each time and switches
    /// to it; a folder that disappears can no longer be switched to, and the
    /// Sessions listing reports why.
    #[test]
    fn open_folder_creates_sessions_and_missing_folders_cannot_be_switched_to() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        let mut local = window(&options);
        let default = local.session_scope().unwrap();
        local.launch_directory = root.path().into();

        local
            .action(Action::OpenFolder("project/.".into()))
            .unwrap();
        let first = local.session_row().unwrap();
        assert_eq!(first.label, "project");
        assert_eq!(first.folder.as_deref(), Some(folder.as_path()));
        local.action(Action::OpenFolder(folder.clone())).unwrap();
        let second = local.session_row().unwrap();
        assert_eq!(second.label, "project (2)");
        assert_ne!(second.id, first.id);

        let missing = local.action(Action::OpenFolder(root.path().join("absent")));
        assert!(missing.is_err());
        assert_eq!(local.session_scope(), Some(second.id));

        local.action(Action::SelectSession(default)).unwrap();
        fs::remove_dir(&folder).unwrap();
        let refused = local.action(Action::SelectSession(first.id));
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("Folder not found")),
            "{refused:?}"
        );
        assert_eq!(local.session_scope(), Some(default));

        let rows: Vec<_> = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.page(None))
            .unwrap()
            .iter()
            .map(listed_row)
            .collect();
        assert_eq!(rows[0].folder_error, None);
        assert_eq!(rows[1].folder_error.as_deref(), Some("Folder not found"));

        fs::create_dir(&folder).unwrap();
        local.action(Action::SelectSession(first.id)).unwrap();
        assert_eq!(local.session_scope(), Some(first.id));
    }

    /// A folder session's panel state is saved by id and restored for a
    /// later attachment and a later launch. The last write wins. (Close is
    /// covered in `closing::tests`.)
    #[test]
    fn folder_panels_save_restore_and_start_fresh_after_close() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        let fault = std::sync::Arc::new(FailPublishOnce::default());
        let mut first = window(&Options {
            faults: Some(fault.clone()),
            ..options.clone()
        });
        let default = first.session_scope().unwrap();
        first.action(Action::OpenFolder(folder.clone())).unwrap();
        let row = first.session_row().unwrap();
        assert_eq!(row.panel, Some(FolderPanel::default()));
        first.attach_session(Some(default)).unwrap();

        let saved = FolderPanel {
            width: 33,
            collapsed: true,
            show_hidden: false,
            show_buttons: false,
            expanded: vec!["src".into(), "src/lib".into()],
        };
        first
            .action(Action::SaveFolderPanel(row.id, saved.clone()))
            .unwrap();
        // Another window attaching starts from the saved state.
        let mut second = window(&options);
        second.action(Action::SelectSession(row.id)).unwrap();
        assert_eq!(second.session_row().unwrap().panel, Some(saved.clone()));
        // The last write wins.
        let later = FolderPanel {
            width: 20,
            ..saved.clone()
        };
        second
            .action(Action::SaveFolderPanel(row.id, later.clone()))
            .unwrap();
        drop(second);
        // A later launch (a fresh window) sees it too.
        let mut third = window(&options);
        third.action(Action::SelectSession(row.id)).unwrap();
        assert_eq!(third.session_row().unwrap().panel, Some(later.clone()));
        drop(third);
        // An ordinary session has no panel to save.
        assert!(
            first
                .action(Action::SaveFolderPanel(default, FolderPanel::default()))
                .is_err()
        );
        // F14: a save that fails in storage tells the window, which keeps
        // the state to save again.
        let (sender, events) = std::sync::mpsc::sync_channel(16);
        first.events = sender;
        fault.0.store(true, std::sync::atomic::Ordering::Release);
        let failed = first.action(Action::SaveFolderPanel(row.id, saved.clone()));
        assert!(failed.is_err());
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, Event::FolderPanelUnsaved(id) if id == row.id))
        );
        // Nothing was published, and the retry the window makes succeeds.
        let mut fourth = window(&options);
        fourth.action(Action::SelectSession(row.id)).unwrap();
        assert_eq!(fourth.session_row().unwrap().panel, Some(later.clone()));
        drop(fourth);
        first
            .action(Action::SaveFolderPanel(row.id, saved.clone()))
            .unwrap();
        let mut fifth = window(&options);
        fifth.action(Action::SelectSession(row.id)).unwrap();
        assert_eq!(fifth.session_row().unwrap().panel, Some(saved));
    }

    /// Fails the next catalog publication once armed. Unlike a read-only
    /// state directory, this also stops a privileged user's write.
    #[derive(Debug, Default)]
    struct FailPublishOnce(std::sync::atomic::AtomicBool);

    impl crate::document::FaultInjector for FailPublishOnce {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            if point == crate::document::IoPoint::Publish
                && self.0.swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                return Err(io::Error::other("injected catalog failure"));
            }
            Ok(())
        }
    }

    /// Cancels a window's running action at the next catalog publication,
    /// as Escape does while Open Folder's first commit is being written.
    #[derive(Debug, Default)]
    struct CancelOnPublish(std::sync::Mutex<Option<crate::document::Cancellation>>);

    impl crate::document::FaultInjector for CancelOnPublish {
        fn check(&self, point: crate::document::IoPoint) -> io::Result<()> {
            if point == crate::document::IoPoint::Publish
                && let Some(cancel) = self.0.lock().unwrap().take()
            {
                cancel.cancel();
            }
            Ok(())
        }
    }

    fn session_labels(local: &Coordinator) -> Vec<String> {
        local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(|registry| registry.page(None))
            .unwrap()
            .iter()
            .map(Session::label)
            .collect()
    }

    /// Open Folder creates its session in one catalog commit and attaches
    /// in a second step. A request cancelled before it starts creates
    /// nothing, and one cancelled between the two steps takes the new,
    /// still empty session back, so a failed Open Folder leaves no session
    /// behind and the window stays where it was.
    #[test]
    fn a_cancelled_open_folder_leaves_no_session_behind() {
        let root = tempfile::tempdir().unwrap();
        let fault = std::sync::Arc::new(CancelOnPublish::default());
        let options = Options {
            root: root.path().join("state"),
            faults: Some(fault.clone()),
            ..Default::default()
        };
        let folder = root.path().join("project");
        fs::create_dir(&folder).unwrap();
        let mut local = window(&options);
        let default = local.session_scope().unwrap();

        // Cancelled before anything was written.
        local.cancel.cancel();
        let result = local.open_folder(&folder);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(local.session_scope(), Some(default));
        assert_eq!(session_labels(&local), ["default"]);

        // Cancelled while the session was being created.
        local.cancel = crate::document::Cancellation::default();
        *fault.0.lock().unwrap() = Some(local.cancel.clone());
        let result = local.open_folder(&folder);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(local.session_scope(), Some(default));
        assert_eq!(
            session_labels(&local),
            ["default"],
            "the cancelled open left a session"
        );

        // The next Open Folder gets the plain name, not `project (2)`.
        local.cancel = crate::document::Cancellation::default();
        local.open_folder(&folder).unwrap();
        assert_eq!(local.session_row().unwrap().label, "project");
    }

    /// `ede DIR` starts in a new folder session for that folder.
    #[test]
    fn startup_folder_attaches_a_new_folder_session() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut local = coordinator(OpenOptions::default());
        local.shared = Some(Shared::new(options).unwrap());
        local
            .attach_startup(false, Some(root.path().to_path_buf()))
            .unwrap();
        let row = local.session_row().unwrap();
        assert!(!row.default);
        assert_eq!(row.folder.as_deref(), Some(root.path()));
    }

    /// A peer refresh that completes while keystrokes for the tab are still
    /// queued is set aside: the queued input meets the text it was typed
    /// against, and the refresh is retried once the input has drained.
    #[test]
    fn peer_refresh_waits_for_pending_input() {
        use crate::recovery::{
            catalog::registry::{Change, NewTab, Registry, TabAuthority, TabChange},
            profile::transact,
        };
        use std::sync::{Condvar, Mutex, atomic::AtomicBool};

        /// Hold the first armed read on the open worker until released.
        #[derive(Debug, Default)]
        struct OpenGate {
            armed: AtomicBool,
            state: Mutex<(bool, bool)>,
            wake: Condvar,
        }
        impl document::FaultInjector for OpenGate {
            fn check(&self, point: document::IoPoint) -> io::Result<()> {
                if point != document::IoPoint::Read
                    || thread::current().name() != Some("ede-open")
                    || !self.armed.swap(false, Ordering::AcqRel)
                {
                    return Ok(());
                }
                let mut state = self.state.lock().unwrap();
                state.0 = true;
                self.wake.notify_all();
                let (_state, wait) = self
                    .wake
                    .wait_timeout_while(state, crate::test_support::timeout(), |state| !state.1)
                    .unwrap();
                assert!(!wait.timed_out(), "the test never released the open");
                Ok(())
            }
        }

        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().join("state"),
            ..Default::default()
        };
        let mut peer = Registry::open(options.clone()).unwrap();
        let session = peer.snapshot(None, None).unwrap().unwrap().session.id;
        let scratch = |registry: &Registry, text: &str| {
            let mut doc = document::Document::new(OpenOptions::default()).unwrap();
            let cancel = Cancellation::default();
            doc.apply(
                doc.revision(),
                [document::Edit {
                    range: document::TextRange::new(0, 0).unwrap(),
                    text,
                }],
                &cancel,
            )
            .unwrap();
            registry
                .writer()
                .prepare(Some(&doc.snapshot().unwrap()), &cancel)
                .unwrap()
        };
        let base = scratch(&peer, "base");
        transact(
            &mut peer,
            Change::Tab(TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Scratch(base, Default::default()),
            }),
        )
        .unwrap();
        let at = TabAuthority::from(&peer.snapshot(Some(session), None).unwrap().unwrap().tabs[0]);
        let gate = Arc::new(OpenGate::default());
        let mut local = coordinator(OpenOptions {
            faults: Some(gate.clone()),
            ..Default::default()
        });
        local.shared = Some(Shared::new(options).unwrap());
        local.attach_startup(false, None).unwrap();
        settle(&mut local, |local| local.tab.screen.document.is_some());
        assert_eq!(crate::editor::tests::contents(&mut local), "base");
        let tab = local.tab.screen.tab.unwrap();
        // Several carets in the text the reload will replace.
        let other = |offset| Position {
            caret: offset,
            anchor: offset,
        };
        local.tab.screen.extra = Arc::from([other(1), other(3)]);

        // A peer saves the scratch as a file, so this window reloads the tab.
        gate.armed.store(true, Ordering::Release);
        let path = root.path().join("saved.txt");
        fs::write(&path, "peer").unwrap();
        transact(
            &mut peer,
            Change::Tab(TabChange::Convert {
                at,
                kind: NewTab::Named(path),
            }),
        )
        .unwrap();
        settle(&mut local, |_| gate.state.lock().unwrap().0);
        // A keystroke is queued for the tab while its refresh is being read.
        let input = local.state(tab).unwrap().input.clone();
        input.pending.store(1, Ordering::Release);
        let submitted = local.counter;
        gate.state.lock().unwrap().1 = true;
        gate.wake.notify_all();
        // Opens run one at a time, so a later submission shows the held one
        // completed; a refresh applied over the queued input ends the loads.
        settle(&mut local, |local| {
            local.counter > submitted || local.tab.screen.message == "Refreshed from session"
        });
        assert_eq!(crate::editor::tests::contents(&mut local), "base");
        assert_ne!(local.tab.screen.message, "Refreshed from session");
        assert_eq!(
            local.tab.screen.extra.len(),
            2,
            "the old text keeps its carets"
        );

        input.pending.store(0, Ordering::Release);
        settle(&mut local, |local| {
            local.tab.screen.message == "Refreshed from session"
        });
        assert!(local.tab.screen.is_routine());
        assert_eq!(crate::editor::tests::contents(&mut local), "peer");
        assert!(local.tab.screen.extra.is_empty(), "new text: one caret");
    }
}

#[cfg(test)]
mod capacity_tests {
    //! Tests for a window that visits several sessions with many tabs.

    use super::*;
    use crate::recovery::catalog::registry::{NewTab, Registry};
    use std::thread;

    /// How many tabs each session has.
    const TABS: usize = 150;

    /// Load every tab of the session of `local`, one after the other.
    fn load(local: &mut Coordinator) {
        let scope = local.session_scope();
        let tabs = local.tabs.iter().filter(|tab| tab.scope == scope);
        for id in tabs.map(|tab| tab.id).collect::<Vec<_>>() {
            local.need(id).unwrap();
            let deadline = crate::test_support::deadline();
            while local.state(id).unwrap().info.is_none() {
                assert!(Instant::now() < deadline, "the tab did not load");
                local.poll_background();
                thread::yield_now();
            }
        }
    }

    /// C9, C11: a window visits three sessions and returns to the first.
    /// Every attach succeeds, the tabs of each session load and edit, and only
    /// those used last keep files open and memory reserved, so document work
    /// always has at least 24 MiB of the default buffer pool. A session that
    /// does not fit the tab allowance is refused whole, with the current session
    /// intact.
    #[test]
    fn a_window_visits_three_sessions_and_refuses_a_fourth() {
        use super::closing::tests::profile;
        use crate::editor::tests::coordinator;
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let mut peer = Registry::open(options.clone()).unwrap();
        let mut sessions = Vec::new();
        for name in ["One", "Two", "Three", "Four"] {
            let generation = transact(
                &mut peer,
                Change::Create {
                    name: name.into(),
                    folder: None,
                    server: None,
                },
            )
            .unwrap();
            let session = peer.created_at(generation).unwrap();
            for n in 0..TABS {
                let path = root.path().join(format!("{name}-{n}"));
                std::fs::write(&path, name).unwrap();
                let id = Id::fresh().unwrap();
                let kind = NewTab::Named(path);
                transact_tab(&mut peer, TabChange::Add { session, id, kind }).unwrap();
            }
            sessions.push(session);
        }

        let mut local = coordinator(crate::document::OpenOptions::default());
        local.shared = Some(Shared::new(options.clone()).unwrap());
        local.attach_startup(false, None).unwrap();
        local.start_file_monitor().unwrap();
        // The fixture's own tab belongs to no session.
        let unscoped = local.tabs[0].id;
        local.remove_tab(unscoped).unwrap();
        for index in 0..3 {
            local.attach_session(Some(sessions[index])).unwrap();
            let awake = local.awake.len();
            assert!(awake <= local.awake_limit + 1, "{awake} to begin with");
            load(&mut local);
            assert_eq!(local.tabs.len(), (index + 1) * TABS);
            local.action(Action::Insert("edited ".into())).unwrap();
            let text = crate::editor::tests::contents(&mut local);
            assert_eq!(text, format!("edited {}", ["One", "Two", "Three"][index]));
            let (buffers, _) = local.service.headroom();
            assert!(buffers >= 24 << 20, "{} leave {buffers}", index + 1);
            super::tests::settle(&mut local, |local| local.awake.len() <= local.awake_limit);
        }
        // Now there is room for almost all of the fourth.
        let idle = Coordinator::idle_charge(Some(&root.path().join("Four-0")));
        let _held = super::tests::take_places(&local, (TABS - 1) * idle);
        let shown = local.tab.screen.tab;
        let before = local.service.headroom();
        let error = local.attach_session(Some(sessions[3])).unwrap_err();
        assert!(
            matches!(error, Error::ResourceLimit("memory for open tabs")),
            "{error}"
        );
        assert_eq!(local.session_scope(), Some(sessions[2]));
        assert_eq!(local.tab.screen.tab, shown);
        assert_eq!(local.tabs.len(), 3 * TABS);
        assert_eq!(local.service.headroom(), before);
        local.attach_session(Some(sessions[0])).unwrap();
        assert_eq!(crate::editor::tests::contents(&mut local), "edited One");
        assert_eq!(local.tabs.len(), 3 * TABS);
    }
}
