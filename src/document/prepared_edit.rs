//! Off-owner batch application with a short revision-guarded generation swap.
use super::{
    Cancellation, Document, DocumentInfo, Error, KeptText, OpenOptions, Snapshot,
    StagedTransaction,
    history::History,
    model::{Baseline, SaveTexts},
    source::{HISTORY, Store, private_file},
};
use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicUsize},
};

/// Immutable branch descriptors captured by the owner before expensive work.
pub struct EditTask {
    before: Snapshot,
    baseline: Option<Baseline>,
    kept: SaveTexts,
    history: History,
    options: OpenOptions,
    attention: bool,
    pruned: u64,
}

/// Fully applied candidate; no live document changes until `finish_edit`.
pub struct PreparedEdit {
    data: Option<Candidate>,
    cleanup: Arc<super::cleanup::Cleanup>,
}
/// The intact bundle retains the old generation after publication until worker disposal.
struct Candidate {
    before: Snapshot,
    candidate: Box<Document>,
    mapping: Option<File>,
    length: u64,
    count: u64,
    changed: bool,
    pruned: u64,
    cancel: Cancellation,
    publish: bool,
    compacted: bool,
    baseline: Option<Baseline>,
    kept: SaveTexts,
    keep_before: bool,
}
impl super::cleanup::Garbage for Candidate {
    fn observe(&self) {
        let _ = self.before.reader.source.check(super::IoPoint::Cleanup);
    }
}
impl Drop for PreparedEdit {
    fn drop(&mut self) {
        if let Some(data) = self.data.take() {
            self.cleanup.retire(data);
        }
    }
}

/// Exact acknowledged metadata; no fallible post-publication lookup is required.
pub struct EditReport {
    /// Resulting live document metadata.
    pub info: DocumentInfo,
    /// Whether text changed; false for identical batches.
    pub changed: bool,
    /// Whole old history transactions pruned to preserve the newest edit.
    pub history_pruned: u64,
    /// The text from before the edit, when the edit changed it and
    /// [`PreparedEdit::keep_before`] asked for it.
    pub before: Option<KeptText>,
}

impl EditTask {
    /// Copy captured prefixes without taking the live owner's store lock.
    fn fork_document(&self, cancel: &Cancellation) -> Result<Box<Document>, Error> {
        let store = Store::fork(&self.before.reader, &self.options, cancel, |_, _| {})?;
        let history = self.history.fork_to(
            private_file(&store.directory.path().join(HISTORY))?,
            &store.source,
            cancel,
        )?;
        Ok(Box::new(Document {
            store: Arc::new(Mutex::new(store)),
            current: *self.before.state,
            baseline: self.baseline.clone(),
            kept: self.kept.clone(),
            attention: self.attention,
            // The document that is edited keeps its own.
            mark: None,
            history,
            id: self.before.document(),
            revision: self.before.revision(),
            leases: Arc::new(AtomicUsize::new(0)),
            blocking_leases: Arc::new(AtomicUsize::new(0)),
            transactions: Arc::new(AtomicUsize::new(0)),
            pruned: self.pruned,
        }))
    }
    /// Reclaim a private generation without changing logical text, revision or undo.
    /// Publication separately checks the saved baseline and live blocking leases.
    pub fn compact(self, cancel: &Cancellation) -> Result<PreparedEdit, Error> {
        let mut candidate = self.fork_document(cancel)?;
        candidate.compact(cancel)?;
        candidate.leave(cancel)?;
        let cleanup = self.before.reader.source.resources.cleanup.clone();
        Ok(PreparedEdit {
            cleanup,
            data: Some(Candidate {
                before: self.before,
                candidate,
                mapping: None,
                length: 0,
                count: 0,
                changed: false,
                pruned: 0,
                cancel: cancel.clone(),
                publish: true,
                compacted: true,
                baseline: self.baseline,
                kept: self.kept,
                keep_before: false,
            }),
        })
    }
    /// Captured text used by the search worker and transaction planner.
    pub fn snapshot(&self) -> &Snapshot {
        &self.before
    }

