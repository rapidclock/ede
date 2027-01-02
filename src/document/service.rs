//! Document owner and independent workers for reads, file preparation, and saves.
//!
//! Submission/poll/close never wait for filesystem work. Result backpressure may
//! stop workers, but closing/cancelling remains independent of queue capacity.

use super::{
    ByteOffset, Cancellation, DocumentId, Earlier, Error, JobId, OpenOptions, OpenProgress,
    Revision, SaveReport, SaveTarget, Snapshot, StagedTransaction, StorageLimits, StorageStats,
    TextRange, Window,
    model::Document,
    resources::{Permit, Resources},
    sleep::Sleeping,
    types::identity,
};
use crate::ssh::files::Files;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Storage operation. Small UI insertions have explicit payload admission;
/// arbitrarily large batches use an already disk-spooled transaction.
pub enum Request {
    /// Prepare a named document, reporting provisional progress through its Job.
    Open(PathBuf),
    /// Take over a file of a server that was read into the working folder.
    #[doc(hidden)]
    OpenFetched(Box<super::Fetched>),
    /// Make a document again from edits that were kept when ede was quit.
    /// Answers with [`Response::Restored`].
    #[doc(hidden)]
    OpenKept(Box<super::OpenKept>),
    /// Restore a validated recovery object as an unnamed document with fresh history.
    Restore {
        /// Immutable recovery-object path, never a named save destination.
        path: PathBuf,
        /// Checkpointed format, including the suggested Enter convention.
        format: super::Format,
        /// Expected logical text length, excluding the serialization BOM.
        len: u64,
    },
    #[doc(hidden)]
    RestorePinned {
        file: std::fs::File,
        format: super::Format,
        len: u64,
    },
    /// Create an unnamed empty document.
    New,
    /// Install a completely prepared capture as a new editable document.
    #[doc(hidden)]
    Adopt(super::CaptureAdoption),
    /// Obtain current path, dirty state and retained history positions.
    Info(DocumentId),
    /// Obtain managed cache usage and working-store disk sizes on the owner.
    Stats(DocumentId),
    /// Capture an immutable bounded read/save lease.
    Snapshot(DocumentId),
    /// Capture a budgeted background lease that pins its own generation during compaction.
    BackgroundSnapshot(DocumentId),
    /// Read a bounded window from a captured state.
    Read {
        /// Captured immutable state.
        snapshot: Snapshot,
        /// Scalar-aligned logical byte position.
        start: ByteOffset,
        /// Maximum output bytes, at least four.
        max_bytes: usize,
    },
    /// Locate a zero-based line in an immutable captured state.
    LocateLine {
        /// Captured immutable state.
        snapshot: Snapshot,
        /// Zero-based line number.
        line: u64,
    },
    /// Begin a disk-spooled transaction for a current document revision.
    BeginTransaction {
        /// Document to edit.
        document: DocumentId,
        /// Required current revision.
        expected: Revision,
    },
    /// Apply a bounded, single replacement from the UI.
    Replace {
        /// Document to edit.
        document: DocumentId,
        /// Required current revision.
        expected: Revision,
        /// Logical replacement range.
        range: TextRange,
        /// Inserted UTF-8 text; charged before queue admission.
        text: String,
    },
    /// Commit a fully disk-staged batch against its captured revision.
    Apply {
        /// Document to edit.
        document: DocumentId,
        /// Completed staged transaction.
        transaction: StagedTransaction,
    },
    /// Undo one transaction.
    Undo {
        /// Document to edit.
        document: DocumentId,
        /// Required current revision.
        expected: Revision,
    },
    /// Redo one transaction.
    Redo {
        /// Document to edit.
        document: DocumentId,
        /// Required current revision.
        expected: Revision,
    },
    /// Save precisely a captured immutable revision.
    Save {
        /// Captured immutable state.
        snapshot: Snapshot,
        /// Explicit target intent.
        target: SaveTarget,
    },
    /// Keep the text as it is now for a save that has to wait. Unlike a
    /// snapshot it is no lease, so that everything else goes on. Answers with
    /// [`Response::TextKept`].
    KeepText {
        /// Document whose text is kept.
        document: DocumentId,
        /// Those kept before that are still wanted.
        beside: Vec<Revision>,
    },
    /// The text of this revision, which [`Request::KeepText`] has kept, for
    /// [`Request::Save`]. A save that is done forgets its text.
    KeptText {
        /// Document whose text was kept.
        document: DocumentId,
        /// What the answer to the request said.
        revision: Revision,
    },
    /// What to store of a document of a server with edits that can not be saved
    /// now. Answers with [`Response::KeptEdits`].
    KeptEdits {
        /// Document with the edits.
        document: DocumentId,
        /// The text of a save that was cut off, which [`Request::KeepText`] has
        /// kept, if nobody could look since whether it arrived.
        cut: Option<Revision>,
    },
    /// Which documents have unsaved edits to a file, and what a backup of them
    /// depends on. Answers with [`Response::Unsaved`]. It reads no file.
    Unsaved,
    /// Where the unsaved edits of these documents are in their working files. A
    /// document that sleeps goes on sleeping. Answers with [`Response::BackedUp`].
    BackUp(Vec<DocumentId>),
    /// Whether these edits still suit their file, which is on this computer. Answers
    /// with [`Response::Suits`].
    Suits(Box<super::OpenKept>),
    /// Reclaim unreachable working data; external leases must first be released.
    Compact(DocumentId),
    /// Follow a rename on disk: a saved path at or inside `from` moves to the
    /// same place under `to`. Answers with the document's new [`Response::Info`].
    Retarget {
        /// Document whose save destination moves.
        document: DocumentId,
        /// The renamed entry's old absolute path.
        from: PathBuf,
        /// Its new absolute path.
        to: PathBuf,
    },
    /// The file of a server was found again after a rename, unchanged: its path
    /// leads to `resolved` now. Answers with the new [`Response::Info`].
    Locate {
        /// Document whose file it is.
        document: DocumentId,
        /// Where the path leads to, with every link in it followed.
        resolved: PathBuf,
    },
    /// Close the document's files until [`Request::Wake`], when nothing uses
    /// it. Its text, undo steps and save point stay, and so does `view`.
    ///
    /// Refused with [`Error::Busy`] while there is a snapshot, a staged
    /// transaction, or work that holds one. A document that sleeps answers
    /// only [`Request::Info`], [`Request::Retarget`], [`Request::Locate`],
    /// [`Request::ClosedText`], [`Request::Wake`] and [`StorageService::close`]; everything else gets
    /// [`Error::Asleep`].
    Sleep {
        /// Document whose files are closed.
        document: DocumentId,
        /// What the caller wants back on waking, such as the carets.
        view: Vec<u8>,
    },
    /// Open the files of a sleeping document again. It stays asleep when that
    /// fails. An open document answers with [`Error::Busy`].
    Wake(DocumentId),
    /// The text of a sleeping document, to read it and leave the document
    /// asleep. An open document answers with [`Error::Busy`].
    ClosedText(DocumentId),
    /// Capture immutable clean named state for background refresh preparation.
    PrepareRefresh(DocumentId),
    #[doc(hidden)]
    PrepareScratchRefresh(DocumentId),
    /// Capture an editable branch for off-owner batch preparation.
    PrepareEdit(DocumentId),
    /// Publish a complete private batch against its original revision.
    FinishEdit {
        /// Stable live document identity.
        document: DocumentId,
        /// Complete candidate whose preparation performed no live mutation.
        prepared: Box<super::PreparedEdit>,
    },
    /// Atomically install prepared content if its captured revision/baseline remain eligible.
    Refresh {
        /// Original runtime document identity.
        document: DocumentId,
        /// Validated private candidate and its original snapshot lease.
        prepared: Box<super::PreparedRefresh>,
    },
}
impl Request {
    /// Whether it is about several documents.
    fn is_shared(&self) -> bool {
        matches!(self, Self::Unsaved | Self::BackUp(_) | Self::Suits(_))
    }

