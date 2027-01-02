//! Incremental disk-spooled batches with sorted, non-overlapping logical ranges.
use super::{
    Cancellation, DocumentId, Error, Newline, Revision, TextRange,
    index::Validator,
    platform,
    resources::{Permit, Resources},
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Counts one staged transaction of a document for as long as it is there. A
/// document with an open one does not sleep (see [`super::sleep`]).
pub(super) struct OpenTransaction(Arc<AtomicUsize>);
impl OpenTransaction {
    /// Count one more in `transactions`.
    pub(super) fn new(transactions: &Arc<AtomicUsize>) -> Self {
        transactions.fetch_add(1, Ordering::AcqRel);
        Self(transactions.clone())
    }
}
impl Drop for OpenTransaction {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Disk-spooled transaction; descriptors and insertion bytes never grow resident with batch size.
pub struct StagedTransaction {
    pub(super) _permit: Permit,
    pub(super) _open: OpenTransaction,
    pub(super) file: File,
    pub(super) document: DocumentId,
    pub(super) expected: Revision,
    /// First LF or CRLF in the same revision the staged edit will target.
    pub(crate) first_line_ending: Option<Newline>,
    pub(super) count: u64,
    pub(super) last_end: u64,
    pub(super) length: u64,
    /// How much was staged since the last sync, for whichever records.
    pub(super) unsynced: u64,
    /// A sync failed. The disk may have lost bytes of any record, and those
    /// read as zeros.
    pub(super) lost: bool,
    pub(super) max_buffer: usize,
    pub(super) reserve: u64,
    pub(super) resources: Arc<Resources>,
    /// Tests only: the document's fault injector, visited at
    /// [`super::IoPoint::Sync`] before each periodic sync of staged bytes.
    #[cfg(test)]
    pub(super) faults: Option<Arc<dyn super::FaultInjector>>,
}
impl StagedTransaction {
    /// Append a sorted non-overlapping replacement, reading insertion bytes incrementally.
    ///
    /// Invalid UTF-8/NUL, overlap, read errors or cancellation discard this record;
    /// previous records remain usable. After a failed sync none is, and the
    /// transaction can't be applied. No document content is changed until apply.
    pub fn replace(
        &mut self,
        range: TextRange,
        text: impl Read,
        cancel: &Cancellation,
    ) -> Result<(), Error> {
        self.replace_counted(range, text, cancel).map(|_| ())
    }

    /// Stage a replacement and report its actual byte count for the editor caret.
    pub(crate) fn replace_counted(
        &mut self,
        range: TextRange,
        mut text: impl Read,
        cancel: &Cancellation,
    ) -> Result<u64, Error> {
        if self.lost {
            return Err(Error::CorruptStorage);
        }
        if self.count != 0 && range.start < self.last_end {
            return Err(Error::InvalidRange);
        }
        let _permit = self.resources.buffers.acquire(self.max_buffer * 3 + 256)?;
        let start = self.length;
        let result = (|| {
            self.file.seek(SeekFrom::Start(start))?;
            let mut validator = Validator::new();
            let mut buffer = vec![0; self.max_buffer];
            let mut written: u64 = 0;
            loop {
                cancel.check()?;
                let count = text.read(&mut buffer)?;
                // A reader may yield short first chunks; collect at least four bytes for BOM recognition.
                let mut count = count;
                if written == 0 {
                    while count < 4 {
                        let n = text.read(&mut buffer[count..4])?;
                        if n == 0 {
                            break;
                        }
                        count += n;
                    }
                }
                validator.feed(&buffer[..count], count == 0)?;
                if count == 0 {
                    break;
                }
                // Insertions are logical bytes; a BOM here is text, never removed.
                let before = start + written;
                platform::reserve(&self.file, before, count as u64 + 32, self.reserve)?;
                self.file.write_all(&buffer[..count])?;
                self.wrote(count as u64)?;
                written = written
                    .checked_add(count as u64)
                    .ok_or(Error::ResourceLimit("transaction length overflow"))?;
            }
            for value in [range.start, range.end, written, start] {
                self.file.write_all(&value.to_le_bytes())?;
            }
            self.wrote(32)?;
            Ok::<u64, Error>(written)
        })();
        match result {
            Ok(written) => {
                self.length = start
                    .checked_add(written)
                    .and_then(|n| n.checked_add(32))
                    .ok_or(Error::ResourceLimit("transaction offset overflow"))?;
                self.last_end = range.end;
                self.count += 1;
                Ok(written)
            }
            Err(error) => {
                self.file.set_len(start)?;
                Err(error)
            }
        }
    }

    /// Count `bytes` that were staged, and wait for the disk each time that
    /// [`platform::UNSYNCED_BYTES`] have come together, of one record or many.
    fn wrote(&mut self, bytes: u64) -> std::io::Result<()> {
        self.unsynced += bytes;
        if self.unsynced < platform::UNSYNCED_BYTES {
            return Ok(());
        }
        #[cfg(test)]
        let checked = match &self.faults {
            Some(faults) => faults.check(super::IoPoint::Sync),
            None => Ok(()),
        };
        #[cfg(not(test))]
        let checked = Ok(());
        let synced = checked.and_then(|()| self.file.sync_data());
        self.lost |= synced.is_err();
        self.unsynced = 0;
        synced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Document, FaultInjector, IoPoint, OpenOptions, StorageLimits};
    use std::sync::{Mutex, atomic::AtomicBool};

    /// Records each sync and fails the next one once armed.
    #[derive(Debug, Default)]
    struct Syncs {
        count: Mutex<usize>,
        fail: AtomicBool,
    }
    impl FaultInjector for Syncs {
        fn check(&self, point: IoPoint) -> std::io::Result<()> {
            if point == IoPoint::Sync {
                *self.count.lock().unwrap() += 1;
                if self.fail.swap(false, Ordering::AcqRel) {
                    return Err(std::io::Error::other("injected sync failure"));
                }
            }
            Ok(())
        }
    }

    /// A document whose syncs are counted.
    fn document(syncs: &Arc<Syncs>) -> (tempfile::TempDir, Document) {
        let directory = tempfile::tempdir().unwrap();
        let document = Document::new(OpenOptions {
            working_directory: Some(directory.path().to_owned()),
            limits: StorageLimits {
                buffer_bytes: 4 << 20,
                ..StorageLimits::default()
            },
            faults: Some(syncs.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        (directory, document)
    }
    /// Stage `length` letters for `start`.
    fn stage(transaction: &mut StagedTransaction, start: u64, length: u64) -> Result<u64, Error> {
        let text = std::io::repeat(b'a').take(length);
        let range = TextRange::new(start, start).unwrap();
        transaction.replace_counted(range, text, &Cancellation::default())
    }

    /// The spool file is synced every 8 MiB, whether they come from one large
    /// insertion or from many short ones, and the 32 bytes that each brings
    /// count too.
    #[test]
    fn staged_bytes_sync_periodically() {
        let syncs = Arc::new(Syncs::default());
        let (_directory, document) = document(&syncs);
        let staged = |lengths: &[(u64, u64)]| {
            let mut transaction = document.transaction(document.revision()).unwrap();
            *syncs.count.lock().unwrap() = 0;
            for &(count, length) in lengths {
                for _ in 0..count {
                    assert_eq!(stage(&mut transaction, 0, length).unwrap(), length);
                }
            }
            *syncs.count.lock().unwrap()
        };
        assert_eq!(staged(&[(1, 17 << 20)]), 2);
        assert_eq!(staged(&[(17, 1 << 20)]), 2);
        assert_eq!(staged(&[(1, 7 << 20), (1, 7 << 20), (1, 7 << 20)]), 2);
        // Without text, only the 32 bytes are left.
        let records = (8 << 20) / 32;
        assert_eq!(staged(&[(records - 1, 0)]), 0);
        assert_eq!(staged(&[(records, 0)]), 1);
    }

    /// The disk reports an error once, for all that was written before, and
    /// what it did not take reads as zeros later. So a failed sync ends the
    /// transaction, with what was staged before.
    #[test]
    fn a_failed_sync_ends_the_transaction() {
        let syncs = Arc::new(Syncs::default());
        let (_directory, mut document) = document(&syncs);
        // While an insertion is read, and after its 32 bytes.
        for length in [17 << 20, (8 << 20) - 3 - 64] {
            let mut transaction = document.transaction(document.revision()).unwrap();
            assert_eq!(stage(&mut transaction, 0, 3).unwrap(), 3);
            syncs.fail.store(true, Ordering::Release);
            let failed = stage(&mut transaction, 0, length);
            assert!(matches!(failed, Err(Error::Io(_))), "{failed:?}");
            assert_eq!((transaction.count, transaction.length), (1, 3 + 32));
            assert_eq!(transaction.file.metadata().unwrap().len(), 3 + 32);
            let next = stage(&mut transaction, 0, 3);
            assert!(matches!(next, Err(Error::CorruptStorage)), "{next:?}");
            let applied = document.apply_staged(transaction, &Cancellation::default());
            assert!(matches!(applied, Err(Error::CorruptStorage)), "{applied:?}");
            assert_eq!(document.info().unwrap().len, 0);
        }
    }

    /// Any other failure takes only its own record: the earlier one still
    /// applies.
    #[test]
    fn a_failed_record_leaves_the_earlier_ones() {
        let syncs = Arc::new(Syncs::default());
        let (_directory, mut document) = document(&syncs);
        let cancel = Cancellation::default();
        let mut transaction = document.transaction(document.revision()).unwrap();
        assert_eq!(stage(&mut transaction, 0, 3).unwrap(), 3);
        let failed = transaction.replace_counted(
            TextRange::new(0, 0).unwrap(),
            b"text\0".as_slice(),
            &cancel,
        );
        assert!(failed.is_err());
        assert_eq!((transaction.count, transaction.length), (1, 3 + 32));
        document.apply_staged(transaction, &cancel).unwrap();
        assert_eq!(document.info().unwrap().len, 3);
    }
}
