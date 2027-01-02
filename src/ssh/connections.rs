//! The connections of this Instance: one for each server, whoever uses it. A
//! target of the settings and another name that is spelled like it are two.
//!
//! The dialogs and the editor both need servers. What one of them logged in to
//! is there for the other. Who wants a server takes a [`Hold`] of it. The first
//! thing that needs the connection logs in with [`Hold::login`], and the
//! connection ends with the last hold.
//!
//! A connection that drops comes back by itself where that is possible. ede
//! tries again at the times of a [`Schedule`], and asks the user nothing in
//! doing so. What it cannot do alone waits for [`Hold::reconnect`]. [`Away`]
//! says how that stands. A server that was never reached is another matter: the
//! user hears of that at once and nothing is tried again.
//!
//! Nothing here waits. Any thread can take in what the connections report, with
//! [`Connections::poll`], and all of them see the result. That also begins the
//! tries, so somebody has to do it many times a second. The questions of `ssh`
//! and what the user is told are for the one thread that shows dialogs, which
//! takes them with [`Connections::news`].

use super::{
    Ssh,
    address::{self, Kind, Server},
    connect::{Connection, Event, Login, Question},
    files::{Files, Stop},
    options::{self, Config},
    outcome::{ChangedKey, Outcome, clean},
    schedule::{Cause, Schedule},
    secret::Owner,
    sleep::Watch,
};
use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// How often a waiting thread looks again.
const TICK: Duration = Duration::from_millis(5);

/// The usual port of ssh, which no text names.
const PORT: &str = "22";

/// All connections. Clones share them.
#[derive(Clone)]
pub(crate) struct Connections(Arc<Shared>);

struct Shared {
    ssh: Ssh,
    table: Mutex<Table>,
    /// Counts what changed.
    changes: AtomicU64,
    clock: Clock,
}

#[derive(Default)]
struct Table {
    /// The settings that a login uses. Nothing until ede has tried to read them.
    config: Option<Result<Config, Unread>>,
    entries: Vec<Entry>,
    news: VecDeque<News>,
    watch: Watch,
    /// How often a dialog has asked for a login.
    asked: u64,
}

struct Entry {
    server: Server,
    held: Weak<Held>,
    stage: Stage,
    /// The connection was lost. This stays until another one holds.
    loss: Option<Loss>,
    /// What there was before a login that only a dialog waits for, and which of
    /// those that asked for one it is.
    before: Option<(u64, Stage)>,
    /// Nobody else tells how the login that goes on ends.
    is_told: bool,
    /// How the last login ended, if it did not succeed. Nothing once another one
    /// has begun.
    failure: Option<Arc<Down>>,
}

enum Stage {
    /// Nobody needed it yet.
    New,
    /// The login begins when the settings were read.
    Waiting,
    LoggingIn {
        connection: Connection,
        by_user: bool,
    },
    LoggedIn(Connection, Account),
    /// The first login did not succeed.
    Down(Arc<Down>),
    /// The connection was lost, and no login goes on.
    Lost(Rest),
}

/// What happens next with a connection that was lost.
enum Rest {
    /// The next try, in its time.
    Try,
    Paused,
    NeedsUser(Arc<str>),
    Disconnected,
}

/// A connection that was lost.
struct Loss {
    schedule: Schedule,
    since: Instant,
    /// How long the computer slept since then. [`Instant`] does not count that.
    slept: Duration,
    /// The user ended it.
    is_wanted: bool,
}

impl Loss {
    fn new(now: Instant, is_wanted: bool) -> Self {
        Self {
            schedule: Schedule::new(now),
            since: now,
            slept: Duration::ZERO,
            is_wanted,
        }
    }

    fn lasts(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since) + self.slept
    }
}

/// The time of this computer. A test can stop it, and move it on itself.
#[derive(Default)]
struct Clock {
    #[cfg(test)]
    stopped: Mutex<Option<(Instant, SystemTime)>>,
}

impl Clock {
    fn now(&self) -> (Instant, SystemTime) {
        #[cfg(test)]
        if let Some(stopped) = *self.stopped.lock().unwrap() {
            return stopped;
        }
        (Instant::now(), SystemTime::now())
    }
}

