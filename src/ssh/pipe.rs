//! Pipes and sockets between ede and `ssh`, read and written without waiting
//! longer than a limit.

use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
    time::{Duration, Instant},
};

/// The most that a pipe holds: 64 KiB as a rule, and 1 MiB on a Linux with
/// large pages.
const HELD: usize = 1024 * 1024;

/// Let reads and writes return at once instead of waiting.
pub(super) fn never_wait(pipe: impl AsFd) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(&pipe, FcntlArg::F_GETFL)?);
    fcntl(&pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// Read what is there, without waiting. False at the end of the pipe.
///
/// All that was written before the call is read, and not much more: a program
/// that never stops writing would keep the caller here for good.
pub(super) fn read(pipe: &mut impl Read, mut take: impl FnMut(&[u8])) -> io::Result<bool> {
    let mut buffer = [0; 8192];
    let mut total = 0;
    while total < HELD {
        match pipe.read(&mut buffer) {
            Ok(0) => return Ok(false),
            Ok(count) => {
                take(&buffer[..count]);
                total += count;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Put all of `bytes` into a pipe or a socket. It fails when the other side
/// has not taken them within `limit`.
pub(super) fn send(pipe: impl AsFd, mut bytes: &[u8], limit: Duration) -> io::Result<()> {
    let until = Instant::now() + limit;
    while !bytes.is_empty() {
        match nix::unistd::write(&pipe, bytes) {
            Ok(count) => bytes = &bytes[count..],
            Err(Errno::EINTR) => {}
            Err(Errno::EAGAIN) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                wait(&[(pipe.as_fd(), PollFlags::POLLOUT)], Some(left));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Wait until something can be done with one of the pipes, one of them is
/// closed, or `limit` has passed. Tells for each whether something happened.
///
/// A signal is no such thing. The one that comes when a stopped ede goes on can
/// reach any thread, and who waits for a pipe to close would take it for that.
pub(super) fn wait(pipes: &[(BorrowedFd, PollFlags)], limit: Option<Duration>) -> Vec<bool> {
    let mut waiting: Vec<_> = pipes
        .iter()
        .map(|(pipe, flags)| PollFd::new(*pipe, *flags))
        .collect();
    let until = limit.map(|limit| Instant::now() + limit);
    loop {
        let left = until.map_or(PollTimeout::NONE, |until| {
            let left = until.saturating_duration_since(Instant::now());
            // Rounded up, so that a short rest does not become a busy loop.
            PollTimeout::try_from(left.as_micros().div_ceil(1000)).unwrap_or(PollTimeout::MAX)
        });
        match poll(&mut waiting, left) {
            Err(Errno::EINTR) => {}
            Ok(_) => {
                let happened = waiting.iter().map(|pipe| pipe.any().unwrap_or(true));
                return happened.collect();
            }
            // Nothing is known, and a look at each does no harm.
            Err(_) => return vec![true; pipes.len()],
        }
    }
}

/// Whether the other side of a socket that sends nothing more has closed it.
pub(super) fn is_closed(socket: impl AsFd) -> bool {
    wait(&[(socket.as_fd(), PollFlags::POLLIN)], Some(Duration::ZERO))[0]
}

/// Wakes a thread that waits for pipes. Clones wake the same thread.
#[derive(Clone, Debug)]
pub(super) struct Wake(Arc<UnixStream>);

/// The end that the waiting thread looks at.
#[derive(Debug)]
pub(super) struct Woken(UnixStream);

impl Wake {
    pub(super) fn new() -> io::Result<(Self, Woken)> {
        let (one, other) = UnixStream::pair()?;
        one.set_nonblocking(true)?;
        other.set_nonblocking(true)?;
        Ok((Self(Arc::new(one)), Woken(other)))
    }

    pub(super) fn wake(&self) {
        // A full pipe wakes as well.
        let _ = nix::unistd::write(&*self.0, &[0]);
    }
}

impl Woken {
    /// Take what woke the thread, so that the next wait waits again.
    pub(super) fn clear(&self) {
        let mut buffer = [0; 64];
        while matches!(nix::unistd::read(&self.0, &mut buffer), Ok(count) if count > 0) {}
    }
}

impl AsFd for Woken {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::deadline;

    #[test]
    fn a_read_takes_what_is_there_and_ends() {
        let (mut from, to) = io::pipe().unwrap();
        never_wait(&from).unwrap();
        never_wait(&to).unwrap();
        let mut held = 0;
        while let Ok(count) = nix::unistd::write(&to, &[b'x'; 1000]) {
            held += count;
        }
        let mut taken = 0;
        assert!(read(&mut from, |bytes| taken += bytes.len()).unwrap());
        assert_eq!(taken, held);
        drop(to);
        // As below, another program can hold the other end for a moment.
        let until = deadline();
        while read(&mut from, |_| panic!("nothing is there")).unwrap() {
            assert!(Instant::now() < until);
        }

        let mut taken = 0;
        let mut more = io::repeat(b'x').take(8 * HELD as u64);
        assert!(read(&mut more, |bytes| taken += bytes.len()).unwrap());
        assert_eq!(taken, HELD);
    }

    #[test]
    fn a_long_text_is_sent_whole_or_the_limit_passes() {
        let (one, _other) = UnixStream::pair().unwrap();
        never_wait(&one).unwrap();
        let text = vec![b'x'; 4 * 1024 * 1024];
        let error = send(&one, &text, Duration::from_millis(20)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(!is_closed(&one));
        let (one, mut second) = UnixStream::pair().unwrap();
        never_wait(&one).unwrap();
        let length = text.len();
        let reader = std::thread::spawn(move || {
            let mut read = vec![0; length];
            second.read_exact(&mut read).unwrap();
            read
        });
        send(&one, &text, Duration::from_secs(20)).unwrap();
        assert!(reader.join().unwrap() == text);
        // A program that another test starts right now can hold the other end
        // for a moment.
        let until = deadline();
        while !is_closed(&one) {
            assert!(Instant::now() < until);
        }
    }

    #[test]
    fn a_waiting_thread_is_woken_once() {
        let (wake, woken) = Wake::new().unwrap();
        let look = |limit| wait(&[(woken.as_fd(), PollFlags::POLLIN)], Some(limit))[0];
        assert!(!look(Duration::ZERO));
        for _ in 0..3 {
            wake.wake();
        }
        assert!(look(Duration::from_secs(20)));
        woken.clear();
        assert!(!look(Duration::ZERO));
    }

    /// After Suspend and `fg` the system gives SIGCONT to any thread of ede, also to one
    /// that waits here, and ede has a handler for it.
    #[test]
    fn a_signal_is_nothing_that_happened() {
        use signal_hook::{consts::SIGCONT, flag, low_level::unregister};
        use std::{sync::atomic::AtomicBool, sync::atomic::Ordering, sync::mpsc, thread};
        const LIMIT: Duration = Duration::from_millis(100);
        let seen = Arc::new(AtomicBool::new(false));
        let handler = flag::register(SIGCONT, seen.clone()).unwrap();
        let (wake, woken) = Wake::new().unwrap();
        let (to, from) = mpsc::channel();
        let waits = thread::spawn(move || {
            // SAFETY: it only tells which thread this is.
            to.send(unsafe { nix::libc::pthread_self() } as usize)
                .unwrap();
            let pipe = [(woken.as_fd(), PollFlags::POLLIN)];
            let since = Instant::now();
            let limited = wait(&pipe, Some(LIMIT))[0];
            (
                limited,
                since.elapsed(),
                wait(&pipe, None)[0],
                since.elapsed(),
            )
        });
        let thread = from.recv().unwrap() as nix::libc::pthread_t;
        let since = Instant::now();
        while since.elapsed() < 2 * LIMIT {
            // SAFETY: the thread has not been joined, and the signal has a handler.
            assert_eq!(unsafe { nix::libc::pthread_kill(thread, SIGCONT) }, 0);
            thread::sleep(Duration::from_millis(2));
        }
        wake.wake();
        let (limited, limit, unlimited, whole) = waits.join().unwrap();
        unregister(handler);
        assert!(seen.load(Ordering::Relaxed));
        assert!(!limited && limit >= LIMIT, "{limited}, {limit:?}");
        assert!(unlimited && whole >= 2 * LIMIT, "{unlimited}, {whole:?}");
    }
}
