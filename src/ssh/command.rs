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
    sync::Arc,
    time::{Duration, Instant},
};

/// How many commands run on a connection at a time.
const AT_ONCE: usize = 4;
/// How long a command can take to start.
const START: Duration = Duration::from_secs(10);
/// How long a command gets that has little to do.
pub(super) const SHORTLY: Duration = Duration::from_secs(30);
/// How long the script can take to go into the pipe.
const SEND: Duration = Duration::from_secs(10);
/// How often a waiting thread looks at whether to stop.
const TICK: Duration = Duration::from_millis(20);
/// The most that is kept of a command's output.
const OUTPUT: usize = 1024 * 1024;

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
    // started itself, which is stopped so that it starts no other one
    // meanwhile. The command starts before there is a copy of the input:
    // the `sh` of macOS, bash 3.2, crashes when it has to close such a copy.
    let start = format!("{{\nprintf '%s\\n' {mark}\n");
    let end = r#" </dev/null &
p=$!
exec 3<&0
( cat <&3 >/dev/null 2>&1
  kill -s STOP "$p" 2>/dev/null
  c=$(ps -A -o pid= -o ppid= 2>/dev/null |
      awk -v p="$p" '$2 == p { print $1 }')
  kill "$p" $c 2>/dev/null
  kill -s CONT "$p" 2>/dev/null ) &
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
    /// the connection, and answers at once afterwards. Nothing when the
    /// connection ended before that.
    pub(crate) fn are_allowed(&self) -> Option<Allowed> {
        let known = &self.0.allowed;
        if known.get().is_none() {
            let allowed = match self.run_shortly("echo", SHORTLY, &|| false) {
                Ok(Ran::Done { status: 0, .. }) => Allowed::Yes,
                // A shell that can not even do this is of no use.
                Ok(Ran::Done { .. }) => Allowed::NoAnswer,
                Ok(Ran::NoAnswer(Some(_))) => Allowed::No,
                Ok(Ran::NoAnswer(None)) | Err(_) => Allowed::NoAnswer,
                Ok(Ran::Stopped) => return None,
            };
            // Whoever asked at the same time has the same answer.
            let _ = known.set(allowed);
        }
        known.get().copied()
    }

    /// Run `command` in `sh` on the server and wait for its end, until `stop`
    /// says that nobody waits for it. An exit status never ends the
    /// connection.
    pub(crate) fn run(
        &self,
        command: impl AsRef<[u8]>,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Ran> {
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
        let _ = send(&input, &script(&mark, command.as_ref()), SEND);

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
                process.end(CLOSING, || {
                    // `ssh` does not end before its output was taken.
                    let _ = pipe::read(&mut output, |_| {});
                });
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

    /// The same for a command that ends soon. When it is not over after
    /// `limit`, it gave no answer.
    pub(super) fn run_shortly(
        &self,
        command: impl AsRef<[u8]>,
        limit: Duration,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Ran> {
        let late = Instant::now() + limit;
        let is_late = || Instant::now() >= late;
        Ok(match self.run(command, &|| stop() || is_late())? {
            Ran::Stopped if is_late() && !stop() && !self.0.is_ending() => Ran::NoAnswer(None),
            ran => ran,
        })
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
    pipe::read(output, |bytes| {
        let room = OUTPUT.saturating_sub(received.len());
        received.extend_from_slice(&bytes[..bytes.len().min(room)]);
    })
}

#[cfg(test)]
pub(super) mod tests {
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
        path::PathBuf,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread,
    };

    /// A connection to a server where `sh` and other programs are looked up in
    /// a folder of the test first.
    struct Shell {
        fixture: Fixture,
        ssh: Ssh,
        server: Server,
        programs: PathBuf,
        connection: Connection,
    }

    impl Shell {
        /// `greeting` is printed at every start of a command, as a start-up file
        /// can do.
        fn new(options: &str, greeting: &str) -> Option<Self> {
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

    /// Text that a start-up file prints is not taken for output.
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

    #[test]
    fn output_starts_after_the_line_with_the_mark() {
        assert_eq!(after_mark(b"MARK\nx", b"MARK\n"), Some(5));
        assert_eq!(after_mark(b"hello\nMARK\n", b"MARK\n"), Some(11));
        assert_eq!(after_mark(b"no MARK\nMARK\n", b"MARK\n"), Some(13));
        assert_eq!(after_mark(b"no MARK\n", b"MARK\n"), None);
        assert_eq!(after_mark(b"MARK", b"MARK\n"), None);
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