/// Something for the user.
#[derive(Debug)]
pub(crate) enum News {
    /// A dialog asks this.
    Asked(Question),
    /// A login that the user wanted ended because the server's key changed. A
    /// dialog tells it.
    KeyChanged { name: String, changed: ChangedKey },
    /// A line about a connection that was lost.
    Told(String),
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

/// Why ede does not know the settings of the user, and with them the SSH targets.
/// Any name could be that of a target then, while `ssh` takes it for another computer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unread {
    /// `config.toml` can not be read, or has an error.
    Error,
    /// The user did not wait for it.
    Skipped,
}

impl Unread {
    fn reason(self) -> &'static str {
        match self {
            Self::Error => "config.toml has an error",
            Self::Skipped => "config.toml was not read",
        }
    }
}

/// Why there is no connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Down {
    /// ede does not know what the name means.
    Unread(Unread),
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
            Self::Unread(unread) => {
                let advice = match unread {
                    Unread::Error => "Correct it and choose Reload in Settings.",
                    Unread::Skipped => "Choose Reload in Settings.",
                };
                let reason = unread.reason();
                vec![format!(
                    "{reason}, so ede does not know its SSH targets. {advice}"
                )]
            }
            Self::Gone => vec![format!(
                "{name} is no longer a target in Settings > SSH. Add it again to connect, or \
                 close this Session."
            )],
            Self::Failed(outcome) => outcome.lines(name),
            Self::Lost(reason) => vec![format!("Connection to {name} lost: {reason}")],
        }
    }

    /// Whether `ssh` refused the server for its key. A dialog explains that to
    /// whoever wanted to log in.
    pub(crate) fn is_changed_key(&self) -> bool {
        matches!(self, Self::Failed(Outcome::ChangedKey(_)))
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
    Away(Away),
}

/// How a server stands that ede was connected to, and is not any more.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Away {
    /// ede tries to reach it, now or in a while.
    Reconnecting {
        /// How long ago the connection was lost.
        lost: Duration,
        /// How long it is until the next try. Nothing while one goes on.
        next: Option<Duration>,
    },
    /// ede has stopped trying.
    Paused,
    /// The login needs the user, for this reason.
    NeedsUser(Arc<str>),
    /// The user wanted it.
    Disconnected,
}

impl Away {
    /// What stands behind the name of a session.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Self::Reconnecting { .. } => "reconnecting",
            Self::Paused => "paused",
            Self::NeedsUser(_) => "needs you",
            Self::Disconnected => "disconnected",
        }
    }

    /// What is going on, in a few words.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Reconnecting { lost, next } => {
                let next = next.map_or_else(
                    || "trying now".into(),
                    // The second that has begun counts.
                    |next| format!("next try in {}", span(next + Duration::from_millis(999))),
                );
                format!("lost {} ago · {next}", span(*lost))
            }
            Self::Paused => "no connection for 1 hour".into(),
            Self::NeedsUser(reason) => reason.to_string(),
            Self::Disconnected => "disconnected by you".into(),
        }
    }

    /// What stands where something of the server will be.
    pub(crate) fn waits(&self, name: &str) -> String {
        if self.rests() {
            format!("Waiting for {name}. Use Reconnect.")
        } else {
            format!("Waiting for {name}…")
        }
    }

    /// What it says of a save of the file `file`.
    pub(crate) fn holds_up(&self, file: &str, name: &str) -> String {
        let user = if self.rests() { ". Use Reconnect." } else { "" };
        format!("Save of {file} waits for {name}{user}")
    }

    /// Whether nothing goes on until the user wants it.
    pub(crate) fn rests(&self) -> bool {
        !matches!(self, Self::Reconnecting { .. })
    }
}