    /// Originating identity, except when opening/creating a new one.
    fn document(&self) -> Option<DocumentId> {
        match self {
            Self::Unsaved | Self::BackUp(_) | Self::Suits(_) => None,
            Self::Open(_)
            | Self::OpenFetched(_)
            | Self::OpenKept(_)
            | Self::Restore { .. }
            | Self::RestorePinned { .. }
            | Self::New
            | Self::Adopt(_) => None,
            Self::Info(id)
            | Self::Stats(id)
            | Self::Snapshot(id)
            | Self::BackgroundSnapshot(id)
            | Self::Wake(id)
            | Self::ClosedText(id)
            | Self::Compact(id)
            | Self::PrepareRefresh(id)
            | Self::PrepareScratchRefresh(id)
            | Self::PrepareEdit(id) => Some(*id),
            Self::Read { snapshot, .. }
            | Self::LocateLine { snapshot, .. }
            | Self::Save { snapshot, .. } => Some(snapshot.document()),
            Self::BeginTransaction { document, .. }
            | Self::Replace { document, .. }
            | Self::Apply { document, .. }
            | Self::Undo { document, .. }
            | Self::Redo { document, .. } => Some(*document),
            Self::KeepText { document, .. }
            | Self::KeptText { document, .. }
            | Self::KeptEdits { document, .. }
            | Self::Refresh { document, .. }
            | Self::FinishEdit { document, .. }
            | Self::Sleep { document, .. }
            | Self::Retarget { document, .. }
            | Self::Locate { document, .. } => Some(*document),
        }
    }
    /// Conservative owned payload charge. Staged file contents do not reside in memory.
    fn payload(&self) -> usize {
        match self {
            Self::Replace { text, .. } => text.capacity(),
            Self::Sleep { view, .. } => view.capacity(),
            Self::Open(path) | Self::Restore { path, .. } => path.capacity(),
            Self::BackUp(documents) => documents.capacity() * size_of::<DocumentId>(),
            Self::Save {
                target: SaveTarget::New(path),
                ..
            } => path.capacity(),
            _ => 0,
        }
    }
}
/// Successful operation result; semantic/OS failures are carried by Completion.
pub enum Response {
    /// A newly opened/created document is ready and owned by its worker.
    Ready {
        /// New identity.
        document: DocumentId,
        /// Initial monotonic epoch.
        revision: Revision,
    },
    /// A document was made again from kept edits.
    Restored {
        /// New identity.
        document: DocumentId,
        /// Initial monotonic epoch.
        revision: Revision,
        /// What became of the edits.
        outcome: super::Restored,
    },
    /// Current document metadata, read on the owning worker.
    Info(DocumentInfo),
    /// Measured managed usage for the owner's current revision.
    Stats {
        /// Current monotonic content epoch.
        revision: Revision,
        /// Managed caches and working-file sizes; OS page cache is separate.
        usage: StorageStats,
    },
    /// Bounded immutable state lease.
    Snapshot(Snapshot),
    /// Valid scalar-aligned text and continuation.
    Window(Window),
    /// Exact logical byte location of a line.
    Line(ByteOffset),
    /// An editable disk-spooled transaction plan.
    Transaction(StagedTransaction),
    /// A published content epoch, including undo/redo or a no-op.
    Changed {
        /// Current epoch.
        revision: Revision,
        /// Number of whole undo roots pruned by this edit.
        history_pruned: u64,
    },
    /// Precise pre/post-commit persistence outcome.
    Saved(SaveReport),
    /// The text of this revision is kept for a save.
    TextKept(Revision),
    /// What to store of edits that can not be saved now.
    KeptEdits(Box<super::KeptEdits>),
    /// The documents with unsaved edits.
    Unsaved(Vec<(DocumentId, super::Unsaved)>),
    /// Where each document has its unsaved edits, or `None` when it has none any
    /// more. A document that was closed is left out.
    BackedUp(Vec<(DocumentId, Result<Option<super::Backup>, Error>)>),
    /// Whether the edits are to the file as it is now, or in it already.
    Suits(bool),
    /// Compaction finished without changing text, revision, or undo semantics.
    Compacted,
    /// The document's files are closed.
    Asleep,
    /// The document's files are open again.
    Awake {
        /// Current document metadata, as from [`Request::Info`].
        info: DocumentInfo,
        /// What [`Request::Sleep`] was given, or `None` when it cannot be read
        /// any more. The text and the undo steps are there in any case.
        view: Option<Vec<u8>>,
    },
    /// Where a sleeping document has its text.
    ClosedText(Box<super::ClosedText>),
    /// Immutable owner-captured task; its caller performs preparation off the mutation path.
    RefreshTask(Box<super::RefreshTask>),
    /// Atomic refresh outcome with explicit history pruning/reset information.
    Refreshed(super::RefreshReport),
    /// Immutable batch preparation input.
    EditTask(Box<super::EditTask>),
    /// Exact metadata acknowledged with the batch root swap.
    Edited(super::EditReport),
}
/// Small owner-consistent metadata for interactive state and bounded undo view history.
#[derive(Clone, Debug)]
pub struct DocumentInfo {
    /// Current monotonic revision.
    pub revision: Revision,
    /// Current content needs saving, including any uncertain publication.
    pub dirty: bool,
    /// Logical UTF-8 byte length, excluding any leading BOM.
    pub len: u64,
    /// Exact number of logical lines, including the final empty line after LF.
    pub lines: u64,
    /// Supplied save destination, separate from its display label.
    pub path: Option<PathBuf>,
    /// Semantic content identity, preserved by Undo and storage compaction.
    pub content_id: u64,
    /// Current retained undo descriptor identifier.
    pub history: u64,
    /// Oldest retained undo descriptor identifier.
    pub history_begin: u64,
    /// A next mutation needs compaction; interactive background leases must yield first.
    pub compaction_pending: bool,
    /// Last acknowledged named-file version; absent for unnamed documents.
    pub file_observation: Option<super::FileObservation>,
    /// The document has kept edits to a file of a server that has changed
    /// since. A save asks first.
    pub changed_meanwhile: bool,
}
/// A bounded progress slot keeps preview until consumed and coalesces numeric progress.
struct Progress {
    _permit: Permit,
    preview: Option<OpenProgress>,
    latest: Option<OpenProgress>,
}
/// Job handle; cancellation never needs a free queue slot.
pub struct Job {
    /// Unique execution identity.
    pub id: JobId,
    /// Originating document identity, allocated before an open begins.
    pub document: DocumentId,
    cancellation: Cancellation,
    progress: Arc<Mutex<Progress>>,
}
impl Job {
    /// Request cooperative cancellation independently of worker/result backpressure.
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }
    #[cfg(test)]
    /// Observe the job's cooperative cancellation in synchronized fault tests.
    pub(crate) fn cancellation(&self) -> Cancellation {
        self.cancellation.clone()
    }
    /// Take the initial preview, then latest coalesced preparation progress.
    pub fn take_progress(&self) -> Option<OpenProgress> {
        let mut progress = self.progress.lock().ok()?;
        progress.preview.take().or_else(|| progress.latest.take())
    }
}
/// Structured completion; retaining it also retains its aggregate admission charge.
pub struct Completion {
    /// Unique execution identity.
    pub job: JobId,
    /// Caller-supplied request identity, useful for discarding obsolete viewports.
    pub request: u64,
    /// Originating document, never reused for a later tab.
    pub document: DocumentId,
    /// Captured/requested revision where applicable.
    pub revision: Option<Revision>,
    /// Precise result; close converts stale pre-commit results to Closed.
    pub result: Result<Response, Error>,
    closed: Arc<AtomicBool>,
    opening: bool,
    _admission: Admission,
}
/// Failed admission returns ownership of the request so the caller can retry.
pub struct SubmissionError {
    /// Busy, Closed, resource exhaustion or worker failure.
    pub error: Error,
    /// Original request; large staged transactions are not lost on backpressure.
    pub request: Box<Request>,
}
impl std::fmt::Debug for SubmissionError {
    /// Show the failure and target without dumping text payloads or private snapshots.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmissionError")
            .field("error", &self.error)
            .field("document", &self.request.document())
            .finish_non_exhaustive()
    }
}
impl std::fmt::Display for SubmissionError {
    /// Present the admission failure; the owned request remains available for retry.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}
impl std::error::Error for SubmissionError {
    /// Retain the underlying typed storage error in the standard error chain.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}
/// Global entry reservation, including queued, running, and unconsumed completions.
struct Admission {
    entries: Arc<AtomicUsize>,
    _buffer: Permit,
}
impl Drop for Admission {
    /// Release exactly one successfully admitted entry.
    fn drop(&mut self) {
        self.entries.fetch_sub(1, Ordering::AcqRel);
    }
}
/// Internal envelope routes a document to the same owner for its entire lifetime.
struct Envelope {
    job: JobId,
    request_id: u64,
    document: DocumentId,
    request: Request,
    cancel: Cancellation,
    detect_line_ending: bool,
    save_copy: bool,
    /// The connection to save over, when the target is on a server.
    files: Option<Files>,
    /// What an earlier try of the save can have left there.
    earlier: Earlier,
    backup: Option<super::UntilBackup>,
    closed: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
    admission: Admission,
}
/// What comes with a request besides its content.
#[derive(Default)]
struct Admit {
    authority: Option<Cancellation>,
    detect_line_ending: bool,
    save_copy: bool,
    files: Option<Files>,
    earlier: Earlier,
    backup: Option<super::UntilBackup>,
}
/// The only worker-owned mutable document state and its resident metadata reservation.
struct OwnedDocument {
    document: Document,
    closed: Arc<AtomicBool>,
    /// The view of a document that is asleep for its caller. It had to be opened
    /// for a backup and could not be closed again.
    asleep: Option<Option<Vec<u8>>>,
    _permit: Permit,
}
/// A document that was just prepared, and what became of its kept edits if it
/// has some.
type Prepared = (OwnedDocument, Option<super::Restored>);
/// What an open document reserves of the buffer pool besides its working files.
const DOCUMENT_CHARGE: usize = 4096;
/// A document as its owner has it: open, or with all its files closed.
enum Held {
    Open(Box<OwnedDocument>),
    Asleep {
        document: Box<Sleeping>,
        closed: Arc<AtomicBool>,
    },
}
impl Held {
    /// Whether the caller has closed the document.
    fn is_closed(&self) -> bool {
        let closed = match self {
            Self::Open(owned) => &owned.closed,
            Self::Asleep { closed, .. } => closed,
        };
        closed.load(Ordering::Acquire)
    }
}
/// The documents of one owner.
struct Documents {
    held: HashMap<DocumentId, Held>,
    resources: Arc<Resources>,
}
impl Documents {
    /// The document `id` for a request that needs its files.
    fn open(&mut self, id: DocumentId) -> Result<&mut Document, Error> {
        match self.held.get_mut(&id) {
            Some(Held::Open(owned)) => Ok(&mut owned.document),
            Some(Held::Asleep { .. }) => {
                self.resources.asleep.fetch_add(1, Ordering::Relaxed);
                Err(Error::Asleep)
            }
            None => Err(Error::Closed),
        }
    }

