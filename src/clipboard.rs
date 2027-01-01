//! Native clipboard transport, admitted only for a positively identified desktop.
use crate::{document::Cancellation, spool::Spool};
use nix::{
    fcntl::{FcntlArg, OFlag, fcntl},
    unistd::Uid,
};
use std::{
    env,
    io::{self, Read},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::worker as macos_worker;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub use x11::worker as x11_worker;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Probed endpoint, independent of the editor's retained clipboard.
#[derive(Debug)]
pub(crate) enum Backend {
    #[cfg(target_os = "macos")]
    Mac(std::path::PathBuf),
    #[cfg(target_os = "linux")]
    Linux(linux::Endpoint),
    #[cfg(test)]
    Test(Arc<dyn TestBackend>),
}

#[cfg(test)]
pub(crate) trait TestBackend: std::fmt::Debug + Send + Sync {
    fn write(&self, spool: &Spool, cancel: &Cancellation) -> Result<(), &'static str>;
    fn read(&self, cancel: &Cancellation) -> Result<Spool, &'static str>;
}

/// Authority is revoked when the session, selection, or explicit command changes.
#[derive(Clone, Debug)]
pub(crate) struct Access {
    pub backend: Arc<Backend>,
    pub cancel: Cancellation,
    pub active: Arc<Mutex<usize>>,
}

impl Access {
    /// Register before checking cancellation so suspension cannot overtake a helper launch.
    pub fn begin(&self) -> InFlight<'_> {
        *self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner()) += 1;
        InFlight(&self.active)
    }
}

/// Release only after the helper has been retired or acknowledged a desktop handoff.
pub(crate) struct InFlight<'a>(&'a Mutex<usize>);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) -= 1;
    }
}

/// Explicit signals of a transport disqualify a native route even with a local display.
fn transport_hint() -> bool {
    transport_hint_in(|key| env::var_os(key))
}

/// [`transport_hint`] over the environment `lookup` gives.
fn transport_hint_in(lookup: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    [
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "TMUX",
        "TMUX_PANE",
        "MOSH_IP",
        "MOSH_PORT",
        "ET_VERSION",
        "ET_SESSION",
        "WT_SESSION",
        "WSL_INTEROP",
        "WSL_DISTRO_NAME",
        "STY",
    ]
    .iter()
    .any(|key| lookup(key).is_some_and(|value| !value.is_empty()))
        || lookup("TERM").is_some_and(|term| {
            let term = term.as_encoded_bytes();
            term.starts_with(b"screen") || term.starts_with(b"tmux")
        })
}

/// Multiplexers and login servers may reset environment variables before running the shell.
fn transport_process(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.as_encoded_bytes();
        [
            b"ssh".as_slice(),
            b"mosh",
            b"tmux",
            b"screen",
            b"etserver",
            b"wsl",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            || name == b"et"
    })
}

/// Discover the endpoint without contacting any pasteboard.
pub(crate) fn discover(executable: Option<&Path>) -> Option<Arc<Backend>> {
    if transport_hint() || Uid::current() != Uid::effective() || Uid::current().is_root() {
        return None;
    }
    #[cfg(target_os = "macos")]
    let backend = executable
        .filter(|_| macos::local_terminal())
        .map(|path| Backend::Mac(path.to_owned()));
    #[cfg(target_os = "linux")]
    let backend = {
        executable
            .and_then(linux::Endpoint::local)
            .map(Backend::Linux)
    };
    backend.map(Arc::new)
}

