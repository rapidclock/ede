//! Logging in to a server, and the connection that this gives.
//!
//! One `ssh` carries a connection. Its input and output are the file transfer
//! with the server, and further `ssh` processes share it to run commands (see
//! [`super::command`]). A thread for each connection starts it, reads what it
//! writes, and ends it. Everything that another thread wants from the
//! connection goes through [`Connection`] and [`Question`], which do not wait.

use super::{
    Answer, Ssh,
    ask::{self, Asked, Class, Ticket},
    command::{Commands, Known},
    files::{Counter, Files, Setup, Unfinished},
    folder::{Pipe, Written},
    options::{self, Config},
    outcome::{self, End, KeyPlace, Messages, Notes, Outcome, Way, clean},
    pipe::{self, Wake, Woken, never_wait},
    probe::{self, LIMIT, NO_ANSWER, Version},
    process::{CLOSING, Process},
    secret::{Key, Owner, Secret, Vault},
    sftp::{self, Client, Job, NotUnderstood, Request},
};
use nix::{errno::Errno, poll::PollFlags};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, Read},
    os::fd::{AsFd, BorrowedFd},
    path::PathBuf,
    process::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    thread,
    time::{Duration, Instant},
};

/// How often the thread looks at `ssh` during a login. Afterwards it waits
/// until something happens.
const TICK: Duration = Duration::from_millis(50);
/// How long ede waits for more of the text that a server printed.
const GARBLED: Duration = Duration::from_millis(100);
/// How much of that text is shown.
const GARBLED_CHARS: usize = 60;
/// Why a connection was lost, when `ssh` does not say it.
const ENDED: &str = "the connection ended";
/// The same, when requests for files stay without an answer. `ssh` does not
/// notice that: the server itself can still be there.
const SILENT: &str = "the server stopped answering";
/// The arguments that leave it to ede how long a server can take for its first answer.
/// With `none`, `ssh` would take the limit in its file.
const NO_LIMIT: &[&str] = &["-o", "ConnectTimeout=0"];
/// How many lines are shown above a question.
const LINES_BEFORE: usize = 4;
/// How long [`Ssh::close`] waits for the connections. This is more than
/// ending the commands and then the connection can take.
const CLOSE: Duration = Duration::from_secs(8);

/// What to log in to, and for whom.
#[derive(Clone, Debug)]
pub(crate) struct Login {
    pub owner: Owner,
    /// The targets and options to use.
    pub config: Config,
    /// Another user than the target's, when the user typed one.
    pub user: Option<String>,
    /// Another port than the target's, when the user typed one.
    pub port: Option<u16>,
    /// Whether a command of the user started this. Otherwise no question is
    /// shown: `ssh` gets a remembered answer or none.
    pub by_user: bool,
}

/// A server as the user named it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Destination {
    pub owner: Owner,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl Login {
    pub(crate) fn destination(&self) -> Destination {
        Destination {
            owner: self.owner.clone(),
            user: self.user.clone(),
            port: self.port,
        }
    }
}

/// What happened to a connection.
#[derive(Debug)]
pub(crate) enum Event {
    /// `ssh` asks something.
    Asked(Question),
    /// The login succeeded.
    LoggedIn {
        /// The user, the host name and the port, as `ssh` reports them.
        server: [String; 3],
        /// The server has another key than the one that `ssh` saved, and the
        /// user's options allow that.
        key_changed: bool,
    },
    /// The login did not succeed, the user ended the connection, or the server
    /// sent something that ede does not understand. This is the last event.
    Ended(Outcome),
    /// The connection was lost once `ssh` had logged in, for this reason. This
    /// is the last event.
    Dropped(&'static str),
}

/// A connection to a server, from the start of the login on. Dropping it ends
/// it.
pub(crate) struct Connection {
    shared: Arc<Shared>,
    events: Receiver<Event>,
}

impl Connection {
    /// What happened next, when something did.
    pub(crate) fn event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// The means to run commands on the server.
    pub(crate) fn commands(&self) -> Commands {
        Commands(self.shared.clone())
    }

    /// The files of the server. They can be used from the login on.
    pub(crate) fn files(&self) -> Files {
        Files(self.shared.clone())
    }

    /// End it. The last event tells when that is done.
    pub(crate) fn end(&self) {
        self.shared.end();
    }

    /// The computer was asleep. A server that gives no sign of life now has
    /// lost the connection.
    pub(super) fn check(&self) {
        self.shared.doubted.store(true, Ordering::Release);
        self.shared.wake();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.end();
    }
}

/// What the threads that use a connection share.
pub(crate) struct Shared {
    /// The name that `ssh` is given.
    pub(super) name: String,
    wake: Wake,
    /// The user or ede ends the connection.
    ending: AtomicBool,
    /// Its socket is gone.
    lost: AtomicBool,
    /// Who waits for the server does not believe that an answer comes.
    silent: AtomicBool,
    /// Nobody knows whether the connection is still there.
    doubted: AtomicBool,
    /// How to use the connection, while it is logged in.
    line: Mutex<Option<Line>>,
    /// How many commands run.
    commands: Mutex<usize>,
    /// Wakes those who wait for a command to end.
    command_ended: Condvar,
    /// Whether the login allows commands, as far as that is known.
    pub(super) allowed: Mutex<Option<Known>>,
    /// Whether its `find` and `grep` can pick files, once that is known.
    pub(super) can_pick: OnceLock<bool>,
    /// What others want of the server's files.
    pub(super) files: Counter,
}

/// What another `ssh` needs to use the connection.
struct Line {
    program: OsString,
    version: Version,
    file: PathBuf,
    socket: PathBuf,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|lock| lock.into_inner())
}

impl Shared {
    pub(super) fn end(&self) {
        self.ending.store(true, Ordering::Release);
        self.wake();
    }

    /// The server does not answer. This loses the connection.
    pub(super) fn set_silent(&self) {
        self.silent.store(true, Ordering::Release);
        self.wake();
    }

    pub(super) fn is_silent(&self) -> bool {
        self.silent.load(Ordering::Acquire)
    }

    /// Lose the connection, as when the network is gone.
    #[cfg(test)]
    pub(super) fn lose(&self) {
        self.lost.store(true, Ordering::Release);
        self.wake();
    }

    /// Let the thread of the connection look at what is new.
    pub(super) fn wake(&self) {
        self.wake.wake();
    }

    pub(super) fn is_ending(&self) -> bool {
        self.ending.load(Ordering::Acquire)
    }

    /// The start of a command line that uses the connection. Nothing when the
    /// connection is not there. A missing socket ends it.
    pub(super) fn command(&self) -> Option<Command> {
        let line = lock(&self.line);
        let line = line.as_ref()?;
        if !line.socket.exists() {
            self.lost.store(true, Ordering::Release);
            self.wake();
            return None;
        }
        let mut command = Command::new(&line.program);
        command.arg("-F").arg(&line.file);
        command.args(options::fixed(line.version));
        command.args(control("no", &line.socket));
        // An `ssh` that finds no connection logs in by itself. These two make
        // it stop instead.
        command.args(["-o", "BatchMode=yes", "-o", "ProxyCommand=false"]);
        Some(command)
    }

    /// Look at the number of commands, or change it. Whoever waits for a command is told
    /// only when there are fewer: two that wait would keep each other awake.
    pub(super) fn count_commands<T>(&self, change: impl FnOnce(&mut usize) -> T) -> T {
        let mut commands = lock(&self.commands);
        let before = *commands;
        let result = change(&mut commands);
        if *commands < before {
            self.command_ended.notify_all();
        }
        result
    }

    /// Wait until a command ends, or for `limit`.
    pub(super) fn wait_for_command(&self, limit: Duration) {
        let commands = lock(&self.commands);
        drop(self.command_ended.wait_timeout(commands, limit));
    }
}

/// How long `ssh` itself waits on a silent connection, by these values of
/// `ServerAliveInterval` and `ServerAliveCountMax`. The user can want to survive a
/// long gap, so ede does not give up before `ssh` does. That does so when the time
/// for one more question has come. Without a count it never does, and ede's own limit
/// holds.
fn ssh_waits(alive: [&str; 2]) -> Duration {
    /// By its end `ssh` has ended, and the drop counts as one of the network.
    const MARGIN: u64 = 2;
    match alive.map(|value| value.parse::<u64>().unwrap_or_default()) {
        [0, _] | [_, 0] => Duration::ZERO,
        [interval, count] => {
            let waits = interval.saturating_mul(count.saturating_add(1));
            Duration::from_secs(waits.saturating_add(MARGIN))
        }
    }
}

/// The options that make `ssh` offer or use a shared connection.
fn control(master: &str, socket: &std::path::Path) -> [OsString; 6] {
    let mut path = OsString::from("ControlPath=");
    path.push(socket);
    [
        "-o".into(),
        format!("ControlMaster={master}").into(),
        "-o".into(),
        path,
        "-o".into(),
        "ControlPersist=no".into(),
    ]
}

/// Whether ede can remember the answer to a question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Remember {
    /// The user can choose it.
    Offered,
    /// `ssh` does not check who the server is.
    UnknownServer,
    /// The system does not let ede lock memory.
    NoLockedMemory,
    /// This kind of question is asked every time.
    Never,
}

/// The user's answer to a question.
#[derive(Debug)]
pub(crate) enum Reply {
    /// A typed text, and whether to remember it.
    Text(Secret, bool),
    Yes,
    /// Say no, and let `ssh` go on.
    No,
    /// End the login.
    Cancel,
}

/// A question of `ssh` for the user. Dropping it ends the login.
#[derive(Debug)]
pub(crate) struct Question {
    /// The name of the target.
    pub name: String,
    pub class: Class,
    /// The words of `ssh` or of the server.
    pub text: String,
    /// What was printed since the last question.
    pub before: Vec<String>,
    /// The same passphrase was asked for before, so the last one was wrong.
    pub again: bool,
    pub remember: Remember,
    /// Where the user's answer is typed. It is there for the questions that
    /// have one.
    pub field: Option<Secret>,
    is_open: Arc<AtomicBool>,
    to: Sender<(u64, Reply)>,
    id: u64,
    wake: Wake,
    is_answered: bool,
}

impl Question {
    /// Whether `ssh` still waits for the answer.
    pub(crate) fn is_open(&self) -> bool {
        self.is_open.load(Ordering::Acquire)
    }

    pub(crate) fn answer(mut self, reply: Reply) {
        self.send(reply);
    }

    fn send(&mut self, reply: Reply) {
        self.is_answered = true;
        if self.to.send((self.id, reply)).is_ok() {
            self.wake.wake();
        }
    }
}

#[cfg(test)]
impl Question {
    /// A question that no `ssh` waits for. The answer goes to the receiver, and
    /// the question is open as long as the flag is set.
    pub(crate) fn for_tests(
        vault: &Vault,
        class: Class,
        text: &str,
    ) -> (Self, Receiver<(u64, Reply)>, Arc<AtomicBool>) {
        let has_field = matches!(class, Class::Password | Class::Passphrase | Class::Other);
        let (to, answers) = channel();
        let is_open = Arc::new(AtomicBool::new(true));
        let question = Self {
            name: "web1".into(),
            class,
            text: text.into(),
            before: Vec::new(),
            again: false,
            remember: if class == Class::Password {
                Remember::Offered
            } else {
                Remember::Never
            },
            field: has_field.then(|| vault.secret().expect("a free slot")),
            is_open: is_open.clone(),
            to,
            id: 1,
            wake: Wake::new().expect("a socket").0,
            is_answered: false,
        };
        (question, answers, is_open)
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        if !self.is_answered {
            self.send(Reply::Cancel);
        }
    }
}

