//! How a catalog is written while ede runs: a *base*, which is a complete set
//! of records, and after it one *block* for each change made since.
//!
//! A change is one appended block, so its cost does not grow with the number
//! of tabs. This module knows the bytes. What the records mean together is
//! checked in [`records`](super::records), and reading, appending and
//! replacing the file is done in [`image`](super::image).
//!
//! All integers are little-endian. The header of the file:
//!
//! ```text
//!  0  8  "EDECAT03"
//!  8  8  generation of the base
//! 16  8  number of records in the base
//! 24  8  bytes of the base
//! 32  4  CRC-32 of the 32 bytes before
//! 36  4  zero
//! ```
//!
//! Then the records of the base, written as in the format at rest (see
//! [`codec`](super::codec)), and then the blocks:
//!
//! ```text
//!  0  4  "EDEB"
//!  4  4  bytes in the block after its first 12
//!  8  4  CRC-32 of the 8 bytes before
//! 12  8  generation, one more than that of the block or base before
//! 20  4  number of operations
//! 24  …  operations: 1, then a record with its length in front, to put it;
//!        or 2, what kind of record and its ID, to remove one
//!  …  4  CRC-32 of the whole block before this
//! ```

use super::{Record, codec};
use crate::recovery::Id;
use std::io;

pub(super) const MAGIC: &[u8; 8] = b"EDECAT03";
/// Bytes before the first record of the base.
pub(super) const HEADER_BYTES: usize = 40;

const LETTERS: &[u8; 4] = b"EDEB";
/// The letters, the length and the header's own CRC of a block.
pub(super) const PREFIX_BYTES: usize = 12;
/// What a block can hold after its prefix. The least is a generation, a
/// number of operations, the shortest operation and a CRC.
const LENGTHS: std::ops::RangeInclusive<usize> = 21..=4 << 20;
/// The longest a block can be. A change that needs more is written as a new
/// base instead.
pub(super) const MAX_BLOCK_BYTES: usize = PREFIX_BYTES + *LENGTHS.end();

/// One step of a change.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a change has a few of them, and most are records"
)]
pub(super) enum Operation {
    /// Replace the record with the same identity, or add this one.
    Put(Record),
    Remove(Key),
}

/// What identifies a record.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Key {
    Session(Id),
    Tab(Id),
    Group(Id),
    /// The receipt of the Instance with this ID, which has at most one.
    Receipt(Id),
}

impl Key {
    pub(super) fn of(record: &Record) -> Self {
        match record {
            Record::Session(session) => Self::Session(session.id),
            Record::Tab(tab) => Self::Tab(tab.id),
            Record::Group(group) => Self::Group(group.id),
            Record::Receipt(receipt) => Self::Receipt(receipt.instance),
        }
    }
}

/// The CRC-32 of zlib and PNG, by which torn and damaged bytes are noticed.
pub(super) fn crc32(bytes: &[u8]) -> u32 {
    let mut check = Check::default();
    check.add(bytes);
    check.value()
}

/// The same of bytes that come in pieces.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Check(u32);

impl Default for Check {
    fn default() -> Self {
        Self(!0)
    }
}

impl Check {
    pub(crate) fn add(&mut self, bytes: &[u8]) {
        const TABLE: [u32; 256] = {
            let mut table = [0; 256];
            let mut byte = 0;
            while byte < 256 {
                let mut value = byte as u32;
                let mut bit = 0;
                while bit < 8 {
                    value = (value >> 1) ^ if value & 1 == 1 { 0xedb8_8320 } else { 0 };
                    bit += 1;
                }
                table[byte] = value;
                byte += 1;
            }
            table
        };
        self.0 = bytes.iter().fold(self.0, |crc, byte| {
            (crc >> 8) ^ TABLE[(crc as u8 ^ byte) as usize]
        });
    }

    pub(crate) fn value(self) -> u32 {
        !self.0
    }
}

