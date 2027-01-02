//! Commands on the server, over a connection that is logged in.
//!
//! Every command is an `ssh` of its own that uses the connection of the first
//! one, without a new login. It runs `sh` on the server, and the command is
//! sent as a script on its input: as an argument it would pass through the
//! user's login shell, whatever that is.
//!
//! The input stays open while the command runs. When it closes, because the
//! command is not wanted any more, because ede died or because the network is
//! gone, the script ends the command on the server.

use super::{
    ask::random,
    connect::{Shared, lock},
    pipe::{self, never_wait, send},
    process::{CLOSING, Process},
};
use nix::poll::PollFlags;
use std::{
    cell::Cell,
    io,
    os::fd::AsFd,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

/// How many commands run on a connection at a time.
const AT_ONCE: usize = 4;
/// How long somebody waits for the first command of a connection who can do without
/// commands, as a search can. It tells whether the login allows any.
const START: Duration = Duration::from_secs(10);
/// How long a command gets that has little to do.
pub(super) const SHORTLY: Duration = Duration::from_secs(30);
/// How long a refused one waits at least before it is tried again.
const AGAIN: Duration = Duration::from_millis(500);
/// How long the script can take to go into the pipe.
const SEND: Duration = Duration::from_secs(10);
/// How often a waiting thread looks at whether to stop.
const TICK: Duration = Duration::from_millis(20);
/// The most that is kept of a command's output.
const OUTPUT: usize = 1024 * 1024;
/// The most that is kept of a line of the error output.
const LINE: usize = 8 * 1024;

/// `text` as one word for `sh`, whatever it holds.
pub(crate) fn quoted(text: &str) -> String {
    String::from_utf8(quoted_bytes(text.as_bytes())).expect("only quotes were added")
}

/// The same for a text that can be anything, such as a path.
pub(crate) fn quoted_bytes(text: &[u8]) -> Vec<u8> {
    let mut quoted = vec![b'\''];
    for byte in text {
        match byte {
            // Nothing else ends the quotes.
            b'\'' => quoted.extend(br"'\''"),
            byte => quoted.push(*byte),
        }
    }
    quoted.push(b'\'');
    quoted
}

/// The script that runs `command` and ends it when the input closes. It prints
/// `mark` first, so that text which the server prints before is told apart.
///
/// A command of several steps has the form `( STEPS; exec LAST )`, so that the
/// process that is ended is the last program and no shell around it.
fn script(mark: &str, command: &[u8]) -> Vec<u8> {
    // The braces make `sh` read all of it before it runs any of it. `cat`
    // waits until the input closes. `ps` names the programs that the command
    // started, and then those that these started, and so on. Each is stopped
    // before that, so that it starts no other one meanwhile. The command itself
    // goes on last: once it has ended, the script ends all of this, and what
    // was still stopped would stay.
    // `echo` puts the numbers from the lines of `ps` in one line. The `ps` of
    // BusyBox knows no `-A`, and lists all programs without it.
    // The command starts before there is a copy of the input: the `sh` of
    // macOS, bash 3.2, crashes when it has to close such a copy.
    let start = format!("{{\nprintf '%s\\n' {mark}\n");
    let end = r#" </dev/null &
p=$!
exec 3<&0
( cat <&3 >/dev/null 2>&1
  a= n=$p
  while [ -n "$n" ]; do
    kill -s STOP $n
    a="$n $a"
    n=$({ ps -A -o pid= -o ppid= || ps -o pid,ppid; } |
        awk -v p=" $n " 'index(p, " " $2 " ") { print $1 }')
    n=$(echo $n)
  done
  kill $a
  kill -s CONT $a ) 2>/dev/null &
w=$!
wait "$p"; s=$?
kill "$w" 2>/dev/null
exit "$s"
}
"#;
    [start.as_bytes(), command, end.as_bytes()].concat()
}

/// How a command ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Ran {
    /// By itself, with this exit status and output.
    Done { status: i32, output: Vec<u8> },
    /// Without a sign that it ever ran. The exit status is missing when that
    /// took too long.
    NoAnswer(Option<i32>),
    /// It was not wanted any more, or the connection ended.
    Stopped,
}

/// How a command ended whose output was taken while it ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Heard {
    /// By itself, with this exit status. `complaints` is how many lines of
    /// its error output the caller counts.
    Done { status: i32, complaints: u64 },
    /// As [`Ran::NoAnswer`].
    NoAnswer(Option<i32>),
    /// As [`Ran::Stopped`].
    Stopped,
    /// The caller had enough of the output, and the command was ended.
    Enough,
}

/// Whoever takes the output of a command while it runs.
pub(crate) struct Listener<'a> {
    /// Gets each piece of the output. False ends the command.
    pub(crate) take: &'a mut dyn FnMut(&[u8]) -> bool,
    /// Whether a line of the error output counts as a complaint. Other lines
    /// there can be those of `ssh` or of the user's shell.
    pub(crate) is_complaint: &'a dyn Fn(&[u8]) -> bool,
    /// How many bytes the command may still print, those of its error output
    /// among them. It is ended when there is no more room.
    pub(crate) room: &'a Cell<usize>,
}

/// Whether a login allows commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Allowed {
    Yes,
    /// Only file transfer.
    No,
    /// The first command gave no answer, which counts as no.
    NoAnswer,
}

/// What is known of whether a login allows commands.
#[derive(Clone, Copy, Debug)]
pub(super) struct Known {
    allowed: Allowed,
    /// Another command would tell nothing new.
    is_final: bool,
}