impl Ssh {
    /// Log in to a server. Does not wait: what happens comes as events. An
    /// error means that the system has no thread or no socket left.
    pub(crate) fn connect(&self, login: Login) -> io::Result<Connection> {
        let (events, received) = channel();
        let (wake, woken) = Wake::new()?;
        let shared = Arc::new(Shared {
            name: login.owner.name.clone(),
            wake,
            ending: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            doubted: AtomicBool::new(false),
            line: Mutex::new(None),
            commands: Mutex::new(0),
            command_ended: Condvar::new(),
            allowed: Mutex::new(None),
            can_pick: OnceLock::new(),
            files: Counter::new(self.unfinished(&login.destination())),
        });
        // `close` says that ede ends before it looks at this list.
        let mut connections = lock(&self.0.connections);
        connections.push(shared.clone());
        drop(connections);
        if self.0.closed.load(Ordering::Acquire) {
            shared.end();
        }
        let run = Listed {
            ssh: self.clone(),
            shared: shared.clone(),
        };
        thread::Builder::new()
            .name("ede-ssh".into())
            .spawn(move || {
                let last = run.run(&login, &woken, &events);
                // Nothing of the connection is left when its end is told.
                drop(run);
                let _ = events.send(last);
            })?;
        Ok(Connection {
            shared,
            events: received,
        })
    }

    /// The files that ede could not remove from this server.
    fn unfinished(&self, server: &Destination) -> Unfinished {
        let mut unfinished = lock(&self.0.unfinished);
        unfinished.entry(server.clone()).or_default().clone()
    }

