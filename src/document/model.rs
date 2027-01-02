//! Document ownership, stable opening, revisions and transaction publication.
use super::{
    Cancellation, DocumentId, Edit, Error, Format, IoPoint, OpenOptions, OpenProgress, Revision,
    Snapshot, StagedTransaction, StorageStats, TextRange,
    history::{History, Newest, State},
    index::Validator,
    kept::Mark,
    platform::{self, Version},
    resources::Resources,
    server::Fetched,
    source::{HISTORY, Original, Store, private_file, replacement_file},
    transaction::OpenTransaction,
    tree::{Entry, Root},
    types::identity,
};
use std::{
    fs::{self, File},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Where the file of a document is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Place {
    Here,
    /// On a server. Which one is for the caller to know.
    Server,
}

/// Immutable expected destination content plus observed path/target identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Baseline {
    pub state: State,
    pub supplied: PathBuf,
    pub resolved: PathBuf,
    pub version: Version,
    pub place: Place,
    /// Whether something in `supplied` was renamed since the server said where
    /// that leads to, so that `resolved` can be wrong.
    pub moved: bool,
}
impl Baseline {
    /// Follow a rename of the save destination, or of a folder containing
    /// it, from `from` to `to`.
    ///
    /// The supplied and resolved paths move to the new location. A rename
    /// updates the file's change time, so when the file at the new path is
    /// the same object with otherwise unchanged metadata the baseline version
    /// is refreshed too, and the next Save passes its baseline check. If the
    /// file changed in the meantime the old version is kept, and Save
    /// reports the conflict as it would for any external change.
    ///
    /// A server can not be asked here. Any folder in `to` can be a link, so
    /// only the next look at the file tells where it is now, see
    /// [`Self::moved`].
    ///
    /// `false` when it was not in the path.
    pub(super) fn retarget(&mut self, from: &Path, to: &Path) -> bool {
        let Some(supplied) = crate::recovery::catalog::registry::rebase(&self.supplied, from, to)
        else {
            return false;
        };
        if self.place == Place::Server {
            self.moved = true;
            if let Some(resolved) =
                crate::recovery::catalog::registry::rebase(&self.resolved, from, to)
            {
                self.resolved = resolved;
            }
            self.supplied = supplied;
            return true;
        }
        let observed = fs::canonicalize(&supplied).and_then(|resolved| {
            let version = super::platform::Version::of(&fs::metadata(&resolved)?);
            Ok((resolved, version))
        });
        match observed {
            Ok((resolved, version)) if version.unchanged_after_rename(&self.version) => {
                self.resolved = resolved;
                self.version = version;
            }
            _ => {
                if let Some(resolved) =
                    crate::recovery::catalog::registry::rebase(&self.resolved, from, to)
                {
                    self.resolved = resolved;
                }
            }
        }
        self.supplied = supplied;
        true
    }
    /// The target and version that the file monitor compares with first.
    pub(super) fn observation(&self) -> super::FileObservation {
        let (resolved, version) = (self.resolved.clone(), self.version.clone());
        super::FileObservation::new(resolved, version).with_moved(self.moved)
    }
    /// The server has said, after a rename, that the file is at `resolved`.
    pub(super) fn locate(&mut self, resolved: PathBuf) {
        self.resolved = resolved;
        self.moved = false;
    }
}
/// Point the parts of a document that know where its file is at the new path of that
/// file, or of a folder above it.
pub(super) fn follow_rename(
    (baseline, mark): (&mut Option<Baseline>, &mut Option<Box<Mark>>),
    from: &Path,
    to: &Path,
) {
    let is_in_path = baseline
        .as_mut()
        .is_some_and(|baseline| baseline.retarget(from, to));
    if let Some(mark) = mark.as_mut().filter(|_| is_in_path) {
        mark.retarget(from, to);
    }
}
/// Whether a document needs saving: `current` is not what `baseline` has, there
/// is none, or a save needs the user's `attention`.
pub(super) fn is_dirty(current: &State, baseline: Option<&Baseline>, attention: bool) -> bool {
    attention
        || baseline.is_none_or(|saved| {
            saved.state.identity != current.identity || saved.state.format != current.format
        })
}
/// A text of a document, and the revision that had it.
pub(super) type Kept = (Revision, State);

/// The texts of a document that saves have, besides the one that it has now.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SaveTexts {
    /// Those that wait, for as long as it takes.
    pub(super) waiting: Vec<Kept>,
    /// What the latest save of the document's own file writes, until it is known
    /// what became of that.
    pub(super) writing: Option<Kept>,
    /// The text that came back from kept edits.
    pub(super) came_back: Option<CameBack>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CameBack {
    /// Which one it is (see [`State::identity`]).
    pub(super) text: u64,
    /// The user has undone it. What is typed then does not have these edits.
    pub(super) is_undone: bool,
}
impl SaveTexts {
    pub(super) fn iter(&self) -> impl Iterator<Item = &Kept> {
        self.waiting.iter().chain(&self.writing)
    }
    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Kept> {
        self.waiting.iter_mut().chain(&mut self.writing)
    }
    pub(super) fn waiting(&self, revision: Revision) -> Result<Kept, Error> {
        let kept = self.waiting.iter().find(|kept| kept.0 == revision);
        kept.copied().ok_or(Error::StaleRevision)
    }
}

