//! The connections of this Instance: one for each server, whoever uses it. A
//! target of the settings and another name that is spelled like it are two.
//!
//! The dialogs and the editor both need servers. What one of them logged in to
//! is there for the other. Who wants a server takes a [`Hold`] of it. The first
//! thing that needs the connection logs in with [`Hold::login`], and the
//! connection ends with the last hold.
//!
//! Nothing here waits. Any thread can take in what the connections report, with
//! [`Connections::poll`], and all of them see the result. The questions of `ssh`
//! are for the one thread that shows dialogs, which takes them with
//! [`Connections::news`].

use super::{
    Ssh,
    address::{self, Kind, Server},
    connect::{Connection, Event, Login, Question},
    files::{Files, Stop},
    options::{self, Config},
    outcome::{ChangedKey, Outcome, clean},
};
use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

/// How often a waiting thread looks again.
const TICK: Duration = Duration::from_millis(5);

/// The usual port of ssh, which no text names.
const PORT: &str = "22";
/// Why a connection that ede itself ended is not there any more.
const ENDED: &str = "the connection ended";

/// All connections. Clones share them.
#[derive(Clone)]
pub(crate) struct Connections(Arc<Shared>);

struct Shared {
    ssh: Ssh,
    table: Mutex<Table>,
    /// Counts what changed.
    changes: AtomicU64,
}

#[derive(Default)]
struct Table {
    /// The settings that a login uses. Nothing until they were read.
    config: Option<Config>,
    entries: Vec<Entry>,
    news: VecDeque<News>,
}

struct Entry {
    server: Server,
    held: Weak<Held>,
    stage: Stage,
}

enum Stage {
    /// Nobody needed it yet.
    New,
    /// The login begins when the settings were read.
    Waiting,
    LoggingIn(Connection),
    LoggedIn(Connection, Account),
    Down(Arc<Down>),
}

/// Something for the user, in a dialog.
#[derive(Debug)]
pub(crate) enum News {
    Asked(Question),
    /// A login ended because the server's key changed.
    KeyChanged {
        name: String,
        changed: ChangedKey,
    },
}

/// Who ede is on a server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Account {
    /// `USER@HOST[:PORT]`, as `ssh` reports them.
    pub address: String,
    /// The server has another key than the one that `ssh` saved, and the
    /// user's options allow that.
    pub key_changed: bool,
}

/// Why there is no connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Down {
    /// The name was a target of the settings, and is none any more.
    Gone,
    /// The login did not succeed.
    Failed(Outcome),
    /// The connection was there, and ended.
    Lost(&'static str),
}

impl Down {
    /// What the user is told, line by line.
    pub(crate) fn lines(&self, name: &str) -> Vec<String> {
        match self {
            Self::Gone => vec![format!(
                "{name} is no longer a target in Settings > SSH. Add it again to connect, or \
                 close this Session."
            )],
            Self::Failed(outcome) => outcome.lines(name),
            Self::Lost(reason) => vec![format!("Connection to {name} lost: {reason}")],
        }
    }

    /// The same in one line.
    pub(crate) fn line(&self, name: &str) -> String {
        let lines = self.lines(name);
        let lines: Vec<_> = lines.iter().map(|line| line.trim()).collect();
        lines.join(" ")
    }
}

/// How a server stands.
#[derive(Clone)]
pub(crate) enum State {
    /// Nobody needed it yet.
    New,
    LoggingIn,
    LoggedIn(Files, Account),
    Down(Arc<Down>),
}

/// A wish to use a server. Its connection stays as long as somebody has one of
/// these. Nobody lets go of one while the table is locked, as the last one
/// changes the table.
#[derive(Clone)]
pub(crate) struct Hold(Arc<Held>);

struct Held {
    server: Server,
    connections: Connections,
}

impl fmt::Debug for Connections {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Connections")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Hold {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("Hold").field(self.server()).finish()
    }
}

impl PartialEq for Hold {
    fn eq(&self, other: &Self) -> bool {
        self.server().has_same_login(other.server())
    }
}