    /// End all connections and wait for that.
    pub(super) fn end_connections(&self) {
        for shared in lock(&self.0.connections).iter() {
            shared.end();
        }
        let until = Instant::now() + CLOSE;
        while !lock(&self.0.connections).is_empty() && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// A connection in the list of those that `close` waits for.
struct Listed {
    ssh: Ssh,
    shared: Arc<Shared>,
}

impl Drop for Listed {
    fn drop(&mut self) {
        lock(&self.ssh.0.connections).retain(|other| !Arc::ptr_eq(other, &self.shared));
    }
}

impl Listed {
    /// Log in, and stay until the connection ends. The result is the last
    /// event.
    fn run(&self, login: &Login, woken: &Woken, events: &Sender<Event>) -> Event {
        let mut attempt = match Attempt::start(&self.ssh, &self.shared, login) {
            Ok(attempt) => attempt,
            Err(_) if self.shared.is_ending() => return Event::Ended(Outcome::Cancelled),
            Err(outcome) => return Event::Ended(outcome),
        };
        let received = match attempt.log_in(woken, events) {
            Ok(received) => received,
            Err(outcome) => {
                attempt.process.end(Duration::ZERO, || {});
                return Event::Ended(outcome);
            }
        };
        let last = attempt.stay(woken, received, events);
        self.shared.files.close();
        // Without the line no command starts, and those that run end.
        *lock(&self.shared.line) = None;
        self.shared.ending.store(true, Ordering::Release);
        while self.shared.count_commands(|count| *count) > 0 {
            self.shared.wait_for_command(TICK);
        }
        attempt.leave();
        last
    }
}

/// The question whether a server is still there, after the computer was asleep.
struct Revival {
    answer: Receiver<(u64, sftp::Reply)>,
    /// When something came from the server last. A slow server can have much to
    /// answer before this.
    heard: Instant,
}

impl Revival {
    fn ask(client: &mut Client) -> Self {
        let (to, answer) = channel();
        client.ask(Job {
            request: Request::RealPath(b".".to_vec()),
            tag: 0,
            to,
        });
        Self {
            answer,
            heard: Instant::now(),
        }
    }

    /// Whether the answer is still missing.
    fn is_open(&self) -> bool {
        matches!(self.answer.try_recv(), Err(TryRecvError::Empty))
    }
}

/// One start of `ssh`, and what is known of it.
struct Attempt<'a> {
    shared: &'a Shared,
    login: &'a Login,
    vault: &'a Vault,
    /// How long it can go on without progress.
    patience: Duration,
    /// How long it can take for a first sign of anybody, when the server is behind a
    /// jump host. Otherwise `ssh` looks at that itself.
    reach: Option<Duration>,
    /// How long a server can leave a request for files without any answer.
    silence: Duration,
    /// It is never left sooner than `ssh` leaves a silent connection.
    least_silence: Duration,
    /// How long it can take for a sign of life after a sleep.
    revival: Duration,
    #[cfg(test)]
    reads_late: bool,
    process: Process,
    input: Option<ChildStdin>,
    /// The file transfer. `None` at its end.
    output: Option<ChildStdout>,
    /// What others than `ssh` print. `None` at its end.
    other: Option<ChildStderr>,
    /// What `ssh` itself prints.
    own: Pipe,
    /// The name of that pipe, until `ssh` has opened it.
    own_name: Option<Written>,
    own_messages: Messages,
    other_messages: Messages,
    notes: Notes,
    /// What was printed since the last question.
    recent: VecDeque<String>,
    /// What was the reason, should the connection be lost now. `None` before
    /// the login.
    reason: Option<&'static str>,
    /// The program and its version.
    program: OsString,
    version: Version,
    /// The user, host name and port that `ssh` uses.
    server: [String; 3],
    way: Way,
    place: KeyPlace,
    /// Whether `ssh` has a place for the keys of servers.
    has_known_hosts: bool,
    questions: Receiver<Asked>,
    replies: Receiver<(u64, Reply)>,
    reply_to: Sender<(u64, Reply)>,
    /// Questions that wait for their turn.
    waiting: VecDeque<Asked>,
    open: Option<Open>,
    /// How many questions the user was asked.
    count: u64,
    /// The passphrases that were asked for, and by which process.
    passphrases: Vec<(u32, String)>,
    /// What the remembered answer that was given belongs to.
    given: Option<Key>,
    /// A typed answer to remember when the login succeeds.
    candidate: Option<(Key, Secret)>,
    /// Kept for as long as `ssh` runs: the right to ask, the socket for
    /// commands, and the configuration.
    _ticket: Ticket,
    socket: Written,
    file: Written,
}

/// The question that the user sees.
struct Open {
    asked: Asked,
    id: u64,
    /// What to remember the answer for, when the user was offered that.
    key: Option<Key>,
    _is_open: StillOpen,
}

/// Tells the [`Question`] when its time is over.
struct StillOpen(Arc<AtomicBool>);

impl Drop for StillOpen {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The arguments for what the user typed.
fn typed(login: &Login) -> Vec<String> {
    let user = login
        .user
        .iter()
        .flat_map(|user| ["-l".into(), user.clone()]);
    let port = login.port.iter();
    let port = port.flat_map(|port| ["-p".into(), port.to_string()]);
    user.chain(port).collect()
}

/// The arguments of the `ssh` that logs in, without the name.
fn arguments(
    file: &Written,
    own: &Written,
    socket: &Written,
    version: Version,
    login: &Login,
) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = vec![
        "-F".into(),
        file.path().into(),
        "-E".into(),
        own.path().into(),
    ];
    arguments.extend(options::fixed(version).map(OsString::from));
    arguments.extend(control("yes", socket.path()));
    arguments.extend(typed(login).into_iter().map(OsString::from));
    arguments
}

impl<'a> Attempt<'a> {
    fn start(ssh: &'a Ssh, shared: &'a Shared, login: &'a Login) -> Result<Self, Outcome> {
        let failed = |error: io::Error| Outcome::Unavailable(format!("ssh did not start: {error}"));
        let stop = || shared.is_ending();
        let until = Instant::now() + LIMIT;
        let resolved = ssh
            .resolve(&shared.name, &login.config, &typed(login), until, &stop)
            .map_err(|answer| match answer {
                Answer::Refused(refusal) => match refusal.unresolved() {
                    Some(reason) => Outcome::Unreachable {
                        way: Way::Direct,
                        reason: clean(reason),
                        other: None,
                    },
                    None => Outcome::Options(refusal),
                },
                Answer::Unavailable(reason) => Outcome::Unavailable(reason),
                Answer::Late | Answer::Values(_) => Outcome::Unavailable(NO_ANSWER.into()),
            })?;
        let value = |key: &str| probe::value(&resolved.values, key).unwrap_or_default();
        let sources = ssh.sources();
        let way = Way::from_values(&resolved.values);
        // A jump host has questions of its own, and `ssh` counts the time that the user
        // takes for them as one in which the server does not answer. So ede counts it.
        let asks_on_the_way = login.by_user && way != Way::Direct;
        let limit = value("connecttimeout").parse().ok();
        let limit = limit.filter(|limit| asks_on_the_way && *limit > 0);
        let file = if asks_on_the_way {
            let config = login.config.clone().without_limit();
            let generated = ssh.generate(&config, resolved.place);
            generated.map_err(Outcome::Unavailable)?.file
        } else {
            resolved.file
        };
        let ede = ssh.0.program.as_ref().ok_or_else(|| {
            Outcome::Unavailable("ede could not find its own program, which ssh starts".into())
        })?;
        let folder = &ssh.0.folder;
        let (own_name, own) = folder.pipe().map_err(failed)?;
        let socket = folder.name().map_err(failed)?;
        let mut command = Command::new(&sources.program);
        command
            .args(arguments(
                &file,
                &own_name,
                &socket,
                resolved.version,
                login,
            ))
            .args(if asks_on_the_way { NO_LIMIT } else { &[] })
            .args(["-s", &shared.name, "sftp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (to, questions) = channel();
        let (mut process, ticket) = ssh
            .0
            .desk
            .start(command, ede, folder, to, shared.wake.clone())
            .map_err(failed)?;
        let input = process.child.stdin.take();
        let output = process.child.stdout.take();
        let other = process.child.stderr.take();
        let greeted = input
            .as_ref()
            .map_or(Ok(()), |input| pipe::send(input, &sftp::GREETING, CLOSING));
        // An `ssh` that has already ended says why in its messages.
        drop(greeted);
        for pipe in [
            input.as_ref().map(AsFd::as_fd),
            output.as_ref().map(AsFd::as_fd),
            other.as_ref().map(AsFd::as_fd),
        ] {
            pipe.map_or(Ok(()), never_wait).map_err(failed)?;
        }
        let (reply_to, replies) = channel();
        let known_hosts = value("userknownhostsfile");
        // `ssh` takes this from the account record, like the place of its config.
        let account = sources.user.as_ref();
        let account = account.and_then(|config| config.ancestors().nth(2));
        let alive = ["serveraliveinterval", "serveralivecountmax"].map(value);
        Ok(Self {
            shared,
            login,
            vault: ssh.vault(),
            patience: sources.patience,
            reach: limit.map(Duration::from_secs),
            silence: sources.silence,
            least_silence: ssh_waits(alive),
            revival: sources.revival,
            #[cfg(test)]
            reads_late: sources.reads_late,
            process,
            input,
            output,
            other,
            own,
            own_name: Some(own_name),
            own_messages: Messages::default(),
            other_messages: Messages::default(),
            notes: Notes::default(),
            recent: VecDeque::new(),
            reason: None,
            program: sources.program.clone(),
            version: resolved.version,
            server: ["user", "hostname", "port"].map(|key| value(key).to_owned()),
            way,
            place: KeyPlace::from_values(&resolved.values, account),
            has_known_hosts: known_hosts
                .split_ascii_whitespace()
                .any(|file| !matches!(file, "/dev/null" | "none")),
            questions,
            replies,
            reply_to,
            waiting: VecDeque::new(),
            open: None,
            count: 0,
            passphrases: Vec::new(),
            given: None,
            candidate: None,
            _ticket: ticket,
            socket,
            file,
        })
    }

    /// Wait until the server is ready for file transfer. The result is what it
    /// sent, from its greeting on. An error is why that will not happen; `ssh`
    /// can still run then.
    fn log_in(&mut self, woken: &Woken, events: &Sender<Event>) -> Result<Vec<u8>, Outcome> {
        let mut received = Vec::new();
        let mut progress = Instant::now();
        loop {
            woken.clear();
            if self.shared.is_ending() {
                return Err(Outcome::Cancelled);
            }
            // Asked before reading: what an ended `ssh` wrote is in the pipes.
            let status = self.process.status();
            let notes = self.notes;
            if !self.reads_late() {
                self.read_messages();
            }
            self.read_output(|bytes| received.extend_from_slice(bytes));
            // Text alone is no progress. A server could write it without end.
            let mut went_on = self.notes != notes;
            match sftp::start(&received) {
                sftp::Start::Greeted => {
                    self.logged_in();
                    return Ok(received);
                }
                sftp::Start::Garbled => return Err(self.garbled(received)),
                sftp::Start::Incomplete => {}
            }
            if let Some(status) = status {
                return Err(self.ended(status));
            }
            self.waiting.extend(self.questions.try_iter());
            went_on |= self.take_reply()?;
            if self.open.as_ref().is_some_and(|open| open.asked.is_gone()) {
                self.open = None;
                went_on = true;
            }
            while self.open.is_none()
                && let Some(asked) = self.waiting.pop_front()
            {
                self.consider(asked, events)?;
                went_on = true;
            }
            if went_on || self.open.is_some() {
                progress = Instant::now();
            } else if let Some(reason) = self.waits_in_vain(progress.elapsed()) {
                return Err(self.end(None).given_up(reason));
            }
            let helper = self.open.as_ref().map(|open| open.asked.helper());
            let helper = helper.map(|helper| (helper.as_fd(), PollFlags::POLLIN));
            self.wait(woken, helper, Some(TICK));
        }
    }

    /// Stay logged in until the connection ends, and carry the requests for
    /// files. `received` is what the server has sent. The result is the last
    /// event.
    fn stay(&mut self, woken: &Woken, received: Vec<u8>, events: &Sender<Event>) -> Event {
        let files = &self.shared.files;
        let Ok(mut client) = Client::new(received, self.shared.wake.clone()) else {
            return Event::Ended(Outcome::NotUnderstood);
        };
        let mut setup = Some(Setup::start(files, &mut client));
        let mut revival: Option<Revival> = None;
        loop {
            woken.clear();
            if self.shared.is_ending() {
                return Event::Ended(Outcome::Cancelled);
            }
            let has_ended = self.process.status().is_some();
            self.read_messages();
            let mut taken = Ok(());
            self.read_output(|bytes| {
                if let Some(revival) = &mut revival {
                    revival.heard = Instant::now();
                }
                if taken.is_ok() {
                    taken = client.take(bytes);
                }
            });
            if let Some(doing) = &mut setup
                && taken.is_ok()
            {
                match doing.go_on(&mut client) {
                    Ok(true) => {
                        setup = None;
                        files.open(client.offers());
                        let _ = events.send(Event::LoggedIn {
                            server: self.server.clone(),
                            key_changed: self.notes.key_changed,
                        });
                    }
                    Ok(false) => {}
                    Err(NotUnderstood) => taken = Err(NotUnderstood),
                }
            }
            if taken.is_err() {
                return Event::Ended(Outcome::NotUnderstood);
            }
            if has_ended || self.shared.lost.load(Ordering::Acquire) {
                return Event::Dropped(self.reason.unwrap_or(ENDED));
            }
            // What arrived before the computer slept has been read by now.
            if self.shared.doubted.swap(false, Ordering::AcqRel) {
                revival = Some(Revival::ask(&mut client));
            }
            revival = revival.filter(Revival::is_open);
            client.ask_all(|| files.jobs());
            let waits_to_send = self.send(&mut client);
            let silence = client.left(self.silence, self.least_silence);
            if silence == Some(Duration::ZERO) {
                // Whoever waits for an answer learns why there is none.
                self.shared.silent.store(true, Ordering::Release);
            }
            let revived = revival
                .as_ref()
                .map(|revival| self.revival.saturating_sub(revival.heard.elapsed()));
            let left = silence.into_iter().chain(revived).min();
            if self.shared.is_silent() || left == Some(Duration::ZERO) {
                return Event::Dropped(SILENT);
            }
            // `ssh` closes its output when it ends.
            let limit = if self.output.is_none() || self.input.is_none() {
                Some(TICK)
            } else {
                left
            };
            let input = self.input.as_ref().filter(|_| waits_to_send);
            let input = input.map(|input| (input.as_fd(), PollFlags::POLLOUT));
            self.wait(woken, input, limit);
        }
    }

    /// Send what `ssh` takes now. True when more is left.
    fn send(&mut self, client: &mut Client) -> bool {
        while let Some(input) = &self.input {
            let bytes = client.outgoing();
            if bytes.is_empty() {
                return false;
            }
            match nix::unistd::write(input, bytes) {
                Ok(count) => client.sent(count),
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => return true,
                // `ssh` is about to end, and says why.
                Err(_) => self.input = None,
            }
        }
        false
    }

    /// End `ssh` after the login. No command runs any more.
    fn leave(&mut self) {
        self.input = None;
        let (own, other) = (&mut self.own.reader, &mut self.other);
        let output = &mut self.output;
        self.process.end(CLOSING, || {
            // A full pipe would keep it from ending.
            read(own, |_| {});
            if let Some(pipe) = other {
                read(pipe, |_| {});
            }
            if let Some(pipe) = output {
                read(pipe, |_| {});
            }
        });
    }

    fn reads_late(&self) -> bool {
        #[cfg(test)]
        return self.reads_late && self.count == 0 && self.waiting.is_empty();
        #[cfg(not(test))]
        false
    }

    /// Wait until something arrives or `limit` has passed.
    fn wait(
        &self,
        woken: &Woken,
        another: Option<(BorrowedFd, PollFlags)>,
        limit: Option<Duration>,
    ) {
        let mut pipes = vec![
            (woken.as_fd(), PollFlags::POLLIN),
            (self.own.reader.as_fd(), PollFlags::POLLIN),
        ];
        let others = [
            self.other.as_ref().map(AsFd::as_fd),
            self.output.as_ref().map(AsFd::as_fd),
        ];
        pipes.extend(
            others
                .into_iter()
                .flatten()
                .map(|pipe| (pipe, PollFlags::POLLIN)),
        );
        pipes.extend(another);
        pipe::wait(&pipes, limit);
    }

    /// Read what was printed on both streams.
    fn read_messages(&mut self) {
        let (notes, recent, reason) = (&mut self.notes, &mut self.recent, &mut self.reason);
        let mut each = |line: &str, is_kept: bool| {
            let explanation = outcome::explanation(line);
            if let Some(text) = explanation.or(is_kept.then_some(line)) {
                if recent.len() == LINES_BEFORE {
                    recent.pop_front();
                }
                recent.push_back(outcome::shown(text));
            }
            if is_kept && let Some(reason) = reason {
                *reason = outcome::reason_of_drop(line).unwrap_or(reason);
            }
        };
        let mut arrived = false;
        let own = &mut self.own_messages;
        read(&mut self.own.reader, |bytes| {
            arrived = true;
            own.take(bytes, |line, is_kept| {
                notes.read(line);
                each(line, is_kept);
            });
        });
        if arrived {
            // `ssh` has opened the pipe, and nobody else has to.
            self.own_name = None;
        }
        if let Some(pipe) = &mut self.other {
            let other = &mut self.other_messages;
            if !read(pipe, |bytes| other.take(bytes, &mut each)) {
                self.other = None;
            }
        }
    }

    /// Read what the server sent.
    fn read_output(&mut self, take: impl FnMut(&[u8])) {
        if let Some(pipe) = &mut self.output
            && !read(pipe, take)
        {
            self.output = None;
        }
    }

    fn logged_in(&mut self) {
        // Nothing is asked after the login.
        self.open = None;
        self.waiting.clear();
        if let Some((key, secret)) = self.candidate.take() {
            // The user can end the connection at the same moment, and have
            // what is remembered wiped with it.
            self.vault
                .remember(key, secret, || !self.shared.is_ending());
        }
        self.reason = Some(ENDED);
        *lock(&self.shared.line) = Some(Line {
            program: self.program.clone(),
            version: self.version,
            file: self.file.path().to_owned(),
            socket: self.socket.path().to_owned(),
        });
    }

    /// The server printed text. More of it can be on the way.
    fn garbled(&mut self, mut received: Vec<u8>) -> Outcome {
        let until = Instant::now() + GARBLED;
        while received.len() < GARBLED_CHARS && Instant::now() < until && self.output.is_some() {
            thread::sleep(TICK / 10);
            self.read_output(|bytes| received.extend_from_slice(bytes));
        }
        received.truncate(GARBLED_CHARS);
        let text = clean(&String::from_utf8_lossy(&received).replace('\n', " "));
        Outcome::Garbled(text.trim().to_owned())
    }

    /// Why ede gives up when nothing has gone on for as long as `time`.
    fn waits_in_vain(&self, time: Duration) -> Option<String> {
        // Somebody on the way can wait for the user without a question, for a tap on a
        // phone for example. All that ede knows of it is that there was some text.
        let is_heard = self.notes.answered || self.count > 0 || self.other_messages.has_begun();
        let (limit, what) = match self.reach.filter(|_| !is_heard) {
            Some(reach) => (self.patience.min(reach), "answer"),
            None => (self.patience, "progress"),
        };
        (time >= limit).then(|| format!("No {what} in {} seconds", limit.as_secs()))
    }

    fn end(&self, status: Option<i32>) -> End<'_> {
        End {
            own: &self.own_messages,
            other: &self.other_messages,
            notes: self.notes,
            way: &self.way,
            place: &self.place,
            status,
        }
    }

    /// `ssh` ended before the login was done.
    fn ended(&mut self, status: Option<i32>) -> Outcome {
        // The last line can be without an end.
        let notes = &mut self.notes;
        self.own_messages.end(|line, _| notes.read(line));
        self.other_messages.end(|_, _| {});
        let outcome = self.end(status).outcome();
        if let Some(given) = &self.given
            && matches!(outcome, Outcome::Refused(_) | Outcome::PasswordsOff)
        {
            self.vault.forget(given);
        }
        outcome
    }

    /// Pass the user's answer on to `ssh`. True when there was one.
    fn take_reply(&mut self) -> Result<bool, Outcome> {
        // An answer to a question that is not open any more is dropped, and
        // what was typed is wiped with it.
        let open = self.open.as_ref().map(|open| open.id);
        let reply = self.replies.try_iter().find(|(id, _)| Some(*id) == open);
        let Some((_, reply)) = reply else {
            return Ok(false);
        };
        if matches!(reply, Reply::Cancel) {
            // The question stays until `ssh` was ended. Without an answer
            // `ssh` would try an empty password.
            return Err(Outcome::Cancelled);
        }
        let Some(open) = self.open.take() else {
            return Ok(false);
        };
        let Open { asked, key, .. } = open;
        // A helper that has gone can not take the answer. `ssh` goes on.
        let _ = match reply {
            Reply::Yes => asked.answer("yes"),
            Reply::No | Reply::Cancel => {
                asked.refuse();
                Ok(())
            }
            Reply::Text(secret, remember) => {
                let result = asked.answer_secret(&secret);
                self.candidate = key
                    .filter(|_| remember && self.vault.has_room())
                    .map(|key| (key, secret));
                result
            }
        };
        Ok(true)
    }

    /// Answer a question from memory, or show it to the user.
    fn consider(&mut self, asked: Asked, events: &Sender<Event>) -> Result<(), Outcome> {
        if asked.is_gone() {
            return Ok(());
        }
        // `ssh` writes that it accepted the server before it asks for the
        // password. All of that must be read before the password is given.
        self.read_messages();
        let class = ask::class(asked.prompt, &asked.text);
        let key = self.key(class, &asked);
        let is_known = self.has_known_hosts && !self.notes.unchecked;
        if let Some(key) = &key {
            // The same question again: the last answer was wrong.
            self.candidate = None;
            if self.given.as_ref() == Some(key) {
                self.vault.forget(key);
            }
            let can_give = self.given.is_none() && is_known && !self.notes.accepted;
            if can_give && self.vault.has(key) {
                self.given = Some(key.clone());
                self.vault.recall(key, |text| asked.answer(text));
                return Ok(());
            }
        }
        if !self.login.by_user {
            // Not refused before `ssh` was ended: it would go on without.
            self.waiting.push_front(asked);
            return Err(Outcome::NeedsUser(class));
        }
        let has_field = matches!(class, Class::Password | Class::Passphrase | Class::Other);
        let field = has_field.then(|| self.vault.secret()).flatten();
        if has_field && field.is_none() {
            self.waiting.push_front(asked);
            return Err(Outcome::Unavailable(
                "ede has no memory left for a typed answer".into(),
            ));
        }
        let remember = if key.is_none() {
            Remember::Never
        } else if !is_known {
            Remember::UnknownServer
        } else if !self.vault.can_remember() {
            Remember::NoLockedMemory
        } else {
            Remember::Offered
        };
        let again = class == Class::Passphrase && {
            let passphrase = (asked.from, asked.text.clone());
            let again = self.passphrases.contains(&passphrase);
            self.passphrases.push(passphrase);
            again
        };
        self.count += 1;
        let mut before: Vec<_> = self.recent.drain(..).collect();
        if class == Class::NewServer {
            // Nobody knows who wrote them, and here they could persuade.
            before.clear();
        }
        let is_open = Arc::new(AtomicBool::new(true));
        let question = Question {
            name: self.shared.name.clone(),
            class,
            text: clean(&asked.text),
            before,
            again,
            remember,
            field,
            is_open: is_open.clone(),
            to: self.reply_to.clone(),
            id: self.count,
            wake: self.shared.wake.clone(),
            is_answered: false,
        };
        self.open = Some(Open {
            asked,
            id: self.count,
            key: key.filter(|_| remember == Remember::Offered),
            _is_open: StillOpen(is_open),
        });
        let _ = events.send(Event::Asked(question));
        Ok(())
    }

    /// What the answer to this question would be remembered for. Nothing but a
    /// password that the login's own `ssh` asks for: ede does not see what a
    /// jump host's `ssh` knows of its server.
    fn key(&self, class: Class, asked: &Asked) -> Option<Key> {
        let is_own = asked.from == self.process.child.id();
        (class == Class::Password && is_own).then(|| Key {
            owner: self.login.owner.clone(),
            server: self.server.clone(),
            question: asked.text.clone(),
        })
    }
}

/// Read what is there. False when nothing more will come.
fn read(pipe: &mut impl Read, take: impl FnMut(&[u8])) -> bool {
    pipe::read(pipe, take).unwrap_or(false)
}

#[cfg(test)]
pub(crate) mod tests {
    //! Logins against a real `sshd`, and against a script in the place of
    //! `ssh` for what a server can not be made to do.