/// Mutable document owner. All methods performing I/O must run on a storage worker.
pub struct Document {
    pub(super) store: Arc<Mutex<Store>>,
    pub(super) current: State,
    pub(super) baseline: Option<Baseline>,
    pub(super) kept: SaveTexts,
    pub(super) attention: bool,
    /// That the document has kept edits to a file that has changed since.
    pub(super) mark: Option<Box<Mark>>,
    pub(super) history: History,
    pub(super) id: DocumentId,
    pub(super) revision: Revision,
    pub(super) leases: Arc<AtomicUsize>,
    pub(super) blocking_leases: Arc<AtomicUsize>,
    /// Staged transactions that are neither committed nor dropped.
    pub(super) transactions: Arc<AtomicUsize>,
    pub(super) pruned: u64,
}
impl Document {
    /// Prepare a stable private snapshot. Preview callbacks precede full validation.
    pub fn open(
        path: impl AsRef<Path>,
        options: OpenOptions,
        cancel: &Cancellation,
        progress: impl FnMut(OpenProgress),
    ) -> Result<Self, Error> {
        let resources = Resources::new(&options.limits)?;
        Self::open_shared(path.as_ref(), options, resources, cancel, progress)
    }
    /// Service entry point sharing cache and allocation budgets across documents.
    pub(super) fn open_shared(
        path: &Path,
        options: OpenOptions,
        resources: Arc<Resources>,
        cancel: &Cancellation,
        progress: impl FnMut(OpenProgress),
    ) -> Result<Self, Error> {
        cancel.check()?;
        let (original, resolved, version) = platform::open(path)?;
        Self::read_open(
            Original::Copy(original),
            version,
            Some((path, resolved)),
            options,
            resources,
            cancel,
            progress,
        )
    }

    /// Restore through an immutable descriptor pinned under the profile registry lock.
    pub(super) fn open_pinned(
        original: File,
        options: OpenOptions,
        resources: Arc<Resources>,
        cancel: &Cancellation,
        progress: impl FnMut(OpenProgress),
    ) -> Result<Self, Error> {
        let version = Version::of(&original.metadata()?);
        Self::read_open(
            Original::Copy(original),
            version,
            None,
            options,
            resources,
            cancel,
            progress,
        )
    }

    /// Open a file of a server that was read into the working folder.
    pub(super) fn open_fetched(
        fetched: Fetched,
        options: OpenOptions,
        resources: Arc<Resources>,
        cancel: &Cancellation,
        progress: impl FnMut(OpenProgress),
    ) -> Result<Self, Error> {
        let Fetched {
            file,
            unsynced,
            supplied,
            resolved,
            version,
        } = fetched;
        let private = Version::of(&file.as_file().metadata()?);
        let mut document = Self::read_open(
            Original::Take(file, unsynced),
            private,
            None,
            options,
            resources,
            cancel,
            progress,
        )?;
        document.baseline = Some(Baseline {
            state: document.current,
            supplied,
            resolved,
            version,
            place: Place::Server,
            moved: false,
        });
        Ok(document)
    }