impl Eq for Hold {}

impl Connections {
    pub(crate) fn new(ssh: Ssh) -> Self {
        Self(Arc::new(Shared {
            ssh,
            table: Mutex::default(),
            changes: AtomicU64::new(0),
        }))
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        let table = &self.0.table;
        table.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    fn changed(&self) {
        self.0.changes.fetch_add(1, Ordering::AcqRel);
    }

    /// Goes up with everything that happens. Who remembers it notices what
    /// another thread took in.
    pub(crate) fn changes(&self) -> u64 {
        self.0.changes.load(Ordering::Acquire)
    }

    /// Use these settings from the next login on. A connection that is there
    /// stays as it is.
    pub(crate) fn configure(&self, config: &Config) {
        let mut table = self.table();
        if table.config.as_ref() == Some(config) {
            return;
        }
        table.config = Some(config.clone());
        for at in 0..table.entries.len() {
            if matches!(table.entries[at].stage, Stage::Waiting) {
                self.start(&mut table, at);
            }
        }
        self.changed();
    }

    /// What a server's name is now: a target, a host of the ssh config, or
    /// neither. `None` until the settings are there.
    pub(crate) fn kind(&self, name: &str) -> Option<Kind> {
        let config = self.config()?;
        Some(address::kind(name, &config, &self.0.ssh.hosts()))
    }

    /// The settings that a login uses, once they were read.
    pub(crate) fn config(&self) -> Option<Config> {
        self.table().config.clone()
    }

    /// Keep the connection to this server from now on. There is none yet when
    /// this is the first hold.
    pub(crate) fn hold(&self, server: &Server) -> Hold {
        let mut table = self.table();
        let mut same = table.entries.iter();
        let same = same.find(|entry| entry.server.has_same_login(server));
        // The last hold can be on its way out. Then its entry is too.
        if let Some(held) = same.and_then(|entry| entry.held.upgrade()) {
            return Hold(held);
        }
        let new = Arc::new(Held {
            server: server.clone(),
            connections: self.clone(),
        });
        table.entries.push(Entry {
            server: server.clone(),
            held: Arc::downgrade(&new),
            stage: Stage::New,
        });
        Hold(new)
    }

    /// Whether ede is logged in to this server although its key had changed.
    pub(crate) fn has_changed_key(&self, server: &Server) -> bool {
        let table = self.table();
        table.entries.iter().any(|entry| {
            let is_changed =
                matches!(&entry.stage, Stage::LoggedIn(_, account) if account.key_changed);
            is_changed && entry.server.has_same_login(server)
        })
    }

    /// Take in what happened. Whether there was anything.
    pub(crate) fn poll(&self) -> bool {
        let mut table = self.table();
        let Table { entries, news, .. } = &mut *table;
        let mut any = false;
        for entry in entries {
            any |= entry.poll(news);
        }
        if any {
            self.changed();
        }
        any
    }

    /// The next thing for a dialog.
    pub(crate) fn news(&self) -> Option<News> {
        self.table().news.pop_front()
    }

    /// Begin a login for this entry.
    fn start(&self, table: &mut Table, at: usize) {
        let entry = &mut table.entries[at];
        entry.stage = match &table.config {
            None => Stage::Waiting,
            Some(config) => match entry.server.destination(config) {
                None => Stage::Down(Arc::new(Down::Gone)),
                Some(to) => self.connect(Login {
                    owner: to.owner,
                    config: config.clone(),
                    user: to.user,
                    port: to.port,
                    by_user: true,
                }),
            },
        };
        self.changed();
    }

    fn connect(&self, login: Login) -> Stage {
        match self.0.ssh.connect(login) {
            Ok(connection) => Stage::LoggingIn(connection),
            Err(error) => {
                let reason = format!("ssh could not be started: {error}");
                Stage::Down(Arc::new(Down::Failed(Outcome::Unavailable(reason))))
            }
        }
    }
}

impl Entry {
    fn poll(&mut self, news: &mut VecDeque<News>) -> bool {
        let mut any = false;
        while let Stage::LoggingIn(connection) | Stage::LoggedIn(connection, _) = &self.stage {
            let Some(event) = connection.event() else {
                break;
            };
            any = true;
            self.stage = match event {
                Event::Asked(question) => {
                    news.push_back(News::Asked(question));
                    continue;
                }
                Event::LoggedIn {
                    server,
                    key_changed,
                } => {
                    let account = Account {
                        address: address(&server),
                        key_changed,
                    };
                    match std::mem::replace(&mut self.stage, Stage::New) {
                        Stage::LoggingIn(connection) => Stage::LoggedIn(connection, account),
                        stage => stage,
                    }
                }
                Event::Ended(outcome) => {
                    if let Outcome::ChangedKey(changed) = &outcome {
                        news.push_back(News::KeyChanged {
                            name: self.server.name.clone(),
                            changed: changed.clone(),
                        });
                    }
                    let was_there = matches!(self.stage, Stage::LoggedIn(..));
                    Stage::Down(Arc::new(match outcome {
                        Outcome::Cancelled if was_there => Down::Lost(ENDED),
                        outcome => Down::Failed(outcome),
                    }))
                }
                Event::Dropped(reason) => Stage::Down(Arc::new(Down::Lost(reason))),
            };
        }
        any
    }
}

/// `USER@HOST[:PORT]` from the three that `ssh` reports.
fn address([user, host, port]: &[String; 3]) -> String {
    let port = Some(port).filter(|port| *port != PORT);
    let port = port.and_then(|port| port.parse().ok());
    clean(&options::address(Some(user), Some(host), port))
}

impl Hold {
    pub(crate) fn server(&self) -> &Server {
        &self.0.server
    }

