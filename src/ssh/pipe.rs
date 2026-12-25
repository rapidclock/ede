//! Pipes and sockets between ede and `ssh`, read and written without waiting
//! longer than a limit.

use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use std::{
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
    time::{Duration, Instant},
};

/// Let reads and writes return at once instead of waiting.
pub(super) fn never_wait(pipe: impl AsFd) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(&pipe, FcntlArg::F_GETFL)?);
    fcntl(&pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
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
pub(super) fn wait(pipes: &[(BorrowedFd, PollFlags)], limit: Option<Duration>) -> Vec<bool> {
    let mut waiting: Vec<_> = pipes
        .iter()
        .map(|(pipe, flags)| PollFd::new(*pipe, *flags))
        .collect();
    // Rounded up, so that a short rest does not become a busy loop.
    let limit = limit.map_or(PollTimeout::NONE, |limit| {
        PollTimeout::try_from(limit.as_micros().div_ceil(1000)).unwrap_or(PollTimeout::MAX)
    });
    match poll(&mut waiting, limit) {
        Ok(_) => waiting
            .iter()
            .map(|pipe| pipe.any().unwrap_or(true))
            .collect(),
        // Interrupted: nothing is known, and a look at each does no harm.
        Err(_) => vec![true; pipes.len()],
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
    use std::io::Read;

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
}
