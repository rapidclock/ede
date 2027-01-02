//! Runs `ssh` to ask it something, and reads what it says.
//!
//! `ssh -V` tells the version, and `ssh -G` the values that `ssh` would use
//! for a host. Neither connects. Both are given a time limit, because the
//! user's ssh config can start programs (`Match exec`) and look up names.

use super::{options::Origin, pipe::never_wait, process::end_with};
use nix::{
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::{Signal, killpg},
    unistd::{Pid, getpid},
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
    let ede = getpid();
    // SAFETY: this can be called between `fork` and `exec`. It takes no memory
    // and no lock.
    unsafe {
        command.pre_exec(move || end_with(ede));
    }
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
    for pipe in [
        output.pipe.as_ref().map(AsFd::as_fd),
        messages.pipe.as_ref().map(AsFd::as_fd),
    ] {
        pipe.map_or(Ok(()), never_wait)?;
    }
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
        // A line of a message ends with a carriage return as well.
        .map(<[u8]>::trim_ascii_end)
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

/// The first value of `key` in what [`values`] returned.
pub(super) fn value<'a>(values: &'a [(String, String)], key: &str) -> Option<&'a str> {
    let found = values.iter().find(|(other, _)| other == key);
    found.map(|(_, value)| value.as_str())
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

impl Refusal {
    /// What `ssh` says when it could not look a name up that it has to
    /// (`CanonicalizeFallbackLocal no`). No option is wrong then.
    pub(super) fn unresolved(&self) -> Option<&str> {
        let text = self.text.strip_prefix("ssh: ssh: ")?;
        text.starts_with("Could not resolve host ").then_some(text)
    }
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

#[cfg(test)]
mod tests {
    use super::super::options::{Part, Slot};
    use super::*;
    use std::ffi::OsStr;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    fn soon() -> Instant {
        Instant::now() + crate::test_support::timeout()
    }

    /// C7: `ssh -V` as different systems print it.
    #[test]
    fn versions_are_read_and_compared() {
        for (line, expected) in [
            (
                "OpenSSH_9.6p1 Ubuntu-3ubuntu13.5, OpenSSL 3.0.13",
                Some((9, 6)),
            ),
            ("OpenSSH_10.2p1, LibreSSL 3.3.6", Some((10, 2))),
            ("OpenSSH_8.5", Some((8, 5))),
            ("OpenSSH_for_Windows_9.5p1, LibreSSL 3.8.2", None),
            ("Dropbear v2022.83", None),
            ("OpenSSH_9", None),
            ("", None),
        ] {
            let expected = expected.map(|(major, minor)| Version::new(major, minor));
            assert_eq!(Version::parse(line), expected, "{line}");
        }
        assert!(Version::new(8, 10) > Version::new(8, 9));
        assert!(Version::new(10, 0) > Version::new(9, 9));
    }

    /// C7: which `ssh` ede can use, and what it says about any other.
    #[test]
    fn an_unusable_ssh_is_named() {
        let ask = |script: &str| Found::from_run(run(shell(script), soon(), &|| false));
        assert_eq!(
            ask("echo OpenSSH_8.5p1, x >&2"),
            Found::Usable(Version::new(8, 5))
        );
        // A warning of another program comes before.
        assert_eq!(
            ask("echo warning >&2; echo OpenSSH_9.9 >&2"),
            Found::Usable(Version::new(9, 9))
        );
        for (script, line) in [
            ("echo OpenSSH_8.4p1, x >&2", "OpenSSH_8.4p1, x"),
            ("echo; echo ' BusyBox '; exit 1", "BusyBox"),
            ("exit 1", "nothing"),
        ] {
            let found = ask(script);
            assert_eq!(found, Found::Unusable(line.into()));
            assert_eq!(
                found.advice(),
                Some(format!("OpenSSH 8.5 or newer is needed. Found: {line}"))
            );
            assert_eq!(found.problem(), found.advice());
        }
        let missing = Command::new("/nonexistent/ssh");
        let found = Found::from_run(run(missing, soon(), &|| false));
        assert_eq!(found.problem().unwrap(), "ssh was not found");
        assert_eq!(
            found.advice().unwrap(),
            "ssh was not found on this computer. Install OpenSSH to connect to servers."
        );
    }

    /// Both streams are read while the program runs, however much comes, and
    /// only the start of each is kept.
    #[test]
    fn long_output_does_not_hold_the_program_up() {
        let script = "head -c 3000000 /dev/zero; head -c 3000000 /dev/zero >&2; echo end >&2";
        let Ended::Exited {
            success,
            output,
            messages,
        } = run(shell(script), soon(), &|| false).unwrap()
        else {
            panic!("stopped");
        };
        assert!(success);
        assert_eq!((output.len(), messages.len()), (OUTPUT, OUTPUT));
    }