    /// Current metadata of the document `id`, open or not.
    fn info(&self, id: DocumentId) -> Result<DocumentInfo, Error> {
        match self.held.get(&id) {
            Some(Held::Open(owned)) => owned.document.info(),
            Some(Held::Asleep { document, .. }) => Ok(document.info()),
            None => Err(Error::Closed),
        }
    }

    /// Follow a rename on disk with the document `id`, open or not.
    fn retarget(&mut self, id: DocumentId, from: &Path, to: &Path) -> Result<(), Error> {
        match self.held.get_mut(&id) {
            Some(Held::Open(owned)) => owned.document.retarget(from, to),
            Some(Held::Asleep { document, .. }) => document.retarget(from, to),
            None => return Err(Error::Closed),
        }
        Ok(())
    }

    /// The file of the document `id` is at `resolved` since a rename.
    fn locate(&mut self, id: DocumentId, resolved: PathBuf) -> Result<(), Error> {
        match self.held.get_mut(&id) {
            Some(Held::Open(owned)) => owned.document.locate(resolved),
            Some(Held::Asleep { document, .. }) => document.locate(resolved),
            None => return Err(Error::Closed),
        }
        Ok(())
    }

    /// Close the files of the document `id` and give back what they reserve.
    /// A document that sleeps already keeps the `view` that it has.
    fn sleep(&mut self, id: DocumentId, view: &[u8]) -> Result<(), Error> {
        let owned = match self.held.remove(&id) {
            Some(Held::Open(owned)) => owned,
            Some(asleep) => {
                self.held.insert(id, asleep);
                return Ok(());
            }
            None => return Err(Error::Closed),
        };
        let OwnedDocument {
            document,
            closed,
            asleep,
            _permit,
        } = *owned;
        let (held, result) = match document.sleep(view) {
            Ok(document) => {
                let document = Box::new(document);
                (Held::Asleep { document, closed }, Ok(()))
            }
            Err((document, error)) => {
                let owned = OwnedDocument {
                    document: *document,
                    closed,
                    asleep,
                    _permit,
                };
                (Held::Open(Box::new(owned)), Err(error))
            }
        };
        self.held.insert(id, held);
        result
    }

    /// Open the files of the document `id` again. Answers with the view that
    /// it was given, or that there is none any more. Nothing changes when it
    /// fails.
    fn wake(&mut self, id: DocumentId, options: &OpenOptions) -> Result<Response, Error> {
        match self.held.get_mut(&id) {
            Some(Held::Asleep { .. }) => {}
            Some(Held::Open(owned)) => {
                let view = owned.asleep.take().ok_or(Error::Busy)?;
                let info = self.info(id)?;
                return Ok(Response::Awake { info, view });
            }
            None => return Err(Error::Closed),
        }
        let _permit = self.resources.buffers.acquire(DOCUMENT_CHARGE)?;
        let Some(Held::Asleep { document, closed }) = self.held.remove(&id) else {
            return Err(Error::Closed);
        };
        let (held, result) = match document.wake(options, &self.resources) {
            Ok((document, view)) => {
                let owned = OwnedDocument {
                    document,
                    closed,
                    asleep: None,
                    _permit,
                };
                (Held::Open(Box::new(owned)), Ok(view))
            }
            Err((document, error)) => (Held::Asleep { document, closed }, Err(error)),
        };
        self.held.insert(id, held);
        Ok(Response::Awake {
            view: result?,
            info: self.info(id)?,
        })
    }

    /// The documents that have unsaved edits.
    fn unsaved(&self) -> Result<Vec<(DocumentId, super::Unsaved)>, Error> {
        let mut found = Vec::new();
        for (id, held) in self.held.iter().filter(|(_, held)| !held.is_closed()) {
            let unsaved = match held {
                Held::Open(owned) => owned.document.unsaved()?,
                Held::Asleep { document, .. } => document.unsaved(),
            };
            found.extend(unsaved.map(|unsaved| (*id, unsaved)));
        }
        Ok(found)
    }

