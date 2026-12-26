//! Disk-backed occurrence ranges with bounded, cancellable UI pages.
//!
//! The matches of all tabs of one search are in one working file
//! ([`Matches`]), and a tab's part is a range of it ([`Index`]). The list holds
//! no text between drawings: a page reads the lines around its rows from the
//! tab's document, from the closed files of a tab that sleeps, or again from
//! the file of a tab that is not loaded, and closes what it has opened.
use super::folder::{self, FileMatches, Hit};
use super::unread::Unread;
use super::*;
use std::{
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64},
};

/// Maximum number of previews prepared at once.
pub(crate) const PAGE_SIZE: usize = 16;

/// How many documents that are awake a page reads at a time. Each takes three
/// more open files while the page is drawn.
const READ_AT_ONCE: usize = 4;

/// A live match or an acknowledged edit in the search list.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub tab: TabId,
    pub line: u64,
    pub column: u64,
    pub before: String,
    pub matched: String,
    pub after: String,
    pub change: Option<&'static str>,
    /// The root-relative path of an unopened folder file's row; tab rows
    /// show their tab's label instead.
    pub file: Option<Arc<str>>,
    target: Target,
}

/// Where selecting a row goes.
#[derive(Clone, Debug)]
enum Target {
    /// An exact match in an open tab's revision.
    Tab { found: Found, caret: u64 },
    /// A match in a tab that is not loaded.
    Unread { hit: Box<Hit> },
    /// A match found by the folder scan in a file that was not open.
    File { file: Arc<FileMatches>, hit: usize },
}

impl Row {
    fn of_hit(hit: &Hit, tab: TabId, file: Option<Arc<str>>, target: Target) -> Self {
        Self {
            tab,
            line: hit.line,
            column: hit.column,
            before: hit.before.clone(),
            matched: hit.matched.clone(),
            after: hit.after.clone(),
            change: None,
            file,
            target,
        }
    }

    /// The row for match `hit` of an unopened folder file.
    fn file(file: &Arc<FileMatches>, hit: usize) -> Self {
        let target = Target::File {
            file: file.clone(),
            hit,
        };
        Self::of_hit(&file.hits[hit], TabId(0), Some(file.label.clone()), target)
    }
}

/// Compact result metadata and the single page available to the UI.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rows {
    pub generation: u64,
    pub count: u64,
    pub live: u64,
    pub current: Option<u64>,
    pub ordinal: Option<u64>,
    pub start: u64,
    pub page: Vec<Row>,
    pub error: Option<String>,
    pub feedback_incomplete: bool,
}

/// A page request and its optional navigation authority, assigned at admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageRequest {
    pub generation: u64,
    pub start: u64,
    pub jump: Option<u64>,
    pub navigation: Option<u64>,
}

/// The working file with the matches of all tabs of one search. It has no name,
/// and is gone with the last [`Index`] that has a part of it.
pub(super) struct Matches {
    file: File,
    /// Where the part of the next tab begins. Tabs are written one after
    /// another.
    end: AtomicU64,
    /// How much was written since the last sync, for whichever tabs.
    unsynced: AtomicU64,
    /// The disk did not take something. That may be of any tab, and reads as
    /// if it were right.
    lost: AtomicBool,
    /// Tests only: the next sync fails.
    #[cfg(test)]
    pub(super) sync_fails: AtomicBool,
    /// Tests only: how often it has waited for the disk.
    #[cfg(test)]
    syncs: AtomicU64,
}

impl Matches {
    /// A new file in `folder`, or `None` when it cannot be made, which only
    /// loses the list and not the search.
    pub(super) fn new(folder: &Path) -> Option<Arc<Self>> {
        Some(Arc::new(Self {
            file: tempfile::tempfile_in(folder).ok()?,
            end: AtomicU64::new(0),
            unsynced: AtomicU64::new(0),
            lost: AtomicBool::new(false),
            #[cfg(test)]
            sync_fails: AtomicBool::new(false),
            #[cfg(test)]
            syncs: AtomicU64::new(0),
        }))
    }