/// The first bytes of a file whose base has this generation, this many
/// records and this many bytes.
pub(super) fn header(generation: u64, records: u64, bytes: u64) -> [u8; HEADER_BYTES] {
    let mut header = [0; HEADER_BYTES];
    header[..8].copy_from_slice(MAGIC);
    header[8..16].copy_from_slice(&generation.to_le_bytes());
    header[16..24].copy_from_slice(&records.to_le_bytes());
    header[24..32].copy_from_slice(&bytes.to_le_bytes());
    let check = crc32(&header[..32]);
    header[32..36].copy_from_slice(&check.to_le_bytes());
    header
}

/// The generation, records and bytes of the base, or `None` for a header that
/// [`header`] did not make.
pub(super) fn read_header(bytes: &[u8; HEADER_BYTES]) -> Option<(u64, u64, u64)> {
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let fields = (word(8), word(16), word(24));
    (header(fields.0, fields.1, fields.2) == *bytes).then_some(fields)
}

/// One change as a block. It may be longer than [`MAX_BLOCK_BYTES`]; then it
/// must not be appended.
pub(super) fn encode(generation: u64, operations: &[Operation]) -> io::Result<Vec<u8>> {
    let mut block = vec![0; PREFIX_BYTES];
    block.extend(generation.to_le_bytes());
    block.extend((operations.len() as u32).to_le_bytes());
    for operation in operations {
        match operation {
            Operation::Put(record) => {
                block.push(1);
                codec::write_record(&mut block, record.clone())?;
            }
            Operation::Remove(key) => {
                let (kind, id) = match key {
                    Key::Session(id) => (1, id),
                    Key::Tab(id) => (2, id),
                    Key::Group(id) => (3, id),
                    Key::Receipt(id) => (4, id),
                };
                block.extend([2, kind]);
                block.extend(id.0.to_le_bytes());
            }
        }
    }
    let length = (block.len() + 4 - PREFIX_BYTES) as u32;
    block[..4].copy_from_slice(LETTERS);
    block[4..8].copy_from_slice(&length.to_le_bytes());
    let check = crc32(&block[..8]);
    block[8..12].copy_from_slice(&check.to_le_bytes());
    let check = crc32(&block);
    block.extend(check.to_le_bytes());
    Ok(block)
}

/// The bytes of the block that starts with `prefix`, or `None` when these are
/// not the first bytes of a block.
pub(super) fn block_bytes(prefix: &[u8; PREFIX_BYTES]) -> Option<usize> {
    let number = |at: usize| u32::from_le_bytes(prefix[at..at + 4].try_into().unwrap());
    let length = number(4) as usize;
    (prefix[..4] == *LETTERS && number(8) == crc32(&prefix[..8]) && LENGTHS.contains(&length))
        .then_some(PREFIX_BYTES + length)
}

/// Whether `bytes`, which are as many as [`block_bytes`] says, were written
/// whole and are as they were written.
pub(super) fn is_intact(bytes: &[u8]) -> bool {
    let (block, check) = bytes.split_at(bytes.len() - 4);
    check == crc32(block).to_le_bytes()
}

/// Whether a whole block starts anywhere in `bytes`.
pub(super) fn holds_a_block(bytes: &[u8]) -> bool {
    (0..bytes.len()).any(|at| {
        let rest = &bytes[at..];
        rest.starts_with(LETTERS)
            && rest
                .first_chunk()
                .and_then(block_bytes)
                .and_then(|length| rest.get(..length))
                .is_some_and(is_intact)
    })
}