    /// Where the document `id` has its unsaved edits.
    fn back_up(
        &mut self,
        id: DocumentId,
        options: &OpenOptions,
        cancel: &Cancellation,
    ) -> Result<Option<super::Backup>, Error> {
        match self.held.get_mut(&id) {
            Some(held) if held.is_closed() => return Err(Error::Closed),
            Some(Held::Open(owned)) => {
                let backup = owned.document.back_up(cancel);
                self.sleep_again(id);
                return backup;
            }
            Some(Held::Asleep { document, .. }) => match document.back_up(&options.limits) {
                Err(Error::Asleep) => {}
                backup => return backup,
            },
            None => return Err(Error::Closed),
        }
        // It needs other files, which it can get only awake.
        let Response::Awake { view, .. } = self.wake(id, options)? else {
            return Err(Error::CorruptStorage);
        };
        let backup = self.open(id)?.back_up(cancel);
        if let Some(Held::Open(owned)) = self.held.get_mut(&id) {
            owned.asleep = Some(view);
        }
        self.sleep_again(id);
        backup
    }

    /// Close the files of a document that is asleep for its caller. When that
    /// fails it goes on as if it was.
    fn sleep_again(&mut self, id: DocumentId) {
        let Some(Held::Open(owned)) = self.held.get_mut(&id) else {
            return;
        };
        let Some(view) = owned.asleep.take() else {
            return;
        };
        if self.sleep(id, view.as_deref().unwrap_or_default()).is_err()
            && let Some(Held::Open(owned)) = self.held.get_mut(&id)
        {
            owned.asleep = Some(view);
        }
    }

    /// The text of the sleeping document `id`.
    fn closed_text(&mut self, id: DocumentId, options: &OpenOptions) -> Result<Response, Error> {
        self.sleep_again(id);
        match self.held.get(&id) {
            Some(Held::Asleep { document, .. }) => Ok(Response::ClosedText(Box::new(
                document.text(options, &self.resources),
            ))),
            Some(Held::Open(_)) => Err(Error::Busy),
            None => Err(Error::Closed),
        }
    }

    /// Let go of the documents that were closed, except of the one with a
    /// running save.
    fn dispose_closed(&mut self, saving: &[PendingSave]) {
        let saves = |id| saving.iter().any(|save| save.envelope.document == id);
        self.held.retain(|id, held| {
            matches!(held, Held::Asleep { .. }) || !held.is_closed() || saves(*id)
        });
        // An open document goes to the reclaimer by itself. The folders of
        // sleeping ones go there together, with the one reservation that
        // everything in its queue holds.
        let closed: Vec<Held> = self
            .held
            .extract_if(|_, held| held.is_closed() && matches!(held, Held::Asleep { .. }))
            .map(|(_, held)| held)
            .collect();
        if closed.is_empty() {
            return;
        }
        match self
            .resources
            .buffers
            .acquire(super::source::GENERATION_CHARGE)
        {
            Ok(_permit) => self.resources.cleanup.retire(ClosedAsleep {
                documents: closed,
                _permit,
            }),
            Err(_) => drop(closed),
        }
    }
}
/// Sleeping documents that were closed, on their way to the reclaimer.
struct ClosedAsleep {
    documents: Vec<Held>,
    _permit: Permit,
}
impl super::cleanup::Garbage for ClosedAsleep {
    fn observe(&self) {}
    fn dispose(self: Box<Self>) {
        drop(self.documents);
    }
}
/// A named document prepared off the owner, still subject to cancellation on transfer.
struct PreparedOpen {
    envelope: Envelope,
    result: Result<Prepared, Error>,
    return_to: SyncSender<PreparedOpen>,
}
/// Rejected prepared storage is fully reclaimed before its terminal completion.
struct CancelledOpen(PreparedOpen);
impl super::cleanup::Garbage for CancelledOpen {
    fn observe(&self) {}
    fn dispose(self: Box<Self>) {
        let mut prepared = self.0;
        drop(std::mem::replace(
            &mut prepared.result,
            Err(Error::Cancelled),
        ));
        let sender = prepared.return_to.clone();
        let _ = sender.send(prepared);
    }
}
/// Bounded asynchronous storage bridge. Drop cancels and detaches; shutdown().wait()
/// provides orderly joining outside the terminal event loop.
pub struct StorageService {
    mutations: SyncSender<Envelope>,
    reads: SyncSender<Envelope>,
    inbox: Receiver<Completion>,
    workers: Vec<JoinHandle<()>>,
    documents: HashMap<DocumentId, Arc<AtomicBool>>,
    entries: Arc<AtomicUsize>,
    resources: Arc<Resources>,
    limits: StorageLimits,
    /// As given in the options: where every document keeps its working files.
    working_directory: Option<PathBuf>,
    captures: super::CaptureFactory,
    stopping: Arc<AtomicBool>,
}
/// Pending orderly shutdown. Waiting may block on OS I/O and must occur off the UI thread.
pub struct Shutdown {
    workers: Vec<JoinHandle<()>>,
    cleanup: Option<Arc<super::cleanup::Cleanup>>,
}
impl Shutdown {
    /// Resolve in-flight publishing saves and release owner-scoped working storage.
    pub fn wait(self) -> Result<(), Error> {
        let mut panicked = false;
        for worker in self.workers {
            // Join every owner even if an earlier one panicked. Returning early would
            // detach later workers while they still own in-flight operations/resources.
            panicked |= worker.join().is_err();
        }
        if let Some(cleanup) = self.cleanup {
            cleanup.wait();
        }
        if panicked {
            Err(Error::Io(std::io::Error::other("storage worker panicked")))
        } else {
            Ok(())
        }
    }
}
impl StorageService {
    /// The folder for working files that this service was given. `None` means
    /// the system's temporary folder, which an editor never uses.
    pub(crate) fn working_directory(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }
    /// How much disk space a file that is read must leave free.
    pub(crate) fn disk_reserve(&self) -> u64 {
        self.limits.disk_reserve_bytes
    }
    /// Share document resource pools with independent stream owners.
    pub(crate) fn captures(&self) -> super::CaptureFactory {
        self.captures.clone()
    }
    /// Charge editor-owned state to the same aggregate buffer pool as storage.
    pub(crate) fn reserve_interaction(&self, bytes: usize) -> Result<Permit, Error> {
        self.resources.buffers.acquire(bytes)
    }
    /// How many tabs the editor keeps awake.
    pub(crate) fn awake_tabs(&self) -> usize {
        self.limits.awake_tabs
    }
    /// Charge one open tab's editor state to the tab allowance, which document
    /// work never draws on.
    pub(crate) fn reserve_tab(&self, bytes: usize) -> Result<Permit, Error> {
        self.resources.tabs.acquire(bytes)
    }
    /// Unreserved bytes of the document buffer pool and of the tab allowance.
    #[cfg(test)]
    pub(crate) fn headroom(&self) -> (usize, usize) {
        (
            self.resources.buffers.available(),
            self.resources.tabs.available(),
        )
    }
    /// How often a request needed the files of a sleeping document. Every one
    /// is a caller that should have woken it first.
    #[cfg(test)]
    pub(crate) fn asleep_requests(&self) -> usize {
        self.resources.asleep.load(Ordering::Relaxed)
    }

