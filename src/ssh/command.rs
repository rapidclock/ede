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
    connect::Shared,
    pipe::{self, never_wait, send},
    process::{CLOSING, Process},
};
use nix::poll::PollFlags;
use std::{
    io::{self, Read},
    os::fd::AsFd,
    process::Stdio,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

/// How many commands run on a connection at a time.
const AT_ONCE: usize = 4;
/// How long a command can take to start.
const START: Duration = Duration::from_secs(10);
/// How long the script can take to go into the pipe.
const SEND: Duration = Duration::from_secs(10);
/// How often a waiting thread looks at whether to stop.
const TICK: Duration = Duration::from_millis(20);
/// The most that is kept of a command's output.
const OUTPUT: usize = 1024 * 1024;

/// `text` as one word for `sh`, whatever it holds.
pub(crate) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The script that runs `command` and ends it when the input closes. It prints
/// `mark` first, so that text which the server prints before is told apart.
///
/// A command of several steps has the form `( STEPS; exec LAST )`, so that the
/// process that is ended is the last program and no shell around it.
fn script(mark: &str, command: &str) -> String {
    // The braces make `sh` read all of it before it runs any of it. `cat`
    // waits until the input closes. `ps` names the programs that the command
    // started itself.
    format!(
        r#"{{
printf '%s\n' {mark}
exec 3<&0
{command} 3<&- </dev/null &
p=$!
( cat <&3 >/dev/null 2>&1
  c=$(ps -A -o pid= -o ppid= 2>/dev/null |
      awk -v p="$p" '$2 == p {{ print $1 }}')
  kill "$p" $c 2>/dev/null ) &
w=$!
wait "$p"; s=$?
kill "$w" 2>/dev/null
exit "$s"
}}
"#
    )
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

/// Whether a login allows commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Allowed {
    Yes,
    /// Only file transfer.
    No,
    /// The first command gave no answer, which counts as no.
    NoAnswer,
}

/// Runs commands on the server of one connection. Clones share the
/// connection.
#[derive(Clone)]
pub(crate) struct Commands(pub(super) Arc<Shared>);

/// The right to run one command.
struct Slot<'a>(&'a Shared);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.count_commands(|count| *count -= 1);
    }
}

impl Commands {
    /// Whether the login allows commands. This waits for the first command of
    /// the connection, and answers at once afterwards.
    pub(crate) fn are_allowed(&self) -> Allowed {
        *self
            .0
            .allowed
            .get_or_init(|| match self.run("echo", &|| false) {
                Ok(Ran::Done { .. }) => Allowed::Yes,
                Ok(Ran::NoAnswer(None)) => Allowed::NoAnswer,
                _ => Allowed::No,
            })
    }

    /// Run `command` in `sh` on the server and wait for its end, until `stop`
    /// says that nobody waits for it. An exit status never ends the
    /// connection.
    pub(crate) fn run(&self, command: &str, stop: &dyn Fn() -> bool) -> io::Result<Ran> {
        let shared = &*self.0;
        let stop = || shared.is_ending() || stop();
        let Some(_slot) = self.slot(&stop) else {
            return Ok(Ran::Stopped);
        };
        let Some(mut ssh) = shared.command() else {
            // Without its socket, `ssh` would log in once more.
            return Ok(Ran::Stopped);
        };
        let mark = random()?;
        ssh.args(["-T", &shared.name, "sh"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = Process::start(&mut ssh)?;
        let input = process.child.stdin.take().expect("a pipe");
        let mut output = process.child.stdout.take().expect("a pipe");
        never_wait(&input)?;
        never_wait(&output)?;
        // An `ssh` that has ended can not take it. Its status says so below.
        let _ = send(&input, script(&mark, command).as_bytes(), SEND);

        let late = Instant::now() + START;
        let mark = format!("{mark}\n");
        let mut received = Vec::new();
        // Where the command's own output starts.
        let mut start = None;
        let mut is_open = true;
        loop {
            // Asked before reading: what an ended process wrote is there.
            let status = process.status();
            is_open = is_open && read(&mut output, &mut received)?;
            if start.is_none() {
                start = after_mark(&received, mark.as_bytes());
            }
            if let Some(status) = status {
                let status = status.unwrap_or(255);
                return Ok(match start {
                    Some(start) => Ran::Done {
                        status,
                        output: received.split_off(start),
                    },
                    None => Ran::NoAnswer(Some(status)),
                });
            }
            let is_late = start.is_none() && Instant::now() >= late;
            if is_late || stop() {
                drop(input);
                process.end(CLOSING, || {});
                return Ok(if is_late {
                    Ran::NoAnswer(None)
                } else {
                    Ran::Stopped
                });
            }
            if is_open {
                pipe::wait(&[(output.as_fd(), PollFlags::POLLIN)], Some(TICK));
            } else {
                std::thread::sleep(TICK / 4);
            }
        }
    }

    /// Wait until fewer than [`AT_ONCE`] commands run.
    fn slot(&self, stop: &dyn Fn() -> bool) -> Option<Slot<'_>> {
        loop {
            if stop() {
                return None;
            }
            let has_room = self.0.count_commands(|count| {
                let has_room = *count < AT_ONCE;
                *count += usize::from(has_room);
                has_room
            });
            if has_room {
                return Some(Slot(&self.0));
            }
            self.0.wait_for_command(TICK);
        }
    }
}

/// Where the output starts that comes after the line `mark`.
fn after_mark(received: &[u8], mark: &[u8]) -> Option<usize> {
    memchr::memmem::find_iter(received, mark)
        .find(|at| *at == 0 || received[at - 1] == b'\n')
        .map(|at| at + mark.len())
}

/// Read what is there. False at the end. What is over the limit is dropped.
fn read(output: &mut impl Read, received: &mut Vec<u8>) -> io::Result<bool> {
    let mut buffer = [0; 8192];
    loop {
        match output.read(&mut buffer) {
            Ok(0) => return Ok(false),
            Ok(count) => {
                let room = OUTPUT.saturating_sub(received.len());
                received.extend_from_slice(&buffer[..count.min(room)]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