impl Backend {
    fn valid(&self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(_) => macos::local_terminal(),
            #[cfg(target_os = "linux")]
            Self::Linux(endpoint) => endpoint.valid(),
            #[cfg(test)]
            Self::Test(_) => true,
        }
    }

    fn command(&self, write: bool) -> Command {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(executable) => {
                let mut command = Command::new(executable);
                command.arg(if write {
                    "--ede-pasteboard-write"
                } else {
                    "--ede-pasteboard-read"
                });
                command
            }
            #[cfg(target_os = "linux")]
            Self::Linux(endpoint) => endpoint.command(write),
            #[cfg(test)]
            Self::Test(_) => unreachable!(),
        }
    }

    pub fn write(&self, spool: &Spool, cancel: &Cancellation) -> Result<(), &'static str> {
        if cancel.is_cancelled() {
            return Err("desktop copy cancelled");
        }
        if !self.valid() {
            return Err("desktop session changed");
        }
        if cancel.is_cancelled() {
            return Err("desktop copy cancelled");
        }
        #[cfg(test)]
        if let Self::Test(backend) = self {
            return backend.write(spool, cancel);
        }
        let input = spool
            .input_file()
            .map_err(|_| "desktop copy staging failed")?;
        #[cfg(target_os = "linux")]
        {
            start_owner(self.command(true).stdin(input), cancel)
        }
        #[cfg(target_os = "macos")]
        {
            wait_for_pasteboard_write(self.command(true).stdin(input), cancel)
        }
    }

    /// Read the desktop's text into a new spool in `folder`, the Instance's
    /// folder for working files.
    pub fn read(&self, folder: &Path, cancel: &Cancellation) -> Result<Spool, &'static str> {
        if cancel.is_cancelled() {
            return Err("Desktop paste cancelled");
        }
        if !self.valid() {
            return Err("Desktop session changed");
        }
        if cancel.is_cancelled() {
            return Err("Desktop paste cancelled");
        }
        #[cfg(test)]
        if let Self::Test(backend) = self {
            return backend.read(cancel);
        }
        let deadline = Instant::now() + TIMEOUT;
        read_helper(&mut self.command(false), folder, cancel, deadline)
    }
}

/// Run a paste helper and stage what it prints in `folder`, until it exits,
/// `cancel` is set or `deadline` passes. Exit code 3 means the clipboard holds no plain
/// text. On any failure the helper is killed and reaped.
fn read_helper(
    command: &mut Command,
    folder: &Path,
    cancel: &Cancellation,
    deadline: Instant,
) -> Result<Spool, &'static str> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Desktop paste helper unavailable")?;
    let result = (|| {
        let mut stdout = child.stdout.take().expect("piped clipboard");
        fcntl(&stdout, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))
            .map_err(|_| "Desktop clipboard read failed")?;
        let mut spool = Spool::new(folder).map_err(|_| "Could not stage desktop text")?;
        let mut buffer = [0; 64 << 10];
        loop {
            if cancel.is_cancelled() {
                return Err("Desktop paste cancelled");
            }
            if Instant::now() >= deadline {
                return Err("Desktop clipboard read timed out");
            }
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => spool
                    .append(&buffer[..count])
                    .map_err(|_| "Could not stage desktop text")?,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err("Desktop clipboard read failed"),
            }
        }
        let exit = wait(&mut child, cancel, deadline).map_err(|failure| failure.paste_message())?;
        if !exit.success() {
            return Err(if exit.code() == Some(3) {
                "No plain text on desktop clipboard"
            } else {
                "Desktop clipboard read failed"
            });
        }
        if spool.len == 0 {
            return Err("Desktop clipboard is empty");
        }
        Ok(spool)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(target_os = "macos")]
fn wait_for_pasteboard_write(
    command: &mut Command,
    cancel: &Cancellation,
) -> Result<(), &'static str> {
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "desktop copy helper unavailable")?;
    let result = wait(&mut child, cancel, Instant::now() + TIMEOUT)
        .map_err(|failure| failure.copy_message())?;
    result
        .success()
        .then_some(())
        .ok_or("desktop clipboard write failed")
}

/// A successful X11 owner keeps serving repeated requests after ede exits.
#[cfg(target_os = "linux")]
fn start_owner(command: &mut Command, cancel: &Cancellation) -> Result<(), &'static str> {
    start_owner_until(command, cancel, Instant::now() + TIMEOUT)
}

