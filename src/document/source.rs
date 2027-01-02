//! Private immutable-prefix text arenas, block indexes and independent read handles.
use super::{
    Cancellation, Error, FaultInjector, IoPoint, Newline, OpenOptions, SourceId, StorageLimits,
    cache::Key,
    folder::{Doubt, Folder},
    history::State,
    index::LineIndex,
    platform,
    resources::{Permit, Resources},
    tree::Tree,
    types::identity,
};
use std::{
    fs::{File, OpenOptions as FsOpenOptions},
    os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{Arc, Weak},
};

/// The name of a document's text in its own folder.
///
/// Every file that a document holds open has its name there for as long as the
/// document lives, so that all of them can be closed and opened again (see
/// [`super::sleep`]). A generation that replaces another one has a folder of
/// its own with the same names.
pub(super) const TEXT: &str = "text";
/// The name of the line index beside [`TEXT`].
pub(super) const LINES: &str = "lines";
/// The name of the tree beside [`TEXT`].
pub(super) const TREE: &str = "tree";
/// The name of the undo history beside [`TEXT`].
pub(super) const HISTORY: &str = "history";

/// Immutable-prefix text arena and block index. Only unpublished suffix bytes are mutable.
pub(super) struct Source {
    pub file: File,
    pub(super) index: LineIndex,
    pub(super) length: u64,
    /// How much of `file` the disk may not have yet.
    pub(super) dirty_bytes: u64,
    pub generation: SourceId,
    pub limits: StorageLimits,
    pub resources: Arc<Resources>,
    pub faults: Option<Arc<dyn FaultInjector>>,
    pub(super) uncached: bool,
    /// What the disk said about these files.
    pub(super) doubt: Doubt,
}
impl Source {
    /// Whether `bytes`, which were read from this page of the text, are what was
    /// written there, as far as that can be told when the disk may have lost some of
    /// it: the lines were counted before the disk was asked.
    pub(super) fn check_lines(&self, page: u64, bytes: &[u8]) -> Result<(), Error> {
        if !self.doubt.is_there() {
            return Ok(());
        }
        let after = if bytes.len() == self.limits.text_page_bytes {
            self.index.prefix(page + 1, self.length)?
        } else {
            self.index.total()
        };
        let lines = memchr::memchr_iter(b'\n', bytes).count() as u64;
        match self.index.prefix(page, self.length)?.checked_add(lines) {
            Some(lines) if lines == after => Ok(()),
            _ => Err(Error::CorruptStorage),
        }
    }
    /// New source; all file handles remain open for the lifetime of its generation.
    pub(super) fn new(
        file: File,
        index: File,
        options: &OpenOptions,
        resources: Arc<Resources>,
    ) -> Result<Self, Error> {
        Ok(Self {
            file,
            index: LineIndex::new(index, options.limits.text_page_bytes)?,
            length: 0,
            dirty_bytes: 0,
            generation: SourceId(identity()?),
            limits: options.limits.clone(),
            resources,
            faults: options.faults.clone(),
            uncached: false,
            doubt: Doubt::default(),
        })
    }
    /// Duplicate immutable-prefix handles without retaining the document mutation lock.
    pub(super) fn reader(&self) -> Result<Self, Error> {
        Ok(Self {
            file: self.file.try_clone()?,
            index: self.index.reader()?,
            length: self.length,
            dirty_bytes: 0,
            generation: self.generation,
            limits: self.limits.clone(),
            resources: self.resources.clone(),
            faults: self.faults.clone(),
            uncached: self.uncached,
            doubt: self.doubt.clone(),
        })
    }
    /// What is needed besides the two files to have this source again.
    pub(super) fn closed(&self) -> ClosedSource {
        ClosedSource {
            length: self.length,
            lines: self.index.total(),
            generation: self.generation,
            uncached: self.uncached,
        }
    }
    /// The text and the line index, which [`ClosedSource::open`] takes again.
    pub(super) fn files(&self) -> (&File, &File) {
        (&self.file, self.index.file())
    }
    /// Whether [`TEXT`] and [`LINES`] in `folder` are the files of this source.
    pub(super) fn is_named_in(&self, folder: &Path) -> bool {
        let (text, lines) = self.files();
        platform::is_named(&folder.join(TEXT), text)
            && platform::is_named(&folder.join(LINES), lines)
    }
    /// Current immutable prefix length, including a possible raw BOM.
    pub fn len(&self) -> u64 {
        self.length
    }
    /// Visit an injectable filesystem boundary.
    pub fn check(&self, point: IoPoint) -> Result<(), Error> {
        if let Some(faults) = &self.faults {
            faults.check(point)?;
        }
        Ok(())
    }
    /// Check that the disk has room for `bytes` and leaves enough free.
    pub fn reserve(&self, bytes: u64) -> Result<(), Error> {
        self.reserve_after(0, bytes)
    }
    /// The same for work that has written `before` already, in small steps.
    pub fn reserve_after(&self, before: u64, bytes: u64) -> Result<(), Error> {
        let most = self.limits.disk_reserve_bytes;
        let reserve = || platform::reserve(&self.file, before, bytes, most);
        #[cfg(test)]
        if self.check(IoPoint::Reserve).is_err() {
            return platform::free_space_override::with(|_| Some(0), reserve);
        }
        reserve()
    }
    /// Append immutable bytes, or only index bytes already copied by a filesystem clone.
    pub(super) fn append(&mut self, bytes: &[u8], cloned: bool) -> Result<(), Error> {
        self.check(IoPoint::Write)?;
        if !cloned {
            self.file.write_all_at(bytes, self.length)?;
        }
        self.index.append(self.length, bytes)?;
        self.length = self
            .length
            .checked_add(bytes.len() as u64)
            .ok_or(Error::ResourceLimit("source offset overflow"))?;
        if !cloned {
            self.dirty_bytes += bytes.len() as u64;
            if self.dirty_bytes >= platform::UNSYNCED_BYTES {
                self.sync()?;
            }
        }
        Ok(())
    }
    /// Wait for the disk.
    pub(super) fn sync(&mut self) -> Result<(), Error> {
        let synced = self.check(IoPoint::Sync);
        let synced = synced.and_then(|()| Ok(self.file.sync_data()?));
        self.doubt.note(synced)?;
        self.dirty_bytes = 0;
        Ok(())
    }
    /// Forget the pages of this source that are in the shared cache.
    pub(super) fn discard_cached(&self) -> Result<(), Error> {
        self.resources
            .text
            .lock()
            .map_err(|_| Error::CorruptStorage)?
            .discard_generation(self.generation.0);
        Ok(())
    }
    /// Discard an unpublished failed suffix without modifying previously referenced bytes.
    pub(super) fn rollback(&mut self, length: u64, lines: u64) -> Result<(), Error> {
        self.discard_cached()?;
        self.file.set_len(length)?;
        self.index.rollback(length, lines)?;
        self.length = length;
        self.dirty_bytes = 0;
        Ok(())
    }
    /// Read a physical range using a shared cache; incomplete append pages are never cached.
    pub fn read(&self, mut offset: u64, mut out: &mut [u8]) -> Result<(), Error> {
        if self.uncached {
            self.check(IoPoint::Read)?;
            if offset
                .checked_add(out.len() as u64)
                .is_none_or(|end| end > self.length)
            {
                return Err(Error::CorruptStorage);
            }
            self.file.read_exact_at(out, offset)?;
            return Ok(());
        }
        if offset
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.length)
        {
            return Err(Error::CorruptStorage);
        }
        self.check(IoPoint::Read)?;
        let page = self.limits.text_page_bytes;
        while !out.is_empty() {
            let page_id = offset / page as u64;
            let within = (offset % page as u64) as usize;
            let count = out.len().min(page - within);
            let (target, remaining) = out.split_at_mut(count);
            let key = Key(self.generation.0, 0, page_id);
            let mut cache = self
                .resources
                .text
                .lock()
                .map_err(|_| Error::CorruptStorage)?;
            if !cache.get(key, within, target) {
                if (page_id + 1) * page as u64 <= self.length {
                    let mut bytes = vec![0; page];
                    self.file.read_exact_at(&mut bytes, page_id * page as u64)?;
                    target.copy_from_slice(&bytes[within..within + count]);
                    cache.insert(key, bytes);
                } else {
                    self.file.read_exact_at(target, offset)?;
                }
            }
            offset += count as u64;
            out = remaining;
        }
        Ok(())
    }
    /// LF prefix before one physical byte position; scans at most one text page.
    fn prefix(&self, offset: u64) -> Result<u64, Error> {
        if offset > self.length {
            return Err(Error::CorruptStorage);
        }
        let page = self.limits.text_page_bytes as u64;
        let count = (offset % page) as usize;
        let mut bytes = vec![0; count];
        self.read(offset - count as u64, &mut bytes)?;
        self.index
            .prefix(offset / page, self.length)?
            .checked_add(memchr::memchr_iter(b'\n', &bytes).count() as u64)
            .ok_or(Error::CorruptStorage)
    }
    /// Exact range LF count, independent of a per-line object array.
    pub fn lines(&self, offset: u64, length: u64) -> Result<u64, Error> {
        let end = offset.checked_add(length).ok_or(Error::CorruptStorage)?;
        self.prefix(end)?
            .checked_sub(self.prefix(offset)?)
            .ok_or(Error::CorruptStorage)
    }
    /// Locate one LF via disk prefix binary search plus a bounded block scan.
    pub fn after_lf(
        &self,
        start: u64,
        length: u64,
        lf: u64,
        cancel: &Cancellation,
    ) -> Result<u64, Error> {
        let target = self
            .prefix(start)?
            .checked_add(lf)
            .ok_or(Error::CorruptStorage)?;
        let page = self.limits.text_page_bytes as u64;
        let end = start.checked_add(length).ok_or(Error::CorruptStorage)?;
        let mut low = start / page;
        let mut high = end / page;
        while low < high {
            cancel.check()?;
            let middle = low + (high - low).div_ceil(2);
            if self.index.prefix(middle, self.length)? <= target {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        let block = low * page;
        let count = (end - block).min(page) as usize;
        let mut bytes = vec![0; count];
        self.read(block, &mut bytes)?;
        let ordinal = target - self.index.prefix(low, self.length)?;
        let offset = memchr::memchr_iter(b'\n', &bytes)
            .nth(usize::try_from(ordinal).map_err(|_| Error::CorruptStorage)?)
            .ok_or(Error::CorruptStorage)?;
        Ok(block + offset as u64 + 1 - start)
    }
}

/// A [`Source`] whose files are closed. What all documents of a service share,
/// such as the limits, is not in it.
#[derive(Clone, Copy)]
pub(super) struct ClosedSource {
    pub(super) length: u64,
    pub(super) lines: u64,
    pub(super) generation: SourceId,
    uncached: bool,
}
impl ClosedSource {
    /// The shortest that the text and the line index can be.
    pub(super) fn lengths(&self, limits: &StorageLimits) -> (u64, u64) {
        (
            self.length,
            super::index::disk_bytes(self.length, limits.text_page_bytes as u64),
        )
    }
    /// The source again, with its files opened by name.
    pub(super) fn open(
        &self,
        text: File,
        lines: File,
        options: &OpenOptions,
        resources: Arc<Resources>,
    ) -> Source {
        Source {
            file: text,
            index: LineIndex::open(lines, options.limits.text_page_bytes, self.lines),
            length: self.length,
            dirty_bytes: 0,
            generation: self.generation,
            limits: options.limits.clone(),
            resources,
            faults: options.faults.clone(),
            uncached: self.uncached,
            doubt: Doubt::default(),
        }
    }
}

/// What every open generation of working files reserves of the buffer pool.
pub(super) const GENERATION_CHARGE: usize = 32 << 10;

/// A generation of private working files. Dropping the last reference gives up
/// its folder, which goes unless somebody else needs it.
pub(super) struct StoreData {
    pub(super) _permit: Permit,
    pub source: Source,
    pub tree: Tree,
    pub directory: Arc<Folder>,
    pub original_longest: u64,
    pub cloned: bool,
    pub(super) captured: Option<super::live::Payload>,
}
/// Where the text of a new generation comes from.
pub(super) enum Original {
    /// A file that stays as it is. It is cloned when the file system can.
    Copy(File),
    /// A file in the same folder for working files, which becomes the text, and
    /// how much of it the disk may not have yet.
    Take(tempfile::NamedTempFile, u64),
}
impl Original {
    pub(super) fn file(&self) -> &File {
        match self {
            Self::Copy(file) => file,
            Self::Take(file, _) => file.as_file(),
        }
    }
}
/// Last-reference disposal transfers the complete generation to its bounded worker.
pub(super) struct Store {
    data: Option<StoreData>,
    cleanup: Arc<super::cleanup::Cleanup>,
}
impl std::ops::Deref for Store {
    type Target = StoreData;
    fn deref(&self) -> &StoreData {
        self.data.as_ref().expect("live generation")
    }
}
impl std::ops::DerefMut for Store {
    fn deref_mut(&mut self) -> &mut StoreData {
        self.data.as_mut().expect("live generation")
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        if let Some(data) = self.data.take() {
            self.cleanup.retire(data);
        }
    }
}
impl Store {
    /// A generation of its parts, with the reservation that every one holds.
    pub(super) fn new(data: StoreData) -> Self {
        Self {
            cleanup: data.source.resources.cleanup.clone(),
            data: Some(data),
        }
    }
    /// The parts, for the caller to dispose of.
    pub(super) fn into_data(mut self) -> StoreData {
        self.data.take().expect("live generation")
    }
    /// Borrow disjoint tree/source fields through the retirement wrapper.
    pub(super) fn initial(
        &mut self,
        piece: super::tree::Entry,
    ) -> Result<super::tree::Root, Error> {
        let data = self.data.as_mut().expect("live generation");
        data.tree.initial(piece, &data.source)
    }
    /// Apply one tree replacement without borrowing the wrapper twice.
    pub(super) fn replace_root(
        &mut self,
        root: super::tree::Root,
        start: u64,
        end: u64,
        piece: Option<super::tree::Entry>,
        cancel: &Cancellation,
    ) -> Result<super::tree::Root, Error> {
        let data = self.data.as_mut().expect("live generation");
        data.tree
            .replace(root, start, end, piece, &data.source, cancel)
    }
    /// Fork captured immutable prefixes into a private generation; no live-store lock spans I/O.
    pub(super) fn fork(
        reader: &Reader,
        options: &OpenOptions,
        cancel: &Cancellation,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<Self, Error> {
        let resources = reader.source.resources.clone();
        let _permit = resources
            .buffers
            .acquire(options.limits.text_page_bytes * 2)?;
        // A clone has what the disk has. Of doubtful files that is not all.
        let is_doubtful = reader.source.doubt.is_there();
        let original = match is_doubtful {
            true => None,
            false => Some(Original::Copy(reader.source.file.try_clone()?)),
        };
        let (mut fresh, cloned) = Self::empty(options, resources, original)?;
        fresh.source.uncached = true;
        fresh
            .source
            .reserve(if cloned { 0 } else { reader.source.length })?;
        if cloned {
            fresh.source.file.set_len(reader.source.length)?;
        }
        let mut bytes = vec![0; options.limits.text_page_bytes];
        let mut offset = 0;
        while offset < reader.source.length {
            cancel.check()?;
            let count = (reader.source.length - offset).min(bytes.len() as u64) as usize;
            reader.source.read(offset, &mut bytes[..count])?;
            let block = offset / options.limits.text_page_bytes as u64;
            reader.source.check_lines(block, &bytes[..count])?;
            fresh.source.append(&bytes[..count], cloned)?;
            offset += count as u64;
            progress(offset, reader.source.length);
        }
        fresh.tree = reader.tree.fork_to(
            replacement_file(&fresh.directory.path().join(TREE))?,
            &fresh.source,
            cancel,
        )?;
        Ok(fresh)
    }
    /// End the work of a worker on these files.
    ///
    /// It has waited for the disk each time that a file had
    /// [`platform::UNSYNCED_BYTES`], so that a little is left. A Replace All in
    /// many tabs leaves that in the files of each. The one with which all of it
    /// comes to [`platform::LEFT_BYTES`] waits here until the disk has it.
    ///
    /// After an error nothing of these files can be used. One of the files of
    /// another document changes nothing here, and its folder remembers it.
    pub(super) fn leave(&mut self, cancel: &Cancellation) -> Result<(), Error> {
        let bytes = self.source.dirty_bytes + self.tree.unsynced();
        if !cfg!(target_os = "linux") || bytes == 0 {
            return Ok(());
        }
        let resources = self.source.resources.clone();
        let lock = || resources.left.lock().map_err(|_| Error::CorruptStorage);
        let mut others = {
            let mut left = lock()?;
            let is_much = |left: &[(Weak<Folder>, u64)]| {
                bytes + left.iter().map(|(_, bytes)| bytes).sum::<u64>() >= platform::LEFT_BYTES
            };
            if is_much(&left) {
                // Files that are gone need no disk any more.
                left.retain(|(folder, _)| folder.strong_count() != 0);
            }
            if !is_much(&left) {
                left.push((Arc::downgrade(&self.directory), bytes));
                return Ok(());
            }
            // Whoever else ends now does not wait for this one.
            std::mem::take(&mut *left)
        };
        let done = self.sync_with(&mut others, cancel);
        if done.is_err() {
            lock()?.append(&mut others);
        }
        done
    }
    /// Wait until the disk has these files and those in the folders `others`,
    /// which loses the ones that are done.
    fn sync_with(
        &mut self,
        others: &mut Vec<(Weak<Folder>, u64)>,
        cancel: &Cancellation,
    ) -> Result<(), Error> {
        let data = self.data.as_mut().expect("live generation");
        data.source.sync()?;
        data.tree.sync(&data.source)?;
        while let Some((folder, _)) = others.last() {
            if let Some(folder) = folder.upgrade() {
                for name in [TEXT, TREE] {
                    cancel.check()?;
                    let file = File::open(folder.path().join(name));
                    let _ = file.and_then(|file| folder.doubt().note(file.sync_data()));
                }
            }
            others.pop();
        }
        Ok(())
    }
    /// Create owner-scoped working files (directory 0700, files 0600).
    ///
    /// Also tells whether the text is there already.
    pub(super) fn empty(
        options: &OpenOptions,
        resources: Arc<Resources>,
        original: Option<Original>,
    ) -> Result<(Self, bool), Error> {
        // Private from the start: a folder that is made private a moment later
        // can be opened by others in between.
        let mut folder = tempfile::Builder::new();
        folder
            .prefix(super::left::FOLDER)
            .permissions(PermissionsExt::from_mode(0o700));
        let directory = match &options.working_directory {
            Some(parent) => folder.tempdir_in(parent)?,
            None => folder.tempdir()?,
        };
        platform::secure_directory(directory.path())?;
        let path = directory.path().join(TEXT);
        let mut unsynced = 0;
        let cloned = match original {
            Some(Original::Take(file, left)) => {
                unsynced = left;
                Some(file.persist_noclobber(&path).map_err(|error| error.error)?)
            }
            Some(Original::Copy(file)) if !options.force_copy => {
                platform::clone_file(&file, &path)?
            }
            _ => None,
        };
        let is_clone = cloned.is_some();
        let file = match cloned {
            Some(file) => file,
            None => private_file(&path)?,
        };
        let mut source = Source::new(
            file,
            private_file(&directory.path().join(LINES))?,
            options,
            resources.clone(),
        )?;
        source.dirty_bytes = unsynced;
        let directory = Arc::new(Folder::new(directory));
        source.doubt = directory.doubt().clone();
        let tree = Tree::new(
            private_file(&directory.path().join(TREE))?,
            options.limits.node_page_bytes,
            source.generation.0,
            resources.nodes.clone(),
        );
        Ok((
            Self::new(StoreData {
                _permit: resources.buffers.acquire(GENERATION_CHARGE)?,
                source,
                tree,
                directory,
                original_longest: 0,
                cloned: is_clone,
                captured: None,
            }),
            is_clone,
        ))
    }
    /// Whether somebody besides the document needs these files where they are.
    pub(super) fn is_held(&self) -> bool {
        Arc::strong_count(&self.directory) > 1
    }
    /// Capture immutable source/index/tree prefixes for lock-independent reads.
    pub(super) fn reader(&self) -> Result<Reader, Error> {
        Ok(Reader {
            source: self.source.reader()?,
            tree: self.tree.reader()?,
        })
    }
    /// Read a logical range through immutable pieces without materializing a line.
    pub fn read(&self, state: State, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        read_text(&self.source, &self.tree, state, offset, out)
    }
    /// Validate a scalar endpoint, optionally requiring CRLF edit atomicity.
    pub(super) fn boundary(&self, state: State, offset: u64, editing: bool) -> Result<(), Error> {
        boundary(&self.source, &self.tree, state, offset, editing)
    }
}
/// Independent immutable-prefix read handles; the snapshot also pins its owner directory.
pub(super) struct Reader {
    pub source: Source,
    pub tree: Tree,
}
impl Reader {
    /// Read a logical range through immutable pieces without materializing a line.
    pub fn read(&self, state: State, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        read_text(&self.source, &self.tree, state, offset, out)
    }
    /// Validate a scalar endpoint, optionally requiring CRLF edit atomicity.
    pub(super) fn boundary(&self, state: State, offset: u64, editing: bool) -> Result<(), Error> {
        boundary(&self.source, &self.tree, state, offset, editing)
    }
}

/// Create a private read/write session file; no accidental reuse of stale paths.
pub(super) fn private_file(path: &Path) -> Result<File, Error> {
    let file = FsOpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(file)
}

/// Like [`private_file`], in the place of a file with that name. The name goes
/// to the new file, and who holds the old one open keeps it.
pub(super) fn replacement_file(path: &Path) -> Result<File, Error> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => private_file(path),
    }
}