    /// Write `bytes` at `at`, and wait for the disk each time that
    /// [`UNSYNCED_BYTES`] have come together, of one tab or of many.
    ///
    /// Only Linux needs it, and it is much slower on macOS, where a sync also
    /// empties the cache of the disk. `sync_file_range` would be a little
    /// faster than this, but does nothing in the file system of a container
    /// (overlayfs).
    fn write(&self, bytes: &[u8], at: u64) -> io::Result<()> {
        self.file.write_all_at(bytes, at)?;
        let unsynced = self.unsynced.load(Ordering::Acquire) + bytes.len() as u64;
        self.unsynced.store(unsynced, Ordering::Release);
        if cfg!(target_os = "linux") && unsynced >= UNSYNCED_BYTES {
            self.sync()
                .inspect_err(|_| self.lost.store(true, Ordering::Release))?;
            self.unsynced.store(0, Ordering::Release);
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(test)]
        {
            self.syncs.fetch_add(1, Ordering::AcqRel);
            if self.sync_fails.swap(false, Ordering::AcqRel) {
                return Err(io::Error::other("injected sync failure"));
            }
        }
        self.file.sync_data()
    }

    /// Whether nothing that was read from the file can be relied on.
    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

/// How the ranges of a search are kept.
#[derive(Clone)]
pub(super) enum Keep {
    /// There is no list.
    Nothing,
    /// There should be a list, but its file could not be made.
    Failed,
    In(Arc<Matches>),
}

/// What is written of one tab at once.
const WRITE_BYTES: usize = 64 << 10;

/// How much of [`Matches`] may wait in memory for the disk.
///
/// A search can write matches much faster than a disk takes them. Linux counts
/// what waits as memory of ede, and where that is limited, as in a container,
/// it kills ede when the limit is reached.
const UNSYNCED_BYTES: u64 = 8 << 20;

/// The ranges of one tab, written in canonical order. Feedback writes only
/// actual text changes.
pub(super) struct Writer {
    matches: Option<Arc<Matches>>,
    /// Where this tab's part begins.
    start: u64,
    written: u64,
    buffer: Vec<u8>,
    count: u64,
    first_match: u64,
    pub(super) failed: bool,
}

impl Writer {
    pub(super) fn new(keep: &Keep) -> Self {
        let matches = match keep {
            Keep::In(matches) => Some(matches.clone()),
            Keep::Nothing | Keep::Failed => None,
        };
        let lost = matches.as_ref().is_some_and(|matches| matches.is_lost());
        Self {
            start: matches
                .as_ref()
                .map_or(0, |matches| matches.end.load(Ordering::Acquire)),
            matches: matches.filter(|_| !lost),
            written: 0,
            buffer: Vec::new(),
            count: 0,
            first_match: 0,
            failed: lost || matches!(keep, Keep::Failed),
        }
    }

    pub(super) fn push(&mut self, range: &Range<u64>) {
        let Some(matches) = &self.matches else {
            return;
        };
        let available = !self.count.is_multiple_of(1 << 16)
            || nix::sys::statvfs::fstatvfs(&matches.file).is_ok_and(|space| {
                u128::from(space.blocks_available()) * u128::from(space.fragment_size())
                    >= (513 << 20)
            });
        if !available {
            self.fail();
            return;
        }
        if self.count == 0 {
            self.first_match = range.start;
        }
        self.count += 1;
        self.buffer.extend(range.start.to_le_bytes());
        self.buffer.extend(range.end.to_le_bytes());
        if self.buffer.len() >= WRITE_BYTES {
            self.flush();
        }
    }

    fn fail(&mut self) {
        self.matches = None;
        self.buffer = Vec::new();
        self.failed = true;
    }

    fn flush(&mut self) {
        let Some(matches) = &self.matches else {
            return;
        };
        let at = self.start + self.written;
        if matches.write(&self.buffer, at).is_err() {
            self.fail();
            return;
        }
        self.written += self.buffer.len() as u64;
        self.buffer.clear();
    }