    use super::super::{
        command::Allowed,
        options::{Scope, Target},
        outcome::ChangedKey,
        test_server::{self, Server, config, make_key},
        tests::Fixture,
    };
    use super::*;
    use crate::test_support::deadline;
    use std::{fs, io::Write, os::unix::net::UnixStream, path::Path};

    /// The start of a script that stands in for `ssh`. It has these commands:
    ///
    /// - `own LINE` and `other LINE` print on one of the two streams;
    /// - `ask QUESTION` asks, and leaves the answer in `$answer`;
    /// - `ask_below QUESTION` asks from one process further down, as the `ssh`
    ///   of a jump host does;
    /// - `greet` is a login that succeeds. It allows no commands;
    /// - `serve` waits until ede ends the connection.
    const STAND_IN: &str = r#"
for argument; do
    case $argument in ControlPath=*) socket=${argument#*=};; esac
    [ "$argument" = -G ] || continue
    [ ! -e "$0.options" ] || . "$0.options"
    printf 'user rt\nhostname h\nport 22\nuserknownhostsfile /k\n'
    [ ! -e "$0.values" ] || cat "$0.values"
    exit
done
case $* in *' sh') echo Welcome; exit 1;; esac
exec 3>>"$4"
own() { printf '%s\r\n' "$1" >&3; }
other() { printf '%s\r\n' "$1" >&2; }
ask() { "$SSH_ASKPASS" "$1" >"$0.$$"; asked=$?; answer=$(cat "$0.$$"); rm "$0.$$"; return $asked; }
below() { sh -c '"$0" "$1"; exit $?' "$SSH_ASKPASS" "$1"; }
ask_below() { below "$1" >"$0.$$"; answer=$(cat "$0.$$"); rm "$0.$$"; }
serve() { cat >/dev/null; }
greeting() { printf '\0\0\0\5\2\0\0\0\3'; }
greet() { : >"$socket"; greeting; }
refuse() { own 'rt@h: Permission denied (password).'; exit 255; }
"#;
    pub(crate) const PASSWORD: &str = "rt@h's password: ";

    pub(crate) fn stand_in(script: &str) -> Fixture {
        Fixture::script("OpenSSH_9.6", &format!("{STAND_IN}{script}\n"))
    }

    pub(crate) fn login(name: &str, config: Config) -> Login {
        Login {
            owner: Owner {
                name: name.into(),
                is_target: true,
            },
            config,
            user: None,
            port: None,
            by_user: true,
        }
    }

    pub(crate) fn target(name: &str) -> Target {
        Target {
            name: name.into(),
            ..Target::default()
        }
    }

    /// A login with the stand-in, which does not look at the target.
    fn web1() -> Login {
        login("web1", config([target("web1")]))
    }

    /// Where they were not typed, `ssh` finds the user and the port in its
    /// settings.
    #[test]
    fn the_user_and_the_port_are_arguments_only_when_typed() {
        assert!(typed(&web1()).is_empty());
        let login = Login {
            user: Some("rt".into()),
            ..web1()
        };
        assert_eq!(typed(&login), ["-l", "rt"]);
        let login = Login {
            port: Some(22),
            ..login
        };
        assert_eq!(typed(&login), ["-l", "rt", "-p", "22"]);
    }

    pub(crate) fn next(connection: &Connection) -> Event {
        let left = deadline().saturating_duration_since(Instant::now());
        connection.events.recv_timeout(left).expect("an event")
    }

