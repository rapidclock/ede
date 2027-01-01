//! Files of servers: the connections that the window uses, and how the tabs of
//! a session on a server get their files over them.
//!
//! A server can take its time, so the editor never waits for one. What needs a
//! server runs on a thread of its own. Finding a file ([`Look`]) and reading it
//! ([`Download`]) go on beside everything else. A file that was read is then
//! opened like one on this computer, in its turn.
//!
//! ede connects only for something that the user asked for: a file to open, or a
//! save. So a session that is there when ede starts is *not connected*, until
//! the user reconnects it ([`Coordinator::reconnect`]). Each window has that for
//! itself, and for each session: one can be connected while another one on the
//! same server is not. Nothing in such a session is loaded, and in place of a
//! text it has a page that says so ([`Unconnected`]).
//!
//! A connection that was there and dropped comes back by itself (see
//! [`connections`](crate::ssh::connections)). Until then everything that needs
//! it waits, and then goes on.

use super::{
    session::{Rest, Tab, same_path},
    *,
};
use crate::{
    document::{Fetched, There},
    recovery::{
        Id,
        catalog::{TabKind, folder},
        profile::create_session,
    },
    ssh::{
        address::Server,
        connections::{Away, Connections, Hold, State},
        files::{self, Files},
        schedule::Cause,
    },
    stream::{HOME, OnServer},
};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::atomic::AtomicU64,
};

mod entries;
pub(crate) mod noted;
mod removals;
pub(crate) use entries::refused_without_connection;

/// How many files are read from one server at the same time.
const DOWNLOADS: usize = 3;

/// Work for a server, on a thread of its own. Dropping it cancels the work.
struct Task<T> {
    cancel: Cancellation,
    worker: Option<JoinHandle<Result<T, Error>>>,
}

impl<T: Send + 'static> Task<T> {
    fn start(
        work: impl FnOnce(&Cancellation) -> Result<T, Error> + Send + 'static,
    ) -> io::Result<Self> {
        let cancel = Cancellation::default();
        let running = cancel.clone();
        let thread = thread::Builder::new().name("ede-server".into());
        Ok(Self {
            cancel,
            worker: Some(thread.spawn(move || work(&running))?),
        })
    }

    /// What came of it, once it has ended.
    fn result(&mut self) -> Option<Result<T, Error>> {
        let worker = self.worker.take_if(|worker| worker.is_finished())?;
        Some(worker.join().unwrap_or(Err(Error::CorruptStorage)))
    }
}

impl<T> Task<T> {
    /// End it, and wait until it has given up what it uses.
    fn stop(mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The session that was made for files, and the one to go back to when none of
/// them opens.
#[derive(Clone, Copy, Debug)]
struct Made {
    session: Id,
    before: Option<Id>,
}

/// What the path of a launch is on the server.
enum Found {
    /// A file, and where the path leads to.
    File(PathBuf),
    /// A folder that can be listed, as a session stores it.
    Folder(PathBuf),
}

/// What was named at launch, before there are tabs for it.
struct Look {
    hold: Hold,
    paths: Vec<PathBuf>,
    /// Why a folder is not opened, if it is not.
    no_folder: Option<&'static str>,
    /// Whether the file is followed.
    follows: bool,
    /// Begins once the server is there. The result tells what each path is.
    task: Option<Task<Vec<Result<Found, Error>>>>,
    /// The session that the launch has made for them.
    made: Made,
}

/// How far a download is.
#[derive(Default)]
struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

/// The file of a tab, on its way here.
struct Download {
    tab: TabId,
    server: Arc<Server>,
    path: PathBuf,
    progress: Arc<Progress>,
    stage: Stage,
}

enum Stage {
    /// Waits for the login, or for its turn.
    Waiting,
    Running(Task<Box<Fetched>>),
    Here(Box<There>),
}

/// A tab that the user has just opened. When its file does not open, the tab
/// goes away again, and so does the session that was made for it.
struct NewTab {
    tab: TabId,
    made: Option<Made>,
}

/// What a session shows in place of a text while its server is not connected.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Unconnected {
    pub(crate) session: Id,
    /// The name of the server.
    pub(crate) server: String,
    /// Whether the user has asked for the connection, and it is not there yet.
    pub(crate) connects: bool,
    /// Why the last attempt failed, line by line.
    pub(crate) failure: Vec<String>,
    /// How many tabs the session has, and how many of them have kept edits.
    pub(crate) tabs: usize,
    pub(crate) kept: usize,
    pub(crate) folder: Option<PathBuf>,
    /// Whether the tab on screen has some.
    pub(crate) has_kept: bool,
}

/// A session that is connected as soon as its server is.
struct Join {
    session: Id,
    /// The name of the session, with its server.
    label: String,
    hold: Hold,
}

/// What the window has to do with servers.
#[derive(Default)]
pub(super) struct Servers {
    connections: Option<Connections>,
    /// The servers in use. A connection stays as long as a session is on it
    /// that this window has connected.
    holds: Vec<Hold>,
    /// The sessions that are on servers, as the catalog had them last.
    in_catalog: Vec<(Id, Server)>,
    /// The sessions that this window has connected, or made. How their
    /// connections stand is another matter.
    joined: HashSet<Id>,
    /// Those that the user is connecting.
    joins: Vec<Join>,
    /// Why others could not be connected.
    failures: HashMap<Id, Vec<String>>,
    /// The last change of the connections that was looked at.
    seen: u64,
    /// The servers that were connected then.
    connected: Vec<Hold>,
    looks: Vec<Look>,
    downloads: Vec<Download>,
    new: Vec<NewTab>,
    /// What goes on in the folders that are open on servers.
    entries: Vec<entries::Entry>,
    /// Deletions there that are not running yet.
    removals: Vec<removals::Removal>,
}

impl Servers {
    pub(super) fn new(connections: Option<Connections>) -> Self {
        Self {
            connections,
            ..Self::default()
        }
    }

