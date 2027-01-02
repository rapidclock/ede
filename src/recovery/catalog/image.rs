//! The catalog file and an Instance's copy of it in memory.
//!
//! Everything here happens under the registry lock. An [`Image`] follows the
//! file: [`Image::catch_up`] reads what other Instances have changed since,
//! which costs four system calls and no read when they have changed nothing,
//! and [`Image::confirm`] makes sure that the disk has it, before anything is
//! acted on. [`Image::publish`] makes a change by appending one block (see
//! [`journal`]).
//!
//! # What a reader accepts
//!
//! An append is one write of a whole block, and the next one starts only after
//! the end of the file has been checked. So an Instance that dies leaves at
//! most one unfinished block, at the end, and nobody was told that its change
//! was made: it is cut off. Everything else that cannot be read is damage and
//! is refused with the file left as it is, above all when a whole block
//! follows. That one's change may have been reported as made, and objects of
//! the recovery store that it replaced may be gone.
//!
//! # What a failed sync means
//!
//! Linux reports a failed write once and then answers that all is well, so a
//! second try proves nothing. The contents then go to a new file, which is
//! written and synced from nothing (a *compaction*).
//!
//! Until that has gone through, the file may also stop giving back what the
//! disk did not take. Another Instance then sees an unfinished append, cuts it
//! off and puts its own change in the place. So an Image whose sync has failed
//! is good only while the lock is held. The next time, the file is read again
//! from the start, and what it has is what counts.
//!
//! # A profile on a network disk
//!
//! With NFS each computer remembers the length of a file and its bytes for a
//! while, and so can miss what an ede on another computer has just written. Then
//! it would write its own change over that one. Neither another open nor a
//! question for the length is enough: the length can be right and the bytes old.
//! A lock on the file itself makes the computer forget all of it, so [`look`]
//! comes before whatever reads the file.

use super::{
    Form, Options, Publication, codec,
    journal::{self, Key, Operation},
    next_generation, private_open,
    records::Records,
    registry::{instance_is_live, refuse_older},
    synchronize, write_catalog,
};
use crate::{document::IoPoint, recovery::try_lock_file};
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
};

/// Changes may take this much of the file, or as much as the base if that is
/// larger, before a new base is written.
const MIN_JOURNAL_BYTES: u64 = 1 << 20;

/// The records of one generation, and the file that they were read from.
pub(super) struct Image {
    /// It stays open so that no other file can get its inode number. A catalog
    /// that is replaced twice could otherwise look like the one before.
    file: File,
    /// The file has the format of ede 0.2 to 0.4, which has no blocks.
    at_rest: bool,
    /// Where the base ends and the first block starts.
    base: u64,
    /// Where the last whole block ends.
    end: u64,
    generation: u64,
    records: Records,
    unconfirmed: Unconfirmed,
    #[cfg(test)]
    pub(super) activity: Activity,
}

/// What the disk has not confirmed yet.
///
/// Whatever is read is synced under the same lock, so contents that are not
/// confirmed are always ones whose sync has failed.
#[derive(Default)]
struct Unconfirmed {
    /// The contents of the file. Only a compaction can confirm them.
    contents: bool,
    /// That this file is the profile's catalog: its name in the folder.
    name: bool,
}

/// What an [`Image`] had to do, for tests.
#[cfg(test)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Activity {
    /// Files read from the start.
    pub(super) loads: usize,
    /// The generations read as blocks, each a change of another Instance.
    pub(super) followed: Vec<u64>,
    /// New files written.
    pub(super) compactions: usize,
}

impl Image {
    /// Read the catalog and cut off a change that was never finished.
    pub(super) fn load(options: &Options) -> io::Result<Self> {
        let mut image = Self::read(&options.root.join("catalog"))?;
        image.cut()?;
        // It may be renamed or appended by an Instance that ended before it
        // could sync.
        image.unconfirmed.name = true;
        image.sync(options);
        Ok(image)
    }

    /// Read and check a catalog without changing it.
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let file = private_open(path, false)?;
        look(&file);
        let mut rows = codec::BaseReader::open(&file)?;
        let mut records = Records::default();
        for row in rows.by_ref() {
            records.push(row?)?;
        }
        let (at_rest, base, generation) = (rows.at_rest, rows.end, rows.generation);
        records.audit(generation)?;
        let mut image = Self {
            file,
            at_rest,
            base,
            end: base,
            generation,
            records,
            unconfirmed: Unconfirmed::default(),
            #[cfg(test)]
            activity: Activity {
                loads: 1,
                ..Activity::default()
            },
        };
        image.follow()?;
        Ok(image)
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn records(&self) -> &Records {
        &self.records
    }

    /// Whether the disk has what the Image has.
    pub(super) fn is_confirmed(&self) -> bool {
        !self.unconfirmed.contents && !self.unconfirmed.name
    }

