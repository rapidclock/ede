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
    command::{Allowed, Commands},
    folder::{Pipe, Written},
    options::{self, Config},
    outcome::{self, End, Messages, Notes, Outcome, Way, clean},
    pipe::{self, Wake, Woken, never_wait},
    probe::{self, LIMIT, NO_ANSWER, Version},
    process::{CLOSING, Process},
    secret::{Key, Owner, Secret, Vault},
    sftp,
};
use nix::poll::PollFlags;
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
        mpsc::{Receiver, Sender, channel},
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

/// What happened to a connection.
#[derive(Debug)]
pub(crate) enum Event {
    /// `ssh` asks something.
    Asked(Question),
    /// The login succeeded.
    LoggedIn {
        /// The user on the server.
        user: String,
        /// The server has another key than the one that `ssh` saved, and the
        /// user's options allow that.
        key_changed: bool,
    },
    /// The login did not succeed, or the user ended the connection. This is
    /// the last event.
    Ended(Outcome),
    /// The connection was lost after the login, for this reason. This is the
    /// last event.
    Dropped(String),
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

    /// End it. The last event tells when that is done.
    pub(crate) fn end(&self) {
        self.shared.end();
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
    /// How to use the connection, while it is logged in.
    line: Mutex<Option<Line>>,
    /// How many commands run.
    commands: Mutex<usize>,
    /// Wakes those who wait for a command to end.
    command_ended: Condvar,
    /// Whether the login allows commands, once that is known.
    pub(super) allowed: OnceLock<Allowed>,
}

/// What another `ssh` needs to use the connection.
struct Line {
    program: OsString,
    version: Version,
    file: PathBuf,
    socket: PathBuf,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|lock| lock.into_inner())
}

impl Shared {
    fn end(&self) {
        self.ending.store(true, Ordering::Release);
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
            self.wake.wake();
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

    /// Look at the number of commands, or change it.
    pub(super) fn count_commands<T>(&self, change: impl FnOnce(&mut usize) -> T) -> T {
        let result = change(&mut lock(&self.commands));
        self.command_ended.notify_all();
        result
    }

    /// Wait until a command ends, or for `limit`.
    pub(super) fn wait_for_command(&self, limit: Duration) {
        let commands = lock(&self.commands);
        drop(self.command_ended.wait_timeout(commands, limit));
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
            line: Mutex::new(None),
            commands: Mutex::new(0),
            command_ended: Condvar::new(),
            allowed: OnceLock::new(),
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

    /// Take a connection that has ended from the list.
    fn gone(&self, shared: &Arc<Shared>) {
        lock(&self.0.connections).retain(|other| !Arc::ptr_eq(other, shared));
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
        if let Err(outcome) = attempt.log_in(woken, events) {
            attempt.process.end(Duration::ZERO, || {});
            return Event::Ended(outcome);
        }
        let _ = events.send(Event::LoggedIn {
            user: attempt.server[0].clone(),
            key_changed: attempt.notes.key_changed,
        });
        let last = attempt.stay(woken);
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

/// One start of `ssh`, and what is known of it.
struct Attempt<'a> {
    shared: &'a Shared,
    login: &'a Login,
    vault: &'a Vault,
    /// How long it can go on without progress.
    patience: Duration,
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
    /// The last line since the login that can be the reason of a drop.
    /// `None` before the login.
    reason: Option<String>,
    /// The program and its version.
    program: OsString,
    version: Version,
    /// The user, host name and port that `ssh` uses.
    server: [String; 3],
    way: Way,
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
    let user = login.user.iter().flat_map(|user| ["-l".into(), user.clone()]);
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
                Answer::Refused(refusal) => Outcome::Options(refusal),
                Answer::Unavailable(reason) => Outcome::Unavailable(reason),
                Answer::Late | Answer::Values(_) => Outcome::Unavailable(NO_ANSWER.into()),
            })?;
        let value = |key: &str| probe::value(&resolved.values, key).unwrap_or_default();
        let sources = ssh.sources();
        let ede = ssh.0.program.as_ref().ok_or_else(|| {
            Outcome::Unavailable("ede could not find its own program, which ssh starts".into())
        })?;
        let folder = &ssh.0.folder;
        let (own_name, own) = folder.pipe().map_err(failed)?;
        let socket = folder.name().map_err(failed)?;
        let mut command = Command::new(&sources.program);
        command
            .args(arguments(
                &resolved.file,
                &own_name,
                &socket,
                resolved.version,
                login,
            ))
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
        let greeted = input.as_ref().map_or(Ok(()), |input| {
            pipe::send(input, &sftp::GREETING, CLOSING)
        });
        // An `ssh` that has already ended says why in its messages.
        drop(greeted);
        for pipe in [
            output.as_ref().map(AsFd::as_fd),
            other.as_ref().map(AsFd::as_fd),
        ] {
            pipe.map_or(Ok(()), never_wait).map_err(failed)?;
        }
        let (reply_to, replies) = channel();
        let known_hosts = value("userknownhostsfile");
        Ok(Self {
            shared,
            login,
            vault: ssh.vault(),
            patience: sources.patience,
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
            way: Way::from_values(&resolved.values),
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
            file: resolved.file,
        })
    }