    /// Spawn the mutation, read, and preparation workers over one resource pool.
    pub fn new(options: OpenOptions) -> Result<Self, Error> {
        Self::with_stop_flag(options, Arc::new(AtomicBool::new(false)), None)
    }
    /// Allow the terminal owner to cancel all storage jobs even if the coordinator is busy.
    pub(crate) fn with_stop_flag(
        options: OpenOptions,
        stopping: Arc<AtomicBool>,
        save_profile: Option<Arc<std::path::Path>>,
    ) -> Result<Self, Error> {
        let resources = Resources::new(&options.limits)?;
        resources.cleanup.enable();
        let entries = Arc::new(AtomicUsize::new(0));
        let (outbox, inbox) = mpsc::sync_channel(options.limits.queue_entries);
        let capacity = options.limits.queue_entries;
        let (mutations, mutation_inbox) = mpsc::sync_channel(capacity);
        let (reads, read_inbox) = mpsc::sync_channel(capacity);
        let (opens, open_inbox) = mpsc::sync_channel(capacity);
        // Prepared results still own their original admission. This channel can
        // hold all admitted jobs, including when shutdown has stopped the owner.
        let (prepared, prepared_inbox) = mpsc::sync_channel(capacity);
        let owner_output = outbox.clone();
        let owner_options = options.clone();
        let owner_resources = resources.clone();
        let owner = thread::Builder::new()
            .name("ede-storage".into())
            .spawn(move || {
                worker(
                    mutation_inbox,
                    opens,
                    prepared_inbox,
                    owner_output,
                    owner_options,
                    owner_resources,
                    save_profile,
                )
            })?;
        let reader = thread::Builder::new()
            .name("ede-read".into())
            .spawn(move || read_worker(read_inbox, outbox))?;
        let open_options = options.clone();
        let open_resources = resources.clone();
        let opener = thread::Builder::new()
            .name("ede-open".into())
            .spawn(move || prepare_opens(open_inbox, prepared, open_options, open_resources))?;
        let captures = super::CaptureFactory::new(options.clone(), resources.clone());
        Ok(Self {
            working_directory: options.working_directory,
            mutations,
            reads,
            inbox,
            workers: vec![owner, reader, opener],
            documents: HashMap::new(),
            entries,
            resources,
            limits: options.limits,
            captures,
            stopping,
        })
    }
    /// Try to enqueue work without filesystem I/O or waiting for queue capacity.
    /// Requests for an opening document wait for its preparation to settle.
    pub fn submit(&mut self, request_id: u64, request: Request) -> Result<Job, SubmissionError> {
        self.submit_authorized(request_id, request, None, false)
    }

    /// Admit a request whose final storage commit also checks the initiating operation's token.
    pub(crate) fn submit_authorized(
        &mut self,
        request_id: u64,
        request: Request,
        authority: Option<Cancellation>,
        detect_line_ending: bool,
    ) -> Result<Job, SubmissionError> {
        let options = Admit {
            authority,
            detect_line_ending,
            ..Admit::default()
        };
        self.admit(request_id, request, options)
            .map_err(|(error, request)| SubmissionError { error, request })
    }
    /// Publish an immutable snapshot at a create-only path without rebinding its document.
    pub(crate) fn submit_save_copy(
        &mut self,
        request_id: u64,
        snapshot: Snapshot,
        path: PathBuf,
        files: Option<Files>,
        earlier: Earlier,
    ) -> Result<Job, Error> {
        let target = SaveTarget::New(path);
        let options = Admit {
            save_copy: true,
            files,
            earlier,
            ..Admit::default()
        };
        self.admit(request_id, Request::Save { snapshot, target }, options)
            .map_err(|(error, _)| error)
    }
    /// Save a snapshot, over the connection to a server when `files` are its. The save
    /// waits for `backup` before its last steps.
    pub(crate) fn submit_save(
        &mut self,
        request_id: u64,
        snapshot: Snapshot,
        target: SaveTarget,
        files: Option<Files>,
        earlier: Earlier,
        backup: Option<super::UntilBackup>,
    ) -> Result<Job, Error> {
        let options = Admit {
            files,
            earlier,
            backup,
            ..Admit::default()
        };
        self.admit(request_id, Request::Save { snapshot, target }, options)
            .map_err(|(error, _)| error)
    }

    /// Reserve entry and payload capacity before sending an envelope to its owner.
    fn admit(
        &mut self,
        request_id: u64,
        request: Request,
        options: Admit,
    ) -> Result<Job, (Error, Box<Request>)> {
        if self
            .entries
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limits.queue_entries).then_some(n + 1)
            })
            .is_err()
        {
            return Err((Error::Busy, Box::new(request)));
        }
        let charge = request.payload().checked_add(4096);
        let permit = match charge.and_then(|n| self.resources.buffers.acquire(n).ok()) {
            Some(permit) => permit,
            None => {
                self.entries.fetch_sub(1, Ordering::AcqRel);
                return Err((
                    Error::ResourceLimit("queued payload budget"),
                    Box::new(request),
                ));
            }
        };
        let admission = Admission {
            entries: self.entries.clone(),
            _buffer: permit,
        };
        let is_shared = request.is_shared();
        let is_new = !is_shared && request.document().is_none();
        let document = match request
            .document()
            .map(Ok)
            .unwrap_or_else(|| identity().map(DocumentId))
        {
            Ok(id) => id,
            Err(error) => return Err((error, Box::new(request))),
        };
        let closed = if is_new || is_shared {
            Arc::new(AtomicBool::new(false))
        } else {
            match self.documents.get(&document) {
                Some(closed) => closed.clone(),
                None => return Err((Error::Closed, Box::new(request))),
            }
        };
        let job_id = match identity() {
            Ok(id) => JobId(id),
            Err(error) => return Err((error, Box::new(request))),
        };
        let mut cancel = Cancellation::linked(closed.clone(), self.stopping.clone());
        if let Some(authority) = options.authority {
            cancel = cancel.with_authority(authority);
        }
        let progress_permit = match self
            .resources
            .buffers
            .acquire(self.limits.text_page_bytes * 2 + 1024)
        {
            Ok(permit) => permit,
            Err(error) => return Err((error, Box::new(request))),
        };
        let progress = Arc::new(Mutex::new(Progress {
            _permit: progress_permit,
            preview: None,
            latest: None,
        }));
        let envelope = Envelope {
            job: job_id,
            request_id,
            document,
            request,
            cancel: cancel.clone(),
            detect_line_ending: options.detect_line_ending,
            save_copy: options.save_copy,
            files: options.files,
            earlier: options.earlier,
            backup: options.backup,
            closed: closed.clone(),
            progress: progress.clone(),
            admission,
        };
        let sender = match envelope.request {
            Request::Read { .. } | Request::LocateLine { .. } => &self.reads,
            _ => &self.mutations,
        };
        match sender.try_send(envelope) {
            Ok(()) => {
                if is_new {
                    self.documents.insert(document, closed);
                }
                Ok(Job {
                    id: job_id,
                    document,
                    cancellation: cancel,
                    progress,
                })
            }
            Err(TrySendError::Full(envelope)) => Err((Error::Busy, Box::new(envelope.request))),
            Err(TrySendError::Disconnected(envelope)) => {
                Err((Error::Closed, Box::new(envelope.request)))
            }
        }
    }
    /// Poll a completion without waiting. Callers compare request/revision for viewport staleness.
    pub fn try_recv(&mut self) -> Result<Option<Completion>, Error> {
        match self.inbox.try_recv() {
            Ok(mut completion) => {
                if completion.closed.load(Ordering::Acquire)
                    && !matches!(completion.result, Ok(Response::Saved(_)))
                {
                    completion.result = Err(Error::Closed);
                }
                if completion.result.is_err() && completion.opening {
                    self.documents.remove(&completion.document);
                }
                Ok(Some(completion))
            }
            Err(TryRecvError::Empty) if self.workers.iter().any(JoinHandle::is_finished) => {
                Err(Error::Closed)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Error::Closed),
        }
    }
    /// Whether it was told to end, or one of its threads has ended by itself. From
    /// `Error::Closed` alone nobody can tell: that is also the answer about a document
    /// that is gone.
    pub(crate) fn has_ended(&self) -> bool {
        self.stopping.load(Ordering::Acquire) || self.workers.iter().any(JoinHandle::is_finished)
    }
    /// Immediately invalidate a document and cancel pre-commit work, even with full queues.
    pub fn close(&mut self, document: DocumentId) {
        if let Some(closed) = self.documents.remove(&document) {
            closed.store(true, Ordering::Release);
        }
    }
    /// Leave all files as they are after `kill -9`, and end the threads. The rest of
    /// this has to be forgotten then.
    #[cfg(test)]
    pub(crate) fn abandon(&mut self) {
        self.resources.abandoned.store(true, Ordering::Release);
        self.reads = mpsc::sync_channel(0).0;
    }
    /// Cancel queued/pre-commit work and return join handles for an off-UI wait.
    pub fn shutdown(mut self) -> Shutdown {
        self.cancel_all();
        Shutdown {
            workers: std::mem::take(&mut self.workers),
            cleanup: Some(self.resources.cleanup.clone()),
        }
    }
    /// Signal every live owner without waiting for queue slots or filesystem calls.
    fn cancel_all(&mut self) {
        self.stopping.store(true, Ordering::Release);
        for closed in self.documents.values() {
            closed.store(true, Ordering::Release);
        }
        self.documents.clear();
    }
}
impl Drop for StorageService {
    /// Never indefinitely join on a terminal thread; workers own in-progress resources.
    fn drop(&mut self) {
        self.cancel_all();
    }
}
/// Save thread ownership that cannot silently detach while its document owner unwinds.
struct SaveWorker {
    handle: Option<JoinHandle<super::save::SaveCompletion>>,
    cancel: Cancellation,
}
impl SaveWorker {
    /// Test readiness without blocking the mutation owner.
    fn is_finished(&self) -> bool {
        self.handle.as_ref().is_some_and(JoinHandle::is_finished)
    }
    /// Reconcile an ordinary completion without cancelling a successful operation.
    fn join(mut self) -> thread::Result<super::save::SaveCompletion> {
        self.handle.take().expect("save worker handle").join()
    }
}
impl Drop for SaveWorker {
    /// Runs only on the storage owner: cancel pre-publication work and join even on panic.
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.cancel.cancel();
            let _ = handle.join();
        }
    }
}
/// Field order keeps the save joined before its document/lease admission can be released.
struct PendingSave {
    worker: SaveWorker,
    envelope: Envelope,
    snapshot: Snapshot,
}
impl PendingSave {
    /// Whether a save to `files` has to wait for this one. Saves on this
    /// computer run one after another, and so do those over one connection.
    /// None of them waits for a server that another one uses.
    fn holds_up(&self, files: Option<&Files>) -> bool {
        match (&self.envelope.files, files) {
            (None, None) => true,
            (Some(running), Some(files)) => running.is_same(files),
            _ => false,
        }
    }

