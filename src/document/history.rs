//! Disk-paged undo roots. Append-only descriptors keep failed edits from destroying redo.

use super::{
    Error, Format, Newline,
    tree::{Entry, Root},
};
use std::{fs::File, os::unix::fs::FileExt};

/// Semantic content identity, independent of its published revision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct State {
    pub root: Root,
    pub format: Format,
    pub identity: u64,
}
/// Append-only root records linked backwards; logical branches have bounded depth.
pub(super) struct History {
    file: File,
    pub begin: u64,
    pub cursor: u64,
    pub end: u64,
}
/// A [`History`] whose file is closed.
#[derive(Clone, Copy)]
pub(super) struct ClosedHistory {
    pub begin: u64,
    pub cursor: u64,
    pub end: u64,
}
impl ClosedHistory {
    /// The shortest that the file can be: the records that can still be read.
    pub(super) fn length(&self) -> u64 {
        (self.end + 1).saturating_mul(64)
    }
}
impl History {
    /// Start history at one accepted state.
    pub fn new(file: File, state: State) -> Result<Self, Error> {
        let history = Self {
            file,
            begin: 0,
            cursor: 0,
            end: 0,
        };
        history.write(0, state, 0)?;
        Ok(history)
    }
    /// A history that was closed, at the same place.
    pub(super) fn open(file: File, closed: ClosedHistory) -> Self {
        Self {
            file,
            begin: closed.begin,
            cursor: closed.cursor,
            end: closed.end,
        }
    }
    /// What is needed besides the file to have this history again.
    pub(super) fn closed(&self) -> ClosedHistory {
        ClosedHistory {
            begin: self.begin,
            cursor: self.cursor,
            end: self.end,
        }
    }
    /// The file with the records.
    pub(super) fn file(&self) -> &File {
        &self.file
    }
    /// Capture immutable records and branch positions without copying on the owner.
    pub(super) fn reader(&self) -> Result<Self, Error> {
        Ok(Self {
            file: self.file.try_clone()?,
            begin: self.begin,
            cursor: self.cursor,
            end: self.end,
        })
    }
    /// Copy the captured branch descriptor prefix away from foreground file operations.
    pub(super) fn fork_to(
        &self,
        file: File,
        source: &super::source::Source,
        cancel: &super::Cancellation,
    ) -> Result<Self, Error> {
        let length = self
            .end
            .checked_add(1)
            .and_then(|records| records.checked_mul(64))
            .ok_or(Error::ResourceLimit("history fork size"))?;
        source.reserve(length)?;
        let _permit = source
            .resources
            .buffers
            .acquire(source.limits.text_page_bytes)?;
        let mut bytes = vec![0; source.limits.text_page_bytes];
        super::platform::copy_prefix(
            &self.file,
            &file,
            length,
            &mut bytes,
            cancel,
            source.faults.as_deref(),
        )?;
        Ok(Self {
            file,
            begin: self.begin,
            cursor: self.cursor,
            end: self.end,
        })
    }
    /// Read a validated immutable descriptor and its predecessor.
    fn record(&self, index: u64) -> Result<(State, u64), Error> {
        let mut bytes = [0; 64];
        self.file.read_exact_at(
            &mut bytes,
            index.checked_mul(64).ok_or(Error::CorruptStorage)?,
        )?;
        if &bytes[..8] != b"EDEHIST2" {
            return Err(Error::CorruptStorage);
        }
        let word = |offset| {
            u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("fixed record"))
        };
        let format = match (bytes[42], bytes[43]) {
            (bom @ 0..=1, newline @ 0..=1) => Format {
                bom: bom == 1,
                newline: if newline == 0 {
                    Newline::Lf
                } else {
                    Newline::CrLf
                },
            },
            _ => return Err(Error::CorruptStorage),
        };
        let previous = word(48);
        if previous >= index && index != 0 {
            return Err(Error::CorruptStorage);
        }
        Ok((
            State {
                root: Root {
                    entry: Entry {
                        id: word(8),
                        bytes: word(16),
                        lines: word(24),
                    },
                    height: u16::from_le_bytes([bytes[40], bytes[41]]),
                },
                identity: word(32),
                format,
            },
            previous,
        ))
    }
    /// Decode a retained state. Logical liveness is owned by the document.
    pub fn read(&self, index: u64) -> Result<State, Error> {
        Ok(self.record(index)?.0)
    }
    /// Previous undo root, with a checked backwards link.
    pub fn previous(&self, index: u64) -> Result<u64, Error> {
        Ok(self.record(index)?.1)
    }
    /// Find the next redo root on the current branch; history length is bounded.
    pub fn successor(&self, cursor: u64) -> Result<u64, Error> {
        let mut next = self.end;
        while next != self.begin {
            let previous = self.previous(next)?;
            if previous == cursor {
                return Ok(next);
            }
            next = previous;
        }
        Err(Error::CorruptStorage)
    }
    /// Serialize a complete descriptor before its new root becomes visible.
    fn write(&self, index: u64, state: State, previous: u64) -> Result<(), Error> {
        let mut bytes = [0; 64];
        bytes[..8].copy_from_slice(b"EDEHIST2");
        for (offset, value) in [
            (8, state.root.entry.id),
            (16, state.root.entry.bytes),
            (24, state.root.entry.lines),
            (32, state.identity),
            (48, previous),
        ] {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes[40..42].copy_from_slice(&state.root.height.to_le_bytes());
        bytes[42] = u8::from(state.format.bom);
        bytes[43] = u8::from(state.format.newline == Newline::CrLf);
        self.file.write_all_at(
            &bytes,
            index
                .checked_mul(64)
                .ok_or(Error::ResourceLimit("history offset overflow"))?,
        )?;
        Ok(())
    }
    /// Append rather than overwrite redo, including after a prior partial write failure.
    pub fn stage(&self, state: State) -> Result<u64, Error> {
        let next = self.file.metadata()?.len().div_ceil(64);
        self.write(next, state, self.cursor)?;
        Ok(next)
    }
    /// Publish a staged record and prune whole oldest transactions.
    pub fn publish(&mut self, next: u64, begin: u64) {
        self.cursor = next;
        self.end = next;
        self.begin = begin;
    }
    /// Count pruned roots before changing the retained oldest root.
    pub fn pruned_count(&self, begin: u64) -> Result<u64, Error> {
        let mut count = 0;
        let mut index = begin;
        while index != self.begin {
            index = self.previous(index)?;
            count += 1;
        }
        Ok(count)
    }
    /// Report physical history bytes, including unreachable branch records until compaction.
    pub fn disk_bytes(&self) -> Result<u64, Error> {
        Ok(self.file.metadata()?.len())
    }
}