    #[track_caller]
    fn asked(connection: &Connection) -> Question {
        match next(connection) {
            Event::Asked(question) => question,
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    pub(crate) fn logged_in(connection: &Connection) -> bool {
        match next(connection) {
            Event::LoggedIn { key_changed, .. } => key_changed,
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    fn ended(connection: &Connection) -> Outcome {
        match next(connection) {
            Event::Ended(outcome) => outcome,
            other => panic!("{other:?}"),
        }
    }

    fn type_in(mut question: Question, text: &str, remember: bool) {
        let mut field = question.field.take().expect("a field");
        assert!(field.push(text));
        question.answer(Reply::Text(field, remember));
    }

    /// Log in once, answer the password question if there is one, and end the
    /// connection. Tells whether there was one.
    #[track_caller]
    fn log_in_with(ssh: &Ssh, login: Login, password: &str) -> bool {
        let connection = ssh.connect(login).unwrap();
        let mut was_asked = false;
        loop {
            match next(&connection) {
                Event::Asked(question) => {
                    assert_eq!(question.remember, Remember::Offered);
                    assert!(!was_asked);
                    was_asked = true;
                    type_in(question, password, true);
                }
                Event::LoggedIn { .. } => break,
                other => panic!("{other:?}"),
            }
        }
        connection.end();
        assert_eq!(ended(&connection), Outcome::Cancelled);
        was_asked
    }

    #[test]
    fn a_key_logs_in_and_nothing_is_left() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let settings = config([server.target("web1", &known)]);
        let ssh = fixture.ssh();
        let connection = ssh.connect(login("web1", settings)).unwrap();
        match next(&connection) {
            Event::LoggedIn {
                server: [user, ..],
                key_changed,
            } => {
                assert_eq!(user, test_server::user());
                assert!(!key_changed);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(connection.commands().are_allowed(), Some(Allowed::Yes));
        // The configuration, the socket for commands, and that for questions.
        assert_eq!(fixture.left(), 3);
        connection.end();
        assert_eq!(ended(&connection), Outcome::Cancelled);
        assert_eq!(fixture.left(), 1);
        ssh.close();
        assert_eq!(fixture.left(), 0);
        assert_eq!(server.logins(), 1);
    }

    /// Stage 05's check C4 with a connection: what ede needs of `ssh` wins over
    /// the ssh config, also where that asks for a shared connection.
    #[test]
    fn the_ssh_config_does_not_change_a_connection() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let shared = fixture.home.join("shared");
        let text = format!(
            "ControlMaster auto\nControlPath {}\nControlPersist yes\nRemoteCommand false\n\
             RequestTTY force\nLogLevel QUIET\nPermitLocalCommand yes\nLocalCommand touch {}\n",
            shared.display(),
            fixture.home.join("ran").display(),
        );
        fixture.user(&text);
        let settings = config([server.target("web1", &known)]);
        let connection = fixture.ssh().connect(login("web1", settings)).unwrap();
        assert!(!logged_in(&connection));
        assert_eq!(connection.commands().are_allowed(), Some(Allowed::Yes));
        assert_eq!(server.logins(), 1);
        assert!(!shared.exists());
        assert!(!fixture.home.join("ran").exists());
        connection.end();
        assert_eq!(ended(&connection), Outcome::Cancelled);
        server.wait_until_idle();
        let user = fixture.home.join(".ssh/config");
        assert_eq!(fs::read_to_string(user).unwrap(), text);
    }

    #[test]
    fn a_login_for_file_transfer_only_allows_no_commands() {
        let options = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::start(options)) else {
            return;
        };
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let settings = config([server.target("web1", &known)]);
        let connection = fixture.ssh().connect(login("web1", settings)).unwrap();
        assert!(!logged_in(&connection));
        assert_eq!(connection.commands().are_allowed(), Some(Allowed::No));
    }

    fn fingerprint(key: &Path) -> String {
        let mut command = Command::new("ssh-keygen");
        let output = command.arg("-lf").arg(key).output().unwrap();
        let line = String::from_utf8(output.stdout).unwrap();
        let word = line.split(' ').find(|word| word.starts_with("SHA256:"));
        word.unwrap().to_owned()
    }

    #[test]
    fn a_new_server_is_trusted_by_the_user_only() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        let settings = config([server.target("web1", &known)]);
        let ssh = fixture.ssh();
        let start = || ssh.connect(login("web1", settings.clone())).unwrap();

        let connection = start();
        let question = asked(&connection);
        assert_eq!(question.class, Class::NewServer);
        assert_eq!(question.name, "web1");
        assert!(question.text.starts_with("The authenticity of host "));
        // The words around it are not the same in every version of ssh.
        assert!(
            question
                .text
                .contains(&fingerprint(&server.path("host.pub")))
        );
        assert!(question.field.is_none());
        question.answer(Reply::Cancel);
        assert_eq!(ended(&connection), Outcome::Cancelled);
        assert!(!known.exists());

        let connection = start();
        asked(&connection).answer(Reply::Yes);
        assert!(!logged_in(&connection));
        assert!(fs::read_to_string(&known).unwrap().contains(&server.host()));

        let connection = start();
        assert!(!logged_in(&connection));

        let settings = config([server.target("web1", Path::new("/dev/null"))]);
        for _ in 0..2 {
            let connection = ssh.connect(login("web1", settings.clone())).unwrap();
            asked(&connection).answer(Reply::Yes);
            assert!(!logged_in(&connection));
        }
    }

    #[test]
    fn a_passphrase_is_asked_for_every_time() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        let key = server.path("locked");
        make_key(&key, "open sesame");
        fs::copy(server.path("locked.pub"), server.path("accepted")).unwrap();
        fs::write(
            &known,
            format!(
                "[127.0.0.1]:{} {}",
                server.port(),
                fs::read_to_string(server.path("host.pub")).unwrap()
            ),
        )
        .unwrap();
        let with_key = |name: &str| {
            let mut target = server.target(name, &known);
            target
                .options
                .set_first("IdentityFile", Some(&key.display().to_string()))
                .unwrap();
            target
        };
        let mut behind = with_key("web1");
        let direct = config([behind.clone()]);
        let ssh = fixture.ssh();
        for _ in 0..2 {
            let connection = ssh.connect(login("web1", direct.clone())).unwrap();
            let question = asked(&connection);
            assert_eq!(question.class, Class::Passphrase);
            assert_eq!(question.remember, Remember::Never);
            assert!(!question.again);
            type_in(question, "wrong", true);
            let question = asked(&connection);
            assert!(question.again);
            type_in(question, "open sesame", true);
            assert!(!logged_in(&connection));
        }
        assert!(ssh.vault().is_wiped());

        // The jump host's `ssh` asks for the same key, and so does the login's.
        behind
            .options
            .add("ProxyJump", "jump", Scope::Target)
            .unwrap();
        let jump = config([behind, with_key("jump")]);
        let connection = ssh.connect(login("web1", jump)).unwrap();
        for _ in 0..2 {
            let question = asked(&connection);
            assert_eq!(question.class, Class::Passphrase);
            assert!(!question.again, "{:?}", question.before);
            type_in(question, "open sesame", true);
        }
        assert!(!logged_in(&connection));
        drop(connection);

        // `ssh` has all of the longest answer.
        let longest = "x".repeat(super::super::secret::BYTES);
        fs::remove_file(&key).unwrap();
        make_key(&key, &longest);
        fs::copy(server.path("locked.pub"), server.path("accepted")).unwrap();
        let connection = ssh.connect(login("web1", direct.clone())).unwrap();
        type_in(asked(&connection), &longest, true);
        assert!(!logged_in(&connection));
        drop(connection);
        fs::remove_file(&key).unwrap();
        make_key(&key, "open sesame");
        fs::copy(server.path("locked.pub"), server.path("accepted")).unwrap();

        // An agent that has the key.
        let socket = fixture.root().join("agent");
        let mut agent = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let until = deadline();
        // The socket is there a moment before the agent listens on it.
        while UnixStream::connect(&socket).is_err() {
            assert!(Instant::now() < until);
            thread::sleep(TICK / 10);
        }
        let ask = fixture.program("passphrase", "#!/bin/sh\necho open sesame\n");
        let added = Command::new("ssh-add")
            .arg(&key)
            .env("SSH_AUTH_SOCK", &socket)
            .env("SSH_ASKPASS", ask)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(added.success());
        let mut settings = direct;
        settings.targets[0]
            .options
            .set_first("IdentityAgent", Some(&socket.display().to_string()))
            .unwrap();
        let connection = ssh.connect(login("web1", settings)).unwrap();
        assert!(!logged_in(&connection));
        agent.kill().unwrap();
        agent.wait().unwrap();
    }

    #[test]
    fn a_password_is_asked_for_until_it_is_right() {
        let fixture = stand_in(&format!(
            "for try in 1 2 3; do ask \"{PASSWORD}\"\n\
             [ \"$answer\" != right ] || {{ greet; serve; exit; }}\n\
             other 'Permission denied, please try again.'; done; refuse"
        ));
        let ssh = fixture.ssh();
        let connection = ssh.connect(web1()).unwrap();
        let question = asked(&connection);
        assert_eq!(question.class, Class::Password);
        assert_eq!(question.text, PASSWORD);
        assert_eq!(question.remember, Remember::Offered);
        assert_eq!(question.before, [""; 0]);
        type_in(question, "wrong", true);
        let question = asked(&connection);
        assert_eq!(question.before, ["Permission denied, please try again."]);
        type_in(question, "right", false);
        assert!(!logged_in(&connection));
        drop(connection);
        assert!(!ssh.vault().remembers(&web1().owner));

        let connection = ssh.connect(web1()).unwrap();
        let question = asked(&connection);
        assert!(question.is_open());
        drop(question);
        assert_eq!(ended(&connection), Outcome::Cancelled);
        ssh.close();
        assert!(ssh.vault().is_wiped());
    }

    /// Check C4 with a real server, which has to run as root to look at
    /// passwords. `EDE_TEST_ACCOUNT` and `EDE_TEST_PASSWORD` name an account of
    /// this computer that nobody needs.
    #[test]
    #[ignore = "needs root and an account with a password"]
    fn ssh_password_login() {
        let account = std::env::var("EDE_TEST_ACCOUNT").unwrap();
        let password = std::env::var("EDE_TEST_PASSWORD").unwrap();
        let options = "Subsystem sftp internal-sftp\nPasswordAuthentication yes\n";
        let fixture = Fixture::real().unwrap();
        let server = Server::start(options).unwrap();
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let mut web1 = server.target("web1", &known);
        web1.user = Some(account.clone());
        web1.options.set_first("IdentityFile", None).unwrap();
        let ssh = fixture.ssh();
        let start = || {
            let settings = config([web1.clone()]);
            ssh.connect(login("web1", settings)).unwrap()
        };

        let connection = start();
        let question = asked(&connection);
        assert_eq!(question.class, Class::Password);
        assert_eq!(question.text, format!("{account}@127.0.0.1's password: "));
        assert_eq!(question.remember, Remember::Offered);
        type_in(question, "wrong", true);
        let question = asked(&connection);
        assert_eq!(question.before, ["Permission denied, please try again."]);
        type_in(question, &password, true);
        match next(&connection) {
            Event::LoggedIn { server, .. } => assert_eq!(server[0], account),
            other => panic!("{other:?}"),
        }
        assert_eq!(connection.commands().are_allowed(), Some(Allowed::Yes));
        drop(connection);

        assert!(!logged_in(&start()), "it is remembered");
        assert_eq!(server.log().matches("Accepted password").count(), 2);
        ssh.vault().forget_owner(&login("web1", config([])).owner);
        let connection = start();
        drop(asked(&connection));
        assert_eq!(ended(&connection), Outcome::Cancelled);
        assert_eq!(server.log().matches("Accepted password").count(), 2);
    }

    /// `ssh` ends before the question is refused. Otherwise it would go on and
    /// try an empty password. It ends at once: closing its input means nothing
    /// to it before the login.
    #[test]
    fn cancelling_a_question_ends_ssh_first() {
        let fixture = stand_in(&format!(
            "ask \"{PASSWORD}\"; echo went on > \"$0.on\"; sleep 60"
        ));
        // A machine that is busy gets more than one try.
        let mut times = (0..5).map(|_| {
            let connection = fixture.ssh().connect(web1()).unwrap();
            let question = asked(&connection);
            let cancelled = Instant::now();
            question.answer(Reply::Cancel);
            assert_eq!(ended(&connection), Outcome::Cancelled);
            cancelled.elapsed()
        });
        assert!(times.any(|time| time < CLOSING));
        assert!(!fixture.root().join("ssh.on").exists());

        let connection = fixture.ssh().connect(web1()).unwrap();
        let question = asked(&connection);
        connection.end();
        assert_eq!(ended(&connection), Outcome::Cancelled);
        assert!(!question.is_open());
        assert!(!fixture.root().join("ssh.on").exists());
    }

    #[test]
    fn yes_and_no_are_answers_and_a_notice_goes_away() {
        let fixture = stand_in(
            "SSH_ASKPASS_PROMPT=confirm; export SSH_ASKPASS_PROMPT\n\
             ask 'Add key?'; echo \"$asked $answer\" >> \"$0.answers\"\n\
             ask 'Add key?'; echo \"$asked $answer\" >> \"$0.answers\"\n\
             SSH_ASKPASS_PROMPT=none \"$SSH_ASKPASS\" 'Touch the key' & notice=$!\n\
             read -r line <\"$0.go\"; kill $notice; greet; serve",
        );
        let go = fixture.root().join("ssh.go");
        let made = Command::new("mkfifo").arg(&go).status().unwrap();
        assert!(made.success());
        let connection = fixture.ssh().connect(web1()).unwrap();
        for reply in [Reply::Yes, Reply::No] {
            let question = asked(&connection);
            assert_eq!(question.class, Class::Confirm);
            question.answer(reply);
        }
        let notice = asked(&connection);
        assert_eq!(notice.class, Class::Notice);
        assert_eq!(notice.text, "Touch the key");
        assert!(notice.is_open());
        fs::write(go, "go\n").unwrap();
        assert!(!logged_in(&connection));
        assert!(!notice.is_open());
        let answers = fs::read_to_string(fixture.root().join("ssh.answers")).unwrap();
        assert_eq!(answers, "0 yes\n1 \n");
    }

    #[test]
    fn a_remembered_password_is_given_to_its_own_server_only() {
        let fixture = stand_in(&format!(
            "[ ! -e \"$0.question\" ] || {{ ask \"$(cat \"$0.question\")\"; greet; serve; exit; }}\n\
             ask \"{PASSWORD}\"; greet; serve"
        ));
        let ssh = fixture.ssh();
        assert!(log_in_with(&ssh, web1(), "right"));
        assert!(ssh.vault().remembers(&web1().owner));
        assert!(!log_in_with(&ssh, web1(), ""));
        assert!(!log_in_with(&ssh, web1(), ""));

        // Another target with the same server, and a host of the same name.
        assert!(log_in_with(
            &ssh,
            login("web2", config([target("web2")])),
            "x"
        ));
        let mut host = web1();
        host.owner.is_target = false;
        assert!(log_in_with(&ssh, host, "x"));
        for values in ["user other", "hostname other", "port 2222"] {
            // The first value counts, as with the real `ssh -G`.
            let before = "user rt\nhostname h\nport 22\nuserknownhostsfile /k\n";
            let key = values.split_once(' ').unwrap().0;
            let rest: String = before
                .split_inclusive('\n')
                .filter(|line| !line.starts_with(&format!("{key} ")))
                .collect();
            let script = fs::read_to_string(fixture.root().join("ssh")).unwrap();
            let start = script.find("    printf 'user rt").unwrap();
            let end = start + script[start..].find('\n').unwrap() + 1;
            let changed = format!("{}{}", &script[..start], &script[end..]);
            fixture.program("ssh", &changed);
            fs::write(
                fixture.root().join("ssh.values"),
                format!("{values}\n{rest}"),
            )
            .unwrap();
            assert!(log_in_with(&ssh, web1(), "x"), "{values}");
            fixture.program("ssh", &script);
            fs::remove_file(fixture.root().join("ssh.values")).unwrap();
        }
        fs::write(fixture.root().join("ssh.question"), "(rt@h) Password: ").unwrap();
        assert!(log_in_with(&ssh, web1(), "x"));
        fs::remove_file(fixture.root().join("ssh.question")).unwrap();

        assert!(!log_in_with(&ssh, web1(), ""));
        ssh.vault().forget_owner(&web1().owner);
        assert!(log_in_with(&ssh, web1(), "right"));
        ssh.close();
        assert!(ssh.vault().is_wiped());
        let connection = ssh.connect(web1()).unwrap();
        assert_eq!(ended(&connection), Outcome::Cancelled);
    }

    #[test]
    fn a_remembered_password_is_given_once() {
        let fixture = stand_in(&format!(
            "ask \"{PASSWORD}\"; echo \"$answer\" >> \"$0.answers\"\n\
             if [ -e \"$0.twice\" ]; then ask \"{PASSWORD}\"; echo \"$answer\" >> \"$0.answers\"; fi\n\
             [ ! -e \"$0.refuse\" ] || refuse\n\
             greet; serve"
        ));
        let ssh = fixture.ssh();
        let file = |name: &str| fixture.root().join(name);
        assert!(log_in_with(&ssh, web1(), "old"));
        fs::write(file("ssh.twice"), "").unwrap();
        let connection = ssh.connect(web1()).unwrap();
        let question = asked(&connection);
        assert!(!ssh.vault().remembers(&web1().owner), "it was wrong");
        type_in(question, "new", true);
        assert!(!logged_in(&connection));
        drop(connection);
        let answers = fs::read_to_string(file("ssh.answers")).unwrap();
        assert_eq!(answers, "old\nold\nnew\n");

        fs::remove_file(file("ssh.twice")).unwrap();
        assert!(ssh.vault().remembers(&web1().owner));
        fs::write(file("ssh.refuse"), "").unwrap();
        let connection = ssh.connect(web1()).unwrap();
        assert!(matches!(ended(&connection), Outcome::Refused(_)));
        assert!(!ssh.vault().remembers(&web1().owner), "it was refused");
    }

    /// One login gets one answer from memory. Another question in it may come
    /// from a server that only wants to have them all.
    #[test]
    fn a_login_gets_one_remembered_answer() {
        let fixture = stand_in(&format!(
            "if [ -e \"$0.both\" ]; then ask \"{PASSWORD}\"; ask '(rt@h) Password: '; greet; serve; exit; fi\n\
             if [ -e \"$0.other\" ]; then ask '(rt@h) Password: '; greet; serve; exit; fi\n\
             ask \"{PASSWORD}\"; greet; serve"
        ));
        let ssh = fixture.ssh();
        let file = |name: &str| fixture.root().join(name);
        assert!(log_in_with(&ssh, web1(), "one"));
        fs::write(file("ssh.other"), "").unwrap();
        assert!(log_in_with(&ssh, web1(), "other"));
        assert!(!log_in_with(&ssh, web1(), ""), "both are remembered");
        fs::remove_file(file("ssh.other")).unwrap();
        assert!(!log_in_with(&ssh, web1(), ""), "both are remembered");

        fs::write(file("ssh.both"), "").unwrap();
        let connection = ssh.connect(web1()).unwrap();
        let question = asked(&connection);
        assert_eq!(question.text, "(rt@h) Password: ");
        type_in(question, "other", true);
        assert!(!logged_in(&connection));
    }

    /// What is remembered is for a server that `ssh` recognizes. The options can
    /// change after that.
    #[test]
    fn an_unchecked_server_gets_no_remembered_password() {
        let fixture = stand_in(&format!(
            "[ ! -e \"$0.line\" ] || own \"$(cat \"$0.line\")\"\nask \"{PASSWORD}\"; greet; serve"
        ));
        let ssh = fixture.ssh();
        assert!(log_in_with(&ssh, web1(), "right"));
        let script = fs::read_to_string(fixture.root().join("ssh")).unwrap();
        let blind = script.replace("userknownhostsfile /k", "userknownhostsfile /dev/null");
        let line = "debug1: Forcing accepting of host key for loopback/localhost.";
        for has_no_file in [true, false] {
            if has_no_file {
                fixture.program("ssh", &blind);
            } else {
                fixture.program("ssh", &script);
                fs::write(fixture.root().join("ssh.line"), line).unwrap();
            }
            let connection = ssh.connect(web1()).unwrap();
            let question = asked(&connection);
            assert_eq!(question.remember, Remember::UnknownServer);
            type_in(question, "right", true);
            assert!(!logged_in(&connection));
        }
        fs::remove_file(fixture.root().join("ssh.line")).unwrap();
        assert!(!log_in_with(&ssh, web1(), ""), "it is still remembered");
    }

    /// A server whose key `ssh` did not know before gets no remembered
    /// password, also when the messages of `ssh` are read late.
    #[test]
    fn a_server_that_was_just_accepted_gets_no_remembered_password() {
        for line in [
            "Warning: Permanently added 'h' (ED25519) to the list of known hosts.",
            "Failed to add the host to the list of known hosts (/k).",
        ] {
            let mut fixture = stand_in(&format!(
                "[ ! -e \"$0.new\" ] || own \"{line}\"\nask \"{PASSWORD}\"; greet; serve"
            ));
            for reads_late in [false, true] {
                fixture.reads_late = reads_late;
                let ssh = fixture.ssh();
                let new = fixture.root().join("ssh.new");
                assert!(log_in_with(&ssh, web1(), "right"));
                fs::write(&new, "").unwrap();
                assert!(log_in_with(&ssh, web1(), "right"), "{line} {reads_late}");
                let mut automatic = web1();
                automatic.by_user = false;
                let connection = ssh.connect(automatic.clone()).unwrap();
                assert_eq!(ended(&connection), Outcome::NeedsUser(Class::Password));
                fs::remove_file(&new).unwrap();
                assert!(!log_in_with(&ssh, automatic, ""));
            }
        }
    }

    /// C2: what a server explains with its question is above it, also where `ssh` writes
    /// that as a note about progress. Nothing follows from such a line.
    #[test]
    fn what_a_server_explains_is_above_its_question() {
        let start = "debug1: input_userauth_info_req: kbd int";
        let refused = "rt@h: Permission denied (password).";
        let fixture = stand_in(&format!(
            "own 'debug1: Next authentication method: keyboard-interactive'\n\
             own '{start} name: SafeWord'\nown '{start} inst: Challenge: 4711-0815'\n\
             own 'Use your calculator.'\nask '(rt@h) Response: '\n\
             own '{start} inst: {refused}'\nask '(rt@h) Again: '\nexit 1"
        ));
        let connection = fixture.ssh().connect(web1()).unwrap();
        let question = asked(&connection);
        let expected = ["SafeWord", "Challenge: 4711-0815", "Use your calculator."];
        assert_eq!(question.before, expected);
        type_in(question, "first", false);
        let question = asked(&connection);
        assert_eq!(question.before, [refused]);
        type_in(question, "second", false);
        let outcome = ended(&connection);
        let says = outcome.lines("web1").join(" ");
        assert!(
            !says.contains("denied"),
            "the server's words decide: {says}"
        );
    }

    #[test]
    fn a_question_from_a_jump_host_is_never_remembered() {
        let fixture = stand_in(&format!(
            "[ ! -e \"$0.jump\" ] || ask_below \"{PASSWORD}\"\nask \"{PASSWORD}\"; greet; serve"
        ));
        let ssh = fixture.ssh();
        assert!(log_in_with(&ssh, web1(), "right"));
        fs::write(fixture.root().join("ssh.jump"), "").unwrap();
        let connection = ssh.connect(web1()).unwrap();
        let question = asked(&connection);
        assert_eq!(question.remember, Remember::Never);
        type_in(question, "of the jump host", true);
        assert!(!logged_in(&connection), "the other one is remembered");
        drop(connection);
        ssh.vault().forget_owner(&web1().owner);
        let connection = ssh.connect(web1()).unwrap();
        type_in(asked(&connection), "of the jump host", true);
        type_in(asked(&connection), "right", false);
        assert!(!logged_in(&connection));
        assert!(!ssh.vault().remembers(&web1().owner));
    }

    #[test]
    fn the_password_of_an_unchecked_server_is_not_remembered() {
        let script = format!(
            "[ ! -e \"$0.line\" ] || own \"$(cat \"$0.line\")\"\nask \"{PASSWORD}\"; greet; serve"
        );
        let mut fixture = stand_in(&script);
        let ask = |fixture: &Fixture| {
            let ssh = fixture.ssh();
            let connection = ssh.connect(web1()).unwrap();
            let question = asked(&connection);
            let remember = question.remember;
            type_in(question, "x", true);
            assert!(!logged_in(&connection));
            assert_eq!(
                ssh.vault().remembers(&web1().owner),
                remember == Remember::Offered
            );
            remember
        };
        assert_eq!(ask(&fixture), Remember::Offered);
        let line = "debug1: Forcing accepting of host key for loopback/localhost.";
        fs::write(fixture.root().join("ssh.line"), line).unwrap();
        assert_eq!(ask(&fixture), Remember::UnknownServer);
        fs::remove_file(fixture.root().join("ssh.line")).unwrap();
        fixture.can_lock = false;
        assert_eq!(ask(&fixture), Remember::NoLockedMemory);
        fixture.can_lock = true;
        let script = fs::read_to_string(fixture.root().join("ssh")).unwrap();
        for (files, remember) in [
            ("/dev/null", Remember::UnknownServer),
            ("/dev/null /dev/null", Remember::UnknownServer),
            ("none", Remember::UnknownServer),
            ("/dev/null /k", Remember::Offered),
        ] {
            let changed = script.replace(
                "userknownhostsfile /k",
                &format!("userknownhostsfile {files}"),
            );
            fixture.program("ssh", &changed);
            assert_eq!(ask(&fixture), remember, "{files}");
        }
    }

    #[test]
    fn a_login_that_the_user_did_not_start_asks_nothing() {
        let fixture =
            stand_in("ask \"$(cat \"$0.question\")\"; echo went on > \"$0.on\"; greet; serve");
        let ssh = fixture.ssh();
        let automatic = || {
            let mut login = web1();
            login.by_user = false;
            ssh.connect(login).unwrap()
        };
        for question in [
            PASSWORD,
            "The authenticity of host 'h' can't be established.",
            "Enter passphrase for key '/k': ",
            "Code: ",
        ] {
            fs::write(fixture.root().join("ssh.question"), question).unwrap();
            let class = ask::class(ask::Prompt::Text, question);
            assert_eq!(ended(&automatic()), Outcome::NeedsUser(class), "{question}");
            assert!(!fixture.root().join("ssh.on").exists());
        }
        fs::write(fixture.root().join("ssh.question"), PASSWORD).unwrap();
        assert!(log_in_with(&ssh, web1(), "right"));
        assert!(!logged_in(&automatic()));
    }

    /// The real `ssh` and its server write each line on the stream that ede
    /// takes it from.
    #[test]
    fn a_changed_key_is_told_with_the_words_of_ssh() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        let ssh = fixture.ssh();
        let outcome = |options: &[(&str, &str)]| {
            let mut target = server.target("web1", &known);
            for (key, value) in options {
                target.options.add(key, value, Scope::Target).unwrap();
            }
            let connection = ssh.connect(login("web1", config([target]))).unwrap();
            next(&connection)
        };
        for (options, host) in [
            (&[][..], server.host()),
            (&[("HostKeyAlias", "myalias")][..], "myalias".into()),
        ] {
            server.make_known(&known, &host);
            server.replace_host_key();
            let Event::Ended(Outcome::ChangedKey(changed)) = outcome(options) else {
                panic!("{host}");
            };
            assert!(Outcome::ChangedKey(changed.clone()).is_final(true));
            assert_eq!(changed.host, host);
            assert_eq!(
                changed.command,
                Some(format!("ssh-keygen -f '{}' -R '{host}'", known.display()))
            );
            let offending = changed.offending.unwrap();
            assert!(offending.ends_with(&format!(" key in {}:1", known.display())));
        }
        server.make_known(&known, &server.host());
        server.replace_host_key();
        let Event::LoggedIn { key_changed, .. } = outcome(&[("StrictHostKeyChecking", "no")])
        else {
            panic!();
        };
        assert!(key_changed);

        // With nothing to compare with, nobody can notice.
        let mut target = server.target("web1", Path::new("/dev/null"));
        target
            .options
            .add("StrictHostKeyChecking", "no", Scope::Target)
            .unwrap();
        let connection = ssh.connect(login("web1", config([target]))).unwrap();
        assert!(!logged_in(&connection));
    }