    /// The part of `tab`, whose ranges are of the text `of`. Nothing when it has
    /// none, or when they could not be written ([`Self::failed`]).
    pub(super) fn finish(
        &mut self,
        tab: TabId,
        of: Origin,
        change: Option<&'static str>,
    ) -> Option<Index> {
        self.flush();
        let matches = self.matches.take().filter(|_| self.count != 0)?;
        matches
            .end
            .store(self.start + self.written, Ordering::Release);
        Some(Index {
            tab,
            of,
            matches,
            start: self.start,
            count: self.count,
            change,
            replaced: None,
            first: 0,
            first_match: self.first_match,
            before_change: None,
        })
    }
}

/// The text that the ranges of a tab are of.
#[derive(Clone, Debug)]
pub(super) enum Origin {
    Document(DocumentId, document::Revision),
    /// The tab was not loaded.
    Unread(Arc<Unread>),
}

/// One tab's ordered segment. The ranges of a change are of the text that it
/// replaced.
#[derive(Clone)]
pub(super) struct Index {
    pub(super) tab: TabId,
    pub(super) of: Origin,
    matches: Arc<Matches>,
    /// Where this tab's part of the file begins.
    start: u64,
    count: u64,
    change: Option<&'static str>,
    /// The text from before the change, with its files closed.
    pub(super) replaced: Option<Arc<document::KeptText>>,
    first: u64,
    first_match: u64,
    pub(super) before_change: Option<u64>,
}

impl Index {
    /// Tests only: leave its file as a failed sync does.
    #[cfg(test)]
    pub(super) fn lose(&self) {
        self.matches.lost.store(true, Ordering::Release);
    }

    fn range(&self, row: u64) -> Result<Range<u64>, Error> {
        if self.matches.is_lost() {
            return Err(Error::CorruptStorage);
        }
        let mut record = [0; 16];
        let offset = (self.first + row)
            .checked_mul(16)
            .and_then(|offset| offset.checked_add(self.start))
            .ok_or(Error::InvalidRange)?;
        self.matches.file.read_exact_at(&mut record, offset)?;
        let start = u64::from_le_bytes(record[..8].try_into().map_err(|_| Error::CorruptStorage)?);
        let end = u64::from_le_bytes(record[8..].try_into().map_err(|_| Error::CorruptStorage)?);
        Ok(start..end)
    }

    fn slice(&self, start: u64, end: u64) -> Self {
        Self {
            first: self.first + start,
            count: end - start,
            ..self.clone()
        }
    }

    /// Whether the ranges are of `revision` of `document`.
    fn is_of(&self, document: DocumentId, revision: document::Revision) -> bool {
        matches!(self.of, Origin::Document(of, at) if of == document && at == revision)
    }

    /// Find the ordinal of a navigation candidate without scanning its document.
    fn ordinal(&self, start: u64) -> Result<Option<u64>, Error> {
        let (mut first, mut end) = (0, self.count);
        while first < end {
            let mid = first + (end - first) / 2;
            match self.range(mid)?.start.cmp(&start) {
                std::cmp::Ordering::Less => first = mid + 1,
                std::cmp::Ordering::Greater => end = mid,
                std::cmp::Ordering::Equal => return Ok(Some(mid)),
            }
        }
        Ok(None)
    }

    /// The rows of a tab that is not loaded, from its text as it was searched.
    fn unread_page(
        &self,
        text: &str,
        range: Range<u64>,
        cancel: &Cancellation,
    ) -> Result<Vec<Row>, Error> {
        let mut lines = folder::Lines::default();
        range
            .map(|index| {
                let range = self.range(index)?;
                let range = range.start as usize..range.end as usize;
                if text.get(range.clone()).is_none() {
                    return Err(Error::CorruptStorage);
                }
                let hit = folder::hit(text, range, &mut lines, cancel).ok_or(Error::Cancelled)?;
                let target = Target::Unread {
                    hit: Box::new(hit.clone()),
                };
                Ok(Row::of_hit(&hit, self.tab, None, target))
            })
            .collect()
    }