use super::{Cancellation, model::Document, source::Store};

/// How large the newest step of Undo may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Newest {
    /// An edit that could not be undone is not made.
    WithinBudget,
    /// The edits that come back after a crash, or after they were kept, are in the
    /// profile already. Refusing them would take them from the user.
    AnySize,
}

impl Document {
    /// Admit newest undo first, then older roots, counting unique non-current physical pages.
    /// The newest one is refused when it is larger than the budget, unless `newest` says
    /// that it always fits.
    pub(super) fn history_budget(
        &self,
        store: &Store,
        candidate: State,
        newest: Newest,
        cancel: &Cancellation,
    ) -> Result<u64, Error> {
        let mut ranges = super::bitmap::Bitmap::new(
            store.directory.path(),
            store
                .source
                .length
                .div_ceil(store.source.limits.text_page_bytes as u64),
        )?;
        let mut nodes = super::bitmap::Bitmap::new(store.directory.path(), store.tree.pages)?;
        let page = store.source.limits.text_page_bytes as u64;
        store.tree.visit(
            candidate.root,
            cancel,
            &mut |id| {
                nodes.mark(id, id + 1, 1, 0)?;
                Ok(true)
            },
            &mut |piece| {
                let first = piece.id.div_ceil(page);
                let last = (piece.id + piece.bytes) / page;
                if first < last {
                    ranges.mark(first, last, 1, 0)?;
                }
                Ok(())
            },
        )?;
        let mut retained = 0u64;
        let mut count = 0;
        let mut index = self.history.cursor;
        let mut begin = index;
        loop {
            cancel.check()?;
            let state = self.history.read(index)?;
            store.tree.visit(
                state.root,
                cancel,
                &mut |id| Ok(nodes.mark(id, id + 1, 2, 3)? != 0),
                &mut |piece| {
                    let pages = ranges.mark(
                        piece.id / page,
                        (piece.id + piece.bytes).div_ceil(page),
                        2,
                        3,
                    )?;
                    retained = retained
                        .checked_add(pages.saturating_mul(page))
                        .ok_or(Error::ResourceLimit("undo accounting overflow"))?;
                    Ok(())
                },
            )?;
            if retained > store.source.limits.undo_bytes {
                if count == 0 && newest == Newest::WithinBudget {
                    return Err(Error::ResourceLimit(
                        "newest transaction exceeds undo budget",
                    ));
                }
                break;
            }
            begin = index;
            count += 1;
            if count >= store.source.limits.undo_transactions || index == self.history.begin {
                break;
            }
            index = self.history.previous(index)?;
        }
        Ok(begin)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Edit, OpenOptions, TextRange};

    #[test]
    fn undo_rejects_a_persisted_stream_marker() {
        let mut document = Document::new(OpenOptions::default()).unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: "retained",
                }],
                &cancel,
            )
            .unwrap();
        let previous = document.history.cursor;
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 1).unwrap(),
                    text: "R",
                }],
                &cancel,
            )
            .unwrap();
        document
            .history
            .file
            .write_all_at(&u64::MAX.to_le_bytes(), previous * 64 + 8)
            .unwrap();
        assert!(matches!(
            document.undo(document.revision()),
            Err(Error::CorruptStorage)
        ));
    }
}