    /// Wait for the end of the save, and tell the document.
    fn settle(self, documents: &mut Documents) {
        if let Ok(saved) = self.worker.join()
            && let Ok(document) = documents.open(self.envelope.document)
        {
            document.finish_save(saved);
        }
    }
}

/// Source validation runs independently; unwinding still cancels and joins its reader.
struct RefreshCheckWorker {
    handle: Option<JoinHandle<Result<Box<super::PreparedRefresh>, Error>>>,
    cancel: Cancellation,
}
impl RefreshCheckWorker {
    fn is_finished(&self) -> bool {
        self.handle.as_ref().is_some_and(JoinHandle::is_finished)
    }
    fn join(mut self) -> Result<Box<super::PreparedRefresh>, Error> {
        self.handle
            .take()
            .ok_or(Error::CorruptStorage)?
            .join()
            .unwrap_or(Err(Error::CorruptStorage))
    }
}
impl Drop for RefreshCheckWorker {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.cancel.cancel();
            let _ = handle.join();
        }
    }
}
struct PendingRefreshCheck {
    worker: RefreshCheckWorker,
    envelope: Envelope,
}
/// Prepare one named file at a time. Only the mutation owner can install it.
fn prepare_opens(
    inbox: Receiver<Envelope>,
    prepared: SyncSender<PreparedOpen>,
    options: OpenOptions,
    resources: Arc<Resources>,
) {
    for mut envelope in inbox {
        let request = std::mem::replace(&mut envelope.request, Request::New);
        let result = (|| {
            envelope.cancel.check()?;
            super::platform::check_descriptors()?;
            let permit = resources.buffers.acquire(DOCUMENT_CHARGE)?;
            let progress = |update| {
                if let Ok(mut slot) = envelope.progress.lock() {
                    match update {
                        OpenProgress::Preview { .. } => slot.preview = Some(update),
                        _ => slot.latest = Some(update),
                    }
                }
            };
            let mut restored = None;
            let (mut document, restore) = match request {
                Request::Open(path) => (
                    Document::open_shared(
                        &path,
                        options.clone(),
                        resources.clone(),
                        &envelope.cancel,
                        progress,
                    )?,
                    None,
                ),
                Request::OpenFetched(fetched) => (
                    Document::open_fetched(
                        *fetched,
                        options.clone(),
                        resources.clone(),
                        &envelope.cancel,
                        progress,
                    )?,
                    None,
                ),
                Request::OpenKept(kept) => {
                    let (document, outcome) = Document::open_kept(
                        *kept,
                        options.clone(),
                        resources.clone(),
                        &envelope.cancel,
                        progress,
                    )?;
                    restored = Some(outcome);
                    (document, None)
                }
                Request::Restore { path, format, len } => (
                    Document::open_shared(
                        &path,
                        options.clone(),
                        resources.clone(),
                        &envelope.cancel,
                        progress,
                    )?,
                    Some((format, len)),
                ),
                Request::RestorePinned { file, format, len } => (
                    Document::open_pinned(
                        file,
                        options.clone(),
                        resources.clone(),
                        &envelope.cancel,
                        progress,
                    )?,
                    Some((format, len)),
                ),
                _ => unreachable!("only opens/restores go to the preparation worker"),
            };
            if let Some((format, len)) = restore {
                document.restore_scratch(format, len)?;
            }
            let owned = OwnedDocument {
                document,
                closed: envelope.closed.clone(),
                asleep: None,
                _permit: permit,
            };
            Ok((owned, restored))
        })();
        if result.is_err() {
            resources.cleanup.wait();
        }
        if prepared
            .send(PreparedOpen {
                envelope,
                result,
                return_to: prepared.clone(),
            })
            .is_err()
        {
            break;
        }
    }
}

/// Run immutable reads without acquiring the mutation owner's document map.
fn read_worker(inbox: Receiver<Envelope>, outbox: SyncSender<Completion>) {
    for mut envelope in inbox {
        let revision = request_revision(&envelope.request);
        let request = std::mem::replace(&mut envelope.request, Request::New);
        let result = envelope.cancel.check().and_then(|()| match request {
            Request::Read {
                snapshot,
                start,
                max_bytes,
            } => Ok(Response::Window(snapshot.read_window_with_cancel(
                start,
                max_bytes,
                &envelope.cancel,
            )?)),
            Request::LocateLine { snapshot, line } => Ok(Response::Line(
                snapshot.locate_line(line, &envelope.cancel)?,
            )),
            _ => unreachable!("only immutable reads go to the read worker"),
        });
        if outbox
            .send(envelope.complete(revision, result, false))
            .is_err()
        {
            break;
        }
    }
}

impl Envelope {
    /// Keep the admission charged until the caller consumes the completion.
    fn complete(
        self,
        revision: Option<Revision>,
        result: Result<Response, Error>,
        opening: bool,
    ) -> Completion {
        Completion {
            job: self.job,
            request: self.request_id,
            document: self.document,
            revision,
            result,
            closed: self.closed,
            opening,
            _admission: self.admission,
        }
    }
}

/// Assign the service identity only when the owner accepts the prepared document.
fn install(id: DocumentId, (mut owned, restored): Prepared, documents: &mut Documents) -> Response {
    owned.document.id = id;
    let revision = owned.document.revision();
    documents.held.insert(id, Held::Open(Box::new(owned)));
    match restored {
        Some(outcome) => Response::Restored {
            document: id,
            revision,
            outcome,
        },
        None => Response::Ready {
            document: id,
            revision,
        },
    }
}