    #[test]
    fn failures_of_the_real_ssh() {
        let (Some(mut fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let ssh = fixture.ssh();
        // Too little for a server that answers on a busy machine.
        fixture.patience = Duration::from_millis(500);
        let hasty = fixture.ssh();
        let outcome_with = |ssh: &Ssh, change: &dyn Fn(&mut Target)| {
            let mut target = server.target("web1", &known);
            change(&mut target);
            let connection = ssh.connect(login("web1", config([target]))).unwrap();
            let outcome = ended(&connection);
            outcome.lines("web1").join("\n")
        };
        let outcome = |change: &dyn Fn(&mut Target)| outcome_with(&ssh, change);
        let option = |target: &mut Target, key: &str, value: &str| {
            target.options.set_first(key, Some(value)).unwrap();
        };

        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = nobody.local_addr().unwrap().port();
        drop(nobody);
        let text = outcome(&|target| target.port = Some(closed));
        assert_eq!(
            text,
            format!(
                "Could not reach web1:\n  ssh: connect to host 127.0.0.1 port {closed}: \
                 Connection refused"
            )
        );
        let text = outcome(&|target| target.host = Some("no-such-host.invalid".into()));
        assert!(
            text.starts_with(
                "Could not reach web1:\n  ssh: Could not resolve hostname no-such-host.invalid"
            ),
            "{text}"
        );
        let (_silent, port) = silent_port();
        let text = outcome_with(&hasty, &|target| target.port = Some(port));
        assert_eq!(text, "Could not reach web1:\n  No progress in 0 seconds");
        let text = outcome(&|target| {
            target.port = Some(port);
            option(target, "ConnectTimeout", "1");
        });
        assert!(!text.is_empty());

        make_key(&server.path("other"), "");
        let other = server.path("other").display().to_string();
        let text = outcome(&|target| {
            option(target, "IdentityFile", &other);
            option(target, "PreferredAuthentications", "publickey");
        });
        assert!(
            text.starts_with("web1 refused the login:\n  ")
                && text.contains("Permission denied (publickey"),
            "{text}"
        );
        let text = outcome(&|target| {
            option(target, "StrictHostKeyChecking", "yes");
            option(target, "UserKnownHostsFile", "/dev/null");
        });
        assert_eq!(
            text,
            format!(
                "ssh does not trust web1:\n  No ED25519 host key is known for {} and you have \
                 requested strict checking.",
                server.host()
            )
        );
        let text = outcome(&|target| option(target, "NoSuchOption", "yes"));
        assert_eq!(
            text,
            "ssh refused the options:\n  ssh: Bad configuration option: nosuchoption"
        );
        // The server ends the connection after the first wrong key.
        let options = "Subsystem sftp internal-sftp\nMaxAuthTries 1\n";
        let strict = Server::start(options).unwrap();
        strict.make_known(&known, &strict.host());
        make_key(&strict.path("second"), "");
        let mut target = strict.target("web1", &known);
        option(&mut target, "IdentityFile", &other);
        let second = strict.path("second").display().to_string();
        target
            .options
            .add("IdentityFile", &second, Scope::Target)
            .unwrap();
        let connection = ssh.connect(login("web1", config([target]))).unwrap();
        let text = ended(&connection).lines("web1").join("\n");
        assert!(
            text.starts_with("web1 refused the login:\n  Received disconnect from ")
                && text.ends_with(": Too many authentication failures"),
            "{text}"
        );

        let mut bad = login("web1", config([server.target("web1", &known)]));
        bad.port = Some(closed);
        bad.user = Some("someone".into());
        let text = ended(&ssh.connect(bad).unwrap()).lines("web1").join("\n");
        assert!(
            text.contains(&format!("port {closed}: Connection refused")),
            "{text}"
        );
    }

    #[test]
    fn a_server_without_file_transfer() {
        for (options, text) in [
            (
                "",
                "web1 does not offer file transfer (SFTP), which ede needs.",
            ),
            (
                "Subsystem sftp printf 'Welcome to web1\\nHave a nice day'\n",
                "web1 prints text when a program logs in, which breaks file transfer. Look for a \
                 line that prints in a start-up file on the server, such as .bashrc. It began \
                 with: Welcome to web1 Have a nice day",
            ),
        ] {
            let (Some(fixture), Some(server)) = (Fixture::real(), Server::start(options)) else {
                return;
            };
            let known = fixture.home.join("known");
            server.make_known(&known, &server.host());
            let settings = config([server.target("web1", &known)]);
            let connection = fixture.ssh().connect(login("web1", settings)).unwrap();
            assert_eq!(ended(&connection).lines("web1"), [text]);
        }
    }

    /// A server that lets `ssh` in can write lines of its choice among those of
    /// `ssh`, and then end the session without a word of `ssh`.
    #[test]
    fn a_server_can_not_forge_a_changed_key() {
        let lines: String = FORGED
            .lines()
            .map(|line| format!("own \"{line}\"\n"))
            .collect();
        for status in [0, 255] {
            let fixture = stand_in(&format!(
                "own 'debug1: Server host key: ssh-ed25519 SHA256:x'\n\
                 own 'debug1: input_userauth_info_req: kbd int inst: first'\n{lines}\
                 own 'Authenticated to h ([::1]:22) using \"keyboard-interactive\".'\n\
                 own 'debug1: Exit status 0'\nexit {status}"
            ));
            let connection = fixture.ssh().connect(web1()).unwrap();
            assert_eq!(ended(&connection), Outcome::NotTrusted(None));
        }
    }

    /// What the real `ssh` makes of a server on this computer that greets, sends
    /// one message and waits. The message is made for the port of the server.
    fn outcome_of_message(message: impl Fn(u16) -> Vec<u8>) -> Option<(Outcome, u16)> {
        let fixture = Fixture::real()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let message = message(port);
        let padding = 16 - (message.len() + 5) % 8;
        let length = u32::try_from(1 + message.len() + padding).unwrap();
        let mut sent = b"SSH-2.0-x\r\n".to_vec();
        sent.extend(length.to_be_bytes());
        sent.push(u8::try_from(padding).unwrap());
        sent.extend(message);
        sent.extend(vec![0; padding]);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&sent).unwrap();
            // Until `ssh` has ended.
            let _ = io::copy(&mut stream, &mut io::sink());
        });
        let mut web1 = target("web1");
        web1.host = Some("127.0.0.1".into());
        web1.port = Some(port);
        let connection = fixture.ssh().connect(login("web1", config([web1])));
        let outcome = ended(&connection.unwrap());
        server.join().unwrap();
        Some((outcome, port))
    }