    pub(super) fn read_open(
        original: Original,
        version: Version,
        named: Option<(&Path, PathBuf)>,
        options: OpenOptions,
        resources: Arc<Resources>,
        cancel: &Cancellation,
        mut progress: impl FnMut(OpenProgress),
    ) -> Result<Self, Error> {
        cancel.check()?;
        let _buffers = resources
            .buffers
            .acquire(options.limits.text_page_bytes * 6 + 512)?;
        let mut preview = vec![0; version.len.min(options.limits.text_page_bytes as u64) as usize];
        let file = original.file().try_clone()?;
        file.read_exact_at(&mut preview, 0)?;
        let mut validator = Validator::new();
        validator.feed(&preview, preview.len() as u64 == version.len)?;
        let skip = if validator.format.bom { 3 } else { 0 };
        let valid = match std::str::from_utf8(&preview[skip..]) {
            Ok(_) => preview.len() - skip,
            Err(e) => e.valid_up_to(),
        };
        progress(OpenProgress::Preview {
            text: std::str::from_utf8(&preview[skip..skip + valid])
                .map_err(|_| Error::CorruptStorage)?
                .to_owned(),
            raw_bytes: version.len,
        });
        cancel.check()?;
        let (mut store, cloned) = Store::empty(&options, resources, Some(original))?;
        let original = file;
        store.source.reserve(
            (if cloned { 0 } else { version.len })
                .saturating_add(version.len / options.limits.text_page_bytes as u64 * 8),
        )?;
        let mut validator = Validator::new();
        let mut bytes = vec![0; options.limits.text_page_bytes];
        let mut offset = 0;
        loop {
            cancel.check()?;
            let count = (version.len - offset).min(bytes.len() as u64) as usize;
            store.source.check(IoPoint::Read)?;
            if cloned {
                store
                    .source
                    .file
                    .read_exact_at(&mut bytes[..count], offset)?;
            } else {
                original.read_exact_at(&mut bytes[..count], offset)?;
            }
            let eof = offset + count as u64 == version.len;
            validator.feed(&bytes[..count], eof)?;
            store.source.append(&bytes[..count], cloned)?;
            offset += count as u64;
            progress(OpenProgress::Preparing {
                completed: offset,
                total: version.len,
            });
            if eof {
                break;
            }
        }
        cancel.check()?;
        let observed = Version::of(&original.metadata()?);
        if let Some((path, resolved)) = &named {
            if observed != version
                || fs::canonicalize(path)? != *resolved
                || Version::of(&fs::metadata(resolved)?) != version
            {
                return Err(Error::SourceChanged);
            }
        } else if !observed.same_immutable_content(&version) {
            return Err(Error::SourceChanged);
        }
        let skip = if validator.format.bom { 3 } else { 0 };
        let piece = Entry {
            id: skip,
            bytes: version.len - skip,
            lines: store.source.index.total(),
        };
        let root = store.initial(piece)?;
        store.leave(cancel)?;
        store.original_longest = validator.longest;
        let state = State {
            root,
            format: validator.format,
            identity: identity()?,
        };
        let baseline = match named {
            Some((path, resolved)) => Some(Baseline {
                state,
                supplied: absolute(path)?,
                resolved,
                version,
                place: Place::Here,
                moved: false,
            }),
            None => None,
        };
        Self::from_store(store, state, baseline)
    }
    /// Create an unnamed empty document; the recovery service persists its snapshots.
    pub fn new(options: OpenOptions) -> Result<Self, Error> {
        let resources = Resources::new(&options.limits)?;
        Self::new_shared(options, resources)
    }
    /// Create an unnamed document using service-wide shared resource pools.
    pub(super) fn new_shared(
        options: OpenOptions,
        resources: Arc<Resources>,
    ) -> Result<Self, Error> {
        let (mut store, _) = Store::empty(&options, resources, None)?;
        let root = store.initial(Entry::default())?;
        let state = State {
            root,
            format: Format::default(),
            identity: identity()?,
        };
        Self::from_store(store, state, None)
    }
    /// Finish publication only after private bytes, tree and initial history exist.
    fn from_store(store: Store, current: State, baseline: Option<Baseline>) -> Result<Self, Error> {
        let history = History::new(
            private_file(&store.directory.path().join(HISTORY))?,
            current,
        )?;
        Ok(Self {
            store: Arc::new(Mutex::new(store)),
            current,
            baseline,
            kept: SaveTexts::default(),
            attention: false,
            mark: None,
            history,
            id: DocumentId(identity()?),
            revision: Revision(0),
            leases: Arc::new(AtomicUsize::new(0)),
            blocking_leases: Arc::new(AtomicUsize::new(0)),
            transactions: Arc::new(AtomicUsize::new(0)),
            pruned: 0,
        })
    }
    /// Remove an object's temporary path and start history at the checkpointed format.
    pub(super) fn restore_scratch(&mut self, format: Format, len: u64) -> Result<(), Error> {
        if self.current.root.entry.bytes != len || self.current.format.bom != format.bom {
            return Err(Error::CorruptStorage);
        }
        self.start_with(format)?;
        self.baseline = None;
        Ok(())
    }
    /// Start the history anew, with this format.
    pub(super) fn start_with(&mut self, format: Format) -> Result<(), Error> {
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let state = State {
            format,
            ..self.current
        };
        self.history = History::new(
            replacement_file(&store.directory.path().join(HISTORY))?,
            state,
        )?;
        self.current = state;
        Ok(())
    }
    /// Follow a rename of the save destination, or of a folder containing it
    /// (see [`Baseline::retarget`]).
    pub(super) fn retarget(&mut self, from: &Path, to: &Path) {
        follow_rename((&mut self.baseline, &mut self.mark), from, to);
    }
    /// The file was found again after a rename (see [`Baseline::locate`]).
    pub(super) fn locate(&mut self, resolved: PathBuf) {
        if let Some(baseline) = &mut self.baseline {
            baseline.locate(resolved);
        }
    }
    /// Stable document identity.
    pub fn id(&self) -> DocumentId {
        self.id
    }
    /// Monotonic content revision.
    pub fn revision(&self) -> Revision {
        self.revision
    }
    /// Whether current content differs from its acknowledged save point.
    pub fn is_dirty(&self) -> bool {
        is_dirty(&self.current, self.baseline.as_ref(), self.attention)
    }
    /// Supplied destination path, retained separately from a resolved symlink target.
    pub fn path(&self) -> Option<&Path> {
        self.baseline.as_ref().map(|b| b.supplied.as_path())
    }
    /// Create a bounded immutable read/save lease; the caller must release it.
    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        self.capture_snapshot(true)
    }
    /// Background readers pin their old immutable generation without blocking a new one.
    pub(super) fn background_snapshot(&self) -> Result<Snapshot, Error> {
        self.capture_snapshot(false)
    }
    pub(super) fn capture_snapshot(&self, blocking: bool) -> Result<Snapshot, Error> {
        self.capture((self.revision, self.current), blocking)
    }
    /// Keep the text as it is now for a save that has to wait, and forget those
    /// that are not `beside` it. Each save has one of its own, also when two of
    /// them have the same text. A [`Snapshot`] would do for a moment. Held for
    /// longer it keeps the document from compacting, and so from editing.
    pub(super) fn keep_text(&mut self, mut beside: Vec<Revision>) -> Revision {
        self.kept.waiting.retain(|(revision, _)| {
            let wanted = beside.iter().position(|beside| beside == revision);
            wanted.map(|at| beside.swap_remove(at)).is_some()
        });
        self.kept.waiting.push((self.revision, self.current));
        self.revision
    }
    /// The text of `revision`, which was [kept](Self::keep_text).
    pub(super) fn kept_text(&self, revision: Revision) -> Result<Snapshot, Error> {
        self.capture(self.kept.waiting(revision)?, true)
    }
    pub(super) fn capture(
        &self,
        (revision, state): Kept,
        blocking: bool,
    ) -> Result<Snapshot, Error> {
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let limit = store.source.limits.leases;
        let mut reader = store.reader()?;
        if !blocking {
            reader.source.uncached = true;
            reader.tree = store.tree.uncached_reader()?;
        }
        let reader = Box::new(reader);
        self.leases
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < limit).then_some(n + 1)
            })
            .map_err(|_| Error::Busy)?;
        if blocking {
            self.blocking_leases.fetch_add(1, Ordering::AcqRel);
        }
        Ok(Snapshot {
            store: Some(self.store.clone()),
            state: Box::new(state),
            reader,
            document: self.id,
            revision,
            leases: self.leases.clone(),
            blocking_leases: blocking.then(|| self.blocking_leases.clone()),
        })
    }
    /// Start an on-disk transaction plan for incremental, bounded-memory staging.
    pub fn transaction(&self, expected: Revision) -> Result<StagedTransaction, Error> {
        self.begin_transaction(expected, None)
    }

    /// Start staging and capture the first current LF or CRLF when requested.
    pub(super) fn begin_transaction(
        &self,
        expected: Revision,
        cancel: Option<&Cancellation>,
    ) -> Result<StagedTransaction, Error> {
        if expected != self.revision {
            return Err(Error::StaleRevision);
        }
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let first_line_ending = if let Some(cancel) = cancel {
            super::source::first_line_ending(&store.source, &store.tree, self.current, cancel)?
        } else {
            None
        };
        Ok(StagedTransaction {
            file: tempfile::tempfile_in(store.directory.path())?,
            document: self.id,
            expected,
            first_line_ending,
            count: 0,
            last_end: 0,
            length: 0,
            unsynced: 0,
            lost: false,
            max_buffer: store.source.limits.text_page_bytes,
            reserve: store.source.limits.disk_reserve_bytes,
            resources: store.source.resources.clone(),
            _permit: store.source.resources.buffers.acquire(1024)?,
            _open: OpenTransaction::new(&self.transactions),
            #[cfg(test)]
            faults: store.source.faults.clone(),
        })
    }
    /// Convenience transaction for borrowed replacements. Large batches spool to disk.
    pub fn apply<'a>(
        &mut self,
        expected: Revision,
        edits: impl IntoIterator<Item = Edit<'a>>,
        cancel: &Cancellation,
    ) -> Result<Revision, Error> {
        let mut transaction = self.transaction(expected)?;
        for edit in edits {
            transaction.replace(edit.range, edit.text.as_bytes(), cancel)?;
        }
        self.apply_staged(transaction, cancel)
    }
    /// Commit one fully staged transaction or leave content, revision and history unchanged.
    pub fn apply_staged(
        &mut self,
        transaction: StagedTransaction,
        cancel: &Cancellation,
    ) -> Result<Revision, Error> {
        self.apply_staged_with_compaction(transaction, cancel, true, Newest::WithinBudget)
    }
    /// The same for edits that come back from the profile, of any size.
    pub(super) fn apply_restored(
        &mut self,
        transaction: StagedTransaction,
        cancel: &Cancellation,
    ) -> Result<Revision, Error> {
        self.apply_staged_with_compaction(transaction, cancel, true, Newest::AnySize)
    }
    /// Private forks retain source/tree offsets for live and in-flight save roots.
    /// Compaction is an owner maintenance decision after the guarded handoff.
    pub(super) fn apply_private_staged(
        &mut self,
        transaction: StagedTransaction,
        cancel: &Cancellation,
    ) -> Result<Revision, Error> {
        self.apply_staged_with_compaction(transaction, cancel, false, Newest::WithinBudget)
    }
    /// End the work of a worker on this document (see [`Store::leave`]).
    pub(super) fn leave(&self, cancel: &Cancellation) -> Result<(), Error> {
        let mut store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        store.leave(cancel)
    }
    /// Shared atomic staging path, optionally reclaiming owner-safe generations.
    fn apply_staged_with_compaction(
        &mut self,
        mut transaction: StagedTransaction,
        cancel: &Cancellation,
        compact: bool,
        newest: Newest,
    ) -> Result<Revision, Error> {
        if transaction.document != self.id || transaction.expected != self.revision {
            return Err(Error::StaleRevision);
        }
        if transaction.lost {
            return Err(Error::CorruptStorage);
        }
        cancel.check()?;
        let next_revision = self.next_revision()?;
        let needs_compaction = self.requires_compaction()?;
        if compact && needs_compaction {
            self.compact(cancel)?;
        }
        let mut store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let _buffers = store.source.resources.buffers.acquire(
            store.source.limits.text_page_bytes * 6
                + store.source.limits.node_page_bytes * 8
                + (128 << 10),
        )?;
        store.source.reserve(transaction.length)?;
        let old_len = store.source.length;
        let old_lines = store.source.index.total();
        let result = self.stage_apply(&mut store, &mut transaction, cancel);
        let (root, changed) = match result {
            Ok(result) => result,
            Err(error) => {
                store.source.rollback(old_len, old_lines)?;
                return Err(error);
            }
        };
        let same = if changed && root.entry.bytes == self.current.root.entry.bytes {
            match same_text(&store, self.current.root, root, cancel) {
                Ok(same) => same,
                Err(error) => {
                    store.source.rollback(old_len, old_lines)?;
                    return Err(error);
                }
            }
        } else {
            !changed
        };
        if same {
            store.source.rollback(old_len, old_lines)?;
            return Ok(self.revision);
        }
        let state = State {
            root,
            format: self.current.format,
            identity: identity()?,
        };
        // History budgeting is checked before logical publication; newest undo is mandatory.
        let begin = match self.history_budget(&store, state, newest, cancel) {
            Ok(begin) => begin,
            Err(error) => {
                store.source.rollback(old_len, old_lines)?;
                return Err(error);
            }
        };
        store.source.check(IoPoint::Write)?;
        let next = self.history.stage(state)?;
        cancel.check()?;
        self.pruned = self
            .pruned
            .checked_add(self.history.pruned_count(begin)?)
            .ok_or(Error::ResourceLimit("pruning counter overflow"))?;
        self.history.publish(next, begin);
        self.current = state;
        self.revision = next_revision;
        Ok(self.revision)
    }
    /// Let interactive clients yield background snapshot leases before mandatory compaction.
    pub(super) fn requires_compaction(&self) -> Result<bool, Error> {
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let live_upper = self
            .current
            .root
            .entry
            .bytes
            .saturating_add(
                self.baseline
                    .as_ref()
                    .map_or(0, |b| b.state.root.entry.bytes),
            )
            .saturating_add(self.kept.iter().map(|kept| kept.1.root.entry.bytes).sum())
            .saturating_add(store.source.limits.undo_bytes.saturating_mul(2));
        Ok(store.source.length > live_upper.saturating_add(1 << 20)
            || store
                .tree
                .disk_bytes()
                .saturating_add(self.history.disk_bytes()?)
                > 64 << 20)
    }
    /// Validate and apply reverse-ordered disk descriptors against one base revision.
    fn stage_apply(
        &self,
        store: &mut Store,
        transaction: &mut StagedTransaction,
        cancel: &Cancellation,
    ) -> Result<(Root, bool), Error> {
        store.tree.begin_work();
        let mut root = self.current.root;
        let mut changed = false;
        let mut tail = transaction.length;
        let mut buffer = vec![0; store.source.limits.text_page_bytes];
        for _ in 0..transaction.count {
            cancel.check()?;
            let mut footer = [0; 32];
            transaction.file.read_exact_at(&mut footer, tail - 32)?;
            let word = |i| u64::from_le_bytes(footer[i..i + 8].try_into().expect("staged footer"));
            let (start, end, length, record_start) = (word(0), word(8), word(16), word(24));
            let range = TextRange::new(start, end)?;
            store.boundary(self.current, start, true)?;
            store.boundary(self.current, end, true)?;
            let mut input_offset = record_start;
            let source_start = store.source.length;
            let mut remaining = length;
            let mut same = length == range.len();
            let mut compared = 0;
            while remaining != 0 {
                cancel.check()?;
                let count = remaining.min(buffer.len() as u64) as usize;
                transaction
                    .file
                    .read_exact_at(&mut buffer[..count], input_offset)?;
                if same {
                    let mut old = vec![0; count];
                    store.read(self.current, start + compared, &mut old)?;
                    same = old == buffer[..count];
                }
                store.source.append(&buffer[..count], false)?;
                input_offset += count as u64;
                remaining -= count as u64;
                compared += count as u64;
            }
            if !same {
                let piece = if length == 0 {
                    None
                } else {
                    Some(Entry {
                        id: source_start,
                        bytes: length,
                        lines: store.source.lines(source_start, length)?,
                    })
                };
                root = store.replace_root(root, start, end, piece, cancel)?;
                changed = true;
            }
            tail = record_start;
        }
        Ok((root, changed))
    }
    /// Check an expected revision and allocate its next epoch before doing writes.
    fn next_revision(&self) -> Result<Revision, Error> {
        self.revision
            .0
            .checked_add(1)
            .map(Revision)
            .ok_or(Error::ResourceLimit("revision overflow"))
    }
    /// Undo one complete transaction, retaining redo and saved-state identity.
    pub fn undo(&mut self, expected: Revision) -> Result<Revision, Error> {
        if expected != self.revision {
            return Err(Error::StaleRevision);
        }
        if self.history.cursor == self.history.begin {
            return Ok(self.revision);
        }
        let revision = self.next_revision()?;
        let previous = self.history.previous(self.history.cursor)?;
        let state = self.history.read(previous)?;
        self.store
            .lock()
            .map_err(|_| Error::CorruptStorage)?
            .tree
            .check_root(state.root)?;
        self.history.cursor = previous;
        self.step_over_kept(self.current, true);
        self.current = state;
        self.revision = revision;
        Ok(revision)
    }
    /// Undo leaves `text`, or Redo comes to it: that decides whether the kept edits
    /// that came back are in the text if it is theirs.
    fn step_over_kept(&mut self, text: State, is_undone: bool) {
        if let Some(came_back) = &mut self.kept.came_back
            && came_back.text == text.identity
        {
            came_back.is_undone = is_undone;
        }
    }
    /// Redo one retained transaction without assigning an old revision number.
    pub fn redo(&mut self, expected: Revision) -> Result<Revision, Error> {
        if expected != self.revision {
            return Err(Error::StaleRevision);
        }
        if self.history.cursor == self.history.end {
            return Ok(self.revision);
        }
        let revision = self.next_revision()?;
        let next = self.history.successor(self.history.cursor)?;
        let state = self.history.read(next)?;
        self.store
            .lock()
            .map_err(|_| Error::CorruptStorage)?
            .tree
            .check_root(state.root)?;
        self.history.cursor = next;
        self.step_over_kept(state, false);
        self.current = state;
        self.revision = revision;
        Ok(revision)
    }
    /// Consume the number of whole undo transactions pruned by successful edits.
    pub fn take_history_pruned(&mut self) -> u64 {
        std::mem::take(&mut self.pruned)
    }
    /// Current measured disk/cache/line state without an unbounded metadata walk.
    pub fn stats(&self) -> Result<StorageStats, Error> {
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        // End each cache lock before taking another. Temporary guards inside a
        // struct initializer otherwise live to its end and can relock the same mutex.
        let (text_bytes, text_peak) = {
            let cache = store
                .source
                .resources
                .text
                .lock()
                .map_err(|_| Error::CorruptStorage)?;
            (cache.bytes(), cache.high_water())
        };
        let (node_bytes, node_peak) = {
            let cache = store
                .source
                .resources
                .nodes
                .lock()
                .map_err(|_| Error::CorruptStorage)?;
            (cache.bytes(), cache.high_water())
        };
        Ok(StorageStats {
            snapshot_cloned: store.cloned,
            cache_bytes: text_bytes + node_bytes,
            text_bytes: store.source.len(),
            cache_high_water_bytes: text_peak + node_peak,
            buffer_high_water_bytes: store.source.resources.buffers.high_water(),
            metadata_bytes: store.tree.disk_bytes()
                + store.source.index.disk_bytes(store.source.length)
                + self.history.disk_bytes()?,
            lines: self.current.root.entry.lines + 1,
            original_longest_line: store.original_longest,
        })
    }
}
/// Compare equal-length candidate text exactly, skipping unchanged physical ranges.
/// Buffers stay page-sized; cancelling a net-zero batch still cannot publish a root.
fn same_text(
    store: &Store,
    before: Root,
    after: Root,
    cancel: &Cancellation,
) -> Result<bool, Error> {
    let mut offset = 0;
    let mut a = vec![0; store.source.limits.text_page_bytes];
    let mut b = vec![0; a.len()];
    while offset < before.entry.bytes {
        cancel.check()?;
        let (left, left_origin) = store.tree.piece_at(before, offset)?;
        let (right, right_origin) = store.tree.piece_at(after, offset)?;
        let left_start = left.id + (offset - left_origin);
        let right_start = right.id + (offset - right_origin);
        let remaining =
            (left.bytes - (offset - left_origin)).min(right.bytes - (offset - right_origin));
        if left_start == right_start {
            offset += remaining;
            continue;
        }
        let count = remaining.min(a.len() as u64) as usize;
        store.source.read(left_start, &mut a[..count])?;
        store.source.read(right_start, &mut b[..count])?;
        if a[..count] != b[..count] {
            return Ok(false);
        }
        offset += count as u64;
    }
    Ok(true)
}
/// Make a supplied relative path stable against later process cwd changes.
pub(super) fn absolute(path: &Path) -> Result<PathBuf, Error> {
    Ok(if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{StorageLimits, platform::free_space_override};

    /// On a disk that is nearly full a letter still goes into the text. An edit leaves as
    /// much free as it writes, 8 MiB at least and the reserve at most. What it writes in
    /// small steps counts as a whole. One that is refused for that changes nothing, and
    /// does not count for the next one.
    #[test]
    fn what_an_edit_writes_decides_how_much_stays_free() {
        const MIB: u64 = 1 << 20;
        let cancel = Cancellation::default();
        let mut document = Document::new(OpenOptions::default()).unwrap();
        let mut edit = |free: u64, edits: &[(u64, &str)]| {
            let length = document.current.root.entry.bytes;
            let edits = edits.iter().map(|(at, text)| Edit {
                range: TextRange::new(*at, *at).unwrap(),
                text,
            });
            let revision = document.revision();
            let result = free_space_override::with(
                move |_| Some(free),
                || document.apply(revision, edits, &cancel),
            );
            match result {
                Ok(_) => true,
                Err(Error::ResourceLimit("insufficient working disk space")) => {
                    assert_eq!(document.revision(), revision);
                    assert_eq!(document.current.root.entry.bytes, length);
                    false
                }
                Err(error) => panic!("{error}"),
            }
        };
        assert!(!edit(8 * MIB, &[(0, "a")]));
        assert!(edit(9 * MIB, &[(0, "a")]));

        let long = "x".repeat(12 << 20);
        assert!(!edit(23 * MIB, &[(0, &long)]));
        assert!(edit(25 * MIB, &[(0, &long)]));

        // Each of them writes some pages of the tree, 32 MiB together.
        let many: Vec<_> = (0..1000).map(|at| (at * 1000, "b")).collect();
        assert!(!edit(20 * MIB, &many));
        assert!(edit(9 * MIB, &[(0, "a")]));
        assert!(edit(600 * MIB, &many));
    }

    /// Room for the text is checked before a working file grows: an open without it is
    /// refused and leaves nothing behind.
    #[test]
    fn an_open_without_room_leaves_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        std::fs::write(&path, b"kept").unwrap();
        let open = |free: u64| {
            let options = OpenOptions {
                working_directory: Some(directory.path().to_owned()),
                force_copy: true,
                ..OpenOptions::default()
            };
            let opens = || Document::open(&path, options, &Cancellation::default(), |_| {});
            free_space_override::with(move |_| Some(free), opens)
        };
        let needed = 4 + (8 << 20);
        assert!(matches!(
            open(needed - 1),
            Err(Error::ResourceLimit("insufficient working disk space"))
        ));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        open(needed + (1 << 20)).unwrap();
    }

    /// Exercise structural occupancy after fragmented edits and broad deletion/repair.
    #[test]
    fn bplus_occupancy_and_cache_rollback() {
        let directory = tempfile::tempdir().unwrap();
        let options = OpenOptions {
            working_directory: Some(directory.path().to_owned()),
            force_copy: true,
            limits: StorageLimits {
                text_page_bytes: 32,
                node_page_bytes: 256,
                text_cache_bytes: 1024,
                node_cache_bytes: 2048,
                buffer_bytes: 1 << 20,
                disk_reserve_bytes: 0,
                ..StorageLimits::default()
            },
            faults: None,
        };
        let mut document = Document::new(options).unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: &"a".repeat(2000),
                }],
                &cancel,
            )
            .unwrap();
        document
            .apply(
                document.revision(),
                (0..1000).map(|i| Edit {
                    range: TextRange::new(i * 2, i * 2).unwrap(),
                    text: "b\n",
                }),
                &cancel,
            )
            .unwrap();
        for (start, end) in [(99, 3088), (0, 95), (0, 300), (1, 2)] {
            document
                .apply(
                    document.revision(),
                    [Edit {
                        range: TextRange::new(start, end).unwrap(),
                        text: "z",
                    }],
                    &cancel,
                )
                .unwrap();
            let store = document.store.lock().unwrap();
            store
                .tree
                .validate(document.current.root, &store.source, true)
                .unwrap();
        }
        let old = document.snapshot().unwrap();
        let revision = document.revision();
        // The later descriptor is staged before the invalid earlier endpoint is encountered.
        assert!(
            document
                .apply(
                    revision,
                    [Edit {
                        range: TextRange::new(0, u64::MAX).unwrap(),
                        text: "bad"
                    }],
                    &cancel
                )
                .is_err()
        );
        drop(old);
        document.compact(&cancel).unwrap();
        let store = document.store.lock().unwrap();
        store
            .tree
            .validate(document.current.root, &store.source, true)
            .unwrap();
    }
    /// Reads of a fragmented document walk its pieces in order. Every window,
    /// across pieces, leaves and tree levels, returns exactly the bytes of a
    /// plain in-memory copy, and the tree's pieces keep exact line counts
    /// when an edit passes uncut pieces through unchanged.
    #[test]
    fn fragmented_reads_match_a_contiguous_copy() {
        use crate::document::ByteOffset;
        let directory = tempfile::tempdir().unwrap();
        let options = OpenOptions {
            working_directory: Some(directory.path().to_owned()),
            force_copy: true,
            limits: StorageLimits {
                text_page_bytes: 32,
                node_page_bytes: 256,
                text_cache_bytes: 1024,
                node_cache_bytes: 2048,
                buffer_bytes: 1 << 20,
                disk_reserve_bytes: 0,
                ..StorageLimits::default()
            },
            faults: None,
        };
        let mut document = Document::new(options).unwrap();
        let cancel = Cancellation::default();
        let mut model = "line of text\n".repeat(120);
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: &model,
                }],
                &cancel,
            )
            .unwrap();
        // Many small edits in one transaction, then single edits that cut,
        // delete across and append to the resulting pieces.
        let inserts: Vec<u64> = (0..200).map(|i| i * 7).collect();
        document
            .apply(
                document.revision(),
                inserts.iter().map(|&at| Edit {
                    range: TextRange::new(at, at).unwrap(),
                    text: "é\n",
                }),
                &cancel,
            )
            .unwrap();
        for &at in inserts.iter().rev() {
            model.insert_str(at as usize, "é\n");
        }
        let singles: [(usize, usize, &str); 6] = [
            (3, 3, "x"),
            (40, 900, ""),
            (0, 1, "head\n"),
            (500, 500, "\n\n"),
            (17, 18, "界"),
            (1000, 1100, "tail"),
        ];
        for (start, end, text) in singles {
            // Storage refuses an edit that cuts a character.
            let floor = |mut at: usize| {
                while !model.is_char_boundary(at) {
                    at -= 1;
                }
                at
            };
            let (start, end) = (floor(start), floor(end));
            document
                .apply(
                    document.revision(),
                    [Edit {
                        range: TextRange::new(start as u64, end as u64).unwrap(),
                        text,
                    }],
                    &cancel,
                )
                .unwrap();
            model.replace_range(start..end, text);
            let store = document.store.lock().unwrap();
            store
                .tree
                .validate(document.current.root, &store.source, true)
                .unwrap();
            assert!(document.current.root.height > 0, "several tree levels");
        }
        let snapshot = document.snapshot().unwrap();
        assert_eq!(snapshot.len(), model.len() as u64);
        assert_eq!(
            snapshot.line_count(),
            model.matches('\n').count() as u64 + 1
        );
        let boundaries: Vec<usize> = (0..=model.len())
            .filter(|&at| model.is_char_boundary(at))
            .collect();
        for (index, &start) in boundaries.iter().enumerate().step_by(3) {
            for length in [4usize, 5, 31, 32, 33, 200, 4096] {
                if start == model.len() {
                    continue;
                }
                let window = snapshot
                    .read_window(ByteOffset(start as u64), length)
                    .unwrap();
                let text = window.text();
                assert!(
                    model[start..].starts_with(text),
                    "window {index} at {start} of {length}"
                );
                // A window stops early only to stay on a character boundary.
                let wanted = length.min(model.len() - start);
                assert!(text.len() + 4 > wanted, "short window at {start}");
            }
        }
    }
}

#[cfg(test)]
mod integrity_tests {
    use super::*;
    use crate::document::ByteOffset;

    /// Corrupt private node headers are reported rather than trusted or interpreted as text.
    #[test]
    fn corrupt_node_is_a_typed_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("input");
        fs::write(&path, b"safe text").unwrap();
        let document = Document::open(
            path,
            OpenOptions {
                working_directory: Some(directory.path().to_owned()),
                ..OpenOptions::default()
            },
            &Cancellation::default(),
            |_| {},
        )
        .unwrap();
        let store = document.store.lock().unwrap();
        let file = fs::OpenOptions::new()
            .write(true)
            .open(store.directory.path().join("tree"))
            .unwrap();
        file.write_all_at(b"badmagic", 0).unwrap();
        store
            .source
            .resources
            .nodes
            .lock()
            .unwrap()
            .discard_generation(store.source.generation.0);
        drop(store);
        assert!(matches!(
            document.snapshot().unwrap().read_window(ByteOffset(0), 8),
            Err(Error::CorruptStorage)
        ));
    }
}