/// A time in seconds, or in minutes when it is longer than one.
fn span(time: Duration) -> String {
    match time.as_secs() {
        seconds @ ..60 => format!("{seconds} s"),
        seconds => format!("{} min", seconds / 60),
    }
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

/// A login that a dialog asked for. Dropping this ends it.
#[derive(Debug)]
pub(crate) struct Asked(Hold, u64);

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.give_up(self.1);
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
            clock: Clock::default(),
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
        self.use_settings(Ok(config.clone()));
    }

    /// The settings could not be read. No login begins until they are there.
    pub(crate) fn has_no_settings(&self, unread: Unread) {
        self.use_settings(Err(unread));
    }

    fn use_settings(&self, config: Result<Config, Unread>) {
        let mut table = self.table();
        if table.config.as_ref() == Some(&config) {
            return;
        }
        table.config = Some(config);
        for at in 0..table.entries.len() {
            if matches!(table.entries[at].stage, Stage::Waiting) {
                self.start(&mut table, at, true);
            }
        }
        self.changed();
    }

    /// What a server's name is now: a target, a host of the ssh config, or
    /// neither. `None` until ede has tried to read the settings. Without them no name
    /// is that of a target, and no login begins.
    pub(crate) fn kind(&self, name: &str) -> Option<Kind> {
        let config = self.table().config.clone()?.unwrap_or_default();
        Some(address::kind(name, &config, &self.0.ssh.hosts()))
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
            loss: None,
            before: None,
            is_told: false,
            failure: None,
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

    /// The connection to this server, if somebody uses it.
    pub(crate) fn find(&self, server: &Server) -> Option<Hold> {
        let table = self.table();
        let at = table.place(server)?;
        table.entries[at].held.upgrade().map(Hold)
    }

    /// How a server stands that was connected and is not any more.
    pub(crate) fn away(&self, server: &Server) -> Option<Away> {
        let table = self.table();
        let now = self.0.clock.now().0;
        let at = table.place(server)?;
        table.entries[at].away(now)
    }

    /// Take in what happened, and try again where it is time for that. Whether
    /// there was anything.
    pub(crate) fn poll(&self) -> bool {
        let mut table = self.table();
        let (now, day) = self.0.clock.now();
        let mut any = false;
        let slept = table.watch.look(now, day);
        for at in 0..table.entries.len() {
            if let Some(slept) = slept {
                self.woke(&mut table, at, now, slept);
            }
            let Table { entries, news, .. } = &mut *table;
            any |= entries[at].poll(news, now);
            if entries[at].is_due(now) {
                self.start(&mut table, at, false);
            }
        }
        if any {
            self.changed();
        }
        any
    }

    /// The computer was asleep. Nobody knows whether a connection is still
    /// there, and the network may be back.
    fn woke(&self, table: &mut Table, at: usize, now: Instant, slept: Duration) {
        let entry = &mut table.entries[at];
        if let Some(loss) = &mut entry.loss {
            loss.slept += slept;
        }
        if let Stage::LoggedIn(connection, _) = &entry.stage {
            connection.check();
            // When it is gone, that is a drop of its own.
            entry.loss = None;
        }
        self.restart(table, at, now, Cause::Wake);
    }

    /// The next thing for the user.
    pub(crate) fn news(&self) -> Option<News> {
        self.table().news.pop_front()
    }

    /// Begin a login for this entry.
    fn start(&self, table: &mut Table, at: usize, by_user: bool) {
        let now = self.0.clock.now().0;
        let entry = &mut table.entries[at];
        entry.failure = None;
        if let Some(loss) = &mut entry.loss {
            loss.schedule.begin();
        }
        let started = match &table.config {
            None => {
                entry.stage = Stage::Waiting;
                return self.changed();
            }
            Some(Err(unread)) => Err(Down::Unread(*unread)),
            Some(Ok(config)) => match entry.server.destination(config) {
                None => Err(Down::Gone),
                Some(to) => {
                    let login = Login {
                        owner: to.owner,
                        config: config.clone(),
                        user: to.user,
                        port: to.port,
                        by_user,
                    };
                    self.0.ssh.connect(login).map_err(|error| {
                        let reason = format!("ssh could not be started: {error}");
                        Down::Failed(Outcome::Unavailable(reason))
                    })
                }
            },
        };
        match started {
            Ok(connection) => {
                entry.stage = Stage::LoggingIn {
                    connection,
                    by_user,
                }
            }
            Err(down) => entry.failed(down, by_user, &mut table.news, now),
        }
        self.changed();
    }

    /// Log in for the user, unless that is done or under way. Returns what there
    /// was before if it does.
    fn reconnect(&self, table: &mut Table, at: usize) -> Option<Stage> {
        let now = self.0.clock.now().0;
        let entry = &mut table.entries[at];
        // Whoever comes to a login that goes on needs it too.
        entry.before = None;
        if matches!(
            entry.stage,
            Stage::Waiting | Stage::LoggedIn(..) | Stage::LoggingIn { by_user: true, .. }
        ) {
            return None;
        }
        if let Some(loss) = &mut entry.loss {
            loss.schedule.start_over(now);
        }
        // A try of ede ends with this.
        let before = match std::mem::replace(&mut entry.stage, Stage::New) {
            Stage::LoggingIn { .. } => Stage::Lost(Rest::Try),
            stage => stage,
        };
        self.start(table, at, true);
        Some(before)
    }

    /// Try at once to reach a server that ede is not connected to any more,
    /// unless only the user can go on there.
    fn restart(&self, table: &mut Table, at: usize, now: Instant, cause: Cause) {
        let entry = &mut table.entries[at];
        let is_open = matches!(
            entry.stage,
            Stage::Lost(Rest::Try | Rest::Paused) | Stage::LoggingIn { .. }
        );
        if let Some(loss) = entry.loss.as_mut().filter(|_| is_open)
            && loss.schedule.restart(now, cause)
        {
            self.start(table, at, false);
        }
    }
}