    fn with<T>(&self, look: impl FnOnce(&Connections, &mut Table, usize) -> T) -> T {
        let connections = &self.0.connections;
        let mut table = connections.table();
        let is_own = |entry: &Entry| std::ptr::eq(entry.held.as_ptr(), Arc::as_ptr(&self.0));
        let at = table.entries.iter().position(is_own);
        let at = at.expect("an entry stays as long as its hold");
        look(connections, &mut table, at)
    }

    /// Log in, unless that is done or under way. The user asked for something
    /// that needs it: questions of `ssh` are shown.
    pub(crate) fn login(&self) {
        self.with(|connections, table, at| {
            if matches!(table.entries[at].stage, Stage::New | Stage::Down(_)) {
                connections.start(table, at);
            }
        });
    }

    /// End a login that is under way.
    #[cfg(test)]
    pub(crate) fn cancel(&self) {
        self.with(|connections, table, at| {
            let stage = &mut table.entries[at].stage;
            if matches!(stage, Stage::Waiting | Stage::LoggingIn(_)) {
                *stage = Stage::Down(Arc::new(Down::Failed(Outcome::Cancelled)));
                connections.changed();
            }
        });
    }

    pub(crate) fn state(&self) -> State {
        self.with(|_, table, at| match &table.entries[at].stage {
            Stage::New => State::New,
            Stage::Waiting | Stage::LoggingIn(_) => State::LoggingIn,
            Stage::LoggedIn(connection, account) => {
                State::LoggedIn(connection.files(), account.clone())
            }
            Stage::Down(down) => State::Down(down.clone()),
        })
    }

    /// Wait for the end of a login that goes on, for a thread that may wait.
    /// `None` when it was stopped, and the reason when there is no connection.
    pub(crate) fn wait(&self, stop: Stop) -> Result<Option<Files>, String> {
        let name = &self.server().name;
        while !stop() {
            match self.state() {
                State::LoggedIn(files, _) => return Ok(Some(files)),
                State::LoggingIn => thread::sleep(TICK),
                State::Down(down) => return Err(down.line(name)),
                State::New => return Err(format!("Not connected to {name}")),
            }
        }
        Ok(None)
    }

