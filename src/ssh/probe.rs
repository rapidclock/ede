//! Runs `ssh` to ask it something, and reads what it says.
//!
//! `ssh -V` tells the version, and `ssh -G` the values that `ssh` would use
//! for a host. Neither connects. Both are given a time limit, because the
//! user's ssh config can start programs (`Match exec`) and look up names.

use super::options::Origin;
use nix::{
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// How long `ssh` can take to answer.
pub(crate) const LIMIT: Duration = Duration::from_secs(5);
/// What to say when it took longer.
pub(crate) const NO_ANSWER: &str = "ssh did not answer in 5 seconds";
/// How often a waiting thread looks at the process and at whether to stop.
const TICK: Duration = Duration::from_millis(5);
/// The most that is kept of each output stream.
const OUTPUT: usize = 1024 * 1024;

/// A version of OpenSSH. Later ones compare greater.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Version(u32, u32);

/// The oldest version that ede can use. It marks questions that a server
/// wrote, and `SSH_ASKPASS_REQUIRE` exists since 8.4.
const OLDEST: Version = Version(8, 5);

impl Version {
    /// OpenSSH `major`.`minor`.
    pub(crate) const fn new(major: u32, minor: u32) -> Self {
        Self(major, minor)
    }

    /// Read the line of `ssh -V`, such as `OpenSSH_9.6p1 Ubuntu-3, OpenSSL
    /// 3.0.13`.
    fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix("OpenSSH_")?;
        let number = |text: &str| {
            let digits = text.bytes().take_while(u8::is_ascii_digit).count();
            text[..digits].parse().ok()
        };
        let (major, minor) = rest.split_once('.')?;
        Some(Self(major.parse().ok()?, number(minor)?))
    }
}

/// Which `ssh` is on this computer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Found {
    /// One that ede can use.
    Usable(Version),
    /// None.
    Missing,
    /// One that is too old, or another program: the line it prints for `-V`.
    Unusable(String),
    /// One that could not be started or did not answer: why.
    Failed(String),
}

impl Found {
    /// Read the result of `ssh -V`, which prints to standard error.
    pub(super) fn from_run(run: io::Result<Ended>) -> Self {
        match run {
            Ok(Ended::Exited {
                output, messages, ..
            }) => {
                let text = String::from_utf8_lossy(&messages).into_owned()
                    + &String::from_utf8_lossy(&output);
                let line = text
                    .lines()
                    .find(|line| line.starts_with("OpenSSH_"))
                    .or_else(|| text.lines().find(|line| !line.trim().is_empty()))
                    .unwrap_or("nothing");
                match Version::parse(line) {
                    Some(version) if version >= OLDEST => Self::Usable(version),
                    _ => Self::Unusable(line.trim().to_owned()),
                }
            }
            Ok(Ended::Stopped) => Self::Failed(NO_ANSWER.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::Missing,
            Err(error) => Self::Failed(format!("ssh did not start: {error}")),
        }
    }

    /// Why ede can not use it, in a few words for the end of a sentence.
    pub(crate) fn problem(&self) -> Option<String> {
        match self {
            Self::Usable(_) => None,
            Self::Missing => Some("ssh was not found".into()),
            Self::Unusable(_) => self.advice(),
            Self::Failed(reason) => Some(reason.clone()),
        }
    }

    /// What the user should know, for the top of the SSH pages.
    pub(crate) fn advice(&self) -> Option<String> {
        match self {
            Self::Usable(_) => None,
            Self::Missing => Some(
                "ssh was not found on this computer. Install OpenSSH to connect to servers.".into(),
            ),
            Self::Unusable(line) => Some(format!("OpenSSH 8.5 or newer is needed. Found: {line}")),
            Self::Failed(reason) => Some(reason.clone()),
        }
    }
}

/// How a run of `ssh` ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Ended {
    /// By itself.
    Exited {
        /// Whether the exit status was 0.
        success: bool,
        /// Standard output.
        output: Vec<u8>,
        /// Standard error.
        messages: Vec<u8>,
    },
    /// It was ended, because the time was up or because `stop` said so.
    Stopped,
}

/// Run `command` without input, and collect what it prints.
///
/// It is ended, together with the programs it started, when it still runs at
/// `until` or once `stop` is true.
pub(super) fn run(
    mut command: Command,
    until: Instant,
    stop: &dyn Fn() -> bool,
) -> io::Result<Ended> {
    // In a process group of its own, so that a `Match exec` program can be
    // ended with it, and so that Ctrl+C in ede's terminal does not reach it.
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut output = Stream::new(child.stdout.take());
    let mut messages = Stream::new(child.stderr.take());
    let result = follow(&mut child, &mut output, &mut messages, until, stop);
    match result {
        Ok(Some(success)) => Ok(Ended::Exited {
            success,
            output: output.kept,
            messages: messages.kept,
        }),
        other => {
            // Nobody has waited for the child yet, so its number, which is
            // also the group's, is still its own.
            let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            let _ = child.wait();
            other.map(|_| Ended::Stopped)
        }
    }
}