    /// The hold of this server. The first one begins it.
    fn hold(&mut self, server: &Server) -> Option<&Hold> {
        let is_it = |hold: &Hold| hold.server().has_same_login(server);
        let place = match self.holds.iter().position(is_it) {
            Some(place) => place,
            None => {
                let hold = self.connections.as_ref()?.hold(server);
                self.keep(hold);
                self.holds.len() - 1
            }
        };
        self.holds.get(place)
    }

    /// Keep this connection. A dialog can have logged in already.
    fn keep(&mut self, hold: Hold) {
        if !self.holds.contains(&hold) {
            self.holds.push(hold);
        }
    }

    /// Whether the window has connected this session, which is on a server.
    pub(super) fn has_joined(&self, session: Id) -> bool {
        self.joined.contains(&session)
    }

    /// From now on this session is connected whenever its server is.
    pub(super) fn join(&mut self, session: Id) {
        self.joined.insert(session);
        self.failures.remove(&session);
        self.joins.retain(|join| join.session != session);
    }

    /// Whether the window can use servers at all.
    pub(super) fn are_there(&self) -> bool {
        self.connections.is_some()
    }

    fn find(&self, server: &Server) -> Option<&Hold> {
        let mut holds = self.holds.iter();
        holds.find(|hold| hold.server().has_same_login(server))
    }

    pub(super) fn state(&self, server: &Server) -> State {
        self.find(server).map_or(State::New, Hold::state)
    }

    /// Whether ede was connected to this server and is not now, and how that
    /// stands.
    pub(super) fn away(&self, server: &Server) -> Option<Away> {
        match self.find(server)?.state() {
            State::Away(away) => Some(away),
            _ => None,
        }
    }

    /// Whether that is so and the window has the reason. Files can be gone a
    /// moment before it.
    pub(super) fn is_lost(&self, server: &Server) -> bool {
        let connections = self.connections.as_ref();
        connections.is_some_and(|connections| connections.away(server).is_some())
    }

    /// The user is back at something of this server. A connection that dropped
    /// is worth a try now.
    pub(super) fn try_again(&self, server: &Server, cause: Cause) {
        if let Some(hold) = self.find(server) {
            hold.restart(cause);
        }
    }

    /// End the connection to this server because the user wants that.
    pub(super) fn disconnect(&self, server: &Server) {
        if let Some(hold) = self.find(server) {
            hold.disconnect();
        }
    }

    fn download(&self, tab: TabId) -> Option<&Download> {
        self.downloads.iter().find(|download| download.tab == tab)
    }

    /// Whether the window uses one now.
    pub(super) fn are_used(&self) -> bool {
        !self.holds.is_empty()
    }
}

/// What a tab without its text says.
pub(super) fn not_connected(server: &Server) -> String {
    format!("Not connected to {}. Use Reconnect.", server.name)
}

/// The files of a server, once the login that goes on has ended. For threads
/// that may wait.
pub(super) fn wait_for_login(hold: &Hold, cancel: &Cancellation) -> Result<Files, Error> {
    let files = hold.wait(&|| cancel.is_cancelled());
    files.map_err(Error::Server)?.ok_or(Error::Cancelled)
}

/// `DONE of TOTAL MiB`, or in KiB for a small file.
fn amount(done: u64, total: u64) -> String {
    let (unit, name) = if total < 1 << 20 {
        (1 << 10, "KiB")
    } else {
        (1 << 20, "MiB")
    };
    let tenths = |bytes: u64| bytes * 10 / unit;
    let whole = |tenths: u64| format!("{}.{}", tenths / 10, tenths % 10);
    let total = if total < 10 * unit {
        // A small one that is not empty is not 0.0.
        whole((total * 10).div_ceil(unit))
    } else {
        total.div_ceil(unit).to_string()
    };
    format!("{} of {total} {name}", whole(tenths(done)))
}

impl Coordinator {
    /// `sessions` are those that are on servers now.
    pub(super) fn keep_servers(&mut self, sessions: Vec<(Id, Server)>) {
        let mut joins = std::mem::take(&mut self.servers.joins);
        // One that was closed is not to be connected any more.
        joins.retain(|join| sessions.iter().any(|(session, _)| *session == join.session));
        self.servers.joins = joins;
        self.servers.in_catalog = sessions;
        self.release_servers();
    }

    /// Let go of the connections that nothing needs any more.
    pub(super) fn release_servers(&mut self) {
        let is_used = |session: Id| self.servers.has_joined(session);
        let here = self.session_server();
        let here = here.filter(|_| self.session_scope().is_some_and(is_used));
        let saving = self.saving.iter().map(|save| &save.intent);
        let saves = saving.chain(&self.saves);
        let sessions = self.servers.in_catalog.iter();
        let sessions = sessions.filter(|(session, _)| is_used(*session));
        let mut needed: Vec<&Server> = sessions.map(|(_, server)| server).collect();
        needed.extend(here.as_deref());
        needed.extend(self.servers.joins.iter().map(|join| join.hold.server()));
        // A session can be younger than what the catalog said.
        let tabs = self.tabs.iter();
        let tabs = tabs.filter(|tab| tab.scope.is_some_and(is_used));
        needed.extend(tabs.filter_map(|tab| tab.server.as_deref()));
        needed.extend(saves.filter_map(|intent| intent.server.as_deref()));
        needed.extend(self.servers.looks.iter().map(|look| look.hold.server()));
        needed.extend(self.servers.entries.iter().map(|entry| &entry.order.server));
        needed.extend(self.servers.removals.iter().map(|removal| &removal.server));
        needed.extend(self.deletions.iter().filter_map(shared::Deletion::server));
        let is_needed = |hold: &Hold| {
            let server = hold.server();
            needed.iter().any(|other| server.has_same_login(other))
        };
        self.servers.holds.retain(is_needed);
        self.servers.connected.retain(is_needed);
    }