impl Known {
    /// What the first command says, for which somebody has `waited` that long. Nothing
    /// when it was stopped.
    fn from(ran: &Ran, waited: Duration) -> Option<Self> {
        let (allowed, is_final) = match ran {
            Ran::Done { .. } => (Allowed::Yes, true),
            // This is the end of `ssh` itself: the server has refused the command.
            // It can be short of something for the moment.
            Ran::NoAnswer(Some(255)) => (Allowed::No, false),
            Ran::NoAnswer(Some(_)) => (Allowed::No, true),
            // A start-up file can take longer than somebody waits.
            Ran::NoAnswer(None) => (Allowed::NoAnswer, waited >= limits().1),
            Ran::Stopped => return None,
        };
        Some(Self { allowed, is_final })
    }
}

/// [`START`] and [`SHORTLY`].
fn limits() -> (Duration, Duration) {
    #[cfg(test)]
    if let Some(limits) = tests::LIMITS.get() {
        return limits;
    }
    (START, SHORTLY)
}

/// Runs commands on the server of one connection. Clones share the
/// connection.
#[derive(Clone)]
pub(crate) struct Commands(pub(super) Arc<Shared>);

/// The server, or ede itself, allows no further command beside those that run, of
/// which there are this many.
#[derive(Debug)]
pub(crate) struct Busy(usize);

/// The right to run one command.
struct Slot<'a>(&'a Shared);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.count_commands(|count| *count -= 1);
    }
}

impl Commands {
    /// Whether the login allows commands. This waits for the first command of
    /// the connection, and answers at once afterwards. Nothing when the
    /// connection ended before that.
    pub(crate) fn are_allowed(&self) -> Option<Allowed> {
        self.are_allowed_until(&|| false)
    }

    /// The same for somebody who can stop waiting, and gets nothing then.
    pub(super) fn are_allowed_until(&self, stop: &dyn Fn() -> bool) -> Option<Allowed> {
        if let Some(known) = self.known() {
            return Some(known.allowed);
        }
        let (start, _) = limits();
        let Ok(ran) = self.run_shortly("echo", start, stop) else {
            // That is about this computer.
            return Some(Allowed::NoAnswer);
        };
        let known = match ran {
            // A shell that can not even do this is of no use.
            Ran::Done { status, .. } if status != 0 => Known {
                allowed: Allowed::NoAnswer,
                is_final: true,
            },
            ran => Known::from(&ran, start)?,
        };
        Some(self.learn(known))
    }

    fn known(&self) -> Option<Known> {
        *lock(&self.0.allowed)
    }

    fn learn(&self, new: Known) -> Allowed {
        let mut known = lock(&self.0.allowed);
        // Somebody else can have had an answer meanwhile.
        if !known.is_some_and(|known| known.allowed == Allowed::Yes) {
            *known = Some(new);
        }
        known.map_or(new.allowed, |known| known.allowed)
    }