impl Table {
    fn place(&self, server: &Server) -> Option<usize> {
        let mut entries = self.entries.iter();
        entries.position(|entry| entry.server.has_same_login(server))
    }
}

impl Entry {
    fn away(&self, now: Instant) -> Option<Away> {
        let loss = self.loss.as_ref()?;
        Some(match &self.stage {
            Stage::LoggedIn(..) => return None,
            Stage::Lost(Rest::Paused) => Away::Paused,
            Stage::Lost(Rest::NeedsUser(reason)) => Away::NeedsUser(reason.clone()),
            Stage::Lost(Rest::Disconnected) => Away::Disconnected,
            _ => Away::Reconnecting {
                lost: loss.lasts(now),
                next: loss.schedule.wait(now),
            },
        })
    }

    /// Whether it is time for the next try.
    fn is_due(&self, now: Instant) -> bool {
        let wait = self.loss.as_ref().and_then(|loss| loss.schedule.wait(now));
        matches!(self.stage, Stage::Lost(Rest::Try)) && wait == Some(Duration::ZERO)
    }

    fn poll(&mut self, news: &mut VecDeque<News>, now: Instant) -> bool {
        let mut any = false;
        while let Stage::LoggingIn { connection, .. } | Stage::LoggedIn(connection, _) = &self.stage
        {
            let Some(event) = connection.event() else {
                break;
            };
            any = true;
            match event {
                Event::Asked(question) => news.push_back(News::Asked(question)),
                Event::LoggedIn {
                    server,
                    key_changed,
                } => {
                    let account = Account {
                        address: address(&server),
                        key_changed,
                    };
                    self.logged_in(account, news, now);
                }
                Event::Ended(outcome) => self.ended(outcome, news, now),
                Event::Dropped(reason) => match self.stage {
                    Stage::LoggingIn { by_user, .. } => {
                        self.failed(Down::Lost(reason), by_user, news, now);
                    }
                    _ => self.dropped(reason, news, now),
                },
            }
        }
        if matches!(self.stage, Stage::LoggedIn(..))
            && self
                .loss
                .as_ref()
                .is_some_and(|loss| loss.schedule.holds(now))
        {
            self.loss = None;
        }
        any
    }

    fn logged_in(&mut self, account: Account, news: &mut VecDeque<News>, now: Instant) {
        if let Some(loss) = &mut self.loss {
            let name = &self.server.name;
            loss.schedule.connected(now);
            news.push_back(News::Told(if loss.is_wanted {
                format!("Reconnected to {name}")
            } else {
                format!("Reconnected to {name} after {}", span(loss.lasts(now)))
            }));
        } else if self.is_told {
            let text = format!("Connected to {}", self.server.name);
            news.push_back(News::Told(text));
        }
        self.before = None;
        self.is_told = false;
        self.stage = match std::mem::replace(&mut self.stage, Stage::New) {
            Stage::LoggingIn { connection, .. } => Stage::LoggedIn(connection, account),
            stage => stage,
        };
    }

    /// `ssh` has ended, and not because the connection dropped.
    fn ended(&mut self, outcome: Outcome, news: &mut VecDeque<News>, now: Instant) {
        let by_user = match self.stage {
            Stage::LoggingIn { by_user, .. } => by_user,
            // ede ends.
            _ if outcome == Outcome::Cancelled => {
                self.loss = Some(Loss::new(now, true));
                self.stage = Stage::Lost(Rest::Disconnected);
                return;
            }
            // The server does something that ede does not understand. It would
            // do that again after another login.
            _ => {
                self.loss = Some(Loss::new(now, false));
                false
            }
        };
        if by_user && let Outcome::ChangedKey(changed) = &outcome {
            news.push_back(News::KeyChanged {
                name: self.server.name.clone(),
                changed: changed.clone(),
            });
        }
        self.failed(Down::Failed(outcome), by_user, news, now);
    }