    /// The server that the session on screen is on.
    pub(super) fn session_server(&self) -> Option<Arc<Server>> {
        Some(Arc::new(self.shared.as_ref()?.server()?.clone()))
    }

    /// The server that the session on screen is on, if that is connected.
    fn joined_server(&self) -> Option<Arc<Server>> {
        let session = self.session_scope()?;
        self.servers.has_joined(session).then_some(())?;
        self.session_server()
    }

    /// The same, if the user still has to connect it.
    pub(super) fn waiting_server(&self) -> Option<Arc<Server>> {
        let session = self.session_scope()?;
        let server = self.session_server()?;
        (!self.servers.has_joined(session)).then_some(server)
    }

    /// The user does something in the session on screen. A connection that it
    /// has lost is worth a try now.
    pub(super) fn is_back(&self, cause: Cause) {
        if self.servers.are_used()
            && let Some(server) = self.joined_server()
        {
            self.servers.try_again(&server, cause);
        }
    }

    /// The server of `tab`, if its session waits for the user to connect it.
    pub(super) fn awaited_server<'a>(&self, tab: &'a Tab) -> Option<&'a Arc<Server>> {
        let session = tab.scope?;
        tab.server
            .as_ref()
            .filter(|_| !self.servers.has_joined(session))
    }

    /// The server that has the file of `tab`, and where it is there. None when
    /// the tab has no file, or one of this computer.
    pub(super) fn file_on_server<'a>(
        &'a self,
        tab: &'a Tab,
    ) -> Option<(&'a Arc<Server>, &'a Path)> {
        let server = tab.server.as_ref()?;
        let path = match tab.shared.as_ref().map(|shared| &shared.row().kind) {
            Some(TabKind::Named { path, .. }) => path,
            Some(_) => return None,
            None => {
                let state = self.state_of(tab)?;
                let is_file = state.live.is_none() && state.scratch.is_none();
                state.screen.path.as_ref().filter(|_| is_file)?
            }
        };
        Some((server, path))
    }

    /// The server that has the file of tab `id`.
    pub(super) fn file_server(&self, id: TabId) -> Option<Arc<Server>> {
        let (server, _) = self.file_on_server(self.tabs.with_id(id)?)?;
        Some(server.clone())
    }

    /// The files of a server, for a save that asked to [log in](Self::log_in).
    /// `None` while the login goes on and while a connection that dropped is
    /// not back, and an error when the login failed.
    pub(super) fn files_of(&self, server: &Server) -> Result<Option<Files>, String> {
        match self.servers.state(server) {
            State::LoggedIn(files, _) => Ok(Some(files)),
            State::LoggingIn | State::Away(_) => Ok(None),
            State::Down(down) => Err(down.line(&server.name)),
            State::New => Err(format!("Not connected to {}", server.name)),
        }
    }

    /// Log in to a server for something that the user wants, unless ede is
    /// connected to it, or was and tries again by itself.
    pub(super) fn log_in(&mut self, server: &Server) -> Result<Hold, Error> {
        let hold = self.servers.hold(server);
        let hold = hold.ok_or_else(|| Error::Server("SSH is not available".into()))?;
        hold.login();
        Ok(hold.clone())
    }

    /// Why the text of tab `id` does not come for now: its session is not
    /// connected, or ede was connected to its server, and is not at the moment.
    pub(super) fn held_up(&self, id: TabId) -> Option<String> {
        let state = self.state(id)?;
        let tab = self.tabs.with_id(id);
        let tab = tab.filter(|_| state.screen.document.is_none())?;
        let server = match (self.awaited_server(tab), self.file_on_server(tab)) {
            (Some(server), _) => server,
            (None, file) => file
                .map(|(server, _)| server)
                .filter(|server| self.servers.away(server).is_some())?,
        };
        Some(format!("Not connected to {}", server.name))
    }

    /// Whether the file of tab `id` is being loaded, so that it is there soon.
    pub(super) fn arrives(&self, id: TabId) -> bool {
        self.loads_file(id) && self.held_up(id).is_none()
    }

    /// Whether tab `id` shows no text because nobody has connected its session,
    /// or because the server of that could not be reached at all.
    pub(super) fn is_unconnected(&self, id: TabId) -> Option<Arc<Server>> {
        if let Some(server) = self.awaited_server(self.tabs.with_id(id)?) {
            return Some(server.clone());
        }
        let rests = self.state(id)?.rest == Rest::NotLoaded;
        let server = self.file_server(id).filter(|_| rests)?;
        let is_there = matches!(
            self.servers.state(&server),
            State::LoggedIn(..) | State::LoggingIn | State::Away(_)
        );
        (!is_there).then_some(server)
    }

    /// What the session on screen shows in place of the text of its tab, while
    /// its server is not connected.
    pub(super) fn unconnected(&self) -> Option<Unconnected> {
        let shared = self.shared.as_ref()?;
        let server = shared.server()?;
        let session = self.session_scope()?;
        let shown = self.tab.screen.tab;
        let failure = if !self.servers.has_joined(session) {
            self.servers.failures.get(&session).cloned()
        } else if shown.and_then(|tab| self.is_unconnected(tab)).is_some() {
            match self.servers.state(server) {
                State::Down(down) => Some(down.lines(&server.name)),
                _ => None,
            }
        } else {
            return None;
        };
        let tabs = self.tabs.iter().filter(|tab| tab.scope == Some(session));
        let has_kept = |tab: &&Tab| {
            tab.shared
                .as_ref()
                .is_some_and(shared::AttachedTab::is_kept)
        };
        Some(Unconnected {
            session,
            server: server.name.clone(),
            connects: self
                .servers
                .joins
                .iter()
                .any(|join| join.session == session),
            failure: failure.unwrap_or_default(),
            tabs: tabs.clone().count(),
            kept: tabs.clone().filter(has_kept).count(),
            folder: self.session_row().and_then(|row| row.folder),
            has_kept: tabs.filter(has_kept).any(|tab| Some(tab.id) == shown),
        })
    }

    /// Connect a session because the user asks for just that. It needs no login
    /// when the window is connected to its server already.
    pub(super) fn reconnect(&mut self, session: Id) -> Result<(), Error> {
        let shared = self.shared.as_ref().ok_or(Error::InvalidRange)?;
        let row = shared
            .profile()
            .call(move |registry| registry.session(session))?;
        let server = row.server.as_ref().ok_or(Error::InvalidRange)?;
        let hold = self.servers.hold(server).cloned();
        let hold = hold.ok_or_else(|| Error::Server("SSH is not available".into()))?;
        let is_shown = self.session_scope() == Some(session);
        if self.servers.has_joined(session) {
            // The tab on screen says that its server is not connected.
            if is_shown
                && let Some(shown) = self.tab.screen.tab
                && self.is_unconnected(shown).is_some()
            {
                hold.reconnect();
                return self.load(shown);
            }
            hold.reconnect_and_tell();
            return Ok(());
        }
        self.servers.failures.remove(&session);
        // The catalog may not have been read since the window uses servers.
        let mut known = self.servers.in_catalog.iter();
        if known.all(|(known, _)| *known != session) {
            self.servers.in_catalog.push((session, server.clone()));
        }
        if hold.files().is_none() {
            // The page of the session shows how it goes on.
            if is_shown {
                hold.reconnect();
            } else {
                hold.reconnect_and_tell();
            }
        }
        self.servers.joins.retain(|join| join.session != session);
        self.servers.joins.push(Join {
            session,
            label: row.label(),
            hold,
        });
        self.poll_joins().map(drop)
    }

    /// Connect the sessions whose servers are there now, and tell those that
    /// have to wait on why. Returns whether anything changed.
    fn poll_joins(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        for join in std::mem::take(&mut self.servers.joins) {
            let name = &join.hold.server().name;
            let why = |away: &Away| {
                let failure = join.hold.failure();
                failure.map_or_else(|| vec![away.text()], |down| down.lines(name))
            };
            let failure = match join.hold.state() {
                State::LoggedIn(..) => {
                    self.servers.join(join.session);
                    self.event(Event::Outcome(format!("Reconnected {}", join.label)));
                    if self.session_scope() == Some(join.session) {
                        self.show_content()?;
                    }
                    changed = true;
                    continue;
                }
                State::Down(down) => down.lines(name),
                State::Away(away) if away.rests() => why(&away),
                // This try was for the session. The next ones are for those that
                // were connected.
                State::Away(away @ Away::Reconnecting { next: Some(_), .. }) => why(&away),
                State::New => vec![format!("Not connected to {name}")],
                State::LoggingIn | State::Away(_) => {
                    self.servers.joins.push(join);
                    continue;
                }
            };
            self.servers.failures.insert(join.session, failure);
            changed = true;
        }
        if changed {
            self.release_servers();
            self.list_sessions_again()?;
        }
        Ok(changed)
    }

    /// Begin on a new session for the files of a server that were named at
    /// launch, and open them.
    pub(super) fn start_on_server(&mut self, files: OnServer) -> Result<(), Error> {
        let connections = self.servers.connections.clone();
        let connections = connections.ok_or(Error::InvalidRange)?;
        // The settings are being read, and say what the server's name means.
        let kind = loop {
            match connections.kind(&files.address.name) {
                Some(kind) => break kind,
                None if self.stop.load(Ordering::Acquire) => return Err(Error::Closed),
                None => thread::sleep(Duration::from_millis(1)),
            }
        };
        let server = files.address.server(kind);
        self.create_and_attach(String::new(), None, Some(server.clone()))?;
        let session = self.session_scope().ok_or(Error::InvalidRange)?;
        let hold = connections.hold(&server);
        self.servers.keep(hold.clone());
        hold.login();
        self.servers.looks.push(Look {
            hold,
            paths: files.paths,
            no_folder: files.no_folder,
            follows: files.follows,
            task: None,
            made: Made {
                session,
                before: None,
            },
        });
        Ok(())
    }

    /// Open the file `path` of a server, which leads to `leads_to` there, for
    /// the user. It comes into the session on screen when that is on the same
    /// server, and otherwise into a new one.
    pub(super) fn open_there(
        &mut self,
        hold: Hold,
        path: PathBuf,
        leads_to: PathBuf,
    ) -> Result<(), Error> {
        let server = hold.server().clone();
        self.servers.keep(hold);
        let mut made = None;
        match self.open_on(&server, &path, &leads_to, &mut made) {
            Ok(tab) => self.switch_tab(tab),
            Err(error) => {
                self.server_open_error(&server, &path, &error);
                self.leave_made(made)?;
                self.release_servers();
                Ok(())
            }
        }
    }

    /// Go on with everything that waits for a server. Whether anything changed.
    pub(super) fn poll_servers(&mut self) -> Result<bool, Error> {
        let Some(connections) = &self.servers.connections else {
            return Ok(false);
        };
        connections.poll();
        let changes = connections.changes();
        let mut changed = changes != self.servers.seen;
        self.servers.seen = changes;
        if changed {
            self.follow_connections()?;
        }
        changed |= self.poll_joins()?;
        changed |= self.poll_looks()?;
        changed |= self.poll_downloads()?;
        changed |= self.poll_new_tabs()?;
        changed |= self.poll_entries()?;
        changed |= self.poll_removals();
        Ok(changed)
    }

    /// Something about the connections is new.
    fn follow_connections(&mut self) -> Result<(), Error> {
        let is_there = |hold: &Hold| matches!(hold.state(), State::LoggedIn(..));
        let connected = self.servers.holds.iter().filter(|hold| is_there(hold));
        let connected: Vec<_> = connected.cloned().collect();
        let mut new = connected.iter();
        if new.any(|hold| !self.servers.connected.contains(hold)) {
            // Others can have changed the file meanwhile.
            self.look_at_file_now();
        }
        self.servers.connected = connected;
        self.start_next_save()?;
        // The tab on screen was not connected, and now it can load.
        if let Some(shown) = self.tab.screen.tab
            && self.tab.rest == Rest::NotLoaded
            && let Some(server) = self.file_server(shown)
            && matches!(self.servers.state(&server), State::LoggedIn(..))
        {
            self.show_content()?;
        }
        Ok(())
    }

    fn poll_looks(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        let mut at = 0;
        while at < self.servers.looks.len() {
            let look = &mut self.servers.looks[at];
            let name = &look.hold.server().name;
            let result = match &mut look.task {
                Some(task) => task.result(),
                None => match look.hold.state() {
                    State::LoggingIn | State::Away(_) => None,
                    State::LoggedIn(files, _) => {
                        let paths = look.paths.clone();
                        let no_folder = look.no_folder;
                        look.task = Some(Task::start(move |cancel| {
                            Ok(paths
                                .iter()
                                .map(|path| find(&files, path, no_folder, cancel))
                                .collect())
                        })?);
                        None
                    }
                    // A dialog of its own has told about the key.
                    State::Down(down) if down.is_changed_key() => Some(Err(Error::Cancelled)),
                    State::Down(down) => Some(Err(Error::Server(down.line(name)))),
                    State::New => Some(Err(Error::Server(format!("Not connected to {name}")))),
                },
            };
            // It begins again when the server is back.
            let is_cut = |found: &Vec<Result<Found, Error>>| {
                let mut found = found.iter();
                found.any(|found| matches!(found, Err(Error::Disconnected)))
            };
            let result = match result {
                Some(Ok(found)) if is_cut(&found) => {
                    look.task = None;
                    None
                }
                result => result,
            };
            let Some(result) = result else {
                at += 1;
                continue;
            };
            let look = self.servers.looks.remove(at);
            changed = true;
            self.open_found(look, result)?;
        }
        Ok(changed)
    }

    /// The server has said what was named at launch. The Sessions pane that the
    /// user has opened meanwhile stays, and shows what became of the session.
    fn open_found(
        &mut self,
        look: Look,
        found: Result<Vec<Result<Found, Error>>, Error>,
    ) -> Result<(), Error> {
        let shared = self.shared.as_ref();
        let pane = shared.and_then(super::shared::Shared::listed_page);
        self.open_what_was_found(look, found)?;
        pane.map_or(Ok(()), |after| self.list_sessions(after))
    }

    fn open_what_was_found(
        &mut self,
        look: Look,
        found: Result<Vec<Result<Found, Error>>, Error>,
    ) -> Result<(), Error> {
        let Look {
            hold,
            paths,
            follows,
            made,
            ..
        } = look;
        let server = hold.server();
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                if !matches!(error, Error::Cancelled) {
                    self.event(Event::OpenFailed(error.to_string()));
                }
                self.leave_made(Some(made))?;
                self.release_servers();
                return Ok(());
            }
        };
        // A folder is always the only one.
        if let [Ok(Found::Folder(root))] = &found[..] {
            return self.open_found_folder(server, root, made);
        }
        let mut first = None;
        for (path, found) in paths.into_iter().zip(found) {
            let mut into = Some(made);
            let opened = match found {
                Ok(Found::File(_)) if follows => self.follow_found(&hold, &path, made),
                Ok(Found::File(leads_to)) => self.open_on(server, &path, &leads_to, &mut into),
                Ok(Found::Folder(_)) => Err(Error::UnsupportedType),
                Err(error) => Err(error),
            };
            match opened {
                Ok(tab) => first = first.or(Some(tab)),
                Err(error) => self.server_open_error(server, &path, &error),
            }
        }
        let Some(first) = first else {
            self.leave_made(Some(made))?;
            self.release_servers();
            return Ok(());
        };
        if self.is_elsewhere(made) {
            let label = self.tabs.with_id(first).map(|tab| tab.label.clone());
            let does = if follows { "followed" } else { "open" };
            self.event(Event::Notice(format!(
                "{} is {does} in its Session on {}",
                label.as_deref().unwrap_or_default(),
                server.name
            )));
            return Ok(());
        }
        self.switch_tab(first)
    }

    /// Whether the user has gone on to something else since the launch. A login
    /// takes its time, and whoever writes something by now goes on with that.
    fn is_elsewhere(&self, made: Made) -> bool {
        self.tab.screen.modified || self.session_scope() != Some(made.session)
    }

    /// The launch named a folder. The session that was made for files, before
    /// the server was asked, gives way to the one for the folder.
    fn open_found_folder(&mut self, server: &Server, root: &Path, made: Made) -> Result<(), Error> {
        let name = folder::base_name(root);
        if self.is_elsewhere(made) {
            let (root, on) = (root.to_path_buf(), server.clone());
            let shared = self.shared.as_ref().ok_or(Error::InvalidRange)?;
            let session = shared.profile().call(move |registry| {
                create_session(registry, String::new(), Some(root), Some(on))
            })?;
            self.servers.join(session);
            let name_of = &server.name;
            self.event(Event::Notice(format!(
                "{name} is open in its Session on {name_of}"
            )));
        } else {
            self.open_folder_on(server, root.to_path_buf())?;
        }
        self.leave_made(Some(made))
    }

    /// Open the folder `root` of a server, which is there and can be listed, in
    /// a new session, and show that. Every call makes one, as for a folder of
    /// this computer.
    pub(super) fn open_folder_there(&mut self, hold: Hold, root: PathBuf) -> Result<(), Error> {
        let server = hold.server().clone();
        self.servers.keep(hold);
        let opened = self.open_folder_on(&server, root);
        if opened.is_err() {
            self.release_servers();
        }
        opened
    }

    fn open_folder_on(&mut self, server: &Server, root: PathBuf) -> Result<(), Error> {
        self.create_and_attach(String::new(), Some(root), Some(server.clone()))?;
        // It has no tab that would keep the connection when the user goes to
        // another session before the catalog is read again.
        let row = self.session_row().ok_or(Error::InvalidRange)?;
        self.servers.in_catalog.push((row.id, server.clone()));
        // With its number, when there are several of one name.
        let name = row.name;
        let name = name.unwrap_or_default();
        self.event(Event::Notice(format!(
            "Opened {name} in a new Session on {}",
            server.name
        )));
        Ok(())
    }

    /// Whether a file of `server` comes into the session on screen. That is
    /// connected by it, as the user wants to use it.
    fn goes_here(&mut self, server: &Server) -> bool {
        let here = self.session_server();
        let is_here = here.is_some_and(|here| here.has_same_login(server));
        if is_here && let Some(session) = self.session_scope() {
            self.servers.join(session);
        }
        is_here
    }

    /// The tab for the file `path` of a server, which leads to `leads_to`. It
    /// comes into the session that was `made` for it, or that this makes when
    /// the one on screen is not on the server.
    fn open_on(
        &mut self,
        server: &Server,
        path: &Path,
        leads_to: &Path,
        made: &mut Option<Made>,
    ) -> Result<TabId, Error> {
        if made.is_none() && !self.goes_here(server) {
            let before = self.session_scope();
            self.create_and_attach(String::new(), None, Some(server.clone()))?;
            *made = self.session_scope().map(|session| Made { session, before });
        }
        let scope = made.map_or_else(|| self.session_scope(), |made| Some(made.session));
        let mut tabs = self.tabs.iter().filter(|tab| tab.scope == scope);
        let is_it = |tab: &&Tab| {
            self.file_of(tab).is_some_and(|open| {
                same_path(open, path) || same_path(open, leads_to) || {
                    let info = self.state_of(tab).and_then(|state| state.info.as_ref());
                    let known = info.and_then(|info| info.file_observation.as_ref());
                    known.is_some_and(|known| same_path(known.leads_to(), leads_to))
                }
            })
        };
        if let Some(open) = tabs.find(is_it).map(|tab| tab.id) {
            self.retry_shared_open(open);
            return Ok(open);
        }
        let next = self.next_tab;
        self.add_named_in_scope(path, false, scope, Some(Arc::new(server.clone())))?;
        let tab = TabId(self.next_tab);
        debug_assert_eq!(self.next_tab, next + 1, "one new tab");
        self.servers.new.push(NewTab { tab, made: *made });
        if let Some(state) = self.state_mut(tab) {
            let name = session::path_label(path);
            state.loaded_message = Some(match made {
                Some(_) => format!("Opened {name} in a new Session on {}", server.name),
                None => format!("Opened {name} from {}", server.name),
            });
        }
        Ok(tab)
    }

    fn server_open_error(&self, server: &Server, path: &Path, error: &Error) {
        self.event(Event::OpenFailed(server_error_message(server, path, error)));
    }

    /// Open a file of this computer from a session on a server: in a new
    /// session, as the one on screen has files of its server only.
    pub(super) fn open_in_local_session(&mut self, path: &Path) -> Result<(), Error> {
        let path = session::absolute(&self.launch_directory, path);
        // No session is made for a file that is not there.
        if let Err(error) = document::open_regular(&path) {
            self.open_error(&path, &error);
            return Ok(());
        }
        let before = self.session_scope();
        self.create_and_attach(String::new(), None, None)?;
        let made = self.session_scope().map(|session| Made { session, before });
        self.add_named(&path, false)?;
        let tab = TabId(self.next_tab);
        self.servers.new.push(NewTab { tab, made });
        if let Some(state) = self.state_mut(tab) {
            let name = session::path_label(&path);
            state.loaded_message = Some(format!("Opened {name} in a new Session on this computer"));
        }
        self.switch_tab(tab)
    }

    /// Follow a file of this computer: like one that opens, in a new session
    /// when the one on screen is on a server.
    pub(super) fn follow(&mut self, path: &Path) -> Result<(), Error> {
        let source = crate::stream::Source::Follow(session::absolute(&self.launch_directory, path));
        if self.session_server().is_none() {
            return self.add_stream(source, true);
        }
        let before = self.session_scope();
        self.create_and_attach(String::new(), None, None)?;
        let made = self.session_scope().map(|session| Made { session, before });
        self.follow_in(source, made)
    }

    /// Follow the file `path` of a server: in the session on screen when that is
    /// on the same server, and otherwise in a new one.
    pub(super) fn follow_there(&mut self, hold: Hold, path: &Path) -> Result<(), Error> {
        let server = hold.server().clone();
        self.servers.keep(hold.clone());
        let source = crate::stream::Source::FollowOnServer(hold, path.to_owned());
        if self.goes_here(&server) {
            return self.follow_in(source, None);
        }
        let before = self.session_scope();
        if let Err(error) = self.create_and_attach(String::new(), None, Some(server.clone())) {
            self.release_servers();
            return Err(error);
        }
        let made = self.session_scope().map(|session| Made { session, before });
        self.follow_in(source, made)
    }

    /// Follow a file in the session on screen, which was `made` for it, or was
    /// there. It goes away again when the file can not be followed.
    fn follow_in(
        &mut self,
        source: crate::stream::Source,
        made: Option<Made>,
    ) -> Result<(), Error> {
        if let Err(error) = self.add_stream(source, true) {
            self.leave_made(made)?;
            self.release_servers();
            return Err(error);
        }
        let tab = TabId(self.next_tab);
        self.servers.new.push(NewTab { tab, made });
        Ok(())
    }

    /// Follow the file of a launch in the session that was `made` for it, which
    /// need not be on screen any more.
    fn follow_found(&mut self, hold: &Hold, path: &Path, made: Made) -> Result<TabId, Error> {
        let source = crate::stream::Source::FollowOnServer(hold.clone(), path.to_owned());
        let server = Arc::new(hold.server().clone());
        let tab = self.add_stream_in(source, Some(made.session), Some(server))?;
        let made = Some(made);
        self.servers.new.push(NewTab { tab, made });
        Ok(tab)
    }

    /// Go back from a session that was made for files of which none opened, and
    /// close it. One that has got something else in the meantime stays.
    fn leave_made(&mut self, made: Option<Made>) -> Result<(), Error> {
        let Some(Made { session, before }) = made else {
            return Ok(());
        };
        if self.tabs.iter().any(|tab| tab.scope == Some(session)) {
            return Ok(());
        }
        if self.session_scope() == Some(session)
            && (before.is_none() || self.attach_session(before).is_err())
        {
            self.attach_session(None)?;
        }
        self.discard_created(session);
        Ok(())
    }

    /// Look after the tabs that the user has just opened.
    fn poll_new_tabs(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        for new in std::mem::take(&mut self.servers.new) {
            match self.state(new.tab) {
                // It was closed before it had loaded.
                None => {
                    self.leave_made(new.made)?;
                    changed = true;
                }
                Some(state) if state.screen.document.is_some() => {}
                // It has been there for a while, and stays for the user.
                Some(_) if self.is_unconnected(new.tab).is_some() => {}
                Some(_) => self.servers.new.push(new),
            }
        }
        Ok(changed)
    }

    /// The file of tab `id` did not open. A tab that the user has just opened
    /// goes away with a message, which this returns true for. A tab that was
    /// there before stays, and so does one that only lost the connection.
    pub(super) fn give_up_new(&mut self, id: TabId, error: &Error) -> Result<bool, Error> {
        let place = self.servers.new.iter().position(|new| new.tab == id);
        let Some(place) = place else {
            return Ok(false);
        };
        let new = self.servers.new.remove(place);
        let path = self.state(id).and_then(|state| state.screen.path.clone());
        let path = path.unwrap_or_default();
        let server = self.file_server(id);
        self.retire_shared_tab(id)?;
        self.remove_tab(id)?;
        match server {
            _ if matches!(error, Error::Cancelled) => {}
            Some(server) => self.server_open_error(&server, &path, error),
            None => self.open_error(&path, error),
        }
        self.leave_made(new.made)?;
        self.release_servers();
        Ok(true)
    }

    /// Have the file of tab `id` read from its server, unless it is on its way.
    fn request_download(&mut self, id: TabId) {
        let file = self
            .tabs
            .with_id(id)
            .and_then(|tab| self.file_on_server(tab));
        let Some((server, path)) = file.map(|(server, path)| (server.clone(), path.to_owned()))
        else {
            return;
        };
        // Its row can have another path since.
        let downloads = &mut self.servers.downloads;
        downloads.retain(|download| download.tab != id || same_path(&download.path, &path));
        if self.servers.download(id).is_none() {
            self.servers.downloads.push(Download {
                tab: id,
                server,
                path,
                progress: Arc::default(),
                stage: Stage::Waiting,
            });
        }
    }

    /// Whether `tab` can be opened now: its file is on this computer, or has
    /// come from its server.
    pub(super) fn is_here(&self, tab: &Tab) -> bool {
        let Some((_, path)) = self.file_on_server(tab) else {
            return true;
        };
        let download = self.servers.download(tab.id);
        download.is_some_and(|download| {
            matches!(download.stage, Stage::Here(_)) && same_path(&download.path, path)
        })
    }

    /// The file that was read for tab `id`.
    pub(super) fn take_download(&mut self, id: TabId) -> Option<Box<There>> {
        let downloads = &mut self.servers.downloads;
        let place = downloads.iter().position(|download| download.tab == id)?;
        match downloads.remove(place).stage {
            Stage::Here(there) => Some(there),
            _ => None,
        }
    }

    /// Nobody needs the file of tab `id` any more.
    pub(super) fn cancel_download(&mut self, id: TabId) {
        self.servers.downloads.retain(|download| download.tab != id);
    }

    fn poll_downloads(&mut self) -> Result<bool, Error> {
        // The tabs that need a file, the one on screen first.
        let wanted = self.wanted_files();
        self.servers
            .downloads
            .retain(|download| wanted.contains(&download.tab));
        for id in &wanted {
            self.request_download(*id);
        }
        let mut changed = false;
        for id in wanted {
            changed |= self.poll_download(id)?;
        }
        Ok(changed)
    }

    fn poll_download(&mut self, id: TabId) -> Result<bool, Error> {
        // Kept edits come back whatever the server has.
        let is_kept = self.awaits_kept(id);
        let servers = &mut self.servers;
        let mut downloads = servers.downloads.iter();
        let Some(place) = downloads.position(|download| download.tab == id) else {
            return Ok(false);
        };
        let server = servers.downloads[place].server.clone();
        let state = servers.state(&server);
        let running = servers.downloads.iter().filter(|other| {
            matches!(other.stage, Stage::Running(_)) && other.server.is_same(&server)
        });
        let is_free = running.count() < DOWNLOADS;
        let download = &mut servers.downloads[place];
        let name = session::path_label(&download.path);
        let mut failed = None;
        let mut said = None;
        match &mut download.stage {
            Stage::Here(_) => return Ok(false),
            Stage::Waiting => match state {
                State::LoggedIn(files, _) if is_free => {
                    let folder = self.service.working_directory();
                    let folder = folder.ok_or(Error::CorruptStorage)?.to_owned();
                    let headroom = self.service.disk_reserve();
                    let path = download.path.clone();
                    let progress = download.progress.clone();
                    download.stage = Stage::Running(Task::start(move |cancel| {
                        let tell = |done, total| {
                            progress.total.store(total, Ordering::Release);
                            progress.done.store(done, Ordering::Release);
                        };
                        document::fetch(&files, &path, &folder, headroom, cancel, tell)
                            .map(Box::new)
                    })?);
                    said = Some(format!("Opening {name} from {}…", server.name));
                }
                State::LoggedIn(..) => {}
                State::LoggingIn => said = Some(format!("Connecting to {}…", server.name)),
                State::Away(away) => said = Some(away.waits(&server.name)),
                State::Down(down) => failed = Some((Error::Server(down.line(&server.name)), true)),
                State::New => failed = Some((Error::Server(not_connected(&server)), true)),
            },
            Stage::Running(task) => match task.result() {
                None => {
                    let total = download.progress.total.load(Ordering::Acquire);
                    if total != 0 {
                        let done = download.progress.done.load(Ordering::Acquire);
                        let amount = amount(done, total);
                        said = Some(format!("Opening {name} from {}… {amount}", server.name));
                    }
                }
                Some(Ok(fetched)) => {
                    download.stage = Stage::Here(Box::new(There::File(fetched)));
                    return Ok(true);
                }
                // It begins again when the server is back.
                Some(Err(Error::Disconnected)) => {
                    download.stage = Stage::Waiting;
                    download.progress = Arc::default();
                    return Ok(true);
                }
                Some(Err(error)) if is_kept => match There::of(Err(error)) {
                    Ok(there) => {
                        download.stage = Stage::Here(Box::new(there));
                        return Ok(true);
                    }
                    Err(error) => failed = Some((error, false)),
                },
                Some(Err(error)) => failed = Some((error, false)),
            },
        }
        if let Some((error, is_unconnected)) = failed {
            self.cancel_download(id);
            self.download_failed(id, &error, is_unconnected)?;
            return Ok(true);
        }
        let Some(said) = said else {
            return Ok(false);
        };
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        let is_new = state.screen.message != said;
        if is_new {
            state.screen.report_routine(said);
        }
        Ok(is_new)
    }

    /// No file came for tab `id`, for this reason: there is no connection, or
    /// something about the file.
    fn download_failed(
        &mut self,
        id: TabId,
        error: &Error,
        is_unconnected: bool,
    ) -> Result<(), Error> {
        if self.give_up_new(id, error)? {
            return Ok(());
        }
        let state = self.state_mut(id).ok_or(Error::Closed)?;
        if let Some(reopen) = state.reopen.take() {
            self.reopen_failed(id, &reopen, error);
            return Ok(());
        }
        let has_text = self
            .state(id)
            .is_some_and(|state| state.screen.document.is_some());
        if is_unconnected && !has_text {
            // It can be loaded once the server is there again.
            self.unload(id);
            if let Some(state) = self.state_mut(id) {
                state.screen.message = error.to_string();
            }
        } else {
            self.shared_open_failed(id, error);
        }
        Ok(())
    }
}