    /// Run a `command` that ends soon, for somebody who needs to know what it says, as
    /// a save does. When nobody knows yet whether the login allows commands, this one
    /// tells. Nothing when it allows none.
    pub(super) fn ask(
        &self,
        command: &[u8],
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Result<Option<Ran>, Busy>> {
        let known = self.known();
        let is_allowed = known.is_some_and(|known| known.allowed == Allowed::Yes);
        if !is_allowed && known.is_some_and(|known| known.is_final) {
            return Ok(Ok(None));
        }
        let (_, limit) = limits();
        let ran = match self.try_shortly(command, limit, stop)? {
            Ok(ran) => ran,
            Err(busy) => return Ok(Err(busy)),
        };
        let new = Known::from(&ran, limit).filter(|_| !is_allowed);
        let has_none = new.is_some_and(|new| self.learn(new) != Allowed::Yes);
        Ok(Ok((!has_none).then_some(ran)))
    }

    /// Run `command` in `sh` on the server and wait for its end, until `stop`
    /// says that nobody waits for it. An exit status never ends the
    /// connection.
    #[cfg(test)]
    pub(crate) fn run(
        &self,
        command: impl AsRef<[u8]>,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Ran> {
        let stop = || self.0.is_ending() || stop();
        match self.slot(&stop) {
            Some(slot) => self.run_in(slot, command.as_ref(), &stop),
            None => Ok(Ran::Stopped),
        }
    }

    fn run_in(&self, slot: Slot, command: &[u8], stop: &dyn Fn() -> bool) -> io::Result<Ran> {
        let mut output = Vec::new();
        let mut listener = Listener {
            take: &mut |bytes| {
                let room = OUTPUT.saturating_sub(output.len());
                output.extend_from_slice(&bytes[..bytes.len().min(room)]);
                true
            },
            is_complaint: &|_| false,
            room: &Cell::new(usize::MAX),
        };
        Ok(match self.listen_in(slot, command, &mut listener, stop)? {
            Heard::Done { status, .. } => Ran::Done { status, output },
            Heard::NoAnswer(status) => Ran::NoAnswer(status),
            // It never has enough.
            Heard::Stopped | Heard::Enough => Ran::Stopped,
        })
    }

    /// The same, with the output handed over while the command runs.
    pub(crate) fn listen(
        &self,
        command: impl AsRef<[u8]>,
        listener: &mut Listener,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Heard> {
        let stop = || self.0.is_ending() || stop();
        match self.slot(&stop) {
            Some(slot) => self.listen_in(slot, command.as_ref(), listener, &stop),
            None => Ok(Heard::Stopped),
        }
    }

    fn listen_in(
        &self,
        _slot: Slot,
        command: &[u8],
        listener: &mut Listener,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Heard> {
        let shared = &*self.0;
        let Some(mut ssh) = shared.command() else {
            // Without its socket, `ssh` would log in once more.
            return Ok(Heard::Stopped);
        };
        let mark = random()?;
        ssh.args(["-T", &shared.name, "sh"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = Process::start(&mut ssh)?;
        let input = process.child.stdin.take().expect("a pipe");
        let mut output = process.child.stdout.take().expect("a pipe");
        let mut errors = process.child.stderr.take().expect("a pipe");
        never_wait(&input)?;
        never_wait(&output)?;
        never_wait(&errors)?;
        // An `ssh` that has ended can not take it. Its status says so below.
        let _ = send(&input, &script(&mark, command), SEND);

        let late = Instant::now() + limits().1;
        let mut heard = Heading::new(&mark);
        let mut complaints = Complaints::default();
        let (mut output_is_open, mut errors_are_open) = (true, true);
        let ended = loop {
            // Asked before reading: what an ended process wrote is there.
            let status = process.status();
            let mut has_enough = false;
            let has_room = |bytes: &[u8]| {
                let room = listener.room.get().saturating_sub(bytes.len());
                listener.room.set(room);
                room > 0
            };
            output_is_open = output_is_open
                && pipe::read(&mut output, |bytes| {
                    has_enough =
                        has_enough || !has_room(bytes) || !heard.hand_over(bytes, listener.take);
                })?;
            errors_are_open = errors_are_open
                && pipe::read(&mut errors, |bytes| {
                    has_enough = has_enough || !has_room(bytes);
                    if !has_enough {
                        complaints.read(bytes, listener.is_complaint);
                    }
                })?;
            if has_enough {
                break Heard::Enough;
            }
            if let Some(status) = status {
                let status = status.unwrap_or(255);
                return Ok(if heard.is_over {
                    let complaints = complaints.count(listener.is_complaint);
                    Heard::Done { status, complaints }
                } else {
                    Heard::NoAnswer(Some(status))
                });
            }
            if stop() {
                break Heard::Stopped;
            }
            if !heard.is_over && Instant::now() >= late {
                break Heard::NoAnswer(None);
            }
            let pipes: Vec<_> = [
                output_is_open.then(|| (output.as_fd(), PollFlags::POLLIN)),
                errors_are_open.then(|| (errors.as_fd(), PollFlags::POLLIN)),
            ]
            .into_iter()
            .flatten()
            .collect();
            if output_is_open {
                pipe::wait(&pipes, Some(TICK));
            } else {
                std::thread::sleep(TICK / 4);
            }
        };
        drop(input);
        process.end(CLOSING, || {
            // `ssh` does not end before its output was taken.
            let _ = pipe::read(&mut output, |_| {});
            let _ = pipe::read(&mut errors, |_| {});
        });
        Ok(ended)
    }

    /// The same for a command that ends soon. When it is not over after
    /// `limit`, it gave no answer.
    ///
    /// A server can allow fewer commands at a time than ede has, so one that it
    /// refuses waits until another one, such as a search, has ended.
    pub(super) fn run_shortly(
        &self,
        command: impl AsRef<[u8]>,
        limit: Duration,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Ran> {
        loop {
            match self.try_shortly(command.as_ref(), limit, stop)? {
                Ok(ran) => return Ok(ran),
                Err(busy) => {
                    if !self.wait_for_turn(busy, stop) {
                        return Ok(Ran::Stopped);
                    }
                }
            }
        }
    }

    /// The same for somebody who has something to do before they wait for their turn.
    pub(super) fn try_shortly(
        &self,
        command: &[u8],
        limit: Duration,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Result<Ran, Busy>> {
        let is_ended = || stop() || self.0.is_ending();
        if is_ended() {
            return Ok(Ok(Ran::Stopped));
        }
        let before = self.running();
        let Some(slot) = self.free_slot() else {
            return Ok(Err(Busy(before.max(AT_ONCE))));
        };
        let late = Instant::now() + limit;
        let is_late = || Instant::now() >= late;
        let ran = self.run_in(slot, command, &|| is_ended() || is_late())?;
        let others = before.max(self.running());
        Ok(match ran {
            Ran::Stopped if is_late() && !is_ended() => Ok(Ran::NoAnswer(None)),
            Ran::NoAnswer(Some(255)) if others > 0 => Err(Busy(others)),
            ran => Ok(ran),
        })
    }

    /// Wait until one of the commands that kept another one from running has ended.
    /// `false` when nobody waits for that any more, or the connection has ended.
    pub(super) fn wait_for_turn(&self, Busy(others): Busy, stop: &dyn Fn() -> bool) -> bool {
        // Two that are refused do not make each other try all the time.
        let next = Instant::now() + AGAIN;
        while self.running() >= others || Instant::now() < next {
            if stop() || self.0.is_ending() {
                return false;
            }
            self.0.wait_for_command(TICK);
        }
        true
    }

    fn running(&self) -> usize {
        self.0.count_commands(|count| *count)
    }

    /// Wait until fewer than [`AT_ONCE`] commands run.
    fn slot(&self, stop: &dyn Fn() -> bool) -> Option<Slot<'_>> {
        loop {
            if stop() {
                return None;
            }
            if let Some(slot) = self.free_slot() {
                return Some(slot);
            }
            self.0.wait_for_command(TICK);
        }
    }

    fn free_slot(&self) -> Option<Slot<'_>> {
        let has_room = self.0.count_commands(|count| {
            let has_room = *count < AT_ONCE;
            *count += usize::from(has_room);
            has_room
        });
        has_room.then(|| Slot(&self.0))
    }
}

/// What a server prints before the line with the mark, which is not for the
/// one who takes the output.
struct Heading {
    mark: Vec<u8>,
    text: Vec<u8>,
    /// Whether the mark was there.
    is_over: bool,
}

impl Heading {
    fn new(mark: &str) -> Self {
        Self {
            mark: format!("{mark}\n").into_bytes(),
            text: Vec::new(),
            is_over: false,
        }
    }

    /// Hand over what comes after the mark. False when `take` has enough.
    fn hand_over(&mut self, bytes: &[u8], take: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        if self.is_over {
            return take(bytes);
        }
        // A mark that comes later than that is not looked for.
        let room = OUTPUT.saturating_sub(self.text.len());
        self.text.extend_from_slice(&bytes[..bytes.len().min(room)]);
        let Some(start) = after_mark(&self.text, &self.mark) else {
            return true;
        };
        self.is_over = true;
        let text = std::mem::take(&mut self.text);
        // What did not fit any more belongs to the output as well.
        let rest = &bytes[bytes.len().min(room)..];
        (start == text.len() || take(&text[start..])) && (rest.is_empty() || take(rest))
    }
}

/// Counts lines of a command's error output.
#[derive(Default)]
struct Complaints {
    /// The start of the line that has not ended yet.
    line: Vec<u8>,
    count: u64,
}

impl Complaints {
    fn read(&mut self, bytes: &[u8], is_complaint: &dyn Fn(&[u8]) -> bool) {
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            let text = piece.strip_suffix(b"\n").unwrap_or(piece);
            let room = LINE.saturating_sub(self.line.len());
            self.line.extend_from_slice(&text[..text.len().min(room)]);
            if text.len() < piece.len() {
                self.end_line(is_complaint);
            }
        }
    }

    fn end_line(&mut self, is_complaint: &dyn Fn(&[u8]) -> bool) {
        self.count += u64::from(is_complaint(&self.line));
        self.line.clear();
    }

    /// How many there were, once nothing more comes.
    fn count(mut self, is_complaint: &dyn Fn(&[u8]) -> bool) -> u64 {
        if !self.line.is_empty() {
            self.end_line(is_complaint);
        }
        self.count
    }
}

/// Where the output starts that comes after the line `mark`.
fn after_mark(received: &[u8], mark: &[u8]) -> Option<usize> {
    memchr::memmem::find_iter(received, mark)
        .find(|at| *at == 0 || received[at - 1] == b'\n')
        .map(|at| at + mark.len())
}

#[cfg(test)]
pub(crate) mod tests {
    //! Commands on a real server, which is this computer.

    use super::super::{
        Ssh,
        connect::{
            Connection, Event,
            tests::{logged_in, login, next, target},
        },
        test_server::{Server, config},
        tests::Fixture,
    };
    use super::*;
    use crate::test_support::deadline;
    use std::{
        fs,
        io::Read,
        path::PathBuf,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread,
    };

    thread_local! {
        /// Take the place of [`START`] and [`SHORTLY`] for commands of this thread.
        pub(crate) static LIMITS: Cell<Option<(Duration, Duration)>> =
            const { Cell::new(None) };
    }

    /// A connection to a server where `sh` and other programs are looked up in
    /// a folder of the test first.
    pub(in crate::ssh) struct Shell {
        pub(in crate::ssh) fixture: Fixture,
        ssh: Ssh,
        server: Server,
        pub(in crate::ssh) programs: PathBuf,
        pub(in crate::ssh) connection: Connection,
    }

    impl Shell {
        /// `greeting` is printed at every start of a command, as a start-up file
        /// can do.
        pub(in crate::ssh) fn new(options: &str, greeting: &str) -> Option<Self> {
            let fixture = Fixture::real()?;
            let programs = fixture.root().join("programs");
            fs::create_dir(&programs).unwrap();
            let force = fixture.program(
                "force",
                &format!(
                    "#!/bin/sh\ncase $SSH_ORIGINAL_COMMAND in *sftp*) exec {};; esac\n\
                     printf '%s' '{greeting}'\nPATH='{}':$PATH exec $SSH_ORIGINAL_COMMAND\n",
                    sftp_server(),
                    programs.display(),
                ),
            );
            let server = Server::start(&format!(
                "Subsystem sftp internal-sftp\nForceCommand exec {}\n{options}",
                force.display()
            ))?;
            let known = fixture.home.join("known");
            server.make_known(&known, &server.host());
            let settings = config([server.target("web1", &known)]);
            let ssh = fixture.ssh();
            let connection = ssh.connect(login("web1", settings)).unwrap();
            assert!(!logged_in(&connection));
            Some(Self {
                fixture,
                ssh,
                server,
                programs,
                connection,
            })
        }

        fn run(&self, command: &str) -> Ran {
            run_to_its_end(&self.connection.commands(), command)
                .unwrap_or_else(|| panic!("{command} did not end\n{}", self.server.log()))
        }

        /// Stop `command`, which then ends within `limit`. A machine that is
        /// busy gets more than one try.
        #[track_caller]
        fn cancel(&self, command: &str, limit: Duration, is_running: impl Fn() -> bool) {
            let mut times = (0..5).map(|_| self.time_to_cancel(command, &is_running));
            assert!(times.any(|time| time < limit), "{command}");
        }

        /// Run `command` until `is_running` holds, stop it, and wait until it
        /// does not hold any more.
        #[track_caller]
        fn time_to_cancel(&self, command: &str, is_running: impl Fn() -> bool) -> Duration {
            let stop = AtomicBool::new(false);
            let commands = self.connection.commands();
            thread::scope(|scope| {
                let running = scope.spawn(|| {
                    let stop = || stop.load(Ordering::Acquire);
                    commands.run(command, &stop).unwrap()
                });
                // Also when the wait fails: the scope ends after the command.
                let stops = Stops(&stop);
                wait_until(&is_running);
                drop(stops);
                let stopped = Instant::now();
                assert_eq!(running.join().unwrap(), Ran::Stopped);
                let time = stopped.elapsed();
                wait_until(|| !is_running());
                time
            })
        }
    }

    /// Run `command` as long as a test waits for anything. Nothing, and a list
    /// of what still runs, when it does not end by then.
    fn run_to_its_end(commands: &Commands, command: &str) -> Option<Ran> {
        let until = deadline();
        let is_late = AtomicBool::new(false);
        let stop = || {
            let now_late = Instant::now() >= until;
            if now_late && !is_late.swap(true, Ordering::AcqRel) {
                eprintln!("{}", what_runs());
            }
            now_late
        };
        let ran = commands.run(command, &stop).unwrap();
        (!is_late.into_inner()).then_some(ran)
    }

    /// The processes below this test program, and every `ssh`.
    fn what_runs() -> String {
        let list = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,stat=,args="])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout).into_owned();
        let mut known = vec![std::process::id().to_string()];
        let mut shown = String::new();
        for line in list.lines() {
            let words: Vec<_> = line.split_whitespace().collect();
            let [id, parent, _, program, ..] = words[..] else {
                continue;
            };
            let is_ssh = program.rsplit('/').next().unwrap().starts_with("ssh");
            if is_ssh || known.iter().any(|known| known == parent) {
                known.push(id.into());
                shown += line;
                shown.push('\n');
            }
        }
        shown
    }

    /// Stops a command when this is dropped.
    struct Stops<'a>(&'a AtomicBool);

    impl Drop for Stops<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    pub(in crate::ssh) fn sftp_server() -> &'static str {
        let places = [
            "/usr/lib/openssh/sftp-server",
            "/usr/libexec/sftp-server",
            "/usr/libexec/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
        ];
        let found = places.into_iter().find(|path| fs::exists(path).unwrap());
        found.expect("sftp-server")
    }

    #[track_caller]
    fn wait_until(is_so: impl Fn() -> bool) {
        let until = deadline();
        while !is_so() {
            assert!(Instant::now() < until, "what runs:\n{}", what_runs());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether a program with exactly these arguments runs.
    fn runs(arguments: &str) -> bool {
        let list = std::process::Command::new("ps")
            .args(["-A", "-o", "args="])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout).into_owned();
        list.lines().any(|line| line.trim() == arguments)
    }

    /// A number of seconds to sleep that no other test uses.
    fn seconds() -> u32 {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed) as u32;
        100_000 + (std::process::id() % 100_000) * 100 + next
    }

    fn done(status: i32, output: &str) -> Ran {
        Ran::Done {
            status,
            output: output.into(),
        }
    }

    #[test]
    fn a_word_is_quoted_for_the_shell() {
        assert_eq!(quoted("a b"), "'a b'");
        assert_eq!(quoted("it's $(x) `y`"), r"'it'\''s $(x) `y`'");
    }

    #[test]
    fn a_command_gives_its_output_and_status() {
        for shell in ["dash", "bash"] {
            let Some(shell_path) = ["/bin", "/usr/bin"]
                .iter()
                .map(|folder| format!("{folder}/{shell}"))
                .find(|path| fs::exists(path).unwrap())
            else {
                eprintln!("Skipped: {shell} is missing");
                continue;
            };
            let Some(on) = Shell::new("", "Welcome\nto web1\n") else {
                return;
            };
            std::os::unix::fs::symlink(shell_path, on.programs.join("sh")).unwrap();
            assert_eq!(on.run("sh -c 'echo hi; exit 5'"), done(5, "hi\n"));
            assert_eq!(on.run("true"), done(0, ""));
            assert_eq!(on.connection.commands().are_allowed(), Some(Allowed::Yes));
            assert_eq!(on.run("( printf one; exec printf two )"), done(0, "onetwo"));
            let word = quoted("a ' \" $(echo x) `echo y` \\ \n b");
            assert_eq!(
                on.run(&format!("printf '%s' {word}")),
                done(0, "a ' \" $(echo x) `echo y` \\ \n b")
            );
            assert_eq!(on.server.logins(), 1);

            let sleep = format!("sleep {}", seconds());
            on.cancel(&sleep, CLOSING, || runs(&sleep));
            // Not `yes`: on a Mac it writes over its arguments, which `ps` shows.
            let endless = format!("cat /dev/zero /{}", seconds());
            on.cancel(&endless, CLOSING, || runs(&endless));
            // With the programs that the command has started itself.
            let sleep = format!("sleep {}", seconds());
            let find = format!("find . -maxdepth 0 -exec {sleep} ;");
            let command = format!("find . -maxdepth 0 -exec {sleep} ';'");
            on.cancel(&command, CLOSING, || runs(&sleep) || runs(&find));
            // A `ps` that says nothing: the command itself still ends. What it
            // started keeps the output open, so its `ssh` is ended by a signal.
            on.fixture.program("programs/ps", "#!/bin/sh\n");
            let sleep = format!("sleep {}", seconds());
            let find = format!("find . -maxdepth 0 -exec {sleep} ;");
            let command = format!("find . -maxdepth 0 -exec {sleep} ';'");
            on.cancel(&command, 2 * CLOSING, || runs(&find));
            let killed = std::process::Command::new("pkill")
                .args(["-f", "-x", &sleep])
                .status();
            assert!(killed.unwrap().success());
        }
    }

    #[test]
    fn output_is_taken_while_the_command_runs() {
        let Some(on) = Shell::new("", "Welcome\n") else {
            return;
        };
        let commands = on.connection.commands();
        let room = Cell::new(20 << 20);
        let listen = |command: &str, take: &mut dyn FnMut(&[u8]) -> bool| {
            let mut listener = Listener {
                take,
                is_complaint: &|line| line.starts_with(b"find: ") && line != b"find: x",
                room: &room,
            };
            commands.listen(command, &mut listener, &|| false).unwrap()
        };

        // The command ends after its first output was taken.
        let go = on.fixture.root().join("go");
        let mut taken = Vec::new();
        let command = format!(
            "( echo first; while [ ! -e {} ]; do sleep 0.02; done; exec echo second )",
            go.display()
        );
        let heard = listen(&command, &mut |bytes| {
            if taken.is_empty() {
                assert_eq!(bytes, b"first\n");
                fs::write(&go, "").unwrap();
            }
            taken.extend_from_slice(bytes);
            true
        });
        let quiet = Heard::Done {
            status: 0,
            complaints: 0,
        };
        assert_eq!((heard, &*taken), (quiet, &b"first\nsecond\n"[..]));

        // More than `run` keeps.
        let mut length = 0;
        let command = "head -c 3000000 /dev/zero";
        let heard = listen(command, &mut |bytes| {
            length += bytes.len();
            true
        });
        assert_eq!((heard, length), (quiet, 3_000_000));

        // Of the lines of the error output, those that count.
        let command = "( { echo find: a; echo find: x; echo other: b; seq 100000; \
                       printf 'find: c' ; } >&2; exec sh -c 'exit 1' )";
        assert_eq!(
            listen(command, &mut |_| true),
            Heard::Done {
                status: 1,
                complaints: 2
            }
        );

        // Enough of it ends the command.
        let endless = format!("cat /dev/zero /{}", seconds());
        let mut calls = 0;
        let heard = listen(&endless, &mut |_| {
            calls += 1;
            false
        });
        assert_eq!((heard, calls), (Heard::Enough, 1));
        wait_until(|| !runs(&endless));

        // So does output of either kind that has no end.
        for to in ["", " >&2"] {
            room.set(10_000_000);
            let endless = format!("cat /dev/zero /{}", seconds());
            let heard = listen(&format!("( exec {endless}{to} )"), &mut |_| true);
            assert_eq!((heard, room.get()), (Heard::Enough, 0), "{to}");
            wait_until(|| !runs(&endless));
        }
    }

    /// A command that is about to start a program when it is cancelled.
    #[test]
    fn a_cancelled_command_starts_nothing_more() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        let sleep = format!("sleep {}", seconds());
        let path = |name| on.fixture.root().join(name).display().to_string();
        let (started, listed) = (path("started"), path("listed"));
        on.fixture.program(
            "programs/late",
            &format!("#!/bin/sh\n: >'{started}'\nwhile [ ! -e '{listed}' ]; do :; done\n{sleep}\n"),
        );
        on.fixture.program(
            "programs/ps",
            &format!(
                "#!/bin/sh\nlist=$(PATH=/bin:/usr/bin ps \"$@\")\n: >'{listed}'\nsleep 0.5\n\
                 printf '%s\\n' \"$list\"\n"
            ),
        );
        let stop = || fs::exists(&started).unwrap();
        let commands = on.connection.commands();
        assert_eq!(commands.run("late", &stop).unwrap(), Ran::Stopped);
        wait_until(|| fs::exists(&listed).unwrap());
        assert!(!runs(&sleep));
        wait_until(|| !runs(&format!("/bin/sh {}", path("programs/late"))));
        assert!(!runs(&sleep));
    }

    /// However deep a program is that was started, it ends, and is not left
    /// stopped.
    #[test]
    fn a_cancelled_command_ends_all_that_it_started() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        for _ in 0..15 {
            let sleep = format!("sleep {}", seconds());
            let inner = format!("sh -c {}; :", quoted(&format!("{sleep}; :")));
            let command = format!("sh -c {}", quoted(&inner));
            on.cancel(&command, CLOSING, || {
                runs(&sleep) || runs(&format!("sh -c {sleep}; :"))
            });
        }
    }

    /// `sh` runs nothing before it has read the whole script, so that no part
    /// of it is taken for input.
    #[test]
    fn a_script_in_two_pieces_runs_once_and_whole() {
        let script = script("MARK", b"echo hi");
        for cut in [20, script.len() / 2, script.len() - 5] {
            let mut sh = std::process::Command::new("sh")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let input = sh.stdin.take().unwrap();
            send(&input, &script[..cut], SEND).unwrap();
            thread::sleep(Duration::from_millis(100));
            send(&input, &script[cut..], SEND).unwrap();
            let mut output = String::new();
            let mut pipe = sh.stdout.take().unwrap();
            pipe.read_to_string(&mut output).unwrap();
            assert_eq!(output, "MARK\nhi\n");
            assert!(sh.wait().unwrap().success());
            drop(input);
        }
    }

    #[test]
    fn four_commands_run_at_a_time() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        let folder = on.fixture.root().join("started");
        fs::create_dir(&folder).unwrap();
        let started = || fs::read_dir(&folder).unwrap().count();
        let go = on.fixture.root().join("go");
        let commands = on.connection.commands();
        thread::scope(|scope| {
            for index in 0..5 {
                let (commands, folder, go) = (&commands, &folder, &go);
                scope.spawn(move || {
                    let command = format!(
                        "( : > {}/{index}; while [ ! -e {} ]; do sleep 0.02; done; exec true )",
                        folder.display(),
                        go.display()
                    );
                    assert_eq!(run_to_its_end(commands, &command), Some(done(0, "")));
                });
            }
            wait_until(|| started() == 4);
            thread::sleep(Duration::from_millis(300));
            assert_eq!(started(), 4);
            fs::write(&go, "").unwrap();
        });
        assert_eq!(started(), 5);
    }