/// The generation and the operations of an intact block. What does not decode
/// is refused: it was written by an ede that knows more than this one, or by
/// something else.
pub(super) fn decode(block: &[u8]) -> io::Result<(u64, Vec<Operation>)> {
    let mut rest = &block[PREFIX_BYTES..block.len() - 4];
    let mut take = |bytes: usize| {
        let (field, after) = rest.split_at_checked(bytes).ok_or_else(codec::damaged)?;
        rest = after;
        Ok::<_, io::Error>(field)
    };
    let generation = u64::from_le_bytes(take(8)?.try_into().unwrap());
    let count = u32::from_le_bytes(take(4)?.try_into().unwrap());
    let mut operations = Vec::new();
    for _ in 0..count {
        operations.push(match take(1)? {
            [1] => {
                let length = u32::from_le_bytes(take(4)?.try_into().unwrap());
                Operation::Put(codec::read_payload(take(length as usize)?)?)
            }
            [2] => {
                let kind = take(1)?[0];
                let id = Id(u128::from_le_bytes(take(16)?.try_into().unwrap()));
                Operation::Remove(match kind {
                    1 => Key::Session(id),
                    2 => Key::Tab(id),
                    3 => Key::Group(id),
                    4 => Key::Receipt(id),
                    _ => return Err(codec::damaged()),
                })
            }
            _ => return Err(codec::damaged()),
        });
    }
    if operations.is_empty() || !rest.is_empty() {
        return Err(codec::damaged());
    }
    Ok((generation, operations))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::catalog::Receipt;

    fn operations() -> Vec<Operation> {
        vec![
            Operation::Remove(Key::Tab(Id(5))),
            Operation::Put(Record::Receipt(Receipt {
                instance: Id(6),
                request: Id(7),
                generation: 9,
            })),
        ]
    }

    /// The documented bytes of a block with one removal, and the check value
    /// that every implementation of this CRC gives.
    #[test]
    fn a_block_has_the_documented_bytes() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let block = encode(9, &operations()[..1]).unwrap();
        let mut expected = b"EDEB".to_vec();
        expected.extend(34u32.to_le_bytes());
        expected.extend(crc32(&expected).to_le_bytes());
        expected.extend(9u64.to_le_bytes());
        expected.extend(1u32.to_le_bytes());
        expected.extend([2, 2]);
        expected.extend(5u128.to_le_bytes());
        expected.extend(crc32(&expected).to_le_bytes());
        assert_eq!(block, expected);
    }

    #[test]
    fn blocks_and_headers_round_trip() {
        let block = encode(9, &operations()).unwrap();
        assert_eq!(block_bytes(block.first_chunk().unwrap()), Some(block.len()));
        assert!(is_intact(&block));
        assert_eq!(decode(&block).unwrap(), (9, operations()));
        assert_eq!(read_header(&header(3, 4, 500)), Some((3, 4, 500)));
    }

    /// Every changed byte of a header or a block is noticed.
    #[test]
    fn changed_bytes_are_noticed() {
        let good = header(3, 4, 500);
        for at in 0..good.len() {
            let mut changed = good;
            changed[at] ^= 0x10;
            assert_eq!(read_header(&changed), None, "{at}");
        }
        let good = encode(9, &operations()).unwrap();
        for at in 0..good.len() {
            let mut changed = good.clone();
            changed[at] ^= 0x10;
            assert!(!holds_a_block(&changed), "{at}");
        }
        let mut behind = vec![0; 100];
        behind.extend(good);
        assert!(holds_a_block(&behind));
    }

    /// What an intact block says is still checked: no operations, one that
    /// this version does not know, or bytes after the last.
    #[test]
    fn a_block_that_says_nothing_known_is_refused() {
        let refused = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut block = encode(9, &operations()[..1]).unwrap();
            block.truncate(block.len() - 4);
            change(&mut block);
            block.extend(crc32(&block).to_le_bytes());
            decode(&block).unwrap_err().to_string()
        };
        let damaged = "Recovery catalog is damaged or truncated; existing data retained";
        assert_eq!(refused(&|block| block[20] = 0), damaged);
        assert_eq!(refused(&|block| block[20] = 2), damaged);
        assert_eq!(refused(&|block| block[24] = 3), damaged);
        assert_eq!(refused(&|block| block[25] = 5), damaged);
        assert_eq!(refused(&|block| block.push(0)), damaged);
        let unknown = |block: &mut Vec<u8>| {
            block.truncate(24);
            block.push(1);
            block.extend(1u32.to_le_bytes());
            block.push(99);
        };
        assert_eq!(refused(&unknown), "Unknown session record kind");
    }
}