    /// C7: when the time is up, or ede ends, the program goes with everything
    /// that it started.
    #[test]
    fn a_program_that_takes_too_long_is_ended() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("numbers");
        // The inner `sleep` stands for a program of a `Match exec` line. It
        // ignores what a closed terminal or a polite request would do.
        let script = format!(
            "trap '' TERM HUP INT; (trap '' TERM HUP INT; sleep 60) & echo $$ $! > {0}.new; \
             mv {0}.new {0}; wait",
            file.display()
        );
        for by_time in [true, false] {
            let _ = std::fs::remove_file(&file);
            let started = Instant::now();
            let until = match by_time {
                true => started + Duration::from_millis(500),
                false => soon(),
            };
            let stop = || !by_time && file.exists();
            assert_eq!(run(shell(&script), until, &stop).unwrap(), Ended::Stopped);
            let text = std::fs::read_to_string(&file).unwrap();
            let deadline = crate::test_support::deadline();
            for number in text.split_whitespace() {
                let pid = Pid::from_raw(number.parse().unwrap());
                while nix::sys::signal::kill(pid, None).is_ok() && !is_zombie(pid) {
                    assert!(Instant::now() < deadline, "{number} runs on");
                    thread::sleep(TICK);
                }
            }
        }
    }

    /// A program that ended but was not collected yet by its new parent, which
    /// in a container can be never.
    fn is_zombie(pid: Pid) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|text| text.rsplit_once(") ").is_some_and(|x| x.1.starts_with('Z')))
    }

    /// A program left running in the background does not hold up the answer,
    /// although it has the pipes open.
    #[test]
    fn a_program_left_behind_is_not_waited_for() {
        let started = Instant::now();
        let ended = run(shell("sleep 20 & echo yes"), soon(), &|| false).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        let Ended::Exited { output, .. } = ended else {
            panic!("stopped");
        };
        assert_eq!(output, b"yes\n");
    }

    fn origin(target: Option<&str>, part: Part) -> Option<Origin> {
        Some(Origin {
            target: target.map(Into::into),
            part,
        })
    }

    /// C6: the two forms in which `ssh` names a line, and messages about other
    /// files.
    #[test]
    fn a_message_is_traced_to_its_row() {
        let slot = Part::Option(Slot {
            setting: 0,
            value: 0,
        });
        let origins = [
            origin(Some("a"), Part::Whole),
            origin(Some("a"), slot.clone()),
            None,
            origin(None, slot.clone()),
        ];
        let file = Path::new("/p/c0");
        let read = |text: &str| refusal(text.as_bytes(), file, &origins);
        for (text, expected, words) in [
            (
                "/p/c0: line 2: Bad configuration option: foo\r\n\
                 /p/c0: terminating, 1 bad configuration options\r\n",
                origins[1].clone(),
                "ssh: Bad configuration option: foo",
            ),
            (
                "OpenSSH_9.6p1, x\ndebug1: Reading configuration data /p/c0\n\
                 /p/c0 line 4: Bad SSH2 cipher spec 'x'.",
                origins[3].clone(),
                "ssh: Bad SSH2 cipher spec 'x'.",
            ),
            (
                "/p/c0 line 4: Bad yes/no argument.\n/p/c0 line 2: second",
                origins[3].clone(),
                "ssh: Bad yes/no argument.",
            ),
            // The user's own config, and a line that is not from a row.
            (
                "a word of a program\n/home/rt/.ssh/config: line 2: Bad configuration option: x",
                None,
                "ssh: /home/rt/.ssh/config: line 2: Bad configuration option: x",
            ),
            ("/p/c0 line 3: Bad include", None, "ssh: Bad include"),
            (
                "Bad owner or permissions on /etc/ssh/ssh_config\n",
                None,
                "ssh: Bad owner or permissions on /etc/ssh/ssh_config",
            ),
            // Lines that only look like one of the file.
            ("/p/c0 line 9: x", None, "ssh: /p/c0 line 9: x"),
            ("/p/c0 line 0: x", None, "ssh: /p/c0 line 0: x"),
            ("/p/c01 line 2: x", None, "ssh: /p/c01 line 2: x"),
            (
                "debug1: only this",
                None,
                "ssh: refused the configuration without saying why",
            ),
        ] {
            assert_eq!(
                read(text),
                Refusal {
                    origin: expected,
                    text: words.into()
                },
                "{text}"
            );
        }
        // Bytes that are no text are shown as far as possible.
        let odd = Path::new(OsStr::from_bytes(b"/p/\xff"));
        let read = refusal(b"/p/\xff line 2: bad \xfe", odd, &origins);
        assert_eq!(read.text, "ssh: /p/\u{fffd} line 2: bad \u{fffd}");
    }

    #[test]
    fn a_second_reading_is_announced_by_ssh_itself() {
        assert!(reads_twice(
            b"OpenSSH_9.6\r\ndebug1: re-parsing configuration\r\ndebug1: x"
        ));
        assert!(reads_twice(
            b"debug1: hostname canonicalisation enabled, will re-parse configuration\n\
              debug1: configuration requests final Match pass\n\
              debug1: re-parsing configuration"
        ));
        for other in [
            &b""[..],
            b"debug1: Reading configuration data /etc/ssh/ssh_config",
            b"re-parsing configuration",
            b"debug1: re-parsing configuration of something",
        ] {
            assert!(!reads_twice(other));
        }
    }

    #[test]
    fn answers_are_keys_and_values() {
        let read =
            values(b"host web1\nport 22\nsetenv A=1 B=2\nproxycommand\n\nidentityfile ~/a b");
        let read: Vec<_> = read.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            read,
            [
                ("host", "web1"),
                ("port", "22"),
                ("setenv", "A=1 B=2"),
                ("proxycommand", ""),
                ("identityfile", "~/a b"),
            ]
        );
    }
}