/// Read both streams until the child ends. `None` when it must be ended.
fn follow(
    child: &mut Child,
    output: &mut Stream<impl Read + AsFd>,
    messages: &mut Stream<impl Read + AsFd>,
    until: Instant,
    stop: &dyn Fn() -> bool,
) -> io::Result<Option<bool>> {
    output.never_wait()?;
    messages.never_wait()?;
    loop {
        // Asked before reading: what an ended child wrote is in the pipes. A
        // program it left running can hold them open, so their end is not
        // waited for.
        let status = child.try_wait()?;
        output.read()?;
        messages.read()?;
        if let Some(status) = status {
            return Ok(Some(status.success()));
        }
        if stop() || Instant::now() >= until {
            return Ok(None);
        }
        let mut waiting: Vec<_> = [
            output.pipe.as_ref().map(AsFd::as_fd),
            messages.pipe.as_ref().map(AsFd::as_fd),
        ]
        .into_iter()
        .flatten()
        .map(|pipe| PollFd::new(pipe, PollFlags::POLLIN))
        .collect();
        if waiting.is_empty() {
            thread::sleep(TICK);
        } else {
            let _ = poll(&mut waiting, PollTimeout::from(TICK.as_millis() as u8));
        }
    }
}

/// One of the child's output streams.
struct Stream<P> {
    /// `None` once it has ended.
    pipe: Option<P>,
    /// The start of what came.
    kept: Vec<u8>,
}

impl<P: Read + AsFd> Stream<P> {
    fn new(pipe: Option<P>) -> Self {
        Self {
            pipe,
            kept: Vec::new(),
        }
    }

    /// Let a read of an empty pipe return at once.
    fn never_wait(&self) -> io::Result<()> {
        if let Some(pipe) = &self.pipe {
            let flags = OFlag::from_bits_retain(fcntl(pipe, FcntlArg::F_GETFL)?);
            fcntl(pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        }
        Ok(())
    }

    /// Take what is there, at most [`OUTPUT`] in one call. What is over the
    /// limit is read and dropped, so that the child can go on.
    fn read(&mut self) -> io::Result<()> {
        let mut buffer = [0; 8192];
        for _ in 0..OUTPUT / buffer.len() {
            let Some(pipe) = &mut self.pipe else {
                return Ok(());
            };
            match pipe.read(&mut buffer) {
                Ok(0) => self.pipe = None,
                Ok(count) => {
                    let room = OUTPUT - self.kept.len();
                    self.kept.extend_from_slice(&buffer[..count.min(room)]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Whether `ssh` read its configuration a second time, by the messages it
/// writes at the level that ede sets.
pub(super) fn reads_twice(messages: &[u8]) -> bool {
    messages
        .split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(b"debug1: ") && line.ends_with(b"re-parsing configuration"))
}

/// The lines of `ssh -G`: a keyword in small letters and its value.
pub(super) fn values(output: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

/// A configuration that `ssh` refuses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Refusal {
    /// The part of ede's settings that the message is about, when `ssh` named
    /// a line that came from there.
    pub origin: Option<Origin>,
    /// `ssh: ` and the words of `ssh`.
    pub text: String,
}

/// Find the first message of `ssh` about its configuration, and the part of
/// ede's settings that caused it. `origins` belongs to the lines of `file`.
pub(super) fn refusal(messages: &[u8], file: &Path, origins: &[Option<Origin>]) -> Refusal {
    let lines: Vec<&[u8]> = messages
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| {
            // Progress notes, and the count of faults at the end.
            !line.is_empty()
                && !line.starts_with(b"debug")
                && !line.starts_with(b"OpenSSH_")
                && memchr::memmem::find(line, b": terminating, ").is_none()
        })
        .collect();
    // `FILE: line 7: …` or `FILE line 7: …`, depending on the fault.
    let in_file = |line: &[u8]| {
        let rest = line.strip_prefix(file.as_os_str().as_bytes())?;
        let rest = rest.strip_prefix(b":").unwrap_or(rest);
        let rest = std::str::from_utf8(rest.strip_prefix(b" line ")?).ok()?;
        let (number, text) = rest.split_once(": ")?;
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        Some((origins.get(index)?.clone(), text.to_owned()))
    };
    // A program of a `Match exec` line can write here too, before `ssh` does.
    if let Some((origin, text)) = lines.iter().find_map(|line| in_file(line)) {
        return Refusal {
            origin,
            text: format!("ssh: {text}"),
        };
    }
    let text = lines
        .iter()
        .find(|line| memchr::memmem::find(line, b" line ").is_some())
        .or(lines.first())
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .unwrap_or_else(|| "refused the configuration without saying why".into());
    Refusal {
        origin: None,
        text: format!("ssh: {text}"),
    }
}