impl Servers {
    /// Stop everything that runs. The connections end with their holds.
    pub(super) fn shutdown(self) {
        let looks = self.looks.into_iter().filter_map(|look| look.task);
        looks.for_each(Task::stop);
        Self::stop_entries(self.entries);
        self.removals.into_iter().for_each(removals::Removal::stop);
        for download in self.downloads {
            if let Stage::Running(task) = download.stage {
                task.stop();
            }
        }
    }
}

/// What `path` is on a server. A folder is refused with `no_folder`, if that
/// says something.
fn find(
    files: &Files,
    path: &Path,
    no_folder: Option<&str>,
    cancel: &Cancellation,
) -> Result<Found, Error> {
    let stop: files::Stop = &|| cancel.is_cancelled();
    let leads_to = files.resolve(path, stop)?;
    let found = files.look_through(&leads_to, stop)?;
    if found.is_file() {
        return Ok(Found::File(leads_to));
    }
    if !found.is_folder() {
        return Err(Error::UnsupportedType);
    }
    if let Some(reason) = no_folder {
        return Err(Error::Server(reason.into()));
    }
    let root = if path == Path::new(HOME) {
        leads_to
    } else {
        folder::normalize_root(path, Path::new("/"))
    };
    // Without a `link/..` the path can name something else.
    if !files.look_through(&root, stop)?.is_folder() {
        return Err(Error::Server("not a folder".into()));
    }
    files.list(&root, &mut |_| false, stop)?;
    Ok(Found::Folder(root))
}

/// `Open NAME on SERVER: REASON`
pub(super) fn server_error_message(
    server: &Server,
    path: &Path,
    error: &dyn std::fmt::Display,
) -> String {
    format!(
        "Open {} on {}: {error}",
        session::path_label(path),
        server.name
    )
}

#[cfg(test)]
pub(super) mod tests;
