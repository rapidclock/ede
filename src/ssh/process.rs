//! An `ssh` that runs until ede or the server ends it.

#[cfg(target_os = "linux")]
use nix::unistd::getppid;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::{Pid, getpid, setsid},
};
use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

/// How long `ssh` can take to end after its input was closed.
pub(super) const CLOSING: Duration = Duration::from_secs(2);
/// How long it can take after `SIGTERM`. Then it is killed.
const TERMINATING: Duration = Duration::from_secs(1);
/// How often a waiting thread looks whether it has ended.
const TICK: Duration = Duration::from_millis(5);

/// Let the system end this process when the thread that started it ends, so
/// that nothing goes on when ede itself was killed. `ssh` does not look at its
/// input during a login, and would wait as long as the server lets it.
#[cfg(target_os = "linux")]
pub(super) fn end_with(ede: Pid) -> io::Result<()> {
    nix::sys::prctl::set_pdeathsig(Signal::SIGKILL)?;
    if getppid() != ede {
        // It was killed before the line above.
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(())
}

/// macOS has nothing like that. There the server ends such a login, which is
/// two minutes later with the usual settings of `sshd`.
#[cfg(not(target_os = "linux"))]
pub(super) fn end_with(_: Pid) -> io::Result<()> {
    Ok(())
}

/// A running `ssh` in a session of its own. It ends when this is dropped.
///
/// Without ede's terminal it can neither draw on the screen nor read the
/// keyboard, and Ctrl+C does not reach it. The programs it starts are in its
/// process group and are ended with it. Those that `ssh` leaves behind when it
/// ends by itself stay, as they do when it was started in a terminal.
#[derive(Debug)]
pub(super) struct Process {
    pub child: Child,
    /// The exit status, once it has ended. `None` in it stands for a signal.
    status: Option<Option<i32>>,
}

impl Process {
    /// Start it. The thread that calls this has to stay until it has ended.
    pub(super) fn start(command: &mut Command) -> io::Result<Self> {
        let ede = getpid();
        // SAFETY: these can be called between `fork` and `exec`. They take no
        // memory and no lock.
        unsafe {
            command.pre_exec(move || {
                setsid()?;
                end_with(ede)
            });
        }
        Ok(Self {
            child: command.spawn()?,
            status: None,
        })
    }

    /// The exit status once it has ended. A signal gives no status.
    pub(super) fn status(&mut self) -> Option<Option<i32>> {
        if self.status.is_none() {
            // An error means that it can not be waited for: it is gone.
            self.status = self
                .child
                .try_wait()
                .map_or(Some(None), |status| status.map(|status| status.code()));
        }
        self.status
    }

    /// End it. It has `patience` to end by itself, because its input was
    /// closed. `meanwhile` is called many times a second.
    pub(super) fn end(&mut self, patience: Duration, mut meanwhile: impl FnMut()) {
        for (limit, signal) in [(patience, Signal::SIGTERM), (TERMINATING, Signal::SIGKILL)] {
            let until = Instant::now() + limit;
            while Instant::now() < until {
                meanwhile();
                if self.status().is_some() {
                    return;
                }
                thread::sleep(TICK);
            }
            self.signal(signal);
        }
        self.status = Some(self.child.wait().ok().and_then(|status| status.code()));
    }

    /// Send a signal to it and the programs it started.
    fn signal(&mut self, signal: Signal) {
        // Until it was waited for, its number belongs to nobody else.
        if self.status().is_none() {
            let _ = killpg(Pid::from_raw(self.child.id() as i32), signal);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.status().is_none() {
            self.signal(Signal::SIGKILL);
            let _ = self.child.wait();
        }
    }
}