    /// The connection is not there any more.
    fn dropped(&mut self, reason: &str, news: &mut VecDeque<News>, now: Instant) {
        let name = &self.server.name;
        news.push_back(News::Told(format!(
            "Connection to {name} lost: {reason}. Reconnecting…"
        )));
        match &mut self.loss {
            // A server that ends every connection at once would be asked every
            // second for ever if the schedule began again.
            Some(loss) if !loss.schedule.holds(now) => {
                loss.schedule.failed(now);
                loss.since = now;
                loss.slept = Duration::ZERO;
                loss.is_wanted = false;
            }
            loss => *loss = Some(Loss::new(now, false)),
        }
        self.go_on(news);
    }

    /// A login did not succeed.
    fn failed(&mut self, down: Down, by_user: bool, news: &mut VecDeque<News>, now: Instant) {
        let is_told = std::mem::take(&mut self.is_told);
        let before = self.before.take();
        self.failure = Some(Arc::new(down.clone()));
        let name = &self.server.name;
        let Some(loss) = &mut self.loss else {
            if is_told {
                news.push_back(News::Told(down.line(name)));
            }
            self.stage = Stage::Down(Arc::new(down));
            return;
        };
        if by_user {
            news.push_back(News::Told(down.line(name)));
        }
        let reason = match &down {
            Down::Unread(unread) => unread.reason().into(),
            Down::Gone => format!("{name} is no longer a target in Settings > SSH"),
            Down::Failed(outcome) if outcome.is_final(by_user) => outcome.need(name),
            Down::Failed(_) | Down::Lost(_) => {
                // The dialog waits on while ede tries again.
                self.before = before;
                loss.schedule.failed(now);
                return self.go_on(news);
            }
        };
        if !by_user {
            news.push_back(News::Told(format!(
                "{name} needs you: {reason}. Use Reconnect."
            )));
        }
        self.stage = Stage::Lost(Rest::NeedsUser(reason.into()));
    }