    /// The rows of a tab that has `snapshot` for its text.
    fn page(
        &self,
        snapshot: &Snapshot,
        range: Range<u64>,
        cancel: &Cancellation,
    ) -> Result<Vec<Row>, Error> {
        let mut text = Text::new(snapshot, cancel);
        let mut cache = Checkpoints::default();
        range
            .map(|index| {
                cancel.check()?;
                let range = self.range(index)?;
                let ceil = text.ceil(range.start)?;
                let caret = if ceil == range.start {
                    ceil
                } else {
                    text.previous(ceil)?
                };
                let (line, column) = text.coordinates(caret, &mut cache)?;
                let (line_start, line_end) = text.line_bounds(line)?;
                let preview_start = snapshot
                    .floor_scalar(ByteOffset(range.start.saturating_sub(24).max(line_start)))?;
                let window = snapshot.read_window_with_cancel(preview_start, 112, cancel)?;
                let value = window.text();
                let match_start = (range.start - preview_start.0) as usize;
                let match_end = value.floor_char_boundary(
                    (range.end - preview_start.0).min(value.len() as u64) as usize,
                );
                let preview_end = match_end.max(
                    value.floor_char_boundary(
                        line_end
                            .saturating_sub(preview_start.0)
                            .min(value.len() as u64) as usize,
                    ),
                );
                Ok(Row {
                    tab: self.tab,
                    line: line + 1,
                    column: column + 1,
                    before: format!(
                        "{}{}",
                        if preview_start.0 > line_start {
                            "…"
                        } else {
                            ""
                        },
                        crate::app::search::display(&value[..match_start])
                    ),
                    matched: crate::app::search::display(&value[match_start..match_end]),
                    after: format!(
                        "{}{}",
                        crate::app::search::display(&value[match_end..preview_end]),
                        if preview_start.0 + (preview_end as u64) < line_end
                            || preview_start.0 + (match_end as u64) < range.end
                        {
                            "…"
                        } else {
                            ""
                        }
                    ),
                    change: self.change,
                    file: None,
                    target: Target::Tab {
                        found: Found {
                            tab: self.tab,
                            document: snapshot.document(),
                            revision: snapshot.revision(),
                            range,
                            extent: snapshot.len(),
                        },
                        caret,
                    },
                })
            })
            .collect()
    }
}

/// Where a page reads the lines of a tab from.
enum RowText {
    /// The document is awake.
    Open(Snapshot),
    /// It sleeps, and stays asleep.
    Closed(Box<document::ClosedText>),
}

impl RowText {
    fn revision(&self) -> document::Revision {
        match self {
            Self::Open(snapshot) => snapshot.revision(),
            Self::Closed(text) => text.revision(),
        }
    }
}

struct Pending {
    request: PageRequest,
    /// The unopened files' rows the page was started with. They join a
    /// generation as the folder scan delivers them, so the same request can
    /// later name more rows than this page will hold.
    file_rows: u64,
    /// The rows of this page that were drawn before, with other documents
    /// open.
    drawn: Vec<Row>,
    /// Whether the rows being drawn now are the last ones.
    last: bool,
    cancel: Cancellation,
    handle: JoinHandle<Result<Page, Error>>,
}

struct Page {
    rows: Vec<Row>,
    /// A tab whose file is not what was searched any more.
    stale: Option<TabId>,
    selected: Option<(u64, u64)>,
    jump_ordinal: Option<u64>,
    previous: Option<Found>,
}

/// A prepared and revalidated jump to an exact live match.
pub(super) struct Jump {
    pub(super) to: JumpTo,
    pub(super) row: u64,
    pub(super) ordinal: Option<u64>,
    pub(super) navigation: u64,
}

/// The destination of a [`Jump`].
pub(super) enum JumpTo {
    /// A match in an open tab.
    Tab { found: Found, caret: u64 },
    /// A match in a tab that is not loaded, which is loaded first.
    Unread { tab: TabId, hit: Box<Hit> },
    /// Match `hit` of an unopened folder file, which is opened first.
    File { file: Arc<FileMatches>, hit: usize },
}

/// What came of looking after the list.
#[derive(Default)]
pub(super) struct Polled {
    /// The list or its page is another one now.
    pub(super) changed: bool,
    pub(super) jump: Option<Jump>,
    /// A tab whose results are of a text that is gone.
    pub(super) stale: Option<TabId>,
}

/// Bounded resident metadata for the submitted search and latest replacement.
#[derive(Default)]
pub(super) struct Results {
    pub(super) live: Vec<Index>,
    pub(super) changes: Vec<Index>,
    /// Unopened folder files with matches, listed after every tab.
    pub(super) files: Vec<Arc<FileMatches>>,
    /// Replaced texts that something still read when they were replaced, so
    /// that their files are open.
    closing: Vec<Arc<document::KeptText>>,
    request: Option<PageRequest>,
    pending: Option<Pending>,
    /// The page that was asked for again because a tab moved to other files
    /// while its text was opened.
    repeated: Option<PageRequest>,
    /// Test hook: a page thread takes this lock before it prepares its
    /// rows, so a test holding it keeps the page in flight.
    #[cfg(test)]
    pub(super) gate: Option<Arc<std::sync::Mutex<()>>>,
}

impl Results {
    /// Whether a page is queued or being prepared.
    #[cfg(test)]
    pub(super) fn preparing(&self) -> bool {
        self.request.is_some() || self.pending.is_some()
    }