/// Start a copy helper and wait for its one-byte handoff status: `1` means it
/// owns the clipboard and keeps serving in the background; anything else, its
/// exit, cancellation or `deadline` kills and reaps it.
#[cfg(target_os = "linux")]
fn start_owner_until(
    command: &mut Command,
    cancel: &Cancellation,
    deadline: Instant,
) -> Result<(), &'static str> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "desktop copy helper unavailable")?;
    let result = (|| {
        let mut stdout = child.stdout.take().expect("piped handoff status");
        fcntl(&stdout, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))
            .map_err(|_| "desktop clipboard write failed")?;
        loop {
            let mut ack = [0];
            match stdout.read(&mut ack) {
                Ok(1) if ack == [1] => return Ok(()),
                Ok(_) => return Err("desktop clipboard write failed"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err("desktop clipboard write failed"),
            }
            if cancel.is_cancelled() {
                return Err("desktop copy cancelled");
            }
            if Instant::now() >= deadline {
                return Err("desktop clipboard write timed out");
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_ok() {
        let _ = thread::Builder::new()
            .name("ede-clipboard-owner".into())
            .spawn(move || child.wait());
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

enum WaitFailure {
    Io,
    Cancelled,
    TimedOut,
}

impl WaitFailure {
    #[cfg(target_os = "macos")]
    fn copy_message(&self) -> &'static str {
        match self {
            Self::Io => "desktop clipboard write failed",
            Self::Cancelled => "desktop copy cancelled",
            Self::TimedOut => "desktop clipboard write timed out",
        }
    }

    fn paste_message(&self) -> &'static str {
        match self {
            Self::Io => "Desktop clipboard read failed",
            Self::Cancelled => "Desktop paste cancelled",
            Self::TimedOut => "Desktop clipboard read timed out",
        }
    }
}

fn wait(
    child: &mut std::process::Child,
    cancel: &Cancellation,
    deadline: Instant,
) -> Result<ExitStatus, WaitFailure> {
    let failure = loop {
        match child.try_wait() {
            // Prefer a definitive success even if cancellation happened before polling.
            Ok(Some(result)) => return Ok(result),
            Ok(None) => {}
            Err(_) => break WaitFailure::Io,
        }
        if cancel.is_cancelled() {
            break WaitFailure::Cancelled;
        }
        if Instant::now() >= deadline {
            break WaitFailure::TimedOut;
        }
        thread::sleep(Duration::from_millis(5));
    };
    let _ = child.kill();
    match child.wait() {
        Ok(status) if status.success() => Ok(status),
        _ => Err(failure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, ffi::OsString};

    /// Every listed transport variable with a value disqualifies the native
    /// route; an empty one does not. `TERM` of screen or tmux does too.
    #[test]
    fn transport_variables_and_multiplexer_terms_are_hints() {
        let hint = |pairs: &[(&str, &str)]| {
            let env: HashMap<String, OsString> = pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).into()))
                .collect();
            transport_hint_in(|key| env.get(key).cloned())
        };
        assert!(!hint(&[]));
        assert!(!hint(&[("TERM", "xterm-256color"), ("DISPLAY", ":0")]));
        for key in [
            "SSH_CONNECTION",
            "SSH_CLIENT",
            "SSH_TTY",
            "TMUX",
            "TMUX_PANE",
            "MOSH_IP",
            "MOSH_PORT",
            "ET_VERSION",
            "ET_SESSION",
            "WT_SESSION",
            "WSL_INTEROP",
            "WSL_DISTRO_NAME",
            "STY",
        ] {
            assert!(hint(&[(key, "1")]), "{key}");
            assert!(!hint(&[(key, "")]), "{key} empty");
        }
        for term in ["screen", "screen-256color", "tmux", "tmux-256color"] {
            assert!(hint(&[("TERM", term)]), "{term}");
        }
        for term in ["xterm-screen", "vt100", "", "linux"] {
            assert!(!hint(&[("TERM", term)]), "{term}");
        }
    }

    /// A shell standing in for a clipboard helper.
    fn helper(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    fn text(spool: &Spool) -> Vec<u8> {
        let mut bytes = Vec::new();
        spool.reader().read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn later() -> Instant {
        Instant::now() + crate::test_support::timeout()
    }

    /// The helper's pid, written by `echo $$ > pid` in its script.
    fn pid_from(path: &Path) -> nix::unistd::Pid {
        let deadline = crate::test_support::deadline();
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse()
            {
                return nix::unistd::Pid::from_raw(pid);
            }
            assert!(Instant::now() < deadline, "the helper never started");
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Run `attempt` with a short deadline that the helper outlives, and
    /// check that the helper it started was killed and reaped.
    ///
    /// On a slow machine the deadline can pass before the helper's shell has
    /// written its pid, and then which process was killed cannot be checked;
    /// the attempt is repeated with a longer deadline until the pid was
    /// written. Every attempt must report the timeout.
    fn late_helper_is_reaped(pid: &Path, mut attempt: impl FnMut(Instant)) {
        let mut wait = Duration::from_millis(300);
        loop {
            let _ = std::fs::remove_file(pid);
            attempt(Instant::now() + wait);
            // The helper has exited, so the file holds all it will hold.
            if let Some(started) = std::fs::read_to_string(pid)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                assert!(reaped(nix::unistd::Pid::from_raw(started)));
                return;
            }
            assert!(
                wait < crate::test_support::timeout(),
                "the helper never wrote its pid before its deadline"
            );
            wait *= 2;
        }
    }

    /// A reaped process no longer exists, not even as a zombie.
    fn reaped(pid: nix::unistd::Pid) -> bool {
        nix::sys::signal::kill(pid, None) == Err(nix::errno::Errno::ESRCH)
    }

    /// Cancel `cancel` once the helper has written its pid.
    fn cancel_when_started(
        cancel: &Cancellation,
        pid: std::path::PathBuf,
    ) -> thread::JoinHandle<()> {
        let cancel = cancel.clone();
        thread::spawn(move || {
            pid_from(&pid);
            cancel.cancel();
        })
    }

    /// Run a paste helper that stages in the system's temporary folder.
    fn read_helper(
        command: &mut Command,
        cancel: &Cancellation,
        deadline: Instant,
    ) -> Result<Spool, &'static str> {
        super::read_helper(command, &env::temp_dir(), cancel, deadline)
    }

    /// A paste helper's output goes in the folder that is given, and nowhere
    /// else: without that folder the paste is refused.
    #[test]
    fn paste_helper_output_is_staged_in_the_given_folder() {
        let directory = tempfile::tempdir().unwrap();
        let cancel = Cancellation::default();
        let read = |folder: &Path| {
            super::read_helper(&mut helper("printf text"), folder, &cancel, later())
        };
        assert_eq!(read(directory.path()).unwrap().len, 4);
        assert_eq!(
            read(&directory.path().join("missing")).err(),
            Some("Could not stage desktop text")
        );
    }

    /// A paste helper's output is staged whole, past one 64 KiB read; exit 3,
    /// another failure, empty output and a missing helper each give their
    /// own message.
    #[test]
    fn paste_helper_output_and_exit_status_are_reported() {
        let cancel = Cancellation::default();
        let spool = read_helper(&mut helper("printf 'local 界\\r\\n'"), &cancel, later()).unwrap();
        assert_eq!(text(&spool), "local 界\r\n".as_bytes());
        let large = read_helper(
            &mut helper("head -c 200000 /dev/zero | tr '\\0' a"),
            &cancel,
            later(),
        )
        .unwrap();
        assert_eq!(large.len, 200_000);
        assert!(text(&large).iter().all(|byte| *byte == b'a'));
        assert_eq!(
            read_helper(&mut helper("exit 3"), &cancel, later()).err(),
            Some("No plain text on desktop clipboard")
        );
        assert_eq!(
            read_helper(&mut helper("printf partial; exit 1"), &cancel, later()).err(),
            Some("Desktop clipboard read failed")
        );
        assert_eq!(
            read_helper(&mut helper("exit 0"), &cancel, later()).err(),
            Some("Desktop clipboard is empty")
        );
        assert_eq!(
            read_helper(
                &mut Command::new("/nonexistent/ede-helper"),
                &cancel,
                later()
            )
            .err(),
            Some("Desktop paste helper unavailable")
        );
    }

    /// Cancellation mid-read, and a passed deadline, kill and reap the helper.
    #[test]
    fn a_cancelled_or_late_paste_helper_is_killed_and_reaped() {
        let root = tempfile::tempdir().unwrap();
        let pid = root.path().join("pid");
        let script = format!("echo $$ > '{}'; printf a; exec sleep 30", pid.display());
        let cancel = Cancellation::default();
        let canceller = cancel_when_started(&cancel, pid.clone());
        let started = Instant::now();
        assert_eq!(
            read_helper(&mut helper(&script), &cancel, later()).err(),
            Some("Desktop paste cancelled")
        );
        canceller.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(reaped(pid_from(&pid)));

        let cancel = Cancellation::default();
        late_helper_is_reaped(&pid, |deadline| {
            assert_eq!(
                read_helper(&mut helper(&script), &cancel, deadline).err(),
                Some("Desktop clipboard read timed out")
            );
        });
    }

    /// An owner acknowledges with byte 1 and keeps running; byte 0, an exit
    /// without a byte and a missing helper are failures.
    #[cfg(target_os = "linux")]
    #[test]
    fn copy_owner_handoff_status_is_read() {
        let root = tempfile::tempdir().unwrap();
        let pid = root.path().join("pid");
        let cancel = Cancellation::default();
        let serving = format!(
            "echo $$ > '{}'; printf '\\001'; exec sleep 30",
            pid.display()
        );
        assert_eq!(
            start_owner_until(&mut helper(&serving), &cancel, later()),
            Ok(())
        );
        let owner = pid_from(&pid);
        assert!(!reaped(owner), "the owner keeps serving");
        nix::sys::signal::kill(owner, nix::sys::signal::Signal::SIGTERM).unwrap();
        let deadline = crate::test_support::deadline();
        while !reaped(owner) {
            assert!(
                Instant::now() < deadline,
                "the owner was not reaped in the background"
            );
            thread::sleep(Duration::from_millis(5));
        }
        for script in ["printf '\\000'; exec sleep 30", "exit 0", "printf '\\002'"] {
            assert_eq!(
                start_owner_until(&mut helper(script), &cancel, later()),
                Err("desktop clipboard write failed"),
                "{script}"
            );
        }
        assert_eq!(
            start_owner_until(
                &mut Command::new("/nonexistent/ede-helper"),
                &cancel,
                later()
            ),
            Err("desktop copy helper unavailable")
        );
    }

    /// Cancellation and a passed deadline before the handoff kill and reap
    /// the owner.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancelled_or_late_copy_owner_is_killed_and_reaped() {
        let root = tempfile::tempdir().unwrap();
        let pid = root.path().join("pid");
        let script = format!("echo $$ > '{}'; exec sleep 30", pid.display());
        let cancel = Cancellation::default();
        let canceller = cancel_when_started(&cancel, pid.clone());
        let started = Instant::now();
        assert_eq!(
            start_owner_until(&mut helper(&script), &cancel, later()),
            Err("desktop copy cancelled")
        );
        canceller.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(reaped(pid_from(&pid)));

        late_helper_is_reaped(&pid, |deadline| {
            assert_eq!(
                start_owner_until(&mut helper(&script), &Cancellation::default(), deadline),
                Err("desktop clipboard write timed out")
            );
        });
    }

    /// `wait` returns the exit status, prefers a finished success over a
    /// cancellation, and kills a running helper when cancelled or late.
    #[test]
    fn waiting_for_a_helper_honours_cancellation_and_deadline() {
        let spawn = |script: &str| helper(script).spawn().unwrap();
        let cancel = Cancellation::default();
        let mut child = spawn("exit 4");
        assert_eq!(
            wait(&mut child, &cancel, later())
                .ok()
                .and_then(|s| s.code()),
            Some(4)
        );

        let cancelled = Cancellation::default();
        cancelled.cancel();
        // `waitid` with `WNOWAIT`, which observes the exit without reaping,
        // is not offered on macOS.
        #[cfg(target_os = "linux")]
        {
            let mut child = spawn("exit 0");
            child_finished(&mut child);
            assert!(wait(&mut child, &cancelled, later()).is_ok_and(|status| status.success()));
        }

        let mut child = spawn("exec sleep 30");
        assert!(matches!(
            wait(&mut child, &cancelled, later()),
            Err(WaitFailure::Cancelled)
        ));
        assert!(child.try_wait().unwrap().is_some(), "killed and reaped");

        let mut child = spawn("exec sleep 30");
        assert!(matches!(
            wait(
                &mut child,
                &cancel,
                Instant::now() + Duration::from_millis(100)
            ),
            Err(WaitFailure::TimedOut)
        ));
        assert!(child.try_wait().unwrap().is_some(), "killed and reaped");
        assert_eq!(
            WaitFailure::Cancelled.paste_message(),
            "Desktop paste cancelled"
        );
        assert_eq!(
            WaitFailure::TimedOut.paste_message(),
            "Desktop clipboard read timed out"
        );
        assert_eq!(
            WaitFailure::Io.paste_message(),
            "Desktop clipboard read failed"
        );
    }

    /// Wait until `child` has exited, without reaping it.
    #[cfg(target_os = "linux")]
    fn child_finished(child: &mut std::process::Child) {
        let pid = nix::unistd::Pid::from_raw(child.id() as i32);
        let deadline = crate::test_support::deadline();
        loop {
            match nix::sys::wait::waitid(
                nix::sys::wait::Id::Pid(pid),
                nix::sys::wait::WaitPidFlag::WEXITED
                    | nix::sys::wait::WaitPidFlag::WNOWAIT
                    | nix::sys::wait::WaitPidFlag::WNOHANG,
            ) {
                Ok(nix::sys::wait::WaitStatus::StillAlive) | Err(_) => {}
                Ok(_) => return,
            }
            assert!(Instant::now() < deadline, "the helper did not exit");
            thread::sleep(Duration::from_millis(2));
        }
    }
}