    /// Wait for the next try, if there is one.
    fn go_on(&mut self, news: &mut VecDeque<News>) {
        let loss = self.loss.as_ref();
        let is_over = loss.is_some_and(|loss| loss.schedule.is_over());
        self.stage = Stage::Lost(if is_over {
            let name = &self.server.name;
            news.push_back(News::Told(format!(
                "No connection to {name} for 1 hour. ede stopped trying; use Reconnect."
            )));
            Rest::Paused
        } else {
            Rest::Try
        });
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
    /// that needs it: questions of `ssh` are shown. A connection that was lost
    /// comes back in its own way.
    pub(crate) fn login(&self) {
        self.with(|connections, table, at| {
            let entry = &mut table.entries[at];
            entry.before = None;
            if matches!(entry.stage, Stage::New | Stage::Down(_)) {
                connections.start(table, at, true);
            }
        });
    }

    /// Something happened that makes it worth trying again now.
    pub(crate) fn restart(&self, cause: Cause) {
        self.with(|connections, table, at| {
            let now = connections.0.clock.now().0;
            connections.restart(table, at, now, cause);
        });
    }

    /// Log in because the user asks for just that. A try of ede that goes on
    /// ends, as this one can show questions.
    pub(crate) fn reconnect(&self) {
        self.with(|connections, table, at| connections.reconnect(table, at));
    }

    /// The same, where nothing on the screen will show how a first login ends.
    /// A line tells it then.
    pub(crate) fn reconnect_and_tell(&self) {
        self.with(|connections, table, at| {
            let entry = &mut table.entries[at];
            if entry.loss.is_none() && !matches!(entry.stage, Stage::LoggedIn(..)) {
                entry.is_told = true;
                let text = format!("Connecting to {}…", entry.server.name);
                table.news.push_back(News::Told(text));
            }
            connections.reconnect(table, at);
        });
    }

    /// The same for a dialog. The login ends with what this returns, unless
    /// somebody else needs it by then.
    pub(crate) fn ask(&self) -> Asked {
        let number = self.with(|connections, table, at| {
            table.asked += 1;
            // This can be the same dialog, whose login goes on.
            let own = table.entries[at].before.take();
            let before = connections.reconnect(table, at);
            let before = own.map(|(_, stage)| stage).or(before);
            let entry = &mut table.entries[at];
            let has_ended = matches!(
                entry.stage,
                Stage::LoggedIn(..) | Stage::Down(_) | Stage::Lost(Rest::NeedsUser(_))
            );
            let before = before.filter(|_| !has_ended);
            entry.before = before.map(|stage| (table.asked, stage));
            table.asked
        });
        Asked(self.clone(), number)
    }

    /// End the login of [`Self::ask`]. All is as it was before.
    fn give_up(&self, number: u64) {
        self.with(|connections, table, at| {
            let now = connections.0.clock.now().0;
            let Table { entries, news, .. } = &mut *table;
            let entry = &mut entries[at];
            let Some((_, before)) = entry.before.take_if(|(asked, _)| *asked == number) else {
                return;
            };
            let is_asked = matches!(
                entry.stage,
                Stage::Waiting | Stage::LoggingIn { by_user: true, .. }
            );
            match (before, &mut entry.loss) {
                (Stage::Lost(Rest::Try | Rest::Paused), Some(loss)) => {
                    // ede can be trying by itself again.
                    if is_asked {
                        loss.schedule.failed(now);
                        entry.go_on(news);
                    }
                }
                (before, _) => entry.stage = before,
            }
            connections.changed();
        });
    }

    /// End the connection because the user wants that, and forget what was
    /// typed for it. Only [`Self::reconnect`] brings it back.
    pub(crate) fn disconnect(&self) {
        self.with(|connections, table, at| {
            let now = connections.0.clock.now().0;
            let entry = &mut table.entries[at];
            if matches!(
                entry.stage,
                Stage::New | Stage::Down(_) | Stage::Lost(Rest::Disconnected)
            ) {
                return;
            }
            let was_there = matches!(entry.stage, Stage::LoggedIn(..));
            entry.before = None;
            entry.is_told = false;
            // This ends `ssh`. A password that it is just about to remember is
            // not remembered any more, or is among those that are wiped.
            entry.stage = Stage::Lost(Rest::Disconnected);
            match &mut entry.loss {
                Some(loss) if !was_there => loss.is_wanted = true,
                loss => *loss = Some(Loss::new(now, true)),
            }
            let server = &entry.server;
            let config = table.config.as_ref();
            let config = config.and_then(|config| config.as_ref().ok());
            let to = config.and_then(|config| server.destination(config));
            let owner = to.map(|to| to.owner).unwrap_or_else(|| Owner {
                name: server.name.clone(),
                is_target: server.kind == Kind::Target,
            });
            connections.0.ssh.vault().forget_owner(&owner);
            let told = format!("Disconnected from {}", server.name);
            table.news.push_back(News::Told(told));
            connections.changed();
        });
    }

    /// End a login that is under way.
    #[cfg(test)]
    pub(crate) fn cancel(&self) {
        self.with(|connections, table, at| {
            let stage = &mut table.entries[at].stage;
            if matches!(stage, Stage::Waiting | Stage::LoggingIn { .. }) {
                *stage = Stage::Down(Arc::new(Down::Failed(Outcome::Cancelled)));
                connections.changed();
            }
        });
    }

    /// How the last login ended that did not succeed.
    pub(crate) fn failure(&self) -> Option<Arc<Down>> {
        self.with(|_, table, at| table.entries[at].failure.clone())
    }

    pub(crate) fn state(&self) -> State {
        self.with(|connections, table, at| {
            let entry = &table.entries[at];
            if let Some(away) = entry.away(connections.0.clock.now().0) {
                return State::Away(away);
            }
            match &entry.stage {
                Stage::New => State::New,
                Stage::Waiting | Stage::LoggingIn { .. } => State::LoggingIn,
                Stage::LoggedIn(connection, account) => {
                    let files = connection.files();
                    if files.are_gone() {
                        // Why is told next.
                        return State::Away(Away::Reconnecting {
                            lost: Duration::ZERO,
                            next: None,
                        });
                    }
                    State::LoggedIn(files, account.clone())
                }
                Stage::Down(down) => State::Down(down.clone()),
                Stage::Lost(_) => unreachable!("a loss is known"),
            }
        })
    }

    /// Wait for the end of a login that goes on, or for a connection that was
    /// lost, for a thread that may wait. `None` when it was stopped, and the
    /// reason when there is no connection.
    pub(crate) fn wait(&self, stop: Stop) -> Result<Option<Files>, String> {
        let name = &self.server().name;
        while !stop() {
            match self.state() {
                State::LoggedIn(files, _) => return Ok(Some(files)),
                State::LoggingIn | State::Away(_) => thread::sleep(TICK),
                State::Down(down) => return Err(down.line(name)),
                State::New => return Err(format!("Not connected to {name}")),
            }
        }
        Ok(None)
    }

    /// The files of the server, while the connection is there.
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
pub(crate) mod tests;