    /// Rows listed for unopened folder files.
    pub(super) fn file_rows(&self) -> u64 {
        self.files.iter().map(|file| file.hits.len() as u64).sum()
    }

    pub(super) fn single_change_start(&self, tab: TabId) -> Option<u64> {
        self.changes
            .iter()
            .find(|index| index.tab == tab && index.count == 1)
            .map(|index| index.first_match)
    }

    /// List what was replaced in a tab, whose text was `replaced` until then.
    pub(super) fn add_change(&mut self, mut index: Index, replaced: document::KeptText) {
        let replaced = Arc::new(replaced);
        self.closing.push(replaced.clone());
        index.replaced = Some(replaced);
        self.changes.push(index);
    }

    /// The parts of the list in the order in which it shows them.
    fn ordered(&self, owner: &Coordinator) -> Vec<Index> {
        let parts = |parts: &[Index]| -> HashMap<TabId, usize> {
            parts.iter().zip(0..).map(|(p, at)| (p.tab, at)).collect()
        };
        let (live, changes) = (parts(&self.live), parts(&self.changes));
        let mut ordered = Vec::with_capacity(self.live.len() + self.changes.len());
        for tab in owner.tabs.iter() {
            let live = live.get(&tab.id).map(|at| &self.live[*at]);
            let change = changes.get(&tab.id).map(|at| &self.changes[*at]);
            if let (Some(live), Some(change)) = (live, change)
                && let Some(split) = live.before_change
                && change.count == 1
            {
                ordered.push(live.slice(0, split));
                ordered.push(change.clone());
                ordered.push(live.slice(split, live.count));
            } else {
                ordered.extend(change.into_iter().chain(live).cloned());
            }
        }
        ordered.retain(|index| index.count != 0);
        ordered
    }

    fn valid(
        owner: &Coordinator,
        tab: TabId,
        document: DocumentId,
        revision: document::Revision,
    ) -> bool {
        owner.state(tab).is_some_and(|state| {
            !state.screen.loading
                && state.pending_edit.is_none()
                && state.screen.document == Some(document)
                && state
                    .info
                    .as_ref()
                    .is_some_and(|info| info.revision == revision)
        })
    }

    /// Drop the results that are in a file that the disk did not take
    /// ([`Matches`]). Returns whether there were live ones and changes.
    pub(super) fn drop_lost(&mut self) -> (bool, bool) {
        let drop_from = |indices: &mut Vec<Index>| {
            let before = indices.len();
            indices.retain(|index| !index.matches.is_lost());
            before != indices.len()
        };
        (drop_from(&mut self.live), drop_from(&mut self.changes))
    }

    /// Drop the results of tabs that were closed or have another text now.
    pub(super) fn prune(&mut self, owner: &Coordinator) -> bool {
        let before = self.live.len() + self.changes.len();
        for indices in [&mut self.live, &mut self.changes] {
            indices.retain(|index| {
                owner.state(index.tab).is_some_and(|state| match index.of {
                    Origin::Unread(_) => state.screen.document.is_none(),
                    Origin::Document(document, revision) => {
                        !state.screen.loading
                            && state.screen.document == Some(document)
                            && state
                                .info
                                .as_ref()
                                .is_some_and(|info| info.revision == revision)
                    }
                })
            });
        }
        before != self.live.len() + self.changes.len()
    }