/// Owner loop: bounded messages, per-document serialization, no result loss under backpressure.
fn worker(
    inbox: Receiver<Envelope>,
    opens: SyncSender<Envelope>,
    prepared: Receiver<PreparedOpen>,
    outbox: SyncSender<Completion>,
    options: OpenOptions,
    resources: Arc<Resources>,
    save_profile: Option<Arc<std::path::Path>>,
) {
    let mut documents = Documents {
        held: HashMap::new(),
        resources: resources.clone(),
    };
    // Requests can use Job.document before Ready. Preserve admission order for
    // that identity while allowing unrelated documents to keep making progress.
    let mut opening: HashMap<DocumentId, VecDeque<Envelope>> = HashMap::new();
    let mut ready = VecDeque::new();
    let mut saving: Vec<PendingSave> = Vec::new();
    let mut checking: Option<PendingRefreshCheck> = None;
    loop {
        #[cfg(test)]
        if resources.abandoned.load(Ordering::Acquire) {
            std::mem::forget((documents, saving, checking));
            return;
        }
        if checking
            .as_ref()
            .is_some_and(|checking| checking.worker.is_finished())
        {
            let PendingRefreshCheck { worker, envelope } =
                checking.take().expect("finished refresh validation");
            let result = worker.join().and_then(|prepared| {
                documents
                    .open(envelope.document)?
                    .finish_refresh_validated(*prepared, &envelope.cancel)
                    .map(Response::Refreshed)
            });
            let revision = match &result {
                Ok(Response::Refreshed(report)) => Some(report.revision),
                _ => None,
            };
            if outbox
                .send(envelope.complete(revision, result, false))
                .is_err()
            {
                break;
            }
        }
        // Process at most one transfer before giving mutations and saves a turn.
        if let Ok(preparation) = prepared.try_recv() {
            // One final classification owns both handback and completion. A
            // second independent check must not bypass disposal of Ready storage.
            let cancelled = preparation.envelope.cancel.is_cancelled();
            if cancelled && preparation.result.is_ok() {
                resources.cleanup.retire(CancelledOpen(preparation));
                continue;
            }
            let PreparedOpen {
                envelope, result, ..
            } = preparation;
            if let Some(mut queued) = opening.remove(&envelope.document) {
                ready.append(&mut queued);
            }
            let result = if cancelled {
                Err(Error::Cancelled)
            } else {
                result.map(|owned| install(envelope.document, owned, &mut documents))
            };
            let revision = match &result {
                Ok(Response::Ready { revision, .. } | Response::Restored { revision, .. }) => {
                    Some(*revision)
                }
                _ => None,
            };
            if outbox
                .send(envelope.complete(revision, result, true))
                .is_err()
            {
                break;
            }
        }
        if let Some(done) = saving.iter().position(|save| save.worker.is_finished()) {
            let PendingSave {
                envelope,
                snapshot,
                worker,
            } = saving.remove(done);
            let result = match worker.join() {
                Ok(saved) => documents
                    .open(envelope.document)
                    .map(|document| Response::Saved(document.finish_save(saved))),
                Err(_) => {
                    if let Ok(document) = documents.open(envelope.document) {
                        document.attention = true;
                    }
                    Err(Error::SaveWorkerPanicked)
                }
            };
            let completion = envelope.complete(Some(snapshot.revision()), result, false);
            if outbox.send(completion).is_err() {
                break;
            }
        }
        documents.dispose_closed(&saving);
        // Nothing but this loop notices that a file has been read.
        let wait = Duration::from_millis(if opening.is_empty() { 10 } else { 1 });
        let mut envelope = match ready
            .pop_front()
            .map(Ok)
            .unwrap_or_else(|| inbox.recv_timeout(wait))
        {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if matches!(
            envelope.request,
            Request::Open(_)
                | Request::OpenFetched(_)
                | Request::OpenKept(_)
                | Request::Restore { .. }
                | Request::RestorePinned { .. }
        ) {
            let document = envelope.document;
            // All envelopes share the admission bound, including this open.
            if let Err(error) = opens.try_send(envelope) {
                let (envelope, error) = match error {
                    TrySendError::Disconnected(envelope) => (envelope, Error::Closed),
                    TrySendError::Full(envelope) => (envelope, Error::Busy),
                };
                if outbox
                    .send(envelope.complete(None, Err(error), true))
                    .is_err()
                {
                    break;
                }
            } else {
                opening.insert(document, VecDeque::new());
            }
            continue;
        }
        if let Some(queued) = opening.get_mut(&envelope.document) {
            queued.push_back(envelope);
            continue;
        }
        let revision = request_revision(&envelope.request);
        let creating = matches!(envelope.request, Request::New | Request::Adopt(_));
        let request = std::mem::replace(&mut envelope.request, Request::New);
        let request = match request {
            Request::Refresh {
                document,
                mut prepared,
            } if !prepared.verified_for_owner() => {
                if checking.is_some() {
                    if outbox
                        .send(envelope.complete(None, Err(Error::Busy), false))
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
                let cancel = envelope.cancel.clone();
                match thread::Builder::new()
                    .name("ede-refresh-verify".into())
                    .spawn(move || {
                        prepared.validate_source(&cancel)?;
                        Ok(prepared)
                    }) {
                    Ok(handle) => {
                        debug_assert_eq!(document, envelope.document);
                        let worker = RefreshCheckWorker {
                            handle: Some(handle),
                            cancel: envelope.cancel.clone(),
                        };
                        checking = Some(PendingRefreshCheck { worker, envelope });
                    }
                    Err(error) => {
                        if outbox
                            .send(envelope.complete(None, Err(error.into()), false))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                continue;
            }
            request => request,
        };
        let request = if let Request::Save { snapshot, target } = request {
            let files = envelope.files.clone();
            let earlier = envelope.earlier;
            let backup = envelope.backup.take();
            let task = if saving.iter().any(|save| save.holds_up(files.as_ref())) {
                Err(Error::Busy)
            } else {
                documents.open(envelope.document).and_then(|document| {
                    let task = document.prepare_save(&snapshot, target)?;
                    let task = task.on_server(files, earlier).after(backup);
                    Ok(match envelope.save_copy {
                        true => task,
                        false => document.note_save_as(task),
                    })
                })
            };
            if let Ok(task) = task {
                let cancel = envelope.cancel.clone();
                let profile = save_profile.clone();
                let save_copy = envelope.save_copy;
                match thread::Builder::new()
                    .name("ede-save".into())
                    .spawn(move || {
                        let completion = task.run(&cancel, profile.as_deref());
                        if save_copy {
                            completion.keep_source()
                        } else {
                            completion
                        }
                    }) {
                    Ok(handle) => {
                        let worker = SaveWorker {
                            handle: Some(handle),
                            cancel: envelope.cancel.clone(),
                        };
                        saving.push(PendingSave {
                            envelope,
                            snapshot,
                            worker,
                        });
                        continue;
                    }
                    Err(error) => {
                        let completion =
                            envelope.complete(Some(snapshot.revision()), Err(error.into()), false);
                        if outbox.send(completion).is_err() {
                            break;
                        }
                        continue;
                    }
                }
            } else {
                let completion = envelope.complete(
                    Some(snapshot.revision()),
                    Err(task.err().expect("failed save preparation")),
                    false,
                );
                if outbox.send(completion).is_err() {
                    break;
                }
                continue;
            }
        } else {
            request
        };
        let result = execute(
            request,
            &envelope,
            &mut documents,
            &options,
            resources.clone(),
        );
        let revision = match &result {
            Ok(Response::Ready { revision, .. } | Response::Changed { revision, .. }) => {
                Some(*revision)
            }
            Ok(Response::Snapshot(snapshot)) => Some(snapshot.revision()),
            Ok(Response::Info(info) | Response::Awake { info, .. }) => Some(info.revision),
            Ok(Response::Stats { revision, .. }) => Some(*revision),
            Ok(Response::Transaction(transaction)) => Some(transaction.expected),
            Ok(Response::Saved(report)) => Some(report.revision),
            _ => revision,
        };
        let completion = envelope.complete(revision, result, creating);
        if outbox.send(completion).is_err() {
            break;
        }
    }
    // Result receiver loss is another shutdown path; never detach a publishing save.
    for save in saving {
        save.settle(&mut documents);
    }
}
/// Captured revision for stale viewport checks; Ready gets its revision in its response.
fn request_revision(request: &Request) -> Option<Revision> {
    match request {
        Request::Read { snapshot, .. }
        | Request::LocateLine { snapshot, .. }
        | Request::Save { snapshot, .. } => Some(snapshot.revision()),
        Request::BeginTransaction { expected, .. }
        | Request::Replace { expected, .. }
        | Request::Undo { expected, .. }
        | Request::Redo { expected, .. } => Some(*expected),
        _ => None,
    }
}
/// Execute an owned request on its document owner. Request ownership avoids payload cloning.
fn execute(
    request: Request,
    envelope: &Envelope,
    documents: &mut Documents,
    options: &OpenOptions,
    resources: Arc<Resources>,
) -> Result<Response, Error> {
    envelope.cancel.check()?;
    match request {
        Request::New | Request::Adopt(_) => {
            #[cfg(test)]
            if matches!(request, Request::Adopt(_))
                && let Some(faults) = &options.faults
            {
                faults.check(super::IoPoint::Adopt)?;
            }
            let permit = resources.buffers.acquire(DOCUMENT_CHARGE)?;
            let document = match request {
                Request::Adopt(value) => value.take(&envelope.cancel)?,
                _ => {
                    super::platform::check_descriptors()?;
                    Document::new_shared(options.clone(), resources)?
                }
            };
            Ok(install(
                envelope.document,
                (
                    OwnedDocument {
                        document,
                        closed: envelope.closed.clone(),
                        asleep: None,
                        _permit: permit,
                    },
                    None,
                ),
                documents,
            ))
        }
        Request::Info(id) => Ok(Response::Info(documents.info(id)?)),
        Request::Retarget { document, from, to } => {
            documents.retarget(document, &from, &to)?;
            Ok(Response::Info(documents.info(document)?))
        }
        Request::Locate { document, resolved } => {
            documents.locate(document, resolved)?;
            Ok(Response::Info(documents.info(document)?))
        }
        Request::Sleep { document, view } => {
            documents.sleep(document, &view)?;
            Ok(Response::Asleep)
        }
        Request::Unsaved => Ok(Response::Unsaved(documents.unsaved()?)),
        Request::BackUp(ids) => {
            let backups = ids
                .into_iter()
                .map(|id| (id, documents.back_up(id, options, &envelope.cancel)))
                .filter(|(_, backup)| !matches!(backup, Err(Error::Closed)));
            Ok(Response::BackedUp(backups.collect()))
        }
        Request::Suits(kept) => {
            let suits = kept.suits(options, &documents.resources, &envelope.cancel)?;
            Ok(Response::Suits(suits))
        }
        Request::Wake(id) => documents.wake(id, options),
        Request::ClosedText(id) => documents.closed_text(id, options),
        request => {
            let document = documents.open(envelope.document)?;
            match request {
                Request::Snapshot(_) => Ok(Response::Snapshot(document.snapshot()?)),
                Request::KeepText { beside, .. } => {
                    Ok(Response::TextKept(document.keep_text(beside)))
                }
                Request::KeptText { revision, .. } => {
                    Ok(Response::Snapshot(document.kept_text(revision)?))
                }
                Request::KeptEdits { cut, .. } => {
                    Ok(Response::KeptEdits(Box::new(document.kept_edits(cut)?)))
                }
                Request::BackgroundSnapshot(_) => {
                    Ok(Response::Snapshot(document.background_snapshot()?))
                }
                Request::Stats(_) => Ok(Response::Stats {
                    revision: document.revision(),
                    usage: document.stats()?,
                }),
                Request::BeginTransaction { expected, .. } => {
                    Ok(Response::Transaction(document.begin_transaction(
                        expected,
                        envelope.detect_line_ending.then_some(&envelope.cancel),
                    )?))
                }
                Request::Replace {
                    expected,
                    range,
                    text,
                    ..
                } => {
                    let revision = document.apply(
                        expected,
                        [super::Edit { range, text: &text }],
                        &envelope.cancel,
                    )?;
                    Ok(Response::Changed {
                        revision,
                        history_pruned: document.take_history_pruned(),
                    })
                }
                Request::Apply { transaction, .. } => {
                    let revision = document.apply_staged(transaction, &envelope.cancel)?;
                    Ok(Response::Changed {
                        revision,
                        history_pruned: document.take_history_pruned(),
                    })
                }
                Request::Undo { expected, .. } => Ok(Response::Changed {
                    revision: document.undo(expected)?,
                    history_pruned: 0,
                }),
                Request::Redo { expected, .. } => Ok(Response::Changed {
                    revision: document.redo(expected)?,
                    history_pruned: 0,
                }),
                Request::Compact(_) => {
                    document.compact(&envelope.cancel)?;
                    Ok(Response::Compacted)
                }
                Request::PrepareRefresh(_) => {
                    Ok(Response::RefreshTask(Box::new(document.prepare_refresh()?)))
                }
                Request::PrepareScratchRefresh(_) => document
                    .prepare_scratch_refresh()
                    .map(|task| Response::RefreshTask(Box::new(task))),
                Request::PrepareEdit(_) => {
                    Ok(Response::EditTask(Box::new(document.prepare_edit()?)))
                }
                Request::FinishEdit { prepared, .. } => Ok(Response::Edited(
                    document.finish_edit(*prepared, &envelope.cancel)?,
                )),
                Request::Refresh { prepared, .. } => Ok(Response::Refreshed(
                    document.finish_refresh_validated(*prepared, &envelope.cancel)?,
                )),
                Request::Read { .. }
                | Request::LocateLine { .. }
                | Request::Save { .. }
                | Request::Open(_)
                | Request::OpenFetched(_)
                | Request::OpenKept(_)
                | Request::Restore { .. }
                | Request::RestorePinned { .. }
                | Request::Adopt(_)
                | Request::New
                | Request::Info(_)
                | Request::Retarget { .. }
                | Request::Locate { .. }
                | Request::Sleep { .. }
                | Request::ClosedText(_)
                | Request::Unsaved
                | Request::BackUp(_)
                | Request::Suits(_)
                | Request::Wake(_) => unreachable!("routed before executing a document mutation"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panicked owner cannot cause shutdown to detach a second still-running worker.
    #[test]
    fn shutdown_joins_every_worker_after_a_panic() {
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let (release, gate) = mpsc::channel();
        let failing = thread::spawn(|| panic!("injected worker panic"));
        let later = thread::spawn(move || {
            gate.recv().unwrap();
            worker_finished.store(true, Ordering::Release);
        });
        let (result_sender, result_receiver) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let outcome = Shutdown {
                workers: vec![failing, later],
                cleanup: None,
            }
            .wait();
            result_sender
                .send((outcome, finished.load(Ordering::Acquire)))
                .unwrap();
        });
        // An early-return implementation completes while the later worker is gated.
        let early = result_receiver.recv_timeout(Duration::from_millis(50)).ok();
        release.send(()).unwrap();
        let (outcome, finished_at_return) = early.unwrap_or_else(|| {
            result_receiver
                .recv_timeout(crate::test_support::timeout())
                .unwrap()
        });
        waiter.join().unwrap();
        assert!(outcome.is_err());
        assert!(
            finished_at_return,
            "shutdown returned before every worker finished"
        );
    }
}
