//! Independent source owners and coalesced publication of immutable retained text.

mod decoder;
mod follow;
mod server;

use crate::{
    document::{Cancellation, Capture, CaptureAdoption, CaptureFactory, Error, Snapshot},
    ssh::{
        address::Address,
        connections::{Connections, Hold},
    },
};
use decoder::{BLOCK, Decoder, PREFIX, within};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, poll},
};
use std::{
    fs::File,
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, Read},
    os::fd::AsFd,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

/// An inherited descriptor is separate from the only terminal decoder.
pub(crate) enum Source {
    Stdin(File),
    Follow(PathBuf),
    /// A file on a server that is followed.
    FollowOnServer(Hold, PathBuf),
    /// A one-shot HTTP(S) download; the policy was checked when the open started
    /// and is checked again for every redirect hop.
    Remote(Box<crate::remote::Request>),
    /// One poll or Refresh of an open remote tab. The whole body is read
    /// into a new capture before anything is published, so a failed or
    /// partial download never replaces the text shown; a failure reports
    /// [`Phase::CheckFailed`] and never removes the tab.
    Check(Box<crate::remote::Request>),
    /// A restored remote tab's cached body in the recovery store. Read once,
    /// published whole like a check, and ending in [`Phase::Downloaded`]. It
    /// takes no live slot: it is a local file read that finishes on its own.
    Cached(PathBuf),
}

/// `ssh://` arguments: files of one server, in the order in which they came, or
/// one folder.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct OnServer {
    pub address: Address,
    /// An address without a path has [`HOME`] here.
    pub paths: Vec<PathBuf>,
    /// Why a path can not be a folder, which only the server knows about.
    pub no_folder: Option<&'static str>,
    /// Whether the only path is a file to follow.
    pub follows: bool,
}

/// The folder that a login starts in, as a path that a server takes. The path
/// of an address is never this one, as it starts at the top.
pub(crate) const HOME: &str = ".";

#[derive(Default)]
pub(crate) struct Startup {
    pub paths: Vec<PathBuf>,
    /// `http(s)://` arguments; the App opens them once settings have loaded.
    pub urls: Vec<String>,
    /// It excludes paths, as one session holds the files of one computer.
    pub on_server: Option<OnServer>,
    pub source: Option<Source>,
    /// `ede DIR`: open this folder as a new folder session. It excludes paths,
    /// URLs and a source, which the command line rejects alongside it.
    pub folder: Option<PathBuf>,
    /// The connections to servers that the window shares. Without them it can
    /// not use servers.
    pub connections: Option<Connections>,
}

/// An observation that can supersede earlier progress without losing terminal status.
pub(crate) enum Phase {
    Reading(Option<String>),
    Waiting(Option<String>),
    /// The server of a followed file is not connected. The text says so.
    Away(String),
    Finishing,
    /// A remote body ended normally; the tab stays read-only and keeps its text.
    Downloaded,
    /// A check got `304 Not Modified`; the text shown is current.
    Unchanged,
    /// A check failed before its body was complete; the text shown stays.
    CheckFailed(String),
    Finished(CaptureAdoption),
    FinishFailed(String),
    Failed(String),
    OpenFailed(String),
}

#[derive(Default)]
pub(crate) struct Update {
    pub snapshot: Option<Snapshot>,
    pub phase: Option<Phase>,
    pub boundary: Option<(u64, &'static str)>,
    pub protected_path: Option<PathBuf>,
    /// Response details of a remote source, published once its headers arrive.
    pub remote: Option<crate::remote::Fetched>,
    /// Keyed digest of a complete remote body, published with
    /// [`Phase::Downloaded`]; equal digests mean an unchanged body.
    pub digest: Option<u64>,
}

/// Hash keys shared by every digest in this process, so two downloads can
/// be compared but a server cannot predict collisions.
fn digest_keys() -> &'static RandomState {
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    KEYS.get_or_init(RandomState::new)
}