    #[test]
    fn a_command_never_logs_in_by_itself() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        let mut ssh = on.connection.commands().0.command().unwrap();
        ssh.args(["-T", "web1", "sh"]).stdin(Stdio::null());
        on.connection.end();
        assert!(matches!(next(&on.connection), Event::Ended(_)));
        assert_eq!(on.run("true"), Ran::Stopped);
        // As if the connection had ended a moment after the look at it.
        let output = ssh.output().unwrap();
        assert_eq!(output.status.code(), Some(255));
        assert_eq!(on.server.logins(), 1);
    }

    #[test]
    fn a_killed_connection_logs_in_no_more() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        let mut ssh = on.connection.commands().0.command().unwrap();
        ssh.args(["-T", "web1", "sh"]).stdin(Stdio::null());
        // The file and the socket's name stay, as after `kill -9`.
        let arguments: Vec<_> = ssh.get_args().map(ToOwned::to_owned).collect();
        let file = PathBuf::from(&arguments[1]);
        let kept = fs::read(&file).unwrap();
        on.server.stop_connections();
        assert!(matches!(next(&on.connection), Event::Dropped(_)));
        fs::write(&file, kept).unwrap();
        let output = ssh.output().unwrap();
        assert_eq!(output.status.code(), Some(255));
        assert_eq!(on.server.logins(), 1);
    }

    #[test]
    fn one_channel_is_for_file_transfer() {
        let Some(on) = Shell::new("MaxSessions 1\n", "") else {
            return;
        };
        assert_eq!(on.run("echo"), Ran::NoAnswer(Some(255)));
        assert_eq!(on.connection.commands().are_allowed(), Some(Allowed::No));
        thread::sleep(Duration::from_millis(300));
        assert!(on.connection.event().is_none(), "it stays logged in");
    }

    #[test]
    fn a_command_that_is_ended_on_the_server_ends_nothing_else() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        assert_eq!(
            on.run("( kill -9 $$; exec true )"),
            Ran::Done {
                status: 255,
                output: vec![]
            }
        );
        assert_eq!(on.run("echo still here"), done(0, "still here\n"));
        assert!(on.connection.event().is_none());
    }

    #[test]
    fn a_missing_socket_ends_the_connection() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        let ssh = on.connection.commands().0.command().unwrap();
        let socket = ssh
            .get_args()
            .find_map(|argument| argument.to_str()?.strip_prefix("ControlPath="))
            .unwrap();
        fs::remove_file(socket).unwrap();
        assert_eq!(on.run("true"), Ran::Stopped);
        match next(&on.connection) {
            Event::Dropped(reason) => assert_eq!(reason, "the connection ended"),
            other => panic!("{other:?}"),
        }
        assert_eq!(on.server.logins(), 1);
    }

    /// The end can be the user's wish, or the end of ede.
    #[test]
    fn the_end_of_the_connection_ends_its_commands() {
        for ede_ends in [false, true] {
            let Some(on) = Shell::new("", "") else {
                return;
            };
            let sleep = format!("sleep {}", seconds());
            let commands = on.connection.commands();
            thread::scope(|scope| {
                let running = scope.spawn(|| run_to_its_end(&commands, &sleep));
                wait_until(|| runs(&sleep));
                if ede_ends {
                    on.ssh.close();
                    // Nothing waits for the threads of ede any more.
                    assert_eq!(on.fixture.left(), 0);
                } else {
                    on.connection.end();
                }
                assert_eq!(running.join().unwrap(), Some(Ran::Stopped));
            });
            assert!(matches!(next(&on.connection), Event::Ended(_)));
            wait_until(|| !runs(&sleep));
            on.server.wait_until_idle();
        }
    }

    /// A command that ought to be over soon, on a server that has other ideas.
    #[test]
    fn a_short_command_without_an_end_gives_no_answer() {
        let Some(shell) = Shell::new("", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let limit = Duration::from_millis(500);
        let run = |command: &str, limit, stop: bool| {
            let ran = commands.run_shortly(command, limit, &|| stop);
            ran.unwrap()
        };
        assert_eq!(run("yes", limit, false), Ran::NoAnswer(None));
        assert_eq!(run("yes", limit, true), Ran::Stopped);
        let done = run("echo", Duration::from_secs(60), false);
        assert!(matches!(done, Ran::Done { status: 0, .. }));
    }

    /// A start-up file can take longer than a search waits. A save waits longer, and
    /// what it learns counts from then on.
    #[test]
    fn a_slow_login_is_asked_once_more() {
        let Some(shell) = Shell::new("", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let ask = || commands.ask(b"echo hi", &|| false).unwrap().unwrap();
        let sh = |script: &str| {
            shell
                .fixture
                .program("programs/sh", &format!("#!/bin/sh\n{script}\n"));
        };
        sh("sleep 1; exec /bin/sh");
        LIMITS.set(Some((Duration::from_millis(200), SHORTLY)));
        assert_eq!(commands.are_allowed(), Some(Allowed::NoAnswer));
        assert_eq!(commands.are_allowed(), Some(Allowed::NoAnswer));
        assert_eq!(ask(), Some(done(0, "hi\n")));
        assert_eq!(commands.are_allowed(), Some(Allowed::Yes));
        // A slow answer after that is none to this command alone.
        LIMITS.set(Some((
            Duration::from_millis(200),
            Duration::from_millis(200),
        )));
        assert_eq!(ask(), Some(Ran::NoAnswer(None)));
        assert_eq!(commands.are_allowed(), Some(Allowed::Yes));
        LIMITS.set(None);
    }

    /// A shell that never answers holds up one save, and not each one. A server that
    /// refuses a command can be short of something, so it is asked again each time.
    #[test]
    fn a_login_without_an_answer_is_known_after_a_save() {
        let Some(shell) = Shell::new("", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let ask = || commands.ask(b"echo hi", &|| false).unwrap().unwrap();
        shell
            .fixture
            .program("programs/sh", "#!/bin/sh\nexec cat >/dev/null\n");
        LIMITS.set(Some((Duration::from_millis(1), Duration::from_secs(2))));
        assert_eq!(commands.are_allowed(), Some(Allowed::NoAnswer));
        assert!(!commands.known().unwrap().is_final);
        assert_eq!(ask(), None);
        assert!(commands.known().unwrap().is_final);
        shell
            .fixture
            .program("programs/sh", "#!/bin/sh\nexec /bin/sh\n");
        assert_eq!(ask(), None, "it is not asked again");
        LIMITS.set(None);

        let Some(shell) = Shell::new("MaxSessions 1\n", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let ran = commands.ask(b"echo hi", &|| false).unwrap().unwrap();
        assert_eq!(ran, None);
        assert_eq!(commands.are_allowed(), Some(Allowed::No));
        assert!(!commands.known().unwrap().is_final);
    }

    /// A server that allows one command at a time refuses the second one. That is
    /// no answer to it, and it runs once the first one has ended.
    #[test]
    fn a_short_command_waits_for_its_turn() {
        let Some(shell) = Shell::new("MaxSessions 1\n", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let sleep = format!("sleep {}", seconds());
        let minute = Duration::from_secs(60);
        // Here the connection itself has the one channel. It allows no command
        // however long anybody waits.
        assert_eq!(
            commands.run_shortly("true", minute, &|| false).unwrap(),
            Ran::NoAnswer(Some(255))
        );

        let Some(shell) = Shell::new("MaxSessions 2\n", "") else {
            return;
        };
        let commands = shell.connection.commands();
        let is_over = AtomicBool::new(false);
        let gave_up = AtomicBool::new(false);
        let stop = || gave_up.load(Ordering::Relaxed);
        thread::scope(|scope| {
            let long = scope.spawn(|| commands.run(&sleep, &|| is_over.load(Ordering::Relaxed)));
            wait_until(|| runs(&sleep));
            assert_eq!(
                commands.run("true", &|| false).unwrap(),
                Ran::NoAnswer(Some(255))
            );
            let short = scope.spawn(|| commands.run_shortly("echo hi", minute, &|| false));
            let other = scope.spawn(|| commands.run_shortly("echo hi", minute, &stop));
            thread::sleep(Duration::from_millis(500));
            assert!(!short.is_finished() && !other.is_finished());
            gave_up.store(true, Ordering::Relaxed);
            assert_eq!(other.join().unwrap().unwrap(), Ran::Stopped);
            is_over.store(true, Ordering::Relaxed);
            assert_eq!(short.join().unwrap().unwrap(), done(0, "hi\n"));
            assert_eq!(long.join().unwrap().unwrap(), Ran::Stopped);
        });
    }

    /// Text that a start-up file prints is not taken for output.
    #[test]
    fn output_starts_after_the_line_with_the_mark() {
        assert_eq!(after_mark(b"MARK\nx", b"MARK\n"), Some(5));
        assert_eq!(after_mark(b"hello\nMARK\n", b"MARK\n"), Some(11));
        assert_eq!(after_mark(b"no MARK\nMARK\n", b"MARK\n"), Some(13));
        assert_eq!(after_mark(b"no MARK\n", b"MARK\n"), None);
        assert_eq!(after_mark(b"MARK", b"MARK\n"), None);
    }

    #[test]
    fn a_heading_in_pieces_is_not_handed_over() {
        let whole = b"Welcome\nMARK\none two";
        for size in [1, 3, 9, 100] {
            let mut heading = Heading::new("MARK");
            let mut taken = Vec::new();
            for piece in whole.chunks(size) {
                assert!(heading.hand_over(piece, &mut |bytes| {
                    taken.extend_from_slice(bytes);
                    true
                }));
            }
            assert_eq!((heading.is_over, &*taken), (true, &b"one two"[..]));
        }
        // A heading without an end does not grow forever.
        let mut heading = Heading::new("MARK");
        for _ in 0..3 {
            assert!(heading.hand_over(&vec![b'x'; OUTPUT], &mut |_| panic!()));
        }
        assert_eq!((heading.is_over, heading.text.len()), (false, OUTPUT));
    }

    #[test]
    fn a_shell_that_fails_is_of_no_use() {
        let Some(on) = Shell::new("", "") else {
            return;
        };
        // It gives the line with the mark and does nothing after it.
        let shell = "#!/bin/sh\nread -r line; read -r line; eval \"$line\"; exit 134\n";
        on.fixture.program("programs/sh", shell);
        assert_eq!(on.run("echo"), done(134, ""));
        assert_eq!(
            on.connection.commands().are_allowed(),
            Some(Allowed::NoAnswer)
        );
    }

    #[test]
    fn a_server_that_answers_no_command() {
        // Its command prints a line and ends with 1.
        let fixture = super::super::connect::tests::stand_in("greet; serve");
        let settings = config([target("web1")]);
        let connection = fixture.ssh().connect(login("web1", settings)).unwrap();
        assert!(!logged_in(&connection));
        assert_eq!(connection.commands().are_allowed(), Some(Allowed::No));
    }
}