/// Traverse logical pieces into an already bounded caller buffer.
fn read_text(
    source: &Source,
    tree: &Tree,
    state: State,
    offset: u64,
    out: &mut [u8],
) -> Result<(), Error> {
    if offset
        .checked_add(out.len() as u64)
        .is_none_or(|end| end > state.root.entry.bytes)
    {
        return Err(Error::InvalidRange);
    }
    if out.is_empty() {
        return Ok(());
    }
    // One in-order walk serves the whole range, however many pieces it spans.
    let mut filled = 0;
    tree.walk(state.root, offset, &mut |piece, within| {
        let count = (piece.bytes - within).min((out.len() - filled) as u64) as usize;
        source.read(piece.id + within, &mut out[filled..filled + count])?;
        filled += count;
        Ok(filled < out.len())
    })?;
    // The length check above promised these bytes: a tree that ran out
    // before supplying them does not match its own root.
    if filled != out.len() {
        return Err(Error::CorruptStorage);
    }
    Ok(())
}

/// Find the first LF or CRLF in the logical text using the existing line index.
pub(super) fn first_line_ending(
    source: &Source,
    tree: &Tree,
    state: State,
    cancel: &Cancellation,
) -> Result<Option<Newline>, Error> {
    if state.root.entry.lines == 0 {
        return Ok(None);
    }
    let limits = &source.limits;
    let _buffers = source
        .resources
        .buffers
        .acquire(limits.text_page_bytes.max(limits.node_page_bytes) * 2 + 256)?;
    let after_lf = tree.after_lf(state.root, 0, source, cancel)?;
    let mut preceding = [0];
    if after_lf >= 2 {
        read_text(source, tree, state, after_lf - 2, &mut preceding)?;
    }
    Ok(Some(if preceding[0] == b'\r' {
        Newline::CrLf
    } else {
        Newline::Lf
    }))
}
/// Validate a logical UTF-8 endpoint and, for edits, an indivisible CRLF pair.
fn boundary(
    source: &Source,
    tree: &Tree,
    state: State,
    offset: u64,
    editing: bool,
) -> Result<(), Error> {
    let length = state.root.entry.bytes;
    if offset > length {
        return Err(Error::InvalidRange);
    }
    if offset == 0 || offset == length {
        return Ok(());
    }
    let mut pair = [0; 2];
    read_text(source, tree, state, offset - 1, &mut pair)?;
    if pair[1] & 0xc0 == 0x80 || (editing && pair == *b"\r\n") {
        return Err(Error::InvalidRange);
    }
    Ok(())
}