    pub(super) fn cancel(&mut self) {
        self.request = None;
        if let Some(pending) = &self.pending {
            pending.cancel.cancel();
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.cancel();
        if let Some(pending) = self.pending.take() {
            let _ = pending.handle.join();
        }
    }

    pub(super) fn reset_page(&mut self, rows: &mut Rows) {
        self.cancel();
        *rows = Rows {
            generation: rows.generation.wrapping_add(1),
            count: self
                .live
                .iter()
                .chain(&self.changes)
                .map(|index| index.count)
                .sum::<u64>()
                + self.file_rows(),
            live: self.live.iter().map(|index| index.count).sum::<u64>() + self.file_rows(),
            error: rows.error.take(),
            feedback_incomplete: rows.feedback_incomplete,
            ..Rows::default()
        };
    }

    pub(super) fn request(&mut self, request: PageRequest, rows: &Rows) {
        if request.generation != rows.generation
            || request.start >= rows.count
            || request.jump.is_some_and(|target| target >= rows.count)
        {
            return;
        }
        // The page being prepared answers this request only if it was
        // started with the file rows there are now.
        let file_rows = self.file_rows();
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.request == request && pending.file_rows == file_rows)
        {
            return;
        }
        if request.jump.is_none() {
            if self.request.is_some_and(|queued| queued.jump.is_some()) {
                return;
            }
            if let Some(pending) = &self.pending
                && pending.request.jump.is_none()
            {
                pending.cancel.cancel();
            }
        } else {
            self.cancel();
        }
        self.request = Some(request);
    }

    pub(super) fn poll(
        &mut self,
        owner: &mut Coordinator,
        status: &mut Status,
        may_start: bool,
    ) -> Result<Polled, Error> {
        let mut polled = Polled::default();
        self.closing.retain(|replaced| !replaced.close());
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.handle.is_finished())
        {
            let pending = self.pending.take().ok_or(Error::CorruptStorage)?;
            let page = pending.handle.join().map_err(|_| Error::CorruptStorage)?;
            let request = pending.request;
            if !pending.cancel.is_cancelled() && request.generation == status.rows.generation {
                polled.changed = true;
                match page {
                    Ok(page) if page.stale.is_some() => polled.stale = page.stale,
                    Ok(page) => {
                        let mut drawn = pending.drawn;
                        drawn.extend(page.rows);
                        if pending.last {
                            self.repeated = None;
                            status.rows.start = request.start;
                            status.rows.page = drawn;
                            if page.previous == status.current {
                                status.rows.current = page.selected.map(|(selected, _)| selected);
                                status.rows.ordinal = page.selected.map(|(_, ordinal)| ordinal);
                            }
                            polled.jump = Self::jump(owner, status, request, page.jump_ordinal);
                        } else if self.start(owner, status, request, drawn)? {
                            polled.changed = false;
                        }
                    }
                    // A tab woke and moved to other files just as this page
                    // opened the ones it slept with.
                    Err(Error::WorkingCopyLost) if self.repeated != Some(request) => {
                        self.repeated = Some(request);
                        self.request.get_or_insert(request);
                    }
                    Err(error) => status.rows.error = Some(error.to_string()),
                }
            }
        }
        if may_start
            && self.pending.is_none()
            && let Some(request) = self.request.take()
            && !self.start(owner, status, request, Vec::new())?
        {
            polled.changed = true;
        }
        Ok(polled)
    }

    /// Where the page that was drawn for `request` leads, if it was asked for
    /// to choose a match and the user has not gone elsewhere since.
    fn jump(
        owner: &Coordinator,
        status: &Status,
        request: PageRequest,
        ordinal: Option<u64>,
    ) -> Option<Jump> {
        let (navigation, index) = (request.navigation?, request.jump?);
        if navigation != owner.view_cancel.search_navigation.load(Ordering::Acquire) {
            return None;
        }
        let local = index.checked_sub(request.start)?;
        let row = status.rows.page.get(local as usize)?;
        if row.change.is_some() {
            return None;
        }
        let to = match &row.target {
            Target::Tab { found, caret } => {
                if !Self::valid(owner, row.tab, found.document, found.revision) {
                    return None;
                }
                JumpTo::Tab {
                    found: found.clone(),
                    caret: *caret,
                }
            }
            Target::Unread { hit } => JumpTo::Unread {
                tab: row.tab,
                hit: hit.clone(),
            },
            Target::File { file, hit } => JumpTo::File {
                file: file.clone(),
                hit: *hit,
            },
        };
        Some(Jump {
            to,
            row: index,
            ordinal,
            navigation,
        })
    }