pub(crate) struct Reader {
    cancel: Cancellation,
    retry: SyncSender<()>,
    latest: Arc<Mutex<Update>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Only actual source owners and in-flight cancelled work consume a reader slot.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The capture threads of one editor that are still running.
///
/// A capture thread owns working files (a directory per capture in the
/// Instance's `work` folder) and hands them to the storage reclaimer only as
/// it ends, which can be shortly after its [`Reader`] is dropped. If the
/// storage shuts down, or the process exits, first, the files are left behind.
/// The editor therefore waits, with a bound, for its capture threads after it
/// cancels its sources and before it shuts its storage down.
#[derive(Default)]
pub(crate) struct Threads {
    live: Mutex<usize>,
    ended: Condvar,
}

impl Threads {
    /// Count one more running capture thread until the guard is dropped.
    fn enter(self: &Arc<Self>) -> Running {
        *self.live.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Running(self.clone())
    }

    /// Wait until every capture thread counted here has ended, or until
    /// `deadline`. Returns whether they all ended. A thread blocked in I/O
    /// that has not yet seen its cancellation can outlast the bound.
    pub(crate) fn wait(&self, deadline: Instant) -> bool {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        while *live > 0 {
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
            else {
                return false;
            };
            live = self
                .ended
                .wait_timeout(live, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

/// One running capture thread, counted in [`Threads`] until dropped.
struct Running(Arc<Threads>);

impl Drop for Running {
    fn drop(&mut self) {
        *self.0.live.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.ended.notify_all();
    }
}

impl Reader {
    /// Start a capture thread for `source`. It takes one of the four live
    /// `slots` (except a cached body) and is counted in `threads` until it
    /// has dropped everything it owns.
    pub(crate) fn spawn(
        source: Source,
        captures: CaptureFactory,
        slots: &Arc<AtomicUsize>,
        threads: &Arc<Threads>,
    ) -> Result<Self, Error> {
        let slot = if matches!(source, Source::Cached(_)) {
            None
        } else {
            slots
                .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                    (used < 4).then_some(used + 1)
                })
                .map_err(|_| Error::ResourceLimit("four live input sources"))?;
            Some(Slot(slots.clone()))
        };
        let check = matches!(source, Source::Check(_));
        let cancel = Cancellation::default();
        let source_cancel = cancel.clone();
        let latest = Arc::new(Mutex::new(Update::default()));
        let output = latest.clone();
        let (retry, retries) = mpsc::sync_channel(1);
        let running = threads.enter();
        thread::Builder::new()
            .name("ede-capture".into())
            .spawn(move || {
                // Bound first, so dropped last: after the capture, its
                // snapshots and the mailbox, whose last owner may be this
                // thread once the Reader is gone.
                let _running = running;
                let output = output;
                let source_cancel = source_cancel;
                let retries = retries;
                let result = capture(source, captures, &source_cancel, &output);
                drop(slot);
                match result {
                    Ok(Some(capture)) => finish(capture, &source_cancel, &output, retries),
                    Ok(None) => {}
                    Err(error) if check => update(&output, |out| {
                        out.phase = Some(Phase::CheckFailed(error.to_string()))
                    }),
                    Err(error) => update(&output, |out| {
                        out.phase = Some(Phase::OpenFailed(error.to_string()))
                    }),
                }
            })?;
        Ok(Self {
            cancel,
            retry,
            latest,
        })
    }

    /// During a Find hold, leave the last coalesced extent in the mailbox.
    pub(crate) fn latest(&self) -> Update {
        std::mem::take(&mut *self.latest.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) fn retry(&self) {
        let _ = self.retry.try_send(());
    }
}

type Block = Box<[u8]>;

struct Pipe {
    buffers: SyncSender<(Block, usize)>,
    blocks: Receiver<io::Result<(Block, usize)>>,
    cancel: Cancellation,
    worker: Option<thread::JoinHandle<()>>,
}

/// Keep readiness races with other FIFO readers cancellable. Restore inherited flags
/// before relinquishing our descriptor because the open description may be shared.
struct Nonblocking {
    file: File,
    restore: bool,
}

impl Nonblocking {
    fn new(file: File) -> io::Result<Self> {
        let flags = OFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GETFL)?);
        let restore = !flags.contains(OFlag::O_NONBLOCK);
        if restore {
            fcntl(&file, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        }
        Ok(Self { file, restore })
    }
}

impl Drop for Nonblocking {
    fn drop(&mut self) {
        if self.restore
            && let Ok(flags) = fcntl(&self.file, FcntlArg::F_GETFL)
        {
            let _ = fcntl(
                &self.file,
                FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) - OFlag::O_NONBLOCK),
            );
        }
    }
}

impl Pipe {
    fn start(stdin: File, cancel: &Cancellation) -> io::Result<Self> {
        let stdin = Nonblocking::new(stdin)?;
        let (buffers, available) = mpsc::sync_channel::<(Block, usize)>(1);
        let (sent, blocks) = mpsc::sync_channel(1);
        let wake = cancel.clone();
        let worker = thread::Builder::new()
            .name("ede-source".into())
            .spawn(move || {
                let mut stdin = Some(stdin);
                while !wake.is_cancelled() {
                    match available.recv_timeout(Duration::from_millis(20)) {
                        Ok((mut block, capacity)) => {
                            let result = ready_read(
                                &mut stdin.as_mut().expect("open source").file,
                                &mut block[PREFIX..PREFIX + capacity],
                                &wake,
                            );
                            let done = !matches!(result, Ok(n) if n > 0);
                            if done {
                                drop(stdin.take());
                            }
                            if sent.send(result.map(|count| (block, count))).is_err() || done {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            buffers,
            blocks,
            cancel: cancel.clone(),
            worker: Some(worker),
        })
    }

    fn read(&self, block: Block, capacity: usize) -> Result<(Block, usize), Error> {
        self.buffers
            .send((block, capacity))
            .map_err(|_| Error::Cancelled)?;
        self.blocks
            .recv()
            .map_err(|_| Error::Cancelled)?
            .map_err(Error::from)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // A source worker may be delayed in storage, but its independent reader
        // observes the same flag while waiting for space, readiness, or a buffer.
        if let Some(worker) = self.worker.take() {
            self.cancel.cancel();
            let _ = worker.join();
        }
    }
}

fn ready_read(file: &mut File, buffer: &mut [u8], cancel: &Cancellation) -> io::Result<usize> {
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "input capture cancelled",
            ));
        }
        let mut fds = [PollFd::new(file.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 20u16) {
            Ok(0) | Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        match file.read(buffer) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            result => return result,
        }
    }
}

enum Input {
    Pipe(Pipe),
    Follower(Box<follow::Follower>),
    ServerFollower(Box<server::Follower>),
    Remote(crate::remote::Body),
}

impl Input {
    /// The followed file, which no export may write over.
    fn followed(&self) -> Option<PathBuf> {
        match self {
            Self::Follower(follower) => Some(follower.resolved().to_owned()),
            Self::ServerFollower(follower) => follower.resolved().map(PathBuf::from),
            Self::Pipe(_) | Self::Remote(_) => None,
        }
    }
}

/// What a follower said of itself last.
#[derive(Eq, PartialEq)]
enum Told {
    Reading(Option<String>),
    Waiting(Option<String>),
    Away(String),
}

impl Told {
    /// Tell it when it is news. The followed file can have been opened since.
    fn tell(self, told: &mut Self, source: &Input, latest: &Mutex<Update>) {
        if self != *told {
            let phase = match &self {
                Self::Reading(warning) => Phase::Reading(warning.clone()),
                Self::Waiting(warning) => Phase::Waiting(warning.clone()),
                Self::Away(text) => Phase::Away(text.clone()),
            };
            update(latest, |out| {
                out.phase = Some(phase);
                out.protected_path = source.followed().or(out.protected_path.take());
            });
            *told = self;
        }
    }
}

fn capture(
    source: Source,
    factory: CaptureFactory,
    cancel: &Cancellation,
    latest: &Mutex<Update>,
) -> Result<Option<Capture>, Error> {
    // Checks and cached bodies publish their text only once it is complete.
    let whole = matches!(source, Source::Check(_) | Source::Cached(_));
    let check = matches!(source, Source::Check(_));
    let mut source = match source {
        Source::Cached(path) => Input::Remote(Box::new(File::open(path)?)),
        Source::Stdin(stdin) => Input::Pipe(Pipe::start(stdin, cancel)?),
        Source::Follow(path) => Input::Follower(Box::new(follow::Follower::open(path)?)),
        Source::FollowOnServer(hold, path) => {
            Input::ServerFollower(Box::new(server::Follower::open(hold, path, cancel)?))
        }
        Source::Remote(request) | Source::Check(request) => {
            let response = crate::remote::open(&request, &|| cancel.is_cancelled())
                .map_err(|reason| Error::Io(io::Error::other(reason)))?;
            cancel.check()?;
            match response {
                crate::remote::Response::Body(fetched, body) => {
                    update(latest, |out| out.remote = Some(fetched));
                    Input::Remote(body)
                }
                crate::remote::Response::NotModified(fetched) => {
                    update(latest, |out| {
                        out.remote = Some(fetched);
                        out.phase = Some(Phase::Unchanged);
                    });
                    return Ok(None);
                }
            }
        }
    };
    let mut data = factory.open()?;
    // A check publishes nothing until its body is complete.
    if !whole {
        update(latest, |out| {
            out.phase = Some(Phase::Reading(None));
            out.protected_path = source.followed();
        });
        let initial = data.snapshot()?;
        update(latest, |out| out.snapshot = Some(initial));
    }
    let mut digest = digest_keys().build_hasher();
    let mut decoder = Decoder::default();
    let mut block = vec![0; PREFIX + BLOCK].into_boxed_slice();
    let mut generations = 1;
    let mut seam = false;
    let mut last = None;
    let mut told = Told::Reading(None);
    let result = (|| {
        loop {
            cancel.check()?;
            let capacity = if data.at_capacity() {
                decoder.lookahead()
            } else {
                BLOCK
            };
            let (count, boundary) = match &mut source {
                Input::Pipe(pipe) => {
                    let (filled, count) = pipe.read(block, capacity)?;
                    block = filled;
                    (count, None)
                }
                Input::Remote(body) => (
                    remote_read(body, &mut block[PREFIX..PREFIX + capacity])?,
                    None,
                ),
                Input::Follower(_) | Input::ServerFollower(_) => {
                    let block = &mut block[PREFIX..PREFIX + capacity];
                    let read = match &mut source {
                        Input::Follower(follower) => follower.read(block)?,
                        Input::ServerFollower(follower) => follower.read(block, cancel)?,
                        Input::Pipe(_) | Input::Remote(_) => unreachable!("not a follower"),
                    };
                    let (now, taken) = match read {
                        follow::Read::Seam(reason) => (None, (0, Some(reason))),
                        follow::Read::Bytes(count, warning) => {
                            (Some(Told::Reading(warning)), (count, None))
                        }
                        follow::Read::Idle(warning) => (Some(Told::Waiting(warning)), (0, None)),
                        follow::Read::Away(text) => (Some(Told::Away(text)), (0, None)),
                    };
                    if let Some(now) = now {
                        now.tell(&mut told, &source, latest);
                    }
                    if taken == (0, None) {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    taken
                }
            };
            let eof = count == 0;
            let decoded = decoder.decode(&mut block, count, eof);
            let mut span = decoded.bytes;
            let bom = generations == 1 && decoder.bom && data.retained() == 0;
            let mut separator = 0;
            if bom {
                span.start -= 3;
            }
            if seam && !span.is_empty() {
                separator = match last {
                    None | Some(b'\n') => 0,
                    Some(b'\r') => 2,
                    Some(_) => 1,
                };
                span.start -= separator;
                if separator > 0 {
                    let end = span.start + separator;
                    block[span.start..end].copy_from_slice(if separator == 2 {
                        b"\r\n"
                    } else {
                        b"\n"
                    });
                }
            }
            let bytes = &block[span];
            if !bytes.is_empty() {
                let prefix = usize::from(bom) * 3 + separator;
                let retained = data.append(
                    bytes,
                    bom,
                    |available| {
                        if available < prefix {
                            return 0;
                        }
                        let text = within(&bytes[prefix..], available - prefix);
                        if separator > 0 && text == 0 {
                            0
                        } else {
                            prefix + text
                        }
                    },
                    cancel,
                )?;
                if retained > 0 {
                    if retained > usize::from(bom) * 3 {
                        last = Some(bytes[retained - 1]);
                    }
                    digest.write(&bytes[..retained]);
                    if !whole {
                        let snapshot = data.snapshot()?;
                        update(latest, |out| out.snapshot = Some(snapshot));
                    }
                }
                if retained < bytes.len() {
                    return Err(Error::ResourceLimit("stream retention quota"));
                }
                seam = false;
            }
            if let Some(reason) = decoded.error {
                return Err(io::Error::new(io::ErrorKind::InvalidData, reason).into());
            }
            if decoder.has_partial_text() && data.at_capacity() {
                return Err(Error::ResourceLimit("stream retention quota"));
            }
            if let Some(reason) = boundary {
                generations += 1;
                // A succession of empty generations must not consume a separator.
                seam = true;
                decoder = Decoder::default();
                update(latest, |out| {
                    out.boundary = Some((generations, reason));
                    out.protected_path = source.followed();
                });
            } else if eof {
                return Ok(());
            }
        }
    })();
    match result {
        Ok(()) if matches!(source, Input::Remote(_)) => {
            let snapshot = if whole { Some(data.snapshot()?) } else { None };
            update(latest, |out| {
                if snapshot.is_some() {
                    out.snapshot = snapshot;
                }
                out.digest = Some(digest.finish());
                out.phase = Some(Phase::Downloaded);
            });
            Ok(None)
        }
        Err(error) if check => {
            update(latest, |out| {
                out.phase = Some(Phase::CheckFailed(error.to_string()))
            });
            Ok(None)
        }
        Ok(()) => {
            update(latest, |out| out.phase = Some(Phase::Finishing));
            // The pipe owner drops its descriptor before sending the EOF block.
            if let Input::Pipe(mut pipe) = source {
                if let Some(worker) = pipe.worker.take() {
                    let _ = worker.join();
                }
                Ok(Some(data))
            } else {
                Ok(None)
            }
        }
        Err(error) => {
            update(latest, |out| {
                out.phase = Some(Phase::Failed(error.to_string()))
            });
            Ok(None)
        }
    }
}

fn finish(
    mut capture: Capture,
    cancel: &Cancellation,
    latest: &Mutex<Update>,
    retries: Receiver<()>,
) {
    loop {
        if cancel.is_cancelled() {
            break;
        }
        match capture.finish(cancel) {
            Ok(document) => {
                update(latest, |out| {
                    out.phase = Some(Phase::Finished(CaptureAdoption::new(document)))
                });
                break;
            }
            Err((stored, error)) => {
                capture = *stored;
                update(latest, |out| {
                    out.phase = Some(Phase::FinishFailed(error.to_string()))
                });
            }
        }
        while !cancel.is_cancelled() {
            match retries.recv_timeout(Duration::from_millis(50)) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
        }
    }
}

/// Read the next block of a remote body, retrying interrupted reads.
fn remote_read(body: &mut crate::remote::Body, buffer: &mut [u8]) -> Result<usize, Error> {
    loop {
        match body.read(buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return Ok(result?),
        }
    }
}

fn update(latest: &Mutex<Update>, change: impl FnOnce(&mut Update)) {
    change(&mut latest.lock().unwrap_or_else(|e| e.into_inner()));
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Earlier, OpenOptions, StorageService};
    use std::io::Write;
    use std::time::Instant;

    #[test]
    fn invalid_stream_exports_only_the_committed_serialized_prefix() {
        use crate::document::SaveOutcome;
        let service = StorageService::new(OpenOptions::default()).unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        let reader = Reader::spawn(
            Source::Stdin(File::from(read)),
            service.captures(),
            &Arc::new(0.into()),
            &Arc::default(),
        )
        .unwrap();
        writer.write_all(b"\xef\xbb\xbflead\r\n\0\xff").unwrap();
        let end = crate::test_support::deadline();
        let mut retained = None;
        loop {
            let update = reader.latest();
            retained = update.snapshot.or(retained);
            if let Some(Phase::Failed(reason)) = update.phase {
                assert!(reason.contains("NUL at byte 9"), "{reason}");
                break;
            }
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        let snapshot = retained.unwrap();
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("retained.txt");
        let cancel = Cancellation::default();
        let report = snapshot.export_retained(
            destination.clone(),
            [None, None],
            Ok(None),
            Earlier::Nothing,
            &cancel,
        );
        assert_eq!(report.outcome, SaveOutcome::Saved);
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"\xef\xbb\xbflead\r\n"
        );
        let report = snapshot.export_retained(
            destination.clone(),
            [None, None],
            Ok(None),
            Earlier::Nothing,
            &cancel,
        );
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert_eq!(std::fs::read(destination).unwrap(), b"\xef\xbb\xbflead\r\n");
    }

    /// A rewrite seam never joins an unterminated line to the next generation and
    /// never adds a blank line after a terminated one.
    #[test]
    fn follow_seam_separates_only_unterminated_lines() {
        let directory = tempfile::tempdir().unwrap();
        // The follower is still running when the test ends, so its working
        // storage goes in the test's own directory, removed with it.
        let service = StorageService::new(OpenOptions {
            working_directory: Some(directory.path().to_owned()),
            ..OpenOptions::default()
        })
        .unwrap();
        let path = directory.path().join("app.log");
        std::fs::write(&path, b"partial").unwrap();
        let reader = Reader::spawn(
            Source::Follow(path.clone()),
            service.captures(),
            &Arc::new(0.into()),
            &Arc::default(),
        )
        .unwrap();
        let mut retained: Option<Snapshot> = None;
        let mut wait = |expected: &str| {
            let end = crate::test_support::deadline();
            loop {
                retained = reader.latest().snapshot.or(retained.take());
                let text = retained.as_ref().map(|snapshot| {
                    snapshot
                        .read_window(crate::document::ByteOffset(0), 256)
                        .unwrap()
                        .text()
                        .to_owned()
                });
                if text.as_deref() == Some(expected) {
                    return;
                }
                assert!(Instant::now() < end, "{text:?} != {expected:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait("partial");
        std::fs::write(&path, b"next\n").unwrap();
        wait("partial\nnext\n");
        std::fs::write(&path, b"x").unwrap();
        wait("partial\nnext\nx");
    }

    /// Names in `directory` of ede working directories (`ede-` and random
    /// characters).
    fn working_directories(directory: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("ede-"))
            .collect()
    }

    /// Dropping a follower's Reader only cancels it: its thread retires the
    /// capture's working directory to the storage reclaimer as it ends.
    /// `Threads::wait` returns only once that thread has ended, so a storage
    /// shutdown after it removes the directory, even though the thread was
    /// sleeping between polls when cancelled.
    #[test]
    fn waiting_for_capture_threads_finds_their_working_files_removed() {
        let directory = tempfile::tempdir().unwrap();
        let work = directory.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let service = StorageService::new(OpenOptions {
            working_directory: Some(work.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        let path = directory.path().join("app.log");
        std::fs::write(&path, b"followed\n").unwrap();
        let threads = Arc::<Threads>::default();
        let reader = Reader::spawn(
            Source::Follow(path),
            service.captures(),
            &Arc::new(0.into()),
            &threads,
        )
        .unwrap();
        let end = crate::test_support::deadline();
        while !matches!(reader.latest().phase, Some(Phase::Waiting(_))) {
            assert!(Instant::now() < end, "the follower never went idle");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(working_directories(&work).len(), 1);
        assert!(
            !threads.wait(Instant::now()),
            "a running follower is still counted"
        );
        // Leave a published snapshot in the mailbox, so the thread holds the
        // last reference to it once the Reader is gone.
        std::fs::OpenOptions::new()
            .append(true)
            .open(directory.path().join("app.log"))
            .unwrap()
            .write_all(b"more\n")
            .unwrap();
        let end = crate::test_support::deadline();
        while reader
            .latest
            .lock()
            .unwrap()
            .snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.len() < 14)
        {
            assert!(Instant::now() < end, "the appended line was not published");
            thread::sleep(Duration::from_millis(2));
        }
        drop(reader);
        assert!(threads.wait(crate::test_support::deadline()));
        // The thread has retired its generation; the storage shutdown waits
        // for the reclaimer that removes it.
        service.shutdown().wait().unwrap();
        assert_eq!(working_directories(&work), Vec::<String>::new());
    }

    /// The wait gives up at its deadline while a capture thread runs on.
    #[test]
    fn waiting_for_a_running_capture_thread_stops_at_the_deadline() {
        let threads = Arc::<Threads>::default();
        let running = threads.enter();
        let started = Instant::now();
        assert!(!threads.wait(started + Duration::from_millis(30)));
        assert!(started.elapsed() >= Duration::from_millis(30));
        drop(running);
        assert!(threads.wait(Instant::now()));
    }

    /// The last capture thread to end wakes a waiter at once, so exit does
    /// not spend its whole bound when every source stopped promptly.
    #[test]
    fn the_last_capture_thread_to_end_wakes_the_waiter() {
        let threads = Arc::<Threads>::default();
        let running = threads.enter();
        let bound = Duration::from_secs(20);
        let waiter = {
            let threads = threads.clone();
            thread::spawn(move || {
                let started = Instant::now();
                let ended = threads.wait(started + bound);
                (ended, started.elapsed())
            })
        };
        // Give the waiter time to block on the condition variable; dropping
        // earlier would only make the test pass without a wake-up.
        thread::sleep(Duration::from_millis(100));
        drop(running);
        let (ended, elapsed) = waiter.join().unwrap();
        assert!(ended);
        assert!(
            elapsed < bound / 2,
            "the waiter slept {elapsed:?}: ending a thread did not wake it"
        );
    }

    #[test]
    fn exact_cap_can_finish_on_eof_and_retry_failed_adoption() {
        use crate::document::{FaultInjector, IoPoint};
        use std::sync::atomic::AtomicBool;

        #[derive(Debug, Default)]
        struct FailWrite(AtomicBool);
        impl FaultInjector for FailWrite {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if point == IoPoint::Write && self.0.swap(false, Ordering::AcqRel) {
                    return Err(io::Error::other("injected finish failure"));
                }
                Ok(())
            }
        }

        let fault = Arc::new(FailWrite::default());
        let service = StorageService::new(OpenOptions {
            faults: Some(fault.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        let (read, write) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(write);
        let reader = Reader::spawn(
            Source::Stdin(File::from(read)),
            service.captures().with_limits(4, 4),
            &Arc::new(0.into()),
            &Arc::default(),
        )
        .unwrap();
        writer.write_all(b"abcd").unwrap();
        let end = crate::test_support::deadline();
        let snapshot = loop {
            if let Some(snapshot) = reader
                .latest()
                .snapshot
                .filter(|snapshot| snapshot.len() == 4)
            {
                break snapshot;
            }
            assert!(
                Instant::now() < end,
                "capture never reached the exact quota"
            );
            thread::sleep(Duration::from_millis(2));
        };
        fault.0.store(true, Ordering::Release);
        drop(writer);
        while !matches!(reader.latest().phase, Some(Phase::FinishFailed(_))) {
            assert!(Instant::now() < end, "clean EOF did not attempt adoption");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            snapshot
                .read_window(crate::document::ByteOffset(0), 4)
                .unwrap()
                .text(),
            "abcd"
        );
        reader.retry();
        while !matches!(reader.latest().phase, Some(Phase::Finished(_))) {
            assert!(
                Instant::now() < end,
                "retry never prepared the same capture"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn exact_cap_detects_extra_cr_without_waiting_for_eof() {
        let (r, w) = nix::unistd::pipe().unwrap();
        let mut writer = File::from(w);
        let service = StorageService::new(OpenOptions::default()).unwrap();
        let factory = service.captures().with_limits(4, 16);
        let reader = Reader::spawn(
            Source::Stdin(File::from(r)),
            factory,
            &Arc::new(0.into()),
            &Arc::default(),
        )
        .unwrap();
        writer.write_all(b"abcd").unwrap();
        let deadline = crate::test_support::deadline();
        loop {
            if reader.latest().snapshot.is_some_and(|s| s.len() == 4) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "initial capture did not reach exact cap"
            );
            thread::sleep(Duration::from_millis(2));
        }
        writer.write_all(b"\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if matches!(reader.latest().phase, Some(Phase::Failed(_))) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "proved overflow by one CR, but still waiting for the idle producer"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use crate::document::{FaultInjector, IoPoint, OpenOptions, StorageService};
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    #[derive(Debug)]
    struct WriteGate {
        arm: AtomicBool,
        hit: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }

    impl FaultInjector for WriteGate {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Write && self.arm.swap(false, Ordering::AcqRel) {
                self.hit.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            Ok(())
        }
    }

    #[test]
    fn close_releases_the_pipe_during_a_blocked_spool_write() {
        let (read_end, write_end) = nix::unistd::pipe().unwrap();
        let (hit, blocked) = mpsc::sync_channel(1);
        let (release, proceed) = mpsc::sync_channel(1);
        let gate = Arc::new(WriteGate {
            arm: AtomicBool::new(false),
            hit,
            release: Mutex::new(proceed),
        });
        let service = StorageService::new(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        let slots = Arc::new(0.into());
        let reader = Reader::spawn(
            Source::Stdin(File::from(read_end)),
            service.captures(),
            &slots,
            &Arc::default(),
        )
        .unwrap();

        let deadline = crate::test_support::deadline();
        while reader.latest().snapshot.is_none() {
            assert!(Instant::now() < deadline, "capture never opened");
            thread::sleep(Duration::from_millis(2));
        }
        gate.arm.store(true, Ordering::Release);
        nix::unistd::write(&write_end, b"gate me").unwrap();
        blocked
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        drop(reader);

        let deadline = Instant::now() + Duration::from_millis(600);
        while nix::unistd::write(&write_end, b"x") != Err(Errno::EPIPE) {
            assert!(
                Instant::now() < deadline,
                "pipe reader remained open while the spool was blocked"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            slots.load(Ordering::Acquire),
            1,
            "cancelled work still occupies its slot"
        );
        release.send(()).unwrap();
        let deadline = crate::test_support::deadline();
        while slots.load(Ordering::Acquire) != 0 {
            assert!(
                Instant::now() < deadline,
                "cancelled capture did not release its slot"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}