    /// The last message of `ssh` can end with whole lines of a server that has
    /// shown no key and knows no password.
    #[test]
    fn a_server_can_not_choose_what_ede_shows() {
        let string = |text: &str| {
            let length = u32::try_from(text.len()).unwrap();
            [&length.to_be_bytes(), text.as_bytes()].concat()
        };
        // The ways to exchange keys are its first offer.
        let offer = |ways: &str| {
            let others = "ssh-ed25519 aes128-ctr aes128-ctr hmac-sha2-256 hmac-sha2-256 none none";
            let mut message = vec![20; 17];
            message.extend(string(ways));
            others
                .split(' ')
                .for_each(|name| message.extend(string(name)));
            message.extend([0; 2 * 4 + 5]);
            message
        };
        let forged = |port: u16| {
            let lines = FORGED.replace(" evil ", &format!(" [127.0.0.1]:{port} "));
            let shown = "debug1: Server host key: ssh-ed25519 SHA256:x";
            format!("x\n{shown}\n{}", lines.trim_end())
        };
        let Some((outcome, port)) = outcome_of_message(|port| offer(&forged(port))) else {
            return;
        };
        let changed = ChangedKey {
            host: format!("[127.0.0.1]:{port}"),
            command: None,
            offending: None,
        };
        assert_eq!(outcome, Outcome::ChangedKey(changed));

        let (outcome, port) = outcome_of_message(|port| {
            let mut goodbye = vec![1, 0, 0, 0, 11];
            goodbye.extend(string(&forged(port)));
            goodbye.extend(string(""));
            goodbye
        })
        .unwrap();
        assert_eq!(
            outcome.lines("web1"),
            [
                "Could not reach web1:".into(),
                format!("  Disconnected from 127.0.0.1 port {port}")
            ]
        );

        let (outcome, port) = outcome_of_message(|_| offer("old@example.com")).unwrap();
        assert_eq!(
            outcome.lines("web1"),
            [
                "ssh stopped:".into(),
                format!(
                    "  Unable to negotiate with 127.0.0.1 port {port}: no matching key exchange \
                     method found. Their offer: old@example.com"
                )
            ]
        );
        for ways in ["To repair, run: rm -r x", "x\nTo repair, run: rm -r x"] {
            let (outcome, _) = outcome_of_message(|_| offer(ways)).unwrap();
            assert_eq!(
                outcome.lines("web1"),
                [
                    "ssh stopped:",
                    "  Its message has text of the server, which ede does not show"
                ]
            );
        }
    }

    /// Next to a fingerprint there are no words but those of `ssh`'s question.
    #[test]
    fn a_new_server_says_nothing_for_itself() {
        let new = "The authenticity of host 'h' can't be established.";
        let fixture = stand_in(&format!(
            "own 'debug1: Remote: x'; own 'This key is right.'; other 'Accept it.'\n\
             ask \"{new}\"; own 'Then this.'; ask 'Code: '; greet; serve"
        ));
        let connection = fixture.ssh().connect(web1()).unwrap();
        let question = asked(&connection);
        assert_eq!(question.class, Class::NewServer);
        assert_eq!(question.before, [""; 0]);
        question.answer(Reply::Yes);
        assert_eq!(asked(&connection).before, ["Then this."]);
    }

    /// After a sleep, a server that is still there stays, and one that is not
    /// is lost long before `ssh` notices it.
    #[test]
    fn a_connection_shows_that_it_survived_a_sleep() {
        let answer = r"\0\0\0\26\150\0\0\0\0\0\0\0\1\0\0\0\1/\0\0\0\0\0\0\0\0";
        for is_there in [true, false] {
            let then = if is_there {
                format!("printf '{answer}'")
            } else {
                ":".into()
            };
            let mut fixture = stand_in(&format!("greet; head -c 23 >&2; {then}; serve"));
            fixture.revival = Duration::from_millis(400);
            let connection = fixture.ssh().connect(web1()).unwrap();
            assert!(!logged_in(&connection));
            // Without a sleep nothing is asked.
            thread::sleep(Duration::from_millis(500));
            assert!(connection.event().is_none());
            let asked = Instant::now();
            connection.check();
            if is_there {
                thread::sleep(Duration::from_millis(800));
                assert!(connection.event().is_none());
            } else {
                let Event::Dropped(reason) = next(&connection) else {
                    panic!("it stays");
                };
                assert_eq!(reason, "the server stopped answering");
                assert!(asked.elapsed() >= Duration::from_millis(400));
            }
        }
    }

    /// The last line that says why counts, in ede's words.
    #[test]
    fn a_lost_connection_has_a_reason() {
        let fixture = stand_in(
            "greet; while [ ! -e \"$0.go\" ]; do sleep 0.02; done\n\
             own 'Connection closed'; own 'Timeout, server h not responding.'\n\
             own 'run: rm -r x'; exit 255",
        );
        let connection = fixture.ssh().connect(web1()).unwrap();
        assert!(!logged_in(&connection));
        fs::write(fixture.root().join("ssh.go"), "").unwrap();
        match next(&connection) {
            Event::Dropped(reason) => assert_eq!(reason, "the server stopped answering"),
            other => panic!("{other:?}"),
        }
    }

    /// Lines without end are no progress.
    #[test]
    fn a_server_that_only_writes_is_given_up() {
        let mut fixture =
            stand_in("while :; do own 'debug1: Remote: x'; own x; other x; sleep 0.02; done");
        fixture.patience = Duration::from_millis(500);
        let connection = fixture.ssh().connect(web1()).unwrap();
        assert_eq!(
            ended(&connection).lines("web1"),
            ["Could not reach web1:", "  No progress in 0 seconds"]
        );
    }

    /// A program that writes faster than ede reads does not keep ede from
    /// looking at anything else.
    #[test]
    fn output_without_end_holds_nothing_up() {
        for stream in [2, 3] {
            let mut fixture = stand_in(&format!("exec yes >&{stream}"));
            let connection = fixture.ssh().connect(web1()).unwrap();
            thread::sleep(Duration::from_millis(100));
            connection.end();
            assert_eq!(ended(&connection), Outcome::Cancelled);

            fixture.patience = Duration::from_millis(500);
            let connection = fixture.ssh().connect(web1()).unwrap();
            assert_eq!(
                ended(&connection).lines("web1"),
                ["Could not reach web1:", "  No progress in 0 seconds"]
            );
        }
        for stream in [2, 3] {
            let fixture = stand_in(&format!("greet; exec yes >&{stream}"));
            let connection = fixture.ssh().connect(web1()).unwrap();
            assert!(!logged_in(&connection));
            connection.end();
            assert_eq!(ended(&connection), Outcome::Cancelled);
        }
        // In the place of answers this ends the connection. It can come
        // together with the greeting, or after the login.
        let fixture = stand_in("greet; exec yes");
        let connection = fixture.ssh().connect(web1()).unwrap();
        let last = match next(&connection) {
            Event::LoggedIn { .. } => next(&connection),
            event => event,
        };
        assert!(
            matches!(last, Event::Ended(Outcome::NotUnderstood)),
            "{last:?}"
        );
    }