    /// Wait until the server is ready for file transfer. An error is why that
    /// will not happen; `ssh` can still run then.
    fn log_in(&mut self, woken: &Woken, events: &Sender<Event>) -> Result<(), Outcome> {
        let mut received = Vec::new();
        let mut progress = Instant::now();
        loop {
            woken.clear();
            if self.shared.is_ending() {
                return Err(Outcome::Cancelled);
            }
            // Asked before reading: what an ended `ssh` wrote is in the pipes.
            let status = self.process.status();
            let mut went_on = !self.reads_late() && self.read_messages();
            went_on |= self.read_output(&mut received);
            match sftp::start(&received) {
                sftp::Start::Greeted => {
                    self.logged_in();
                    return Ok(());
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
            } else if progress.elapsed() >= self.patience {
                return Err(Outcome::Unreachable {
                    way: Way::Direct,
                    reason: format!("No progress in {} seconds", self.patience.as_secs()),
                    other: None,
                });
            }
            let helper = self.open.as_ref().map(|open| open.asked.helper());
            let helper = helper.map(|helper| (helper.as_fd(), PollFlags::POLLIN));
            self.wait(woken, helper, Some(TICK));
        }
    }

    /// Stay logged in until the connection ends. The result is the last event.
    fn stay(&mut self, woken: &Woken) -> Event {
        loop {
            woken.clear();
            if self.shared.is_ending() {
                return Event::Ended(Outcome::Cancelled);
            }
            let has_ended = self.process.status().is_some();
            self.read_messages();
            // Nothing asks for file transfer yet, so nothing of it arrives.
            self.read_output(&mut Vec::new());
            if has_ended || self.shared.lost.load(Ordering::Acquire) {
                let reason = self.reason.take().filter(|reason| !reason.is_empty());
                return Event::Dropped(reason.unwrap_or("the connection ended".into()));
            }
            // `ssh` closes its output when it ends.
            let limit = self.output.is_none().then_some(TICK);
            self.wait(woken, None, limit);
        }
    }

    /// End `ssh` after the login. No command runs any more.
    fn leave(&mut self) {
        self.input = None;
        let (own, other) = (&mut self.own.reader, &mut self.other);
        self.process.end(CLOSING, || {
            // A full pipe would keep it from ending.
            read(own, |_| {});
            if let Some(pipe) = other {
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
        helper: Option<(BorrowedFd, PollFlags)>,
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
        pipes.extend(others.into_iter().flatten().map(|pipe| (pipe, PollFlags::POLLIN)));
        pipes.extend(helper);
        pipe::wait(&pipes, limit);
    }

    /// Read what was printed on both streams. True when there was something.
    fn read_messages(&mut self) -> bool {
        let (notes, recent, reason) = (&mut self.notes, &mut self.recent, &mut self.reason);
        let mut each = |line: &str, is_kept: bool| {
            if !is_kept {
                return;
            }
            if recent.len() == LINES_BEFORE {
                recent.pop_front();
            }
            recent.push_back(outcome::shown(line));
            if let Some(reason) = reason
                && outcome::is_reason_of_drop(line)
            {
                *reason = clean(line);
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
            let is_open = read(pipe, |bytes| {
                arrived = true;
                other.take(bytes, &mut each);
            });
            if !is_open {
                self.other = None;
            }
        }
        arrived
    }

    /// Read what the server sent. True when there was something.
    fn read_output(&mut self, received: &mut Vec<u8>) -> bool {
        let Some(pipe) = &mut self.output else {
            return false;
        };
        let before = received.len();
        if !read(pipe, |bytes| received.extend_from_slice(bytes)) {
            self.output = None;
        }
        received.len() > before
    }

    fn logged_in(&mut self) {
        if let Some((key, secret)) = self.candidate.take() {
            self.vault.remember(key, secret);
        }
        self.reason = Some(String::new());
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
            self.read_output(&mut received);
        }
        received.truncate(GARBLED_CHARS);
        let text = clean(&String::from_utf8_lossy(&received).replace('\n', " "));
        Outcome::Garbled(text.trim().to_owned())
    }

    /// `ssh` ended before the login was done.
    fn ended(&mut self, status: Option<i32>) -> Outcome {
        // The last line can be without an end.
        let notes = &mut self.notes;
        self.own_messages.end(|line, _| notes.read(line));
        self.other_messages.end(|_, _| {});
        let outcome = End {
            own: &self.own_messages,
            other: &self.other_messages,
            notes: self.notes,
            way: &self.way,
            status,
        }
        .outcome();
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
            return Err(Outcome::NeedsUser);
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
        let is_open = Arc::new(AtomicBool::new(true));
        let question = Question {
            name: self.shared.name.clone(),
            class,
            text: clean(&asked.text),
            before: self.recent.drain(..).collect(),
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

/// Read what is there. False at the end of the pipe.
fn read(pipe: &mut impl Read, mut take: impl FnMut(&[u8])) -> bool {
    let mut buffer = [0; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return false,
            Ok(count) => take(&buffer[..count]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
        }
    }
}