    /// Fork storage/history and apply the staged batch away from the live owner.
    pub fn run(
        self,
        transaction: StagedTransaction,
        cancel: &Cancellation,
    ) -> Result<PreparedEdit, Error> {
        cancel.check()?;
        let mapping = transaction.file.try_clone()?;
        let length = transaction.length;
        let count = transaction.count;
        let mut candidate = self.fork_document(cancel)?;
        candidate.apply_private_staged(transaction, cancel)?;
        candidate.leave(cancel)?;
        let changed = candidate.revision() != self.before.revision();
        let pruned = candidate.take_history_pruned();
        let cleanup = self.before.reader.source.resources.cleanup.clone();
        Ok(PreparedEdit {
            cleanup,
            data: Some(Candidate {
                before: self.before,
                candidate,
                mapping: Some(mapping),
                length,
                count,
                changed,
                pruned,
                cancel: cancel.clone(),
                publish: changed,
                compacted: false,
                baseline: None,
                kept: SaveTexts::default(),
                keep_before: false,
            }),
        })
    }
}

impl PreparedEdit {
    /// Original captured revision for validation and mapping the old viewport.
    pub fn before(&self) -> &Snapshot {
        &self.data.as_ref().expect("live candidate").before
    }
    /// Whether the edit changes the text.
    pub(crate) fn changes_text(&self) -> bool {
        self.data.as_ref().expect("live candidate").changed
    }
    /// Have the report of this edit bring the text from before it, instead of
    /// removing that once the edit is made.
    pub fn keep_before(&mut self) {
        self.data.as_mut().expect("live candidate").keep_before = true;
    }
    /// Candidate revision for fallible view mapping, never a publication authority.
    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        self.data
            .as_ref()
            .expect("live candidate")
            .candidate
            .background_snapshot()
    }
    /// Map a small fixed set of latest view offsets through all replacements.
    ///
    /// Descriptors are read backwards, as in storage application, without a
    /// resident result list. Caller maps offsets to grapheme boundaries afterward.
    pub fn map_offsets(&self, offsets: &mut [u64], cancel: &Cancellation) -> Result<(), Error> {
        let data = self.data.as_ref().expect("live candidate");
        if !data.changed {
            return Ok(());
        }
        let mut tail = data.length;
        let mut footer = [0; 32];
        for _ in 0..data.count {
            cancel.check()?;
            tail = tail.checked_sub(32).ok_or(Error::CorruptStorage)?;
            data.mapping
                .as_ref()
                .ok_or(Error::CorruptStorage)?
                .read_exact_at(&mut footer, tail)?;
            let number = |i| u64::from_le_bytes(footer[i..i + 8].try_into().expect("fixed footer"));
            let (start, end, inserted, previous) = (number(0), number(8), number(16), number(24));
            for offset in offsets.iter_mut() {
                if *offset >= end {
                    *offset = offset
                        .checked_sub(end - start)
                        .and_then(|n| n.checked_add(inserted))
                        .ok_or(Error::ResourceLimit("mapped offset overflow"))?;
                } else if *offset >= start {
                    *offset = start
                        .checked_add(inserted)
                        .ok_or(Error::ResourceLimit("mapped offset overflow"))?;
                }
            }
            tail = previous;
        }
        Ok(())
    }
}

impl Document {
    /// Capture immutable history/text descriptors for an off-thread atomic batch.
    pub fn prepare_edit(&self) -> Result<EditTask, Error> {
        let before = self.background_snapshot()?;
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let options = OpenOptions {
            limits: store.source.limits.clone(),
            working_directory: store.directory.path().parent().map(Path::to_owned),
            force_copy: false,
            faults: store.source.faults.clone(),
        };
        Ok(EditTask {
            before,
            baseline: self.baseline.clone(),
            kept: self.kept.clone(),
            history: self.history.reader()?,
            options,
            attention: self.attention,
            pruned: self.pruned,
        })
    }