    /// Draw the rows of the page `request` that come after `drawn`, as far as
    /// [`READ_AT_ONCE`] goes. Returns whether that has started: a tab may have
    /// another text by now, and then the list is about to change.
    fn start(
        &mut self,
        owner: &mut Coordinator,
        status: &mut Status,
        request: PageRequest,
        drawn: Vec<Row>,
    ) -> Result<bool, Error> {
        let ordered = self.ordered(owner);
        let files = self.files.clone();
        let file_rows = self.file_rows();
        let current = status.current.clone();
        let mut texts = HashMap::new();
        let from = request.start + drawn.len() as u64;
        let mut end = request.start.saturating_add(PAGE_SIZE as u64);
        let mut last = true;
        let mut open = 0;
        let mut offset = 0;
        for index in &ordered {
            let next = offset + index.count;
            if offset >= end {
                break;
            }
            if next > from
                && index.change.is_none()
                && let Origin::Document(document, revision) = index.of
                && !texts.contains_key(&index.tab)
            {
                let sleeps = owner.is_asleep(index.tab);
                if !sleeps && open == READ_AT_ONCE {
                    (end, last) = (offset, false);
                    break;
                }
                open += usize::from(!sleeps);
                let text = if sleeps {
                    owner.closed_text(document).map(RowText::Closed)
                } else {
                    owner
                        .snapshot_for_search(index.tab, document)
                        .map(RowText::Open)
                };
                match text {
                    Ok(text) if text.revision() == revision => {
                        texts.insert(index.tab, text);
                    }
                    Ok(_) | Err(Error::StaleRevision | Error::Closed) => return Ok(false),
                    Err(error) => {
                        status.rows.error = Some(format!("Result page unavailable: {error}"));
                        return Ok(false);
                    }
                }
            }
            offset = next;
        }
        let cancel = Cancellation::default();
        let token = cancel.clone();
        #[cfg(test)]
        let gate = self.gate.clone();
        let handle = thread::Builder::new()
            .name("ede-search-page".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(gate) = &gate {
                    drop(gate.lock());
                }
                let mut page = Page {
                    rows: Vec::new(),
                    stale: None,
                    selected: None,
                    jump_ordinal: None,
                    previous: None,
                };
                let mut offset = 0;
                let mut live = 0;
                for index in ordered {
                    token.check()?;
                    let next = offset + index.count;
                    if index.change.is_none()
                        && let Some(found) = &current
                        && found.tab == index.tab
                        && index.is_of(found.document, found.revision)
                        && let Some(local) = index.ordinal(found.range.start)?
                    {
                        page.selected = Some((offset + local, live + local + 1));
                    }
                    if let Some(target) = request.jump
                        && index.change.is_none()
                        && (offset..next).contains(&target)
                    {
                        page.jump_ordinal = Some(live + target - offset + 1);
                    }
                    if offset < end && next > from {
                        let range = from.saturating_sub(offset)..index.count.min(end - offset);
                        let rows = match (&index.of, &index.replaced) {
                            (_, Some(replaced)) => index.page(&replaced.open()?, range, &token)?,
                            (Origin::Unread(unread), None) => {
                                let Some(text) = unread.again() else {
                                    page.stale = Some(index.tab);
                                    return Ok(page);
                                };
                                index.unread_page(&text, range, &token)?
                            }
                            (Origin::Document(..), None) => {
                                match texts.get(&index.tab).ok_or(Error::CorruptStorage)? {
                                    RowText::Open(snapshot) => {
                                        index.page(snapshot, range, &token)?
                                    }
                                    RowText::Closed(text) => {
                                        index.page(&text.open()?, range, &token)?
                                    }
                                }
                            }
                        };
                        page.rows.extend(rows);
                    }
                    offset = next;
                    if index.change.is_none() {
                        live += index.count;
                    }
                }
                // Unopened folder files follow every tab, in tree order.
                for file in &files {
                    let count = file.hits.len() as u64;
                    if let Some(target) = request.jump
                        && (offset..offset + count).contains(&target)
                    {
                        page.jump_ordinal = Some(live + target - offset + 1);
                    }
                    for hit in 0..count {
                        if (from..end).contains(&(offset + hit)) {
                            page.rows.push(Row::file(file, hit as usize));
                        }
                    }
                    offset += count;
                    live += count;
                }
                page.previous = current;
                Ok(page)
            })?;
        self.pending = Some(Pending {
            request,
            file_rows,
            drawn,
            last,
            cancel,
            handle,
        });
        Ok(true)
    }
}

