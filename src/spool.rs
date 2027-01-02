//! Private disk-backed clipboard/paste bytes with bounded streaming readers.
use crate::document::{Newline, headroom};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::FileExt,
    path::Path,
};

/// Free space that a spool leaves beside itself: as much again as it has, between these
/// two. An append that would leave less fails.
const LEAST: u64 = 8 << 20;
const RESERVE: u64 = 512 << 20;

/// The error that such an append reports.
pub(crate) const INSUFFICIENT_SPACE: &str = "Insufficient temporary disk space";

/// Bytes available to unprivileged writers on `file`'s file system.
///
/// Tests on this thread can replace the answer with
/// [`tests::with_available`].
fn available(file: &File) -> io::Result<u128> {
    #[cfg(test)]
    if let Some(bytes) = tests::AVAILABLE.with(std::cell::Cell::get) {
        return Ok(bytes);
    }
    let space = nix::sys::statvfs::fstatvfs(file)?;
    Ok((space.blocks_available() as u128) * (space.fragment_size() as u128))
}

/// Immutable paste/clipboard after staging; dropping the last owner removes its file.
#[derive(Debug)]
pub(crate) struct Spool {
    file: File,
    pub len: u64,
}
impl Spool {
    /// Create a private file without a name in `folder`, the Instance's
    /// folder for working files. No system clipboard access is implied.
    pub fn new(folder: &Path) -> io::Result<Self> {
        Ok(Self {
            file: tempfile::tempfile_in(folder)?,
            len: 0,
        })
    }
    /// Append a bounded chunk after checking available disk space and the reserve.
    ///
    /// The chunk is refused, and nothing is written, when it would leave
    /// too little free on the spool's file system.
    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let len = self
            .len
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("Paste length overflow"))?;
        let headroom = headroom(len, LEAST, RESERVE);
        if available(&self.file)? < u128::from(headroom) + bytes.len() as u128 {
            return Err(io::Error::other(INSUFFICIENT_SPACE));
        }
        self.file.write_all(bytes)?;
        self.len = len;
        Ok(())
    }
    /// Read without changing another user's file position (clipboard reads may overlap).
    pub fn reader(&self) -> impl Read + '_ {
        Reader {
            spool: self,
            offset: 0,
        }
    }

    /// Stream pasted text with its LF, CRLF and bare CR converted to the destination ending.
    pub fn paste_reader(&self, newline: Newline) -> impl Read + '_ {
        PasteReader {
            input: BufReader::new(self.reader()),
            newline,
            pending: b"",
        }
    }

    /// Feed one native helper from the immutable staging file.
    /// Other users of the spool use positional reads and keep their own cursors.
    pub fn input_file(&self) -> io::Result<File> {
        let mut file = self.file.try_clone()?;
        file.rewind()?;
        Ok(file)
    }
}
/// Independent forward-only file cursor; resident memory does not scale with the payload.
struct Reader<'a> {
    spool: &'a Spool,
    offset: u64,
}
impl Read for Reader<'_> {
    /// Use positional reads so an Arc-shared clipboard stays immutable.
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.spool.file.read_at(output, self.offset)?;
        self.offset += count as u64;
        Ok(count)
    }
}

/// Normalize line endings without changing the immutable clipboard spool.
struct PasteReader<R> {
    input: R,
    newline: Newline,
    pending: &'static [u8],
}

impl<R: BufRead> Read for PasteReader<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < output.len() {
            if !self.pending.is_empty() {
                written += self.pending.read(&mut output[written..])?;
                continue;
            }
            let input = self.input.fill_buf()?;
            if input.is_empty() {
                break;
            }
            let count = input.len().min(output.len() - written);
            let plain = memchr::memchr2(b'\r', b'\n', &input[..count]).unwrap_or(count);
            let ending = input.get(plain).copied();
            output[written..written + plain].copy_from_slice(&input[..plain]);
            written += plain;
            self.input.consume(plain);
            if plain < count {
                self.input.consume(1);
                if ending == Some(b'\r') && self.input.fill_buf()?.first() == Some(&b'\n') {
                    self.input.consume(1);
                }
                self.pending = self.newline.as_str().as_bytes();
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// Free space reported to spools appended on this thread, if set.
        pub(super) static AVAILABLE: Cell<Option<u128>> = const { Cell::new(None) };
    }

    impl Spool {
        /// A spool for a test, in the system's temporary folder.
        pub(crate) fn temporary() -> Self {
            Self::new(&std::env::temp_dir()).unwrap()
        }
    }

    /// Run `f` with spools on this thread seeing `bytes` of free space.
    pub(crate) fn with_available<T>(bytes: u128, f: impl FnOnce() -> T) -> T {
        /// Clears the override even if `f` panics.
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                AVAILABLE.with(|available| available.set(None));
            }
        }
        AVAILABLE.with(|available| available.set(Some(bytes)));
        let _reset = Reset;
        f()
    }

    /// F14: an append succeeds while it leaves as much free as the spool has then,
    /// between 8 and 512 MiB, and fails, writing nothing, once it would leave less.
    /// (The override is a fixed answer: it does not shrink as the spool grows.)
    #[test]
    fn append_keeps_the_disk_reserve() {
        let available = |spare: u64| u128::from(spare);
        let mut spool = Spool::temporary();
        with_available(available(LEAST + 4), || {
            spool.append(b"abcd").unwrap();
            let error = spool.append(b"abcde").unwrap_err();
            assert_eq!(error.to_string(), INSUFFICIENT_SPACE);
        });
        with_available(available(LEAST - 1), || {
            assert!(spool.append(b"").is_err(), "already inside the reserve");
        });
        for (len, spare) in [(100 << 20, (100 << 20) + 1), (5 << 30, RESERVE)] {
            let mut spool = Spool::temporary();
            spool.len = len;
            with_available(available(spare), || {
                assert!(spool.append(b"a").is_err(), "{len} bytes before");
            });
            with_available(available(spare + 1), || spool.append(b"a").unwrap());
        }
        assert_eq!(spool.len, 4);
        let mut text = String::new();
        spool.reader().read_to_string(&mut text).unwrap();
        assert_eq!(text, "abcd", "a refused chunk writes nothing");
        // Without the override the real file system answers.
        assert_eq!(AVAILABLE.with(Cell::get), None);
    }

    /// Both staged input and transaction output can split a line ending.
    #[test]
    fn paste_normalizes_split_line_endings() {
        let payload = "\r\r\n界\n\rX\r";
        for (newline, expected) in [
            (Newline::Lf, "\n\n界\n\nX\n"),
            (Newline::CrLf, "\r\n\r\n界\r\n\r\nX\r\n"),
        ] {
            let mut reader = PasteReader {
                input: BufReader::with_capacity(1, payload.as_bytes()),
                newline,
                pending: b"",
            };
            let mut actual = Vec::new();
            let mut byte = [0];
            while reader.read(&mut byte).unwrap() != 0 {
                actual.push(byte[0]);
            }
            assert_eq!(actual, expected.as_bytes());
        }
    }
}