    /// Bring the Image to what the file has now.
    ///
    /// The disk may not have confirmed it yet. That is enough to tell that
    /// nothing has changed, or what a change of this Instance came to. Before
    /// anything else [`Self::confirm`] is needed, under the same lock.
    pub(super) fn catch_up(&mut self, options: &Options) -> io::Result<()> {
        look(&self.file);
        let own = self.file.metadata();
        let present = fs::symlink_metadata(options.root.join("catalog"))?;
        // The name can lead to the file of before for a while on a network disk. Once
        // that file has lost its name, another one has taken its place.
        let same = own.is_ok_and(|own| {
            own.nlink() != 0 && (present.dev(), present.ino()) == (own.dev(), own.ino())
        });
        // The file may not give back any more what its disk did not take.
        let doubtful = same && self.unconfirmed.contents;
        if same && !doubtful {
            if present.len() == self.end {
                return Ok(());
            }
            if present.len() > self.end && !self.at_rest {
                // Blocks are read as they come, so after an error the Image
                // has those before it and the next call meets the rest again.
                let read = self.follow().and_then(|()| self.cut());
                self.sync(options);
                return read;
            }
        }
        let mut image = Self::load(options)?;
        image.unconfirmed.contents |= doubtful;
        #[cfg(test)]
        {
            image.activity.loads += self.activity.loads;
            image.activity.followed = std::mem::take(&mut self.activity.followed);
            image.activity.compactions = self.activity.compactions;
        }
        *self = image;
        self.start_journal(options);
        Ok(())
    }

    /// Give a catalog at rest the form it has while ede runs, which older
    /// versions refuse. It stays as it is without room on the disk, or beside
    /// an older ede that has started meanwhile: it can be read, and the first
    /// change that nothing stands in the way of gives it that form.
    pub(super) fn start_journal(&mut self, options: &Options) {
        if self.at_rest {
            let _ = self.compact(options, Form::Journal);
        }
    }

    /// Read the blocks after [`Self::end`], up to the end of the file or to a
    /// change that was not finished.
    fn follow(&mut self) -> io::Result<()> {
        if self.at_rest {
            return Ok(());
        }
        let length = self.file.metadata()?.len();
        let mut input = BufReader::with_capacity(64 << 10, &self.file);
        input.seek(SeekFrom::Start(self.end))?;
        let mut block = Vec::new();
        while self.end < length {
            let left = length - self.end;
            block.clear();
            (&mut input)
                .take(journal::PREFIX_BYTES as u64)
                .read_to_end(&mut block)?;
            let whole = block
                .first_chunk()
                .and_then(journal::block_bytes)
                .filter(|whole| *whole as u64 <= left);
            if let Some(whole) = whole {
                let rest = (whole - block.len()) as u64;
                (&mut input).take(rest).read_to_end(&mut block)?;
                if block.len() == whole && journal::is_intact(&block) {
                    let (generation, operations) = journal::decode(&block)?;
                    if generation != next_generation(self.generation)? {
                        return Err(codec::damaged());
                    }
                    let _ = self.records.apply(operations, generation)?;
                    self.generation = generation;
                    self.end += whole as u64;
                    #[cfg(test)]
                    self.activity.followed.push(generation);
                    continue;
                }
            }
            // An unfinished append, or damage?
            if left > journal::MAX_BLOCK_BYTES as u64 {
                return Err(codec::damaged());
            }
            let mut rest = vec![0; left as usize];
            self.file.read_exact_at(&mut rest, self.end)?;
            return if journal::holds_a_block(&rest) {
                Err(codec::damaged())
            } else {
                Ok(())
            };
        }
        Ok(())
    }

    /// Cut off what [`Self::follow`] found unfinished at the end.
    fn cut(&mut self) -> io::Result<()> {
        if self.file.metadata()?.len() > self.end {
            self.file.set_len(self.end)?;
        }
        Ok(())
    }

    /// Ask the disk to keep the contents that were just read.
    fn sync(&mut self, options: &Options) {
        self.unconfirmed.contents |= sync(options, &self.file).is_err();
    }

    /// Make sure that the disk has what the Image has. Until it does, nothing
    /// may be acted on and no change reported as made. It comes after
    /// [`Self::catch_up`], under the same lock.
    pub(super) fn confirm(&mut self, options: &Options) -> io::Result<()> {
        #[cfg(test)]
        options.check(IoPoint::CatalogLook)?;
        if self.unconfirmed.contents {
            // In the form it has, which an older ede may be reading.
            let form = match self.at_rest {
                true => Form::AtRest,
                false => Form::Journal,
            };
            return self.compact(options, form)?.confirmed();
        }
        if self.unconfirmed.name {
            synchronize(options)?;
            self.unconfirmed.name = false;
        }
        Ok(())
    }

    /// Make one change, which must have been prepared from this Image after
    /// [`Self::confirm`]. After an error it was not made.
    ///
    /// The Image takes it as another Instance will read it, from the encoded
    /// block, so that both always hold the same.
    pub(super) fn publish(
        &mut self,
        options: &Options,
        operations: &[Operation],
    ) -> io::Result<Publication> {
        let before = self.generation;
        let generation = next_generation(before)?;
        let block = journal::encode(generation, operations)?;
        let undo = self.records.apply(journal::decode(&block)?.1, generation)?;
        self.generation = generation;
        self.save(options, &block).inspect_err(|_| {
            self.generation = before;
            self.records.revert(undo);
        })
    }