/// Only Linux needs the results on the disk, see [`UNSYNCED_BYTES`].
#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;

    fn writer(matches: &Arc<Matches>) -> Writer {
        Writer::new(&Keep::In(matches.clone()))
    }

    /// Have `count` ranges in `matches` for another tab, and look at the file
    /// after each write.
    fn list(matches: &Arc<Matches>, count: u64, look: &mut impl FnMut()) -> Option<Index> {
        let mut index = writer(matches);
        for at in 0..count {
            index.push(&(at..at + 1));
            if index.buffer.is_empty() {
                look();
            }
        }
        let of = Origin::Document(DocumentId(1), document::Revision(1));
        let part = index.finish(TabId(1), of, None);
        look();
        assert_eq!(part.is_none(), index.failed);
        part
    }

    /// How many bytes of `file` are in memory and not on the disk, or `None`
    /// when the kernel cannot say (before Linux 6.5, or where a sandbox forbids
    /// the question).
    fn unsynced(file: &File) -> Option<u64> {
        use nix::libc;
        use std::os::fd::AsRawFd;
        // `cachestat` has this number wherever ede runs, and libc has no name
        // for it.
        const CACHESTAT: libc::c_long = 451;
        // Offset and length; no length stands for the whole file.
        let range = [0_u64; 2];
        // Pages in the cache, dirty, being written, evicted, recently evicted.
        let mut pages = [0_u64; 5];
        // SAFETY: The kernel reads `range` and writes `pages`. Both have the
        // layout of its `cachestat_range` and `cachestat`, and outlive the call.
        let result = unsafe {
            libc::syscall(
                CACHESTAT,
                file.as_raw_fd(),
                range.as_ptr(),
                pages.as_mut_ptr(),
                0,
            )
        };
        // SAFETY: It takes no pointer.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        (result == 0).then(|| (pages[1] + pages[2]) * page as u64)
    }

    /// Linux counts what waits for the disk as memory of ede, and kills it when
    /// a limit is reached before the disk has taken enough.
    #[test]
    fn few_results_wait_for_the_disk() {
        let folder = tempfile::tempdir().unwrap();
        let matches = Matches::new(folder.path()).unwrap();
        matches.file.write_all_at(&[1; WRITE_BYTES], 0).unwrap();
        // The file systems of memory and of containers do not say it either.
        if unsynced(&matches.file).is_none_or(|waiting| waiting == 0) {
            eprintln!("skipped: the system does not say what waits for the disk");
            return;
        }
        let mut most = 0;
        let mut look = || most = most.max(unsynced(&matches.file).unwrap());
        // One match, so that no later part begins or ends at a round place.
        list(&matches, 1, &mut look).unwrap();
        // A part that is not finished. The next one is written over it.
        let mut cut = writer(&matches);
        for at in 0..(2 * UNSYNCED_BYTES - 2 * WRITE_BYTES as u64) / 16 {
            cut.push(&(at..at + 1));
        }
        list(&matches, UNSYNCED_BYTES / 16 - 2, &mut look).unwrap();
        // One tab with many matches, and then many tabs with few.
        let many = 3 * UNSYNCED_BYTES / 16;
        for count in [many].into_iter().chain([many / 64 + 1; 64]) {
            let part = list(&matches, count, &mut look).expect("a list, with 513 MiB free");
            assert_eq!(part.range(0).unwrap(), 0..1);
            assert_eq!(part.range(count - 1).unwrap(), count - 1..count);
        }
        // The kernel counts whole pages, so allow one write more.
        let bound = UNSYNCED_BYTES + WRITE_BYTES as u64;
        assert!(most <= bound, "{most} bytes wait");
        // It does not wait more often than it has to.
        assert_eq!(matches.syncs.load(Ordering::Acquire), 8);
    }

    /// The disk reports an error once, for all that was written before, and
    /// what it did not take reads as zeros later. So nothing of the file is
    /// listed any more, of whichever tab.
    #[test]
    fn a_failed_sync_loses_the_results_of_all_tabs() {
        let folder = tempfile::tempdir().unwrap();
        let matches = Matches::new(folder.path()).unwrap();
        let before = list(&matches, 3, &mut || {}).unwrap();
        assert_eq!(before.range(2).unwrap(), 2..3);
        matches.sync_fails.store(true, Ordering::Release);
        assert!(list(&matches, UNSYNCED_BYTES / 16, &mut || {}).is_none());
        assert!(matches!(before.range(2), Err(Error::CorruptStorage)));
        assert!(list(&matches, 3, &mut || {}).is_none());
    }
}