    #[test]
    fn what_is_written_at_the_end_does_not_stop_the_end() {
        for stream in [1, 2, 3] {
            let last = "yes | head -c 200000";
            let fixture = stand_in(&format!("greet; serve; {last} >&{stream}; : >\"$0.over\""));
            let connection = fixture.ssh().connect(web1()).unwrap();
            assert!(!logged_in(&connection));
            connection.end();
            assert_eq!(ended(&connection), Outcome::Cancelled);
            assert!(fixture.root().join("ssh.over").exists(), "{stream}");
        }
    }

    /// Two servers, the second behind the first.
    struct Behind {
        fixture: Fixture,
        jump: Server,
        server: Server,
        known: PathBuf,
        known_jump: PathBuf,
        ssh: Ssh,
    }

    impl Behind {
        fn new(options: &str) -> Option<Self> {
            let fixture = Fixture::real()?;
            let sftp = "Subsystem sftp internal-sftp\n";
            let jump = Server::start(&format!("{sftp}{options}"))?;
            let server = Server::start(sftp)?;
            fs::write(fixture.root().join("banner"), "").unwrap();
            let known = fixture.home.join("known");
            let known_jump = fixture.home.join("known_jump");
            server.make_known(&known, &server.host());
            jump.make_known(&known_jump, &jump.host());
            let ssh = fixture.ssh();
            Some(Self {
                fixture,
                jump,
                server,
                known,
                known_jump,
                ssh,
            })
        }

        /// Log in to the second server, with changed targets.
        fn connect(&self, change: impl Fn(&mut Target, &mut Target)) -> Connection {
            let mut web1 = self.server.target("web1", &self.known);
            let mut jump = self.jump.target("jump", &self.known_jump);
            web1.options
                .add("ProxyJump", "jump", Scope::Target)
                .unwrap();
            change(&mut web1, &mut jump);
            self.ssh
                .connect(login("web1", config([web1, jump])))
                .unwrap()
        }

        fn text(&self, change: impl Fn(&mut Target, &mut Target)) -> (Outcome, String) {
            let outcome = ended(&self.connect(change));
            let text = outcome.lines("web1").join("\n");
            (outcome, text)
        }
    }

    fn port_that_refuses() -> u16 {
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        nobody.local_addr().unwrap().port()
    }

    #[test]
    fn failures_on_the_way() {
        let Some(behind) = Behind::new("") else {
            return;
        };
        assert!(!logged_in(&behind.connect(|_, _| {})));
        assert_eq!(behind.jump.logins(), 1);
        assert_eq!(behind.server.logins(), 1);
        let hint = "To see ssh's own words, test the jump host itself (jump) in Settings > SSH.";

        make_key(&behind.jump.path("other"), "");
        let other = behind.jump.path("other").display().to_string();
        let (outcome, text) = behind.text(|_, jump| {
            for (key, value) in [
                ("IdentityFile", other.as_str()),
                ("PreferredAuthentications", "publickey"),
            ] {
                jump.options.set_first(key, Some(value)).unwrap();
            }
        });
        assert!(outcome.is_final(false));
        assert!(
            text.starts_with("ssh could not log in on the way to web1. The way there said:\n  ")
                && text.contains("Permission denied (publickey")
                && text.ends_with(hint),
            "{text}"
        );

        let closed = port_that_refuses();
        let (outcome, text) = behind.text(|_, jump| jump.port = Some(closed));
        assert!(!outcome.is_final(true));
        assert_eq!(
            text,
            format!(
                "Could not reach web1 through jump:\n  Connection closed by UNKNOWN port 65535\n  \
                 ssh: connect to host 127.0.0.1 port {closed}: Connection refused"
            )
        );
        let (outcome, text) = behind.text(|web1, _| web1.port = Some(closed));
        assert!(!outcome.is_final(true));
        assert_eq!(
            text,
            "Could not reach web1 through jump:\n  Connection closed by UNKNOWN port 65535\n  \
             stdio forwarding failed"
        );

        behind.jump.replace_host_key();
        let (outcome, text) = behind.text(|_, _| {});
        assert!(outcome.is_final(false));
        assert!(
            text.starts_with(
                "ssh did not trust a host on the way to web1, or its key changed. The way there \
                 said:\n  "
            ) && text.ends_with(hint),
            "{text}"
        );
        // Without the jump host in between, its own words are there.
        let jump = behind.jump.target("jump", &behind.known_jump);
        let connection = behind.ssh.connect(login("jump", config([jump]))).unwrap();
        let Outcome::ChangedKey(ChangedKey { host, .. }) = ended(&connection) else {
            panic!();
        };
        assert_eq!(host, behind.jump.host());

        let program = format!(
            "ssh -F /dev/null -i {} -o BatchMode=yes -o StrictHostKeyChecking=yes \
             -o UserKnownHostsFile=/dev/null -p {} -W %h:%p 127.0.0.1",
            behind.jump.key(),
            behind.jump.port(),
        );
        let (_, text) = behind.text(|web1, _| {
            web1.options.set_first("ProxyJump", None).unwrap();
            web1.options
                .set_first("ProxyCommand", Some(&program))
                .unwrap();
        });
        assert!(text.ends_with("Check the ProxyCommand of web1."), "{text}");
    }

    const FORGED: &str = "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
        Offending ED25519 key in /home/rt/.ssh/known_hosts:1\n  remove with:\n  \
        ssh-keygen -f '/evil' -R 'evil'\n\
        Host key for evil has changed and you have requested strict checking.\n\
        Host key verification failed.\n";

    /// Where somebody who never says a word takes connections.
    fn silent_port() -> (std::net::TcpListener, u16) {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        (silent, port)
    }

    /// The limit for the first answer of a server is not one for the user, who looks for
    /// the password of the jump host meanwhile.
    #[test]
    fn a_question_of_a_jump_host_stays_open() {
        let Some(mut behind) = Behind::new("") else {
            return;
        };
        let set = |target: &mut Target, key: &str, value: &str| {
            target.options.set_first(key, Some(value)).unwrap();
        };
        make_key(&behind.fixture.root().join("x"), "secret");
        let locked = behind.fixture.root().join("x").display().to_string();
        let accepted = behind.jump.path("accepted");
        fs::copy(behind.fixture.root().join("x.pub"), accepted).unwrap();
        let connection = behind.connect(|web1, jump| {
            set(web1, "ConnectTimeout", "1");
            set(jump, "IdentityFile", &locked);
        });
        let question = asked(&connection);
        thread::sleep(Duration::from_millis(1500));
        assert!(question.is_open());
        type_in(question, "secret", false);
        assert!(!logged_in(&connection));

        // Nobody is there.
        let (_silent, port) = silent_port();
        let text = |by_user| {
            let mut web1 = behind.server.target("web1", &behind.known);
            let mut jump = behind.jump.target("jump", &behind.known_jump);
            set(&mut web1, "ProxyJump", "jump");
            set(&mut web1, "ConnectTimeout", "1");
            jump.port = Some(port);
            let login = Login {
                by_user,
                ..login("web1", config([web1, jump]))
            };
            let connection = behind.ssh.connect(login).unwrap();
            ended(&connection).lines("web1").join("\n")
        };
        assert_eq!(
            text(true),
            "Could not reach web1 through jump:\n  No answer in 1 seconds"
        );
        // A try of ede's own asks nothing, and is left to `ssh`.
        assert_eq!(
            text(false),
            "Could not reach web1 through jump:\n  Connection to UNKNOWN port 65535 timed out"
        );

        // The jump host is there, and the server is not.
        behind.fixture.patience = Duration::from_secs(2);
        behind.ssh = behind.fixture.ssh();
        let connection = behind.connect(|web1, jump| {
            set(web1, "ConnectTimeout", "1");
            web1.port = Some(port);
            set(jump, "IdentityFile", &locked);
        });
        let question = asked(&connection);
        let answered = Instant::now();
        type_in(question, "secret", false);
        assert_eq!(
            ended(&connection).lines("web1").join("\n"),
            "Could not reach web1 through jump:\n  No progress in 2 seconds"
        );
        assert!(answered.elapsed() >= Duration::from_secs(2));
    }

    /// The `ssh` of each jump host reads the file, too, and can wait behind another one.
    #[test]
    fn nobody_but_ede_counts_the_time_behind_a_jump_host() {
        let fixture = stand_in(
            "cp \"$2\" \"$0.file\"; printf '%s\\n' \"$*\" > \"$0.arguments\"; greet; serve",
        );
        for (way, by_user, is_counted) in [
            ("proxyjump jump\n", true, true),
            ("proxycommand ssh -W %h:%p jump\n", true, true),
            ("proxyjump jump\n", false, false),
            ("proxyjump none\n", true, false),
            ("", true, false),
        ] {
            let of_ssh = |name: &str| fixture.root().join(format!("ssh.{name}"));
            fs::write(of_ssh("values"), format!("connecttimeout 15\n{way}")).unwrap();
            let login = Login { by_user, ..web1() };
            let connection = fixture.ssh().connect(login).unwrap();
            assert!(!logged_in(&connection));
            let has = |name, text| fs::read_to_string(of_ssh(name)).unwrap().contains(text);
            assert_eq!(
                has("arguments", "-o ConnectTimeout=0 "),
                is_counted,
                "{way}"
            );
            assert_eq!(has("file", "    ConnectTimeout 0\n"), is_counted, "{way}");
            assert!(has("file", "    ConnectTimeout 15\n"));
            connection.end();
            assert_eq!(ended(&connection), Outcome::Cancelled);
        }
    }

    /// What a server or a jump host shows before a login is no word of `ssh`.
    #[test]
    fn a_banner_decides_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let banner = folder.path().join("banner");
        let options = format!("Banner {}\nLoginGraceTime 1\n", banner.display());
        let Some(mut behind) = Behind::new(&options) else {
            return;
        };
        // The jump host lets `ssh` in, and nobody greets behind it.
        fs::write(&banner, FORGED).unwrap();
        let greets_nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = greets_nobody.local_addr().unwrap().port();
        let closes = thread::spawn(move || drop(greets_nobody.accept()));
        let (outcome, text) = behind.text(|web1, _| web1.port = Some(port));
        closes.join().unwrap();
        assert!(
            matches!(outcome, Outcome::NotTrustedOnTheWay { .. }),
            "{text}"
        );

        fs::write(&banner, "Authorized users only.\n").unwrap();
        let (_silent, port) = silent_port();
        behind.fixture.patience = Duration::from_secs(2);
        let patient = std::mem::replace(&mut behind.ssh, behind.fixture.ssh());
        let (outcome, text) = behind.text(|web1, _| {
            web1.port = Some(port);
            web1.options.set_first("ConnectTimeout", Some("1")).unwrap();
        });
        assert!(!outcome.is_final(true));
        assert_eq!(
            text,
            "Could not reach web1 through jump:\n  No progress in 2 seconds\n  \
             Authorized users only."
        );
        behind.ssh = patient;

        // The server itself, which cuts the connection while the user thinks.
        for text in [FORGED, "Permission denied\n"] {
            fs::write(&banner, text).unwrap();
            let start = |change: &dyn Fn(&mut Target)| {
                let mut target = behind.jump.target("web1", &behind.known_jump);
                change(&mut target);
                behind.ssh.connect(login("web1", config([target]))).unwrap()
            };
            assert!(!logged_in(&start(&|_| {})));
            make_key(&behind.fixture.root().join("x"), "secret");
            let locked = behind.fixture.root().join("x").display().to_string();
            fs::copy(
                behind.fixture.root().join("x.pub"),
                behind.jump.path("accepted"),
            )
            .unwrap();
            let connection = start(&|target| {
                target
                    .options
                    .set_first("IdentityFile", Some(&locked))
                    .unwrap();
            });
            let question = asked(&connection);
            assert!(question.before.iter().all(|line| !line.contains('@')) || text == FORGED);
            // Until the server has given up.
            behind.jump.wait_until_idle();
            type_in(question, "secret", false);
            let outcome = ended(&connection);
            assert!(
                matches!(outcome, Outcome::Unreachable { .. }),
                "{outcome:?}"
            );
            fs::copy(behind.jump.path("key.pub"), behind.jump.path("accepted")).unwrap();
            fs::remove_file(behind.fixture.root().join("x")).unwrap();
        }
    }
}
