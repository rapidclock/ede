//! Polling pathname followers. Published text is never read from a mutable log.

use crate::document::{Error, FileVersion, open_regular};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(250);
/// How much of what was read is compared with the file again.
const WITNESS: usize = 4096;

/// Why text that comes next does not continue the text before it.
pub(super) const TRUNCATED: &str = "File truncated or rewritten";
pub(super) const ROTATED: &str = "File rotated";
pub(super) const GAP: &str = "Rotation with a gap in the old file";

/// What a follower has for the reader. The text is a warning.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum Read {
    Bytes(usize, Option<String>),
    Idle(Option<String>),
    /// The file is on a server that ede is not connected to. The text says so.
    Away(String),
    Seam(&'static str),
}

/// The warning when the followed path can not be opened, or leads to nothing.
pub(super) fn unavailable(error: &dyn std::fmt::Display) -> String {
    format!("Follow path unavailable: {error}")
}

/// The last bytes that were read, which tell whether a file is still the same.
#[derive(Default)]
pub(super) struct Witness(Vec<u8>);

impl Witness {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// These bytes were read next.
    pub(super) fn add(&mut self, bytes: &[u8]) {
        if bytes.len() >= WITNESS {
            self.0.clear();
            self.0.extend_from_slice(&bytes[bytes.len() - WITNESS..]);
        } else {
            let remove = (self.0.len() + bytes.len()).saturating_sub(WITNESS);
            self.0.drain(..remove);
            self.0.extend_from_slice(bytes);
        }
    }

    /// A file is read from its start.
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

struct Generation {
    file: File,
    resolved: PathBuf,
    version: FileVersion,
    offset: u64,
    witness: Witness,
}

impl Generation {
    fn open(path: &Path) -> Result<Self, Error> {
        let (file, version) = open_regular(path)?;
        let resolved = fs::canonicalize(path)?;
        if !FileVersion::of(&fs::metadata(&resolved)?).same_object(&version) {
            return Err(Error::SourceChanged);
        }
        Ok(Self {
            file,
            resolved,
            version,
            offset: 0,
            witness: Witness::default(),
        })
    }

    fn changed_at_cursor(&self, observed: &FileVersion) -> Result<bool, Error> {
        if observed.len < self.offset || observed.len < self.version.len {
            return Ok(true);
        }
        let witness = self.witness.bytes();
        if witness.is_empty() || !observed.content_changed(&self.version) {
            return Ok(false);
        }
        let mut bytes = [0; WITNESS];
        let count = witness.len();
        match self
            .file
            .read_exact_at(&mut bytes[..count], self.offset - count as u64)
        {
            Ok(()) => Ok(bytes[..count] != *witness),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    fn rewind(&mut self, version: FileVersion) {
        self.offset = 0;
        self.witness.clear();
        self.version = version;
    }

    fn advance(&mut self, bytes: &[u8], version: FileVersion) {
        self.offset += bytes.len() as u64;
        self.witness.add(bytes);
        self.version = version;
    }
}

pub(super) struct Follower {
    path: PathBuf,
    current: Generation,
    replacement: Option<(Generation, u64)>,
    next_check: Instant,
    warning: Option<String>,
}

impl Follower {
    pub fn resolved(&self) -> &Path {
        &self.current.resolved
    }
    pub fn open(path: PathBuf) -> Result<Self, Error> {
        Ok(Self {
            current: Generation::open(&path)?,
            path,
            replacement: None,
            next_check: Instant::now() + INTERVAL,
            warning: None,
        })
    }

    /// Check the path on a fixed cadence even if the old descriptor still has readable data.
    fn observe(&mut self, observed: &FileVersion) {
        if self.replacement.is_some() || Instant::now() < self.next_check {
            return;
        }
        self.next_check = Instant::now() + INTERVAL;
        let checked = (|| {
            let named = fs::metadata(&self.path)?;
            if !FileVersion::of(&named).same_object(observed) {
                let replacement = Generation::open(&self.path)?;
                if !replacement.version.same_object(observed) {
                    let cutoff = self.current.file.metadata()?.len();
                    self.replacement = Some((replacement, cutoff));
                }
            }
            Ok::<_, Error>(())
        })();
        self.warning = checked.err().map(|error| unavailable(&error));
    }

    fn restart(&mut self, version: FileVersion) -> Read {
        if self.replacement.is_some() {
            self.switch(GAP)
        } else {
            self.current.rewind(version);
            Read::Seam(TRUNCATED)
        }
    }

    fn switch(&mut self, reason: &'static str) -> Read {
        let (next, _) = self.replacement.take().expect("open replacement");
        self.current = next;
        self.next_check = Instant::now();
        Read::Seam(reason)
    }

    /// Observe the witness around bounded positional reads, discarding superseded data.
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<Read, Error> {
        let before = FileVersion::of(&self.current.file.metadata()?);
        self.observe(&before);
        if self.current.changed_at_cursor(&before)? {
            return Ok(self.restart(before));
        }
        self.current.version = before.clone();
        let mut end = before.len;
        if let Some((_, cutoff)) = &self.replacement {
            if self.current.offset >= *cutoff {
                return Ok(self.switch(ROTATED));
            }
            end = end.min(*cutoff);
        }
        let count = (end - self.current.offset).min(buffer.len() as u64) as usize;
        if count == 0 {
            return Ok(Read::Idle(self.warning.clone()));
        }
        let read = loop {
            match self
                .current
                .file
                .read_at(&mut buffer[..count], self.current.offset)
            {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                read => break read?,
            }
        };
        let after = FileVersion::of(&self.current.file.metadata()?);
        if after.len < self.current.offset + read as u64
            || self.current.changed_at_cursor(&after)?
        {
            return Ok(self.restart(after));
        }
        if read == 0 {
            return Ok(Read::Idle(self.warning.clone()));
        }
        self.current.advance(&buffer[..read], after);
        Ok(Read::Bytes(read, self.warning.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    fn next(follower: &mut Follower) -> (Vec<u8>, Option<&'static str>) {
        let mut buffer = [0; 64];
        match follower.read(&mut buffer).unwrap() {
            Read::Bytes(count, _) => (buffer[..count].to_vec(), None),
            Read::Idle(_) | Read::Away(_) => (Vec::new(), None),
            Read::Seam(reason) => (Vec::new(), Some(reason)),
        }
    }

    /// copytruncate and an in-place rewrite of equal length both restart at a seam.
    #[test]
    fn truncation_and_same_length_rewrite_restart_with_a_seam() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("app.log");
        fs::write(&path, b"first line\n").unwrap();
        let mut follower = Follower::open(path.clone()).unwrap();
        assert_eq!(next(&mut follower).0, b"first line\n");
        fs::write(&path, b"new\n").unwrap();
        assert_eq!(next(&mut follower).1, Some("File truncated or rewritten"));
        assert_eq!(next(&mut follower).0, b"new\n");
        let file = File::options().write(true).open(&path).unwrap();
        file.write_all_at(b"NEW\n", 0).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(next(&mut follower).1, Some("File truncated or rewritten"));
        assert_eq!(next(&mut follower).0, b"NEW\n");
        assert_eq!(next(&mut follower), (Vec::new(), None));
    }
}
