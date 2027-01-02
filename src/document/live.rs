//! Append-only text for live captures, using the document store's paged source and index.

use super::{
    Cancellation, Document, DocumentId, Earlier, Error, Format, Newline, OpenOptions, Revision,
    SaveOutcome, SaveReport, Snapshot,
    history::{History, State},
    kept::{KeptTexts, OneText},
    resources::Resources,
    source::{HISTORY, replacement_file},
    tree::{Entry, Root},
    types::identity,
};
use std::{
    fs::File,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

/// Per-session allocator for stream sources sharing ordinary document resource pools.
#[derive(Clone)]
pub(crate) struct CaptureFactory {
    options: OpenOptions,
    resources: Arc<Resources>,
    quota: Arc<Quota>,
    per_stream: u64,
}

/// A text in the profile that is to be copied.
pub(crate) enum StoredCopy {
    /// Of an unnamed tab.
    Scratch(File),
    /// Kept edits.
    Kept(KeptTexts, Format),
}

/// Single-use handoff prepared at clean EOF. Failed admission leaves the capture owned here.
#[derive(Clone)]
pub struct CaptureAdoption(Arc<Mutex<Option<Document>>>);

impl CaptureAdoption {
    pub(crate) fn new(document: Document) -> Self {
        Self(Arc::new(Mutex::new(Some(document))))
    }

    pub(super) fn take(&self, cancel: &Cancellation) -> Result<Document, Error> {
        let mut value = self.0.lock().map_err(|_| Error::CorruptStorage)?;
        let document = value.as_ref().ok_or(Error::Closed)?;
        let mut store = document.store.lock().map_err(|_| Error::CorruptStorage)?;
        cancel.check()?;
        store.captured.take();
        drop(store);
        value.take().ok_or(Error::Closed)
    }
}

impl CaptureFactory {
    pub(super) fn new(options: OpenOptions, resources: Arc<Resources>) -> Self {
        Self {
            options,
            resources,
            quota: Arc::new(Quota {
                limit: 8 << 30,
                used: Mutex::default(),
                settled: Condvar::new(),
            }),
            per_stream: 2 << 30,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(mut self, per_stream: u64, total: u64) -> Self {
        self.per_stream = per_stream;
        self.quota = Arc::new(Quota {
            limit: total,
            used: Mutex::default(),
            settled: Condvar::new(),
        });
        self
    }

    /// Write a text that is in the profile to a new file at `path` on this
    /// computer. Kept edits have to be as they were.
    pub(crate) fn copy_stored(
        &self,
        text: StoredCopy,
        path: PathBuf,
        cancel: &Cancellation,
    ) -> SaveReport {
        let open = || {
            let options = self.options.clone();
            let resources = self.resources.clone();
            let file = match text {
                StoredCopy::Scratch(file) => file,
                StoredCopy::Kept(texts, format) => {
                    match texts.edited(format, &options, &resources, cancel)? {
                        None => return Err(Error::CorruptStorage),
                        Some(OneText::Stored(text, _)) => text.file,
                        Some(OneText::Left(text)) => return Ok((None, text)),
                    }
                }
            };
            let document = Document::open_pinned(file, options, resources, cancel, |_| {})?;
            let snapshot = document.snapshot()?;
            Ok((Some(document), snapshot))
        };
        match open() {
            Ok((_document, snapshot)) => {
                snapshot.export_retained(path, [None; 2], Ok(None), Earlier::Nothing, cancel)
            }
            Err(error) => SaveReport {
                document: DocumentId(0),
                revision: Revision(0),
                outcome: SaveOutcome::NotCommitted,
                error: Some(error),
            },
        }
    }

    /// Allocate a private contiguous source on its own worker.
    pub(crate) fn open(&self) -> Result<Capture, Error> {
        let document = Document::new_shared(self.options.clone(), self.resources.clone())?;
        let staging = self.resources.buffers.acquire((64 << 10) + 512)?;
        {
            let mut store = document.store.lock().map_err(|_| Error::CorruptStorage)?;
            store.captured = Some(Payload {
                quota: self.quota.clone(),
                committed: 0,
            });
        }
        Ok(Capture {
            document,
            last_width: 0,
            limit: self.per_stream,
            _staging: staging,
        })
    }
}

#[derive(Default)]
struct Used {
    committed: u64,
    pending: u64,
}

struct Quota {
    limit: u64,
    used: Mutex<Used>,
    settled: Condvar,
}

/// Held by the store generation, so the last lease releases retained capacity.
pub(super) struct Payload {
    quota: Arc<Quota>,
    committed: u64,
}

impl Drop for Payload {
    fn drop(&mut self) {
        let mut used = self.quota.used.lock().unwrap_or_else(|e| e.into_inner());
        used.committed -= self.committed;
        self.quota.settled.notify_all();
    }
}

/// Pending capacity is counted before disk work and returned even on cancellation.
struct Reservation {
    quota: Arc<Quota>,
    bytes: u64,
    committed: bool,
}

impl Reservation {
    fn acquire(
        quota: &Arc<Quota>,
        want: usize,
        choose: impl FnOnce(usize) -> usize,
        cancel: &Cancellation,
    ) -> Result<Self, Error> {
        let mut used = quota.used.lock().map_err(|_| Error::CorruptStorage)?;
        let mut available = quota.limit - used.committed - used.pending;
        while want as u64 > available && used.pending > 0 {
            cancel.check()?;
            (used, _) = quota
                .settled
                .wait_timeout(used, Duration::from_millis(20))
                .map_err(|_| Error::CorruptStorage)?;
            available = quota.limit - used.committed - used.pending;
        }
        cancel.check()?;
        let bytes = choose(want.min(available as usize)) as u64;
        used.pending += bytes;
        Ok(Self {
            quota: quota.clone(),
            bytes,
            committed: false,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut used = self.quota.used.lock().unwrap_or_else(|e| e.into_inner());
        used.pending -= self.bytes;
        if self.committed {
            used.committed += self.bytes;
        }
        self.quota.settled.notify_all();
    }
}

/// One writer privately owns storage until clean stdin EOF allows scratch adoption.
pub(crate) struct Capture {
    document: Document,
    last_width: u64,
    limit: u64,
    _staging: super::Permit,
}

impl Capture {
    /// Serialized bytes committed so far, including a leading BOM.
    pub(crate) fn retained(&self) -> u64 {
        self.document.current.root.entry.bytes + u64::from(self.document.current.format.bom) * 3
    }

    /// Limit source lookahead when the per-source quota is exactly filled.
    pub(crate) fn at_capacity(&self) -> bool {
        self.retained() == self.limit
            || self.document.store.lock().ok().is_some_and(|store| {
                store.captured.as_ref().is_some_and(|payload| {
                    payload
                        .quota
                        .used
                        .lock()
                        .ok()
                        .is_some_and(|used| used.committed == payload.quota.limit)
                })
            })
    }

    /// Prefix lease can be read independently while an append or finish is in flight.
    pub(crate) fn snapshot(&self) -> Result<Snapshot, Error> {
        let mut snapshot = self.document.capture_snapshot(false)?;
        snapshot.reader.tree.stream_reader = true;
        Ok(snapshot)
    }

    /// Commit only complete validated units, with no per-append tree pages.
    pub(crate) fn append(
        &mut self,
        bytes: &[u8],
        bom: bool,
        complete_prefix: impl FnOnce(usize) -> usize,
        cancel: &Cancellation,
    ) -> Result<usize, Error> {
        let previous = self.retained();
        let want = bytes.len().min((self.limit - previous) as usize);
        let mut store = self
            .document
            .store
            .lock()
            .map_err(|_| Error::CorruptStorage)?;
        let payload = store.captured.as_ref().ok_or(Error::CorruptStorage)?;
        let mut reservation = Reservation::acquire(&payload.quota, want, complete_prefix, cancel)?;
        let count = reservation.bytes as usize;
        if count == 0 {
            return Ok(0);
        }
        let bom_len = usize::from(bom) * 3;
        let text = &bytes[bom_len..count];
        let lines = store.source.index.total();
        let next_revision = self
            .document
            .revision
            .0
            .checked_add(1)
            .ok_or(Error::CorruptStorage)?;
        let next_identity = identity()?;
        let received = store.source.length;
        store.source.reserve_after(received, count as u64 + 512)?;
        if let Err(error) = store
            .source
            .append(&bytes[..count], false)
            .and_then(|()| cancel.check())
        {
            let _ = store.source.rollback(previous, lines);
            return Err(error);
        }
        let format = Format {
            bom: self.document.current.format.bom || bom,
            newline: if lines == 0 {
                match memchr::memchr(b'\n', text) {
                    Some(i) if i > 0 && text[i - 1] == b'\r' => Newline::CrLf,
                    Some(_) => Newline::Lf,
                    None => self.document.current.format.newline,
                }
            } else {
                self.document.current.format.newline
            },
        };
        let mut start = 0;
        for lf in memchr::memchr_iter(b'\n', text) {
            self.last_width += (lf - start) as u64;
            store.original_longest = store.original_longest.max(self.last_width);
            self.last_width = 0;
            start = lf + 1;
        }
        self.last_width += (text.len() - start) as u64;
        store.original_longest = store.original_longest.max(self.last_width);
        let skip = if format.bom { 3 } else { 0 };
        self.document.current = State {
            root: Root::contiguous(Entry {
                id: skip,
                bytes: store.source.len() - skip,
                lines: store.source.index.total(),
            }),
            format,
            identity: next_identity,
        };
        self.document.revision = Revision(next_revision);
        store.captured.as_mut().expect("live capture").committed += reservation.bytes;
        reservation.committed = true;
        Ok(count)
    }

    /// Convert its final text into a scratch leaf and start fresh undo history in place.
    pub(crate) fn finish(mut self, cancel: &Cancellation) -> Result<Document, (Box<Self>, Error)> {
        let result = (|| {
            let mut store = self
                .document
                .store
                .lock()
                .map_err(|_| Error::CorruptStorage)?;
            let old = self.document.current;
            let id = identity()?;
            let revision = Revision(
                self.document
                    .revision
                    .0
                    .checked_add(1)
                    .ok_or(Error::CorruptStorage)?,
            );
            let root = store.initial(Entry {
                id: if old.format.bom { 3 } else { 0 },
                ..old.root.entry
            })?;
            let state = State {
                root,
                identity: id,
                ..old
            };
            let history = History::new(
                replacement_file(&store.directory.path().join(HISTORY))?,
                state,
            )?;
            cancel.check()?;
            self.document.current = state;
            self.document.revision = revision;
            self.document.history = history;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(self.document),
            Err(error) => Err((Box::new(self), error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{FaultInjector, IoPoint, StorageService, platform};
    use std::{
        io,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    /// Holds the next source write until released, then fails it.
    #[derive(Debug)]
    struct FailingWriteGate {
        armed: AtomicBool,
        hit: mpsc::SyncSender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl FaultInjector for FailingWriteGate {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Write && self.armed.swap(false, Ordering::AcqRel) {
                self.hit.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                return Err(io::Error::other("injected write failure"));
            }
            Ok(())
        }
    }

    fn gated_factory() -> (
        StorageService,
        CaptureFactory,
        Arc<FailingWriteGate>,
        mpsc::Receiver<()>,
        mpsc::SyncSender<()>,
    ) {
        let (hit, blocked) = mpsc::sync_channel(1);
        let (release, proceed) = mpsc::sync_channel(1);
        let gate = Arc::new(FailingWriteGate {
            armed: AtomicBool::new(false),
            hit,
            release: Mutex::new(proceed),
        });
        let service = StorageService::new(OpenOptions {
            faults: Some(gate.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        let factory = service.captures().with_limits(8, 8);
        (service, factory, gate, blocked, release)
    }

    /// Appends `bytes` on another thread, reporting the granted count.
    fn append_on_thread(
        mut capture: Capture,
        bytes: &'static [u8],
        cancel: Cancellation,
    ) -> (
        mpsc::Receiver<Result<usize, Error>>,
        thread::JoinHandle<Capture>,
    ) {
        let (done, result) = mpsc::channel();
        let handle = thread::spawn(move || {
            done.send(capture.append(bytes, false, |n| n, &cancel))
                .unwrap();
            capture
        });
        (result, handle)
    }

    /// A stream can go on for ever. It takes no more than half of a disk that has little
    /// room, in however small pieces it comes.
    #[test]
    fn a_stream_leaves_as_much_free_as_it_has() {
        let service = StorageService::new(OpenOptions::default()).unwrap();
        let mut capture = service.captures().open().unwrap();
        let (piece, cancel) = ([b'a'; 32 << 10], Cancellation::default());
        let free = 9 << 20;
        let mut received = 0;
        let error = loop {
            let appended = platform::free_space_override::with(
                move |_| Some(free),
                || capture.append(&piece, false, |n| n, &cancel),
            );
            match appended {
                Ok(count) => received += count as u64,
                Err(error) => break error,
            }
        };
        assert!(matches!(
            error,
            Error::ResourceLimit("insufficient working disk space")
        ));
        assert!(free - received < 1 << 20, "{received}");
    }

    /// Another capture's in-flight reservation is not treated as used: a contending append
    /// waits for it to settle and then receives the capacity a failed append gave back.
    #[test]
    fn contending_appends_wait_for_pending_reservations_to_settle() {
        let (_service, factory, gate, blocked, release) = gated_factory();
        let first = factory.open().unwrap();
        let second = factory.open().unwrap();
        gate.armed.store(true, Ordering::Release);
        let (first_result, first_handle) =
            append_on_thread(first, b"aaaaaa", Cancellation::default());
        blocked
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let (second_result, second_handle) =
            append_on_thread(second, b"bbbbbb", Cancellation::default());
        assert!(
            second_result
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "the second append must wait while six of eight bytes are pending"
        );
        release.send(()).unwrap();
        assert!(
            first_result
                .recv_timeout(crate::test_support::timeout())
                .unwrap()
                .is_err()
        );
        assert_eq!(
            second_result
                .recv_timeout(crate::test_support::timeout())
                .unwrap()
                .unwrap(),
            6
        );
        let first = first_handle.join().unwrap();
        let second = second_handle.join().unwrap();
        assert_eq!((first.retained(), second.retained()), (0, 6));

        let mut third = factory.open().unwrap();
        assert_eq!(
            third
                .append(b"cccccc", false, |n| n, &Cancellation::default())
                .unwrap(),
            2,
            "settled capacity is shared: only the remainder is granted"
        );
        assert!(third.at_capacity());
    }

    /// Cancellation ends the wait for a pending reservation without reserving anything.
    #[test]
    fn cancellation_ends_a_wait_for_pending_capacity() {
        let (_service, factory, gate, blocked, release) = gated_factory();
        let first = factory.open().unwrap();
        let second = factory.open().unwrap();
        gate.armed.store(true, Ordering::Release);
        let (first_result, first_handle) =
            append_on_thread(first, b"aaaaaa", Cancellation::default());
        blocked
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        let cancel = Cancellation::default();
        let (second_result, second_handle) = append_on_thread(second, b"bbbbbb", cancel.clone());
        cancel.cancel();
        assert!(matches!(
            second_result
                .recv_timeout(crate::test_support::timeout())
                .unwrap(),
            Err(Error::Cancelled)
        ));
        release.send(()).unwrap();
        assert!(
            first_result
                .recv_timeout(crate::test_support::timeout())
                .unwrap()
                .is_err()
        );
        assert_eq!(second_handle.join().unwrap().retained(), 0);
        drop(first_handle.join().unwrap());
        let mut third = factory.open().unwrap();
        assert_eq!(
            third
                .append(b"cccccccc", false, |n| n, &Cancellation::default())
                .unwrap(),
            8,
            "neither the failed nor the cancelled append kept capacity"
        );
    }
}