    /// The files of the server, while the connection is there.
    #[cfg(test)]
    pub(crate) fn files(&self) -> Option<Files> {
        match self.state() {
            State::LoggedIn(files, _) => Some(files),
            _ => None,
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut table = self.connections.table();
        let is_own = |entry: &Entry| std::ptr::eq(entry.held.as_ptr(), self);
        let at = table.entries.iter().position(is_own);
        // Its connection ends when it is dropped, which waits for nothing.
        let entry = at.map(|at| table.entries.swap_remove(at));
        drop(table);
        drop(entry);
        self.connections.changed();
    }
}

#[cfg(test)]
mod tests {
    //! Two users of one server, as the dialogs and the editor are.

    use super::{
        super::{
            address::Kind,
            ask::Class,
            connect::{
                Reply,
                tests::{PASSWORD, stand_in, target},
            },
            files::tests::Remote,
            test_server::config,
        },
        *,
    };
    use crate::test_support::deadline;
    use std::{thread, time::Duration, time::Instant};

    impl Connections {
        /// Take in what happens until `is_done`.
        #[track_caller]
        pub(crate) fn until<T>(&self, what: &str, mut is_done: impl FnMut() -> Option<T>) -> T {
            let until = deadline();
            loop {
                self.poll();
                if let Some(done) = is_done() {
                    return done;
                }
                assert!(Instant::now() < until, "{what}");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Hold {
        /// Log in and wait for the end of that.
        #[track_caller]
        pub(crate) fn logged_in(&self) -> Files {
            self.login();
            self.0.connections.until("no login", || match self.state() {
                State::LoggedIn(files, _) => Some(files),
                State::Down(down) => panic!("{down:?}"),
                State::New | State::LoggingIn => None,
            })
        }

        #[track_caller]
        pub(crate) fn down(&self) -> Arc<Down> {
            self.0
                .connections
                .until("still there", || match self.state() {
                    State::Down(down) => Some(down),
                    _ => None,
                })
        }
    }

    fn web1() -> Server {
        Server::picked("web1", Kind::Target)
    }

    /// C14: whoever uses a server shares its connection, and the last one ends
    /// it.
    #[test]
    fn a_server_has_one_connection_until_nobody_needs_it() {
        let Some(remote) = Remote::new() else {
            return;
        };
        drop(remote.connection);
        remote.server.wait_until_idle();
        let before = remote.server.logins();
        let known = remote.fixture.home.join("known");
        let connections = Connections::new(remote.ssh);
        connections.configure(&config([remote.server.target("web1", &known)]));
        let (one, other) = (connections.hold(&web1()), connections.hold(&web1()));
        assert!(matches!(one.state(), State::New));
        let files = one.logged_in();
        assert!(files.is_same(&other.logged_in()));
        assert_eq!(remote.server.logins(), before + 1);
        let State::LoggedIn(_, account) = other.state() else {
            panic!("the other does not see it");
        };
        let user = super::super::test_server::user();
        let port = remote.server.port();
        assert_eq!(account.address, format!("{user}@127.0.0.1:{port}"));
        assert!(!account.key_changed);
        drop(one);
        assert!(files.home(&|| false).is_ok());
        drop(other);
        remote.server.wait_until_idle();
        assert!(files.home(&|| false).is_err());
        // The next one starts anew.
        let again = connections.hold(&web1());
        assert!(matches!(again.state(), State::New));
        assert!(!files.is_same(&again.logged_in()));
    }

    /// The same name with another user or port is another server.
    #[test]
    fn what_was_typed_tells_servers_apart() {
        let fixture = stand_in("greet; serve");
        let connections = Connections::new(fixture.ssh());
        connections.configure(&config([target("web1")]));
        let plain = connections.hold(&web1());
        let user = Server {
            user: Some("rt".into()),
            ..web1()
        };
        let port = Server {
            port: Some(22),
            ..web1()
        };
        let others = [connections.hold(&user), connections.hold(&port)];
        let files = plain.logged_in();
        for other in &others {
            assert!(matches!(other.state(), State::New));
            assert!(!other.logged_in().is_same(&files));
        }
    }

    /// C17: a name that was a target reaches nothing once the target is gone,
    /// while the same name as one of a computer does.
    #[test]
    fn a_target_that_is_gone_starts_no_ssh() {
        let fixture = stand_in("touch \"$0.started\"; greet; serve");
        let connections = Connections::new(fixture.ssh());
        connections.configure(&config([target("web2")]));
        let hold = connections.hold(&web1());
        hold.login();
        assert_eq!(
            hold.down().line("web1"),
            "web1 is no longer a target in Settings > SSH. Add it again to connect, or close \
             this Session."
        );
        let started = fixture.root().join("ssh.started");
        assert!(!started.exists());
        // It was added again.
        connections.configure(&config([target("web1")]));
        let files = hold.logged_in();
        // A connection that is there stays.
        connections.configure(&config([]));
        assert!(files.is_same(&hold.files().unwrap()));
        drop(hold);
        std::fs::remove_file(&started).unwrap();
        connections
            .hold(&Server::picked("web1", Kind::Other))
            .logged_in();
        assert!(started.exists());
    }

    /// A target was taken out of the settings, and its name is one of a computer
    /// too. Whoever comes first, only the one who means the computer gets it.
    #[test]
    fn a_target_that_is_gone_takes_no_connection_of_another() {
        let fixture = stand_in("greet; serve");
        let host = Server::picked("web1", Kind::Host);
        for target_first in [true, false] {
            let connections = Connections::new(fixture.ssh());
            connections.configure(&config([]));
            let hold = |server: &Server| {
                let hold = connections.hold(server);
                hold.login();
                hold
            };
            let (gone, there) = if target_first {
                (hold(&web1()), hold(&host))
            } else {
                let there = hold(&host);
                there.logged_in();
                (hold(&web1()), there)
            };
            there.logged_in();
            assert_eq!(*gone.down(), Down::Gone);
            assert!(gone != there);
            // Names that were never a target are one.
            assert!(there == connections.hold(&Server::picked("web1", Kind::Other)));
        }
    }

    #[test]
    fn a_login_waits_for_the_settings() {
        let fixture = stand_in("greet; serve");
        let connections = Connections::new(fixture.ssh());
        let hold = connections.hold(&web1());
        hold.login();
        assert!(!connections.poll());
        assert!(matches!(hold.state(), State::LoggingIn));
        connections.configure(&config([target("web1")]));
        hold.logged_in();
    }

    /// Both threads see everything, and the questions go to the one that asks
    /// for them.
    #[test]
    fn questions_and_ends_arrive() {
        let fixture = stand_in(&format!(
            "ask \"{PASSWORD}\"; [ \"$answer\" = right ] || refuse; greet; read stop; exit 1"
        ));
        let connections = Connections::new(fixture.ssh());
        connections.configure(&config([target("web1")]));
        let hold = connections.hold(&web1());
        for (answer, expected) in [
            (None, Some("Login to web1 cancelled")),
            (
                Some("wrong"),
                Some("web1 refused the login: rt@h: Permission denied (password)."),
            ),
            (Some("right"), None),
        ] {
            let before = connections.changes();
            hold.login();
            let news = connections.until("no question", || connections.news());
            assert!(connections.changes() > before);
            let News::Asked(mut question) = news else {
                panic!("{news:?}");
            };
            assert_eq!(question.class, Class::Password);
            match answer {
                Some(answer) => {
                    let mut field = question.field.take().unwrap();
                    assert!(field.push(answer));
                    question.answer(Reply::Text(field, false));
                }
                None => {
                    hold.cancel();
                    connections.until("still asks", || (!question.is_open()).then_some(()));
                }
            }
            match expected {
                Some(expected) => assert_eq!(hold.down().line("web1"), expected),
                None => {
                    hold.logged_in();
                }
            }
        }
        hold.files().unwrap().cut();
        assert_eq!(
            hold.down().line("web1"),
            "Connection to web1 lost: the connection ended"
        );
        // It is not told twice.
        assert!(!connections.poll());
        assert!(hold.files().is_none());
    }
}