    /// Write the change that the records have already, as `block` or with a
    /// new base.
    fn save(&mut self, options: &Options, block: &[u8]) -> io::Result<Publication> {
        let bytes = block.len() as u64;
        options.reserve(&self.file, bytes)?;
        let changes = self.end - self.base + bytes;
        if self.at_rest
            || block.len() > journal::MAX_BLOCK_BYTES
            || changes > self.base.max(MIN_JOURNAL_BYTES)
        {
            return self.compact(options, Form::Journal);
        }
        options.check(IoPoint::Publish)?;
        if let Err(error) = self.append(options, block) {
            // What is left when this fails as well is an unfinished append,
            // which whoever reads the file next cuts off. Nobody may do that
            // later from memory: another Instance's block could be there.
            let _ = self.shorten(options);
            return Err(error);
        }
        let Err(error) = sync(options, &self.file) else {
            self.end += bytes;
            return Ok(Publication::Confirmed);
        };
        if let Ok(publication) = self.compact(options, Form::Journal) {
            return Ok(publication);
        }
        if self.take_back(options, block) {
            return Err(error);
        }
        self.end += bytes;
        self.unconfirmed.contents = true;
        Ok(Publication::Uncertain(error))
    }

    fn append(&self, _options: &Options, block: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if let Err(error) = _options.check(IoPoint::JournalWrite) {
            // As a full disk does: a part of it is written.
            self.file
                .write_all_at(&block[..block.len() / 2], self.end)?;
            return Err(error);
        }
        self.file.write_all_at(block, self.end)
    }

    /// Take what was just appended off the file again.
    fn shorten(&self, _options: &Options) -> io::Result<()> {
        #[cfg(test)]
        _options.check(IoPoint::JournalCut)?;
        self.file.set_len(self.end)
    }

    /// Remove the block that was just appended and could not be confirmed.
    /// Returns whether it is gone. If not, the file has it: every Instance
    /// reads it, and this one must go on as if it were made.
    fn take_back(&mut self, options: &Options, block: &[u8]) -> bool {
        if self.shorten(options).is_err() {
            return false;
        }
        if sync(options, &self.file).is_ok() {
            return true;
        }
        // The file no longer has the block, but the disk may. What this
        // Instance says and what others read must agree, so put it back.
        if self.append(options, block).is_ok() {
            return false;
        }
        // At most a part of it is there now, which nobody takes for a change.
        let _ = self.shorten(options);
        self.unconfirmed.contents = true;
        true
    }

    /// Write everything as the base of a new file and put that in the place of
    /// the catalog. After an error the old one is still there.
    ///
    /// Receipts of Instances that are no longer running are left out.
    ///
    /// An older ede can have started while the catalog was at rest. It could
    /// not go on with the other form, so then this is refused.
    pub(super) fn compact(&mut self, options: &Options, form: Form) -> io::Result<Publication> {
        let instances = options.root.join("instances");
        if self.at_rest && form == Form::Journal {
            refuse_older(&instances)?;
        }
        let mut dead = Vec::new();
        for receipt in self.records.receipts() {
            if !instance_is_live(&instances, receipt.instance)? {
                dead.push(Operation::Remove(Key::Receipt(receipt.instance)));
            }
        }
        let undo = self.records.apply(dead, self.generation)?;
        let rows = self.records.iter().cloned().map(Ok);
        let written = match write_catalog(options, form, self.generation, rows) {
            Ok(written) => written,
            Err(error) => {
                self.records.revert(undo);
                return Err(error);
            }
        };
        self.file = written.file;
        self.at_rest = form == Form::AtRest;
        self.base = written.length;
        self.end = written.length;
        self.unconfirmed = Unconfirmed {
            name: matches!(written.publication, Publication::Uncertain(_)),
            ..Unconfirmed::default()
        };
        #[cfg(test)]
        {
            self.activity.compactions += 1;
        }
        Ok(written.publication)
    }

    /// Write the catalog as ede 0.2 to 0.4 read it, for the time that no ede
    /// runs.
    pub(super) fn put_to_rest(&mut self, options: &Options) -> io::Result<()> {
        if self.at_rest && !self.unconfirmed.contents {
            return Ok(());
        }
        self.compact(options, Form::AtRest)?.confirmed()
    }
}

/// Make this computer ask for what `file` has now, in case it is on a network disk.
///
/// On a local disk this costs two system calls and does nothing. It is no reason to
/// stop when it fails: the registry lock, which comes before, is of the same kind.
fn look(file: &File) {
    #[cfg(test)]
    LOOKS.set(LOOKS.get() + 1);
    drop(try_lock_file(file));
}

#[cfg(test)]
thread_local! {
    /// How often this thread has called [`look`].
    pub(super) static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Ask the disk to keep the contents of the catalog.
fn sync(_options: &Options, file: &File) -> io::Result<()> {
    #[cfg(test)]
    _options.check(IoPoint::JournalSync)?;
    file.sync_data()
}