    /// Publish only if the live identity, generation and revision still match.
    pub fn finish_edit(
        &mut self,
        mut edit: PreparedEdit,
        cancel: &Cancellation,
    ) -> Result<EditReport, Error> {
        let prepared = edit.data.as_mut().expect("live candidate");
        cancel.check()?;
        prepared.cancel.check()?;
        if prepared.before.document() != self.id
            || prepared.before.revision() != self.revision()
            || !prepared.before.is_of(&self.store)
        {
            return Err(Error::StaleRevision);
        }
        // Saves may finish while planning without changing the text revision.
        // Preserve their current destination/save point and conflict attention.
        if prepared.compacted {
            if self
                .blocking_leases
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
            {
                return Err(Error::Busy);
            }
            if self.baseline != prepared.baseline || self.kept != prepared.kept {
                return Err(Error::StaleRevision);
            }
        } else {
            prepared.candidate.baseline = self.baseline.clone();
            prepared.candidate.kept = self.kept.clone();
        }
        prepared.candidate.attention = self.attention;
        prepared.candidate.mark = self.mark.clone();
        let info = if prepared.publish {
            prepared.candidate.info()?
        } else {
            self.info()?
        };
        let mut report = EditReport {
            info,
            changed: prepared.changed,
            history_pruned: prepared.pruned,
            before: None,
        };
        if prepared.publish {
            prepared.candidate.leases = self.leases.clone();
            prepared.candidate.blocking_leases = self.blocking_leases.clone();
            prepared.candidate.transactions = self.transactions.clone();
            {
                let mut store = prepared
                    .candidate
                    .store
                    .lock()
                    .map_err(|_| Error::CorruptStorage)?;
                store.source.uncached = false;
                store.tree.uncached = false;
            }
            cancel.check()?;
            prepared.cancel.check()?;
            std::mem::swap(self, prepared.candidate.as_mut());
            // Publication is final: an observer cannot turn the committed edit
            // into a failure or discard its acknowledgement.
            let _ = prepared
                .before
                .reader
                .source
                .check(super::IoPoint::EditCommitted);
            if prepared.keep_before
                && prepared.changed
                && let Some(Candidate {
                    before, candidate, ..
                }) = edit.data.take()
            {
                // What was the document until now holds the old files too.
                drop(candidate);
                report.before = Some(KeptText::new(before));
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Earlier, Edit, Revision, SaveOutcome, SaveTarget, TextRange};
    #[cfg(target_os = "linux")]
    use crate::document::{folder::Folder, resources::Resources};
    #[cfg(target_os = "linux")]
    use std::sync::atomic::Ordering;
    #[cfg(target_os = "linux")]
    use waiting::Watched;

    /// Explicitly order Save capture, batch publication, and late Save acknowledgement.
    #[test]
    fn save_finishes_after_private_batch_publication() {
        let cancel = Cancellation::default();
        let directory = tempfile::tempdir().unwrap();
        let mut options = OpenOptions::default();
        options.limits.undo_transactions = 1;
        options.limits.undo_bytes = 128 << 10;
        let mut document = Document::new(options).unwrap();
        for index in 0..22 {
            let text = if index % 2 == 0 { "a" } else { "b" }.repeat(64 << 10);
            document
                .apply(
                    document.revision(),
                    [Edit {
                        range: TextRange::new(0, document.current.root.entry.bytes).unwrap(),
                        text: &text,
                    }],
                    &cancel,
                )
                .unwrap();
        }
        assert!(document.requires_compaction().unwrap());
        let saved = document.snapshot().unwrap();
        let save = document
            .prepare_save(&saved, SaveTarget::New(directory.path().join("saved")))
            .unwrap();
        let task = document.prepare_edit().unwrap();
        let mut transaction = document.transaction(document.revision()).unwrap();
        transaction
            .replace(TextRange::new(0, 1).unwrap(), b"z".as_slice(), &cancel)
            .unwrap();
        let prepared = task.run(transaction, &cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        assert_eq!(
            document.finish_save(save.run(&cancel, None)).outcome,
            SaveOutcome::Saved
        );
        assert!(document.is_dirty());
        drop(saved);
        let report = document.save(&document.snapshot().unwrap(), SaveTarget::Current, &cancel);
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
    }

    /// Put `text` in the place of everything.
    fn replace(document: &mut Document, text: &str) {
        let range = TextRange::new(0, document.current.root.entry.bytes).unwrap();
        let revision = document.revision();
        document
            .apply(revision, [Edit { range, text }], &Cancellation::default())
            .unwrap();
    }

    /// Change the first letter as Replace All does, in a document of its own.
    fn replace_first(document: &mut Document, by: &str) {
        let cancel = Cancellation::default();
        let task = document.prepare_edit().unwrap();
        let mut transaction = document.transaction(document.revision()).unwrap();
        transaction
            .replace(TextRange::new(0, 1).unwrap(), by.as_bytes(), &cancel)
            .unwrap();
        let prepared = task.run(transaction, &cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
    }

    fn kept(document: &Document, revision: Revision) -> Result<String, Error> {
        let snapshot = document.kept_text(revision)?;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("text");
        let cancel = Cancellation::default();
        let report = snapshot.export_retained(
            path.clone(),
            [None, None],
            Ok(None),
            Earlier::Nothing,
            &cancel,
        );
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
        Ok(std::fs::read_to_string(path).unwrap())
    }

    /// A text with which a save waits stays what it is while the user goes on,
    /// for as long as that takes, and holds up nothing.
    #[test]
    fn a_text_that_a_save_waits_with_stays() {
        let cancel = Cancellation::default();
        let mut options = OpenOptions::default();
        options.limits.undo_transactions = 1;
        options.limits.undo_bytes = 128 << 10;
        let mut document = Document::new(options).unwrap();
        replace(&mut document, "first");
        // Two saves of the same text, one of which is done.
        let first = document.keep_text(vec![]);
        assert_eq!(document.keep_text(vec![first]), first);
        assert_eq!(document.kept.waiting.len(), 2);
        document.kept.waiting.pop();
        // Enough that the document has to compact several times.
        let mut compacted = 0;
        for index in 0..100 {
            let text = if index % 2 == 0 { "a" } else { "b" }.repeat(64 << 10);
            compacted += usize::from(document.requires_compaction().unwrap());
            replace(&mut document, &text);
        }
        assert!(compacted > 1, "{compacted}");
        assert_eq!(kept(&document, first).unwrap(), "first");
        replace(&mut document, "second");
        let second = document.keep_text(vec![first]);
        replace_first(&mut document, "z");
        assert_eq!(kept(&document, second).unwrap(), "second");
        document.compact(&cancel).unwrap();
        let task = document.prepare_edit().unwrap();
        let prepared = task.compact(&cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        for (revision, text) in [(first, "first"), (second, "second")] {
            assert_eq!(kept(&document, revision).unwrap(), text);
        }
        // One that comes while a private copy is made is not lost.
        let task = document.prepare_edit().unwrap();
        let third = document.keep_text(vec![first, second]);
        let prepared = task.compact(&cancel).unwrap();
        assert!(matches!(
            document.finish_edit(prepared, &cancel),
            Err(Error::StaleRevision)
        ));
        assert_eq!(kept(&document, third).unwrap(), "zecond");

        // Only the wanted ones stay. One that was saved goes, but not that of
        // another save of the same text.
        document.keep_text(vec![second, third]);
        assert!(matches!(kept(&document, first), Err(Error::StaleRevision)));
        let folder = tempfile::tempdir().unwrap();
        for (revision, text, left) in [(second, "second", 2), (third, "zecond", 1)] {
            let path = folder.path().join(text);
            let snapshot = document.kept_text(revision).unwrap();
            let save = document.prepare_save(&snapshot, SaveTarget::New(path.clone()));
            let report = document.finish_save(save.unwrap().run(&cancel, None));
            assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
            assert_eq!(std::fs::read(path).unwrap(), text.as_bytes());
            assert_eq!(document.kept.waiting.len(), left);
            assert_eq!(kept(&document, third).unwrap(), "zecond");
        }
        assert!(!document.is_dirty());
    }

    /// Watches how much waits for the disk while a document is written.
    #[cfg(target_os = "linux")]
    mod waiting {
        use crate::document::{Cancellation, FaultInjector, IoPoint};
        use std::{
            fs::{self, File},
            io,
            path::{Path, PathBuf},
            sync::{
                Mutex,
                atomic::{AtomicBool, AtomicU64, Ordering},
            },
        };

        /// The working files of one document, at each write to them.
        #[derive(Debug, Default)]
        pub(super) struct Watched {
            /// Empty when only the syncs count.
            pub(super) folder: PathBuf,
            /// The most that waited in one file.
            pub(super) most: AtomicU64,
            pub(super) syncs: AtomicU64,
            /// Which of the next syncs fails, from 1.
            pub(super) sync_fails: AtomicU64,
            /// The next sync is done, and stops the work with this.
            pub(super) sync_stops: Mutex<Option<Cancellation>>,
            /// The names of files that a compaction keeps can't be moved.
            pub(super) names_stay: AtomicBool,
        }
        impl Watched {
            /// What waits now, in the file with the most of it.
            pub(super) fn look(&self) -> u64 {
                let waiting = waiting(&self.folder).max().unwrap_or(0);
                self.most.fetch_max(waiting, Ordering::AcqRel);
                waiting
            }
        }

        /// What waits now in each working file of the documents in `folder`.
        pub(super) fn waiting(folder: &Path) -> impl Iterator<Item = u64> {
            // A generation that is not needed any more goes meanwhile.
            let files = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten();
            files(folder.to_owned())
                .flat_map(move |generation| files(generation.path()))
                .filter_map(|file| crate::test_support::unsynced(&File::open(file.path()).ok()?))
        }
        impl FaultInjector for Watched {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if matches!(point, IoPoint::Write | IoPoint::Sync) {
                    self.look();
                }
                if point == IoPoint::Sync {
                    self.syncs.fetch_add(1, Ordering::AcqRel);
                    let fails = self.sync_fails.load(Ordering::Acquire);
                    self.sync_fails
                        .store(fails.saturating_sub(1), Ordering::Release);
                    if fails == 1 {
                        return Err(io::Error::from_raw_os_error(nix::libc::EIO));
                    }
                }
                if point == IoPoint::Sync
                    && let Some(cancel) = self.sync_stops.lock().unwrap().take()
                {
                    cancel.cancel();
                }
                if point == IoPoint::KeepName && self.names_stay.load(Ordering::Acquire) {
                    return Err(io::Error::from_raw_os_error(nix::libc::EIO));
                }
                Ok(())
            }
        }
    }

    /// A document with `lines` empty lines whose syncs are counted, and what
    /// waits for the disk too if `look`.
    #[cfg(target_os = "linux")]
    fn watched(lines: u64, look: bool) -> (tempfile::TempDir, Arc<Watched>, Document) {
        let folder = tempfile::tempdir().unwrap();
        let mut disk = Watched::default();
        if look {
            disk.folder = folder.path().to_owned();
        }
        let disk = Arc::new(disk);
        let mut document = Document::new(OpenOptions {
            working_directory: Some(folder.path().to_owned()),
            faults: Some(disk.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        replace(&mut document, &"\n".repeat(lines as usize));
        (folder, disk, document)
    }

    /// Stage an `x` for the start of each of the first `lines` lines, all of
    /// which have `width` letters.
    #[cfg(target_os = "linux")]
    fn stage(document: &Document, lines: u64, width: u64) -> StagedTransaction {
        let mut transaction = document.transaction(document.revision()).unwrap();
        for line in 0..lines {
            let start = line * (width + 1);
            let range = TextRange::new(start, start).unwrap();
            let cancel = Cancellation::default();
            transaction
                .replace(range, b"x".as_slice(), &cancel)
                .unwrap();
        }
        transaction
    }

    /// Linux counts what waits for the disk as memory of ede, and kills it when
    /// a limit is reached before the disk has taken enough. Each replacement
    /// writes about 32 KiB of the tree, and the next edit copies the tree.
    #[cfg(target_os = "linux")]
    #[test]
    fn little_of_a_background_edit_waits_for_the_disk() {
        const LINES: u64 = 1000;
        let (_folder, disk, mut document) = watched(LINES, true);
        if disk.look() == 0 {
            eprintln!("the system does not say what waits: only the syncs are tested");
        }
        let cancel = Cancellation::default();
        let edits = 4;
        let mut syncs = 0;
        for width in 0..edits {
            let task = document.prepare_edit().unwrap();
            let transaction = stage(&document, LINES, width);
            let prepared = task.run(transaction, &cancel).unwrap();
            document.finish_edit(prepared, &cancel).unwrap();
            disk.look();
            // It does not wait more often than it has to.
            let bytes = document.store.lock().unwrap().tree.disk_bytes();
            syncs += bytes / (8 << 20);
            assert_eq!(disk.syncs.load(Ordering::Acquire), syncs);
        }
        assert!(syncs > 20, "{syncs} are not enough to test it");
        // One page more, because it is written before it is counted.
        let bound = (8 << 20) + (16 << 10);
        let most = disk.most.load(Ordering::Acquire);
        assert!(most <= bound, "{most} bytes wait");
        let line = "x".repeat(edits as usize) + "\n";
        let revision = document.revision();
        document.keep_text(vec![]);
        assert_eq!(
            kept(&document, revision).unwrap(),
            line.repeat(LINES as usize)
        );
    }

    /// A Replace All in many tabs leaves a little in the files of each. That
    /// does not add up, and neither does what only opening them leaves.
    #[cfg(target_os = "linux")]
    #[test]
    fn little_of_many_documents_waits_for_the_disk() {
        const LINES: u64 = 150;
        let folder = tempfile::tempdir().unwrap();
        let work = folder.path().join("work");
        std::fs::create_dir(&work).unwrap();
        // The text and the tree of one are too small to wait for.
        let path = folder.path().join("file");
        let line = "x".repeat((3 << 20) / LINES as usize) + "\n";
        std::fs::write(&path, line.repeat(LINES as usize)).unwrap();
        File::open(&path).unwrap().sync_all().unwrap();
        let disk = Arc::new(Watched::default());
        let options = OpenOptions {
            working_directory: Some(work.clone()),
            force_copy: true,
            faults: Some(disk.clone()),
            ..OpenOptions::default()
        };
        let resources = Resources::new(&options.limits).unwrap();
        let cancel = Cancellation::default();
        let together = || waiting::waiting(&work).sum::<u64>();
        let (mut most, mut documents) = (0, Vec::new());
        for _ in 0..30 {
            let (options, resources) = (options.clone(), resources.clone());
            let document = Document::open_shared(&path, options, resources, &cancel, |_| {});
            documents.push(document.unwrap());
            most = most.max(together());
        }
        for document in &mut documents {
            let task = document.prepare_edit().unwrap();
            let transaction = stage(document, LINES, line.len() as u64 - 1);
            let prepared = task.run(transaction, &cancel).unwrap();
            document.finish_edit(prepared, &cancel).unwrap();
            most = most.max(together());
        }
        let bytes = documents[0].store.lock().unwrap().tree.disk_bytes();
        assert!((2 << 20..8 << 20).contains(&bytes), "{bytes} bytes");
        // What the last one brought was not counted before.
        let bound = (64 << 20) + (16 << 20);
        assert!(most <= bound, "{most} bytes wait");
        // It does not wait more often than it has to: 90 MiB were read, and then
        // the trees written, and as much text where the file system can't share
        // it. Each time are two files of the one that waits.
        let times = disk.syncs.load(Ordering::Acquire) / 2;
        assert!((2..=6).contains(&times), "{times} times");
    }

    /// Whatever a worker does with a document, what it leaves is counted.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_a_worker_leaves_is_counted() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file");
        let write = |lines| std::fs::write(&path, "x\n".repeat(lines)).unwrap();
        write(1000);
        let options = OpenOptions {
            working_directory: Some(folder.path().to_owned()),
            force_copy: true,
            ..OpenOptions::default()
        };
        let cancel = Cancellation::default();
        let mut document = Document::open(&path, options, &cancel, |_| {}).unwrap();
        // The text has `length` bytes, of which the last work brought `new`.
        #[track_caller]
        fn check(document: &Document, length: u64, new: u64) {
            let store = document.store.lock().unwrap();
            let is_opened = length == new;
            assert_eq!(store.source.length, length);
            // Where the file system can share the rest, that is not written.
            let text = if store.cloned { new } else { length };
            let left = store.source.resources.left.lock().unwrap();
            let own = Arc::as_ptr(&store.directory);
            let own = left.iter().find(|left| left.0.as_ptr() == own);
            // The only page of the tree of an opened document does not count.
            let tree = if is_opened {
                0
            } else {
                store.tree.disk_bytes()
            };
            assert_eq!(own.map(|own| own.1), Some(text + tree));
        }
        check(&document, 2000, 2000);
        let task = document.prepare_edit().unwrap();
        let prepared = task.run(stage(&document, 1, 1), &cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        check(&document, 2001, 1);
        let prepared = document.prepare_edit().unwrap().compact(&cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        check(&document, 2001, 0);
        // Only a document without unsaved edits can be read again.
        document.undo(document.revision()).unwrap();
        write(1001);
        let prepared = document.prepare_refresh().unwrap().run(&cancel).unwrap();
        assert!(document.finish_refresh(prepared, &cancel).unwrap().changed);
        check(&document, 2001 + 2002, 2002);
    }

    /// So much of other documents is left that the next one has to wait. Their
    /// folder is there as long as the result.
    #[cfg(target_os = "linux")]
    fn much_is_left(document: &Document) -> Arc<Folder> {
        let other = Arc::new(Folder::new(tempfile::tempdir().unwrap()));
        let store = document.store.lock().unwrap();
        let mut left = store.source.resources.left.lock().unwrap();
        left.push((Arc::downgrade(&other), 64 << 20));
        other
    }

    /// An error in what is left, of the text or of the tree, fails the change
    /// that it belongs to. Files of another document that can't be opened do not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_disk_error_at_the_end_leaves_the_document_as_it_was() {
        let (_folder, disk, mut document) = watched(10, false);
        let cancel = Cancellation::default();
        let _other = much_is_left(&document);
        let resources = document.store.lock().unwrap().source.resources.clone();
        let revision = document.revision();
        for file in 1..=2 {
            disk.sync_fails.store(file, Ordering::Release);
            let task = document.prepare_edit().unwrap();
            let failed = task.run(stage(&document, 1, 0), &cancel);
            assert!(matches!(failed, Err(Error::Io(_))), "{file}");
            assert_eq!(document.revision(), revision);
            // What others have left stays to be waited for.
            assert_eq!(resources.left.lock().unwrap().len(), 1);
        }
        let task = document.prepare_edit().unwrap();
        let prepared = task.run(stage(&document, 1, 0), &cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        assert!(document.revision() != revision);
        assert!(resources.left.lock().unwrap().is_empty());
        let store = document.store.lock().unwrap();
        assert_eq!((store.source.dirty_bytes, store.tree.unsynced()), (0, 0));
    }

    /// Quit and typing stop the work, which does not wait for the files of all
    /// others then. The next one does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_change_that_waits_for_others_can_be_stopped() {
        let (_folder, disk, document) = watched(10, false);
        let _other = much_is_left(&document);
        let resources = document.store.lock().unwrap().source.resources.clone();
        let cancel = Cancellation::default();
        *disk.sync_stops.lock().unwrap() = Some(cancel.clone());
        let task = document.prepare_edit().unwrap();
        let stopped = task.run(stage(&document, 1, 0), &cancel);
        assert!(matches!(stopped, Err(Error::Cancelled)));
        // It had come to the others: both of its own files were done.
        assert_eq!(disk.syncs.load(Ordering::Acquire), 2);
        assert_eq!(resources.left.lock().unwrap().len(), 1);
    }

    /// The text that a compaction keeps can be without a name in its folder.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_text_without_a_name_gets_to_the_disk() {
        let (_folder, disk, mut document) = watched(5 << 20, false);
        let cancel = Cancellation::default();
        let _other = much_is_left(&document);
        disk.names_stay.store(true, Ordering::Release);
        let prepared = document.prepare_edit().unwrap().compact(&cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        let store = document.store.lock().unwrap();
        assert!(!store.source.is_named_in(store.directory.path()));
        for file in [&store.source.file, store.tree.file()] {
            let waiting = crate::test_support::unsynced(file).unwrap_or(0);
            assert_eq!(waiting, 0);
        }
    }

    /// Each Replace Next copies the text and leaves that, but what was left
    /// before is gone by then.
    #[cfg(target_os = "linux")]
    #[test]
    fn replace_next_does_not_wait_for_what_is_gone() {
        let (folder, disk, mut document) = watched(5 << 20, false);
        let before = disk.syncs.load(Ordering::Acquire);
        for _ in 0..20 {
            replace_first(&mut document, "y");
            let deadline = crate::test_support::deadline();
            while std::fs::read_dir(folder.path()).unwrap().count() > 1 {
                assert!(std::time::Instant::now() < deadline, "the old files stay");
                std::thread::yield_now();
            }
            replace_first(&mut document, "z");
        }
        assert_eq!(disk.syncs.load(Ordering::Acquire), before);
    }

    /// Typing with many carets writes as much, but there the user waits.
    #[cfg(target_os = "linux")]
    #[test]
    fn typing_does_not_wait_for_the_disk() {
        const CARETS: u64 = 1000;
        let (folder, disk, mut document) = watched(CARETS, false);
        let cancel = Cancellation::default();
        // The last ones have to compact first.
        for width in 0..4 {
            let transaction = stage(&document, CARETS, width);
            document.apply_staged(transaction, &cancel).unwrap();
        }
        assert_eq!(disk.syncs.load(Ordering::Acquire), 0);
        // It does not after a change in the background either.
        let task = document.prepare_edit().unwrap();
        let prepared = task.run(stage(&document, CARETS, 4), &cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        let before = disk.syncs.load(Ordering::Acquire);
        assert!(before > 0);
        let transaction = stage(&document, CARETS, 5);
        document.apply_staged(transaction, &cancel).unwrap();
        assert_eq!(disk.syncs.load(Ordering::Acquire), before);
        // Nor after a reload.
        let path = folder.path().join("file");
        let write = |lines| std::fs::write(&path, "\n".repeat(lines as usize)).unwrap();
        write(CARETS);
        let options = OpenOptions {
            working_directory: Some(folder.path().to_owned()),
            faults: Some(disk.clone()),
            ..OpenOptions::default()
        };
        let mut document = Document::open(&path, options, &cancel, |_| {}).unwrap();
        write(CARETS + 1);
        let prepared = document.prepare_refresh().unwrap().run(&cancel).unwrap();
        assert!(document.finish_refresh(prepared, &cancel).unwrap().changed);
        let transaction = stage(&document, CARETS, 0);
        document.apply_staged(transaction, &cancel).unwrap();
        assert_eq!(disk.syncs.load(Ordering::Acquire), before);
    }

    /// Each of the many steps changes one leaf, and all that Undo needs of the
    /// tree is written again by a compaction.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_compaction_waits_for_the_disk_only_in_the_background() {
        const LINES: u64 = 400;
        let (_folder, disk, mut document) = watched(LINES, false);
        let cancel = Cancellation::default();
        document
            .apply_staged(stage(&document, LINES, 0), &cancel)
            .unwrap();
        for _ in 0..300 {
            document
                .apply_staged(stage(&document, 1, 0), &cancel)
                .unwrap();
        }
        document.compact(&cancel).unwrap();
        let bytes = document.store.lock().unwrap().tree.disk_bytes();
        assert!(bytes > 9 << 20, "{bytes} bytes are not enough to test it");
        assert_eq!(disk.syncs.load(Ordering::Acquire), 0);
        // The tree is copied, and then written anew.
        let task = document.prepare_edit().unwrap();
        let prepared = task.compact(&cancel).unwrap();
        document.finish_edit(prepared, &cancel).unwrap();
        assert_eq!(disk.syncs.load(Ordering::Acquire), 2 * (bytes / (8 << 20)));
    }

    /// The disk reports an error once, for all that was written before, and
    /// what it did not take reads as zeros later. So nothing of the edit is
    /// used, whether the error comes while it copies or while it changes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_disk_error_leaves_the_document_as_it_was() {
        const LINES: u64 = 1000;
        let (folder, disk, mut document) = watched(LINES, false);
        let cancel = Cancellation::default();
        let resources = document.store.lock().unwrap().source.resources.clone();
        // How many generations have files, and what can still be reserved. What
        // is not needed any more goes in the background.
        let settles_at = |wanted: Option<(usize, usize)>| {
            let deadline = crate::test_support::deadline();
            loop {
                let generations = std::fs::read_dir(folder.path()).unwrap().count();
                let now = (generations, resources.buffers.available());
                if wanted.is_none_or(|wanted| wanted == now) && generations == 1 {
                    return now;
                }
                let is_late = std::time::Instant::now() > deadline;
                assert!(!is_late, "{now:?} and not {wanted:?}");
                std::thread::yield_now();
            }
        };
        for width in 0..2 {
            let before = settles_at(None);
            let revision = document.revision();
            disk.sync_fails.store(1, Ordering::Release);
            let syncs = disk.syncs.load(Ordering::Acquire);
            let task = document.prepare_edit().unwrap();
            let failed = task.run(stage(&document, LINES, width), &cancel);
            assert!(matches!(failed, Err(Error::Io(_))));
            drop(failed);
            assert_eq!(disk.syncs.load(Ordering::Acquire), syncs + 1);
            settles_at(Some(before));
            assert_eq!(document.revision(), revision);
            let undone = document.undo(revision).unwrap();
            document.redo(undone).unwrap();
            assert_eq!(document.info().unwrap().len, LINES * (width + 1));
            // The next try is a new one.
            let task = document.prepare_edit().unwrap();
            let prepared = task.run(stage(&document, LINES, width), &cancel).unwrap();
            assert!(document.finish_edit(prepared, &cancel).unwrap().changed);
        }
    }
}
