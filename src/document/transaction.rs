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
    /// previous records remain usable. No document content is changed until apply.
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
            let mut dirty_bytes = 0;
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
                platform::reserve(&self.file, count as u64 + 32, self.reserve)?;
                self.file.write_all(&buffer[..count])?;
                dirty_bytes += count;
                if dirty_bytes >= 8 << 20 {
                    #[cfg(test)]
                    if let Some(faults) = &self.faults {
                        faults.check(super::IoPoint::Sync)?;
                    }
                    self.file.sync_data()?;
                    dirty_bytes = 0;
                }
                written = written
                    .checked_add(count as u64)
                    .ok_or(Error::ResourceLimit("transaction length overflow"))?;
            }
            for value in [range.start, range.end, written, start] {
                self.file.write_all(&value.to_le_bytes())?;
            }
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

    /// An insertion staged past 8 MiB syncs its spool file every 8 MiB, and
    /// a failed sync discards only that record: the earlier one still applies.
    #[test]
    fn large_insertions_sync_periodically_and_a_failed_sync_drops_the_record() {
        let directory = tempfile::tempdir().unwrap();
        let syncs = Arc::new(Syncs::default());
        let mut document = Document::new(OpenOptions {
            working_directory: Some(directory.path().to_owned()),
            limits: StorageLimits {
                buffer_bytes: 4 << 20,
                ..StorageLimits::default()
            },
            faults: Some(syncs.clone()),
            ..OpenOptions::default()
        })
        .unwrap();
        let cancel = Cancellation::default();
        let large = (17 << 20) as u64;
        let mut transaction = document.transaction(document.revision()).unwrap();
        let staged = |transaction: &mut StagedTransaction, start, length: u64| {
            let text = std::io::repeat(b'a').take(length);
            transaction.replace_counted(TextRange::new(start, start).unwrap(), text, &cancel)
        };
        *syncs.count.lock().unwrap() = 0;
        assert_eq!(staged(&mut transaction, 0, large).unwrap(), large);
        assert_eq!(*syncs.count.lock().unwrap(), 2, "17 MiB carry two syncs");

        let mut transaction = document.transaction(document.revision()).unwrap();
        assert_eq!(staged(&mut transaction, 0, 3).unwrap(), 3);
        syncs.fail.store(true, Ordering::Release);
        let failed = staged(&mut transaction, 0, large);
        assert!(matches!(failed, Err(Error::Io(_))), "{failed:?}");
        assert_eq!((transaction.count, transaction.length), (1, 3 + 32));
        assert_eq!(transaction.file.metadata().unwrap().len(), 3 + 32);
        document.apply_staged(transaction, &cancel).unwrap();
        assert_eq!(document.info().unwrap().len, 3);
    }
}
