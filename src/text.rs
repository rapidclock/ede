//! Chunked Unicode navigation and a shared immutable text/cell map.
//!
//! All methods reading snapshots run on the editor worker. Only visible spans
//! are retained; checkpoints are sparse, disposable, and revision tagged.

use crate::document::{ByteOffset, Cancellation, Error, Revision, Snapshot};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};
use unicode_width::UnicodeWidthStr;

/// Maximum scalar-aligned text window, independent of line or grapheme length.
const WINDOW: usize = 64 << 10;
/// Maximum bytes materialized for one rendered grapheme.
const GLYPH_BYTES: u64 = 1024;

/// Logical selection and caret; anchor preserves selection direction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Position {
    pub caret: u64,
    pub anchor: u64,
}
impl Position {
    /// Selected logical bytes without materializing their contents.
    pub fn selection(self) -> Range<u64> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    /// Set the active end, optionally starting or extending a selection.
    pub fn move_to(&mut self, offset: u64, extend: bool) {
        self.caret = offset;
        if !extend {
            self.anchor = offset;
        }
    }
}

/// Most selections one tab may hold at once.
///
/// The limit bounds the memory of the set and the size of one multi-caret
/// edit, which stages one record per selection.
pub(crate) const MAX_SELECTIONS: usize = 1000;

/// Every selection of one tab: the primary and the others.
///
/// A tab with one caret has an empty `extra`. The primary owns the terminal
/// cursor, the status row's line and column, view reveal, and where Find and
/// Go To start. `extra` holds the other selections in document order. The set
/// is kept *normalized* (see [`Selections::normalized`]): no two selections
/// overlap, and a bare caret never touches another selection.
///
/// `whole_word` records that an occurrence command built the set by
/// expanding a bare caret to a word, so later occurrence searches match whole
/// words only. Any other change to the set clears it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Selections {
    pub primary: Position,
    pub extra: Arc<[Position]>,
    pub whole_word: bool,
}

impl From<Position> for Selections {
    fn from(primary: Position) -> Self {
        Self {
            primary,
            extra: Arc::default(),
            whole_word: false,
        }
    }
}

impl Selections {
    /// Number of selections, the primary included.
    pub fn len(&self) -> usize {
        self.extra.len() + 1
    }

    /// Every selection in document order, and the index of the primary.
    pub fn ordered(&self) -> (Vec<Position>, usize) {
        let mut all = Vec::with_capacity(self.len());
        let start = self.primary.selection().start;
        let index = self
            .extra
            .partition_point(|other| other.selection().start < start);
        all.extend_from_slice(&self.extra[..index]);
        all.push(self.primary);
        all.extend_from_slice(&self.extra[index..]);
        (all, index)
    }

    /// Build a normalized set from selections in any order.
    ///
    /// `primary` indexes `all`. Selections are sorted into document order
    /// and merged when they share a byte, when both are bare carets at one
    /// offset, or when one is a bare caret inside or at an edge of the other.
    /// Two non-empty selections that only touch stay separate. A merged
    /// selection covers both; it is primary if either was, and its caret is
    /// on the side the primary's caret was on, or the first selection's when
    /// neither was primary (a bare caret has no side and defers to the other).
    ///
    /// Returns the set and, for each resulting selection in document order,
    /// the index in `all` of the selection it took its direction from, so a
    /// caller can carry per-selection data (a preferred column) across.
    pub fn normalized(all: &[Position], primary: usize) -> (Self, Vec<usize>) {
        debug_assert!(primary < all.len());
        let mut order: Vec<usize> = (0..all.len()).collect();
        order.sort_by_key(|&index| {
            let range = all[index].selection();
            (range.start, range.end, index)
        });
        // (range, caret at end, source index, is primary)
        let mut merged: Vec<(Range<u64>, bool, usize, bool)> = Vec::with_capacity(all.len());
        for index in order {
            let position = all[index];
            let range = position.selection();
            let forward = position.caret >= position.anchor;
            let is_primary = index == primary;
            if let Some(last) = merged.last_mut() {
                let touching = range.start <= last.0.end;
                let overlapping = range.start < last.0.end;
                if overlapping || (touching && (range.is_empty() || last.0.is_empty())) {
                    // Direction: the primary's when it has one, otherwise the
                    // first selection that has one.
                    let take = if last.0.is_empty() {
                        !(last.3 && range.is_empty())
                    } else {
                        is_primary && !range.is_empty()
                    };
                    if take {
                        last.1 = forward;
                        last.2 = index;
                    }
                    last.0.end = last.0.end.max(range.end);
                    last.3 |= is_primary;
                    continue;
                }
            }
            merged.push((range, forward, index, is_primary));
        }
        let mut sources = Vec::with_capacity(merged.len());
        let mut extra = Vec::with_capacity(merged.len().saturating_sub(1));
        let mut chosen = Position::default();
        for (range, forward, source, is_primary) in merged {
            let position = if forward {
                Position {
                    anchor: range.start,
                    caret: range.end,
                }
            } else {
                Position {
                    anchor: range.end,
                    caret: range.start,
                }
            };
            sources.push(source);
            if is_primary {
                chosen = position;
            } else {
                extra.push(position);
            }
        }
        (
            Self {
                primary: chosen,
                extra: extra.into(),
                whole_word: false,
            },
            sources,
        )
    }

    /// The selection that contains `offset`, edges included, as an index
    /// into [`Self::ordered`].
    pub fn containing(&self, offset: u64) -> Option<usize> {
        let (all, _) = self.ordered();
        all.iter().position(|position| {
            let range = position.selection();
            range.start <= offset && offset <= range.end
        })
    }

    /// Whether `range` shares a byte with any selection.
    pub fn overlaps(&self, range: &Range<u64>) -> bool {
        std::iter::once(&self.primary)
            .chain(self.extra.iter())
            .any(|position| {
                let own = position.selection();
                own.start < range.end && range.start < own.end
            })
    }
}

/// One atomic token or run of equal-byte/equal-cell graphemes, shared by drawing and hits.
#[derive(Debug)]
pub(crate) struct Span {
    pub bytes: Range<u64>,
    pub column: u64,
    pub width: u64,
    pub text: String,
    /// Byte/cell strides for a prepared run; None keeps an escaped token atomic.
    pub unit: Option<(u16, u16)>,
}
/// Prepared visible logical line; does not retain the offscreen line's text.
#[derive(Debug)]
pub(crate) struct Row {
    pub end: u64,
    pub spans: Box<[Span]>,
}
impl Row {
    /// Find the first retained span at the hit column.
    fn span_at(&self, column: u64) -> Option<&Span> {
        self.spans
            .iter()
            .find(|glyph| column < glyph.column + glyph.width)
    }

    /// Nearest boundary with ties before a glyph; all occupied cells are atomic.
    pub fn hit(&self, column: u64) -> u64 {
        let Some(glyph) = self.span_at(column) else {
            return self.end;
        };
        let delta = column.saturating_sub(glyph.column);
        if let Some((bytes, cells)) = glyph.unit {
            let cells = u64::from(cells);
            let index = delta / cells + u64::from(delta % cells * 2 > cells);
            return glyph.bytes.start + index * u64::from(bytes);
        }
        if delta * 2 <= glyph.width {
            glyph.bytes.start
        } else {
            glyph.bytes.end
        }
    }

    /// Resolve the grapheme under the cell, including the trailing cells of wide glyphs.
    pub fn grapheme_at(&self, column: u64) -> u64 {
        let Some(glyph) = self.span_at(column) else {
            return self.end;
        };
        let index = glyph.unit.map_or(0, |(bytes, cells)| {
            column.saturating_sub(glyph.column) / u64::from(cells) * u64::from(bytes)
        });
        glyph.bytes.start + index
    }
}
/// Immutable viewport result. Geometry and revision guard every pointer hit.
#[derive(Debug)]
pub(crate) struct View {
    _lease: LayoutLease,
    pub revision: Revision,
    pub generation: u64,
    pub width: u16,
    pub height: u16,
    pub top: u64,
    pub left: u64,
    pub rows: Vec<Row>,
    /// Caret cell within the text columns (right of the gutter).
    pub cursor: Option<(u16, u16)>,
    pub line: u64,
    pub column: u64,
    /// Cells of the line-number gutter at the left of `width`; text starts
    /// after it. Zero when no gutter is shown.
    pub gutter: u16,
}

/// Admission limit for one window's live layouts.
///
/// A window may hold at most [`LayoutBudget::SLOTS`] live layout allocations
/// (3 MiB each) at once: the displayed view plus one under construction.
/// Each editor worker owns one budget and passes it to [`Text::view`], so the
/// limit bounds that window's memory without coupling separate windows. Ede
/// runs one window per process, so in production this is also the process
/// limit; tests that run several editors at once no longer compete for, or
/// deadlock on, each other's slots.
#[derive(Debug, Default)]
pub(crate) struct LayoutBudget {
    live: AtomicUsize,
    /// Bytes currently charged by this window's admitted layouts.
    bytes: AtomicUsize,
    /// Highest value `bytes` has reached, for resource tests.
    peak: AtomicUsize,
}
impl LayoutBudget {
    /// Live layouts one window may hold, including in-flight construction.
    pub(crate) const SLOTS: usize = 2;

    /// A fresh budget for one window.
    pub(crate) fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Measured admission high water of this window, including displayed and
    /// in-flight layouts.
    #[cfg(test)]
    pub(crate) fn high_water(&self) -> usize {
        self.peak.load(Ordering::Acquire)
    }
}

/// One admitted layout. Shared Arcs of a View do not consume extra slots;
/// dropping the final View releases its slot to the owning budget.
#[derive(Debug)]
struct LayoutLease {
    charged: usize,
    budget: Arc<LayoutBudget>,
}
impl LayoutLease {
    /// Wait only on a background worker, observing cancellation while the UI swaps old frames.
    fn acquire(cancel: &Cancellation, budget: &Arc<LayoutBudget>) -> Result<Self, Error> {
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if budget
                .live
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < LayoutBudget::SLOTS).then_some(n + 1)
                })
                .is_ok()
            {
                return Ok(Self {
                    charged: 0,
                    budget: Arc::clone(budget),
                });
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    /// Record conservative retained-allocation charges, including construction.
    fn charge(&mut self, bytes: usize) {
        if bytes != 0 {
            self.charged += bytes;
            let total = self.budget.bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
            self.budget.peak.fetch_max(total, Ordering::AcqRel);
        }
    }
    /// Return capacity released when a completed row is packed to its exact span count.
    fn release(&mut self, bytes: usize) {
        self.charged -= bytes;
        self.budget.bytes.fetch_sub(bytes, Ordering::AcqRel);
    }
}
/// Admit actual descriptor capacity before growing; even the first Vec allocation is charged.
fn reserve_slot<T>(
    values: &mut Vec<T>,
    budget: &mut usize,
    lease: &mut LayoutLease,
) -> Result<(), Error> {
    if values.len() == values.capacity() {
        let next = values.capacity().saturating_mul(2).max(4);
        let charge = (next - values.capacity()) * std::mem::size_of::<T>();
        if charge > *budget {
            return Err(Error::ResourceLimit("visible layout budget"));
        }
        values
            .try_reserve_exact(next - values.len())
            .map_err(|_| Error::ResourceLimit("layout allocation"))?;
        *budget -= charge;
        lease.charge(charge);
    }
    Ok(())
}
impl Drop for LayoutLease {
    /// Retained screen results keep their admission reservation until the final Arc is dropped.
    fn drop(&mut self) {
        self.budget.bytes.fetch_sub(self.charged, Ordering::AcqRel);
        self.budget.live.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Bounded Unicode reader and sparse cell checkpoints for a single captured revision.
pub(crate) struct Text<'a> {
    snapshot: &'a Snapshot,
    cancel: &'a Cancellation,
    start: usize,
    chunk: String,
    cursor: Option<GraphemeCursor>,
}
impl<'a> Text<'a> {
    /// Empty reader; text windows are fetched on demand.
    pub fn new(snapshot: &'a Snapshot, cancel: &'a Cancellation) -> Self {
        Self {
            snapshot,
            cancel,
            start: 0,
            chunk: String::new(),
            cursor: None,
        }
    }
    /// Fetch an aligned window starting at or just before the requested byte.
    fn load(&mut self, start: usize) -> Result<(), Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.start = self.snapshot.floor_scalar(ByteOffset(start as u64))?.0 as usize;
        self.chunk = self
            .snapshot
            .read_window_with_cancel(ByteOffset(self.start as u64), WINDOW, self.cancel)?
            .text()
            .to_owned();
        Ok(())
    }
    /// Resolve one boundary request without ever joining windows into a long string.
    fn boundary(&mut self, offset: u64, direction: i8) -> Result<u64, Error> {
        let length = usize::try_from(self.snapshot.len())
            .map_err(|_| Error::ResourceLimit("address space"))?;
        let offset = usize::try_from(offset).map_err(|_| Error::InvalidRange)?;
        if offset > length {
            return Err(Error::InvalidRange);
        }
        let mut cursor = self
            .cursor
            .take()
            .filter(|cursor| cursor.cur_cursor() == offset)
            .unwrap_or_else(|| GraphemeCursor::new(offset, length, true));
        let usable = offset >= self.start
            && offset <= self.start + self.chunk.len()
            && if direction < 0 {
                offset > self.start
            } else {
                offset < self.start + self.chunk.len()
            };
        if !usable {
            self.load(if direction < 0 {
                offset.saturating_sub(WINDOW / 2)
            } else {
                offset
            })?;
        }
        loop {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let result = if direction < 0 {
                cursor.prev_boundary(&self.chunk, self.start)
            } else {
                cursor.next_boundary(&self.chunk, self.start)
            };
            match result {
                Ok(Some(boundary)) => {
                    self.cursor = Some(cursor);
                    return Ok(boundary as u64);
                }
                Ok(None) => return Ok(if direction < 0 { 0 } else { length as u64 }),
                Err(GraphemeIncomplete::NextChunk) => self.load(self.start + self.chunk.len())?,
                Err(GraphemeIncomplete::PrevChunk) => {
                    self.load(self.start.saturating_sub(WINDOW / 2))?
                }
                Err(GraphemeIncomplete::PreContext(end)) => {
                    let saved_start = self.start;
                    let saved = std::mem::take(&mut self.chunk);
                    self.load(end.saturating_sub(WINDOW / 2))?;
                    let count = end.checked_sub(self.start).ok_or(Error::CorruptStorage)?;
                    cursor.provide_context(&self.chunk[..count], self.start);
                    self.start = saved_start;
                    self.chunk = saved;
                }
                Err(GraphemeIncomplete::InvalidOffset) => return Err(Error::InvalidRange),
            }
        }
    }
    /// Next extended grapheme boundary; CRLF is one unit under UAX 29.
    pub fn next(&mut self, offset: u64) -> Result<u64, Error> {
        self.boundary(offset, 1)
    }
    /// Previous extended grapheme boundary, including across chunk boundaries.
    pub fn previous(&mut self, offset: u64) -> Result<u64, Error> {
        self.boundary(offset, -1)
    }
    /// First valid caret boundary at or after an insertion endpoint.
    pub fn ceil(&mut self, offset: u64) -> Result<u64, Error> {
        if offset == 0 || offset == self.snapshot.len() {
            return Ok(offset);
        }
        let next = self.next(offset)?;
        let previous = self.previous(next)?;
        Ok(if previous == offset { offset } else { next })
    }
    /// Materialize only a bounded glyph; huge clusters become one labeled token.
    fn glyph(&mut self, start: u64, end: u64, column: u64) -> Result<Span, Error> {
        let text = if end - start > GLYPH_BYTES {
            "[cluster]".to_owned()
        } else {
            if start >= self.start as u64 && end <= (self.start + self.chunk.len()) as u64 {
                self.chunk[(start as usize - self.start)..(end as usize - self.start)].to_owned()
            } else {
                self.snapshot
                    .read_window_with_cancel(
                        ByteOffset(start),
                        (end - start).max(4) as usize,
                        self.cancel,
                    )?
                    .text()[..(end - start) as usize]
                    .to_owned()
            }
        };
        let mut unit = None;
        let (text, width) = if text == "\t" {
            (" ".repeat((4 - column % 4) as usize), 4 - column % 4)
        } else {
            let escaped = safe(&text);
            let width = escaped.width() as u64;
            if width == 0 {
                ("[zero]".to_owned(), 6)
            } else {
                if escaped == text && end - start <= GLYPH_BYTES {
                    unit = Some(((end - start) as u16, width as u16));
                }
                (escaped, width)
            }
        };
        Ok(Span {
            bytes: start..end,
            column,
            width,
            text,
            unit,
        })
    }
    /// Exact logical start/end, excluding a line's LF or CRLF terminator.
    pub fn line_bounds(&self, line: u64) -> Result<(u64, u64), Error> {
        let start = self.snapshot.locate_line(line, self.cancel)?.0;
        if line + 1 == self.snapshot.line_count() {
            return Ok((start, self.snapshot.len()));
        }
        let next = self.snapshot.locate_line(line + 1, self.cancel)?.0;
        let tail = self
            .snapshot
            .floor_scalar(ByteOffset(next.saturating_sub(2)))?
            .0
            .max(start);
        let window = self
            .snapshot
            // Rounding next-2 down can include a four-byte scalar followed by
            // LF (five bytes). Four bytes would omit the LF and panic below.
            .read_window_with_cancel(ByteOffset(tail), 8, self.cancel)?;
        let end = next
            - if window.text()[..(next - tail) as usize].ends_with("\r\n") {
                2
            } else {
                1
            };
        Ok((start, end))
    }

    /// Read the leading scalar at a grapheme boundary using the navigation window.
    fn leading_scalar(&mut self, offset: u64) -> Result<char, Error> {
        let offset = usize::try_from(offset).map_err(|_| Error::InvalidRange)?;
        if offset < self.start || offset >= self.start + self.chunk.len() {
            self.load(offset)?;
        }
        self.chunk[offset - self.start..]
            .chars()
            .next()
            .ok_or(Error::CorruptStorage)
    }

    /// The word that contains `offset` or touches it, within `line`.
    ///
    /// A word is a run of graphemes that begin with a Unicode word character
    /// (letters, digits, underscores and their combining marks), the rule
    /// Find's Whole word option uses. The result is the word that contains
    /// or starts at `offset`, or else the one that ends there; it is empty
    /// when no word character lies on either side.
    pub fn word_touching(&mut self, offset: u64, line: Range<u64>) -> Result<Range<u64>, Error> {
        let mut start = offset;
        while start > line.start {
            let previous = self.previous(start)?;
            if previous < line.start
                || !regex_syntax::is_word_character(self.leading_scalar(previous)?)
            {
                break;
            }
            start = previous;
        }
        let mut end = offset;
        while end < line.end && regex_syntax::is_word_character(self.leading_scalar(end)?) {
            end = self.next(end)?;
        }
        Ok(start..end)
    }

    /// Select whole alphanumeric graphemes and any underscore or hyphen between them.
    pub fn word_at(&mut self, offset: u64, line: Range<u64>) -> Result<Range<u64>, Error> {
        if offset == line.end {
            return Ok(offset..offset);
        }
        let target = self.leading_scalar(offset)?;
        if !target.is_alphanumeric() && !matches!(target, '_' | '-') {
            return Ok(offset..offset);
        }
        let mut start = offset;
        let mut left = offset;
        while left > line.start {
            left = self.previous(left)?;
            match self.leading_scalar(left)? {
                ch if ch.is_alphanumeric() => start = left,
                '_' | '-' => {}
                _ => break,
            }
        }
        let mut end = offset;
        let mut right = offset;
        while right < line.end {
            match self.leading_scalar(right)? {
                ch if ch.is_alphanumeric() => {
                    right = self.next(right)?;
                    end = right;
                }
                '_' | '-' => right = self.next(right)?,
                _ => break,
            }
        }
        if end > offset && (start < offset || target.is_alphanumeric()) {
            Ok(start..end)
        } else {
            Ok(offset..offset)
        }
    }
    /// Scan a logical line to a cell or byte target; only sparse checkpoints survive.
    fn scan(
        &mut self,
        line: u64,
        byte: Option<u64>,
        cell: Option<u64>,
        cache: &mut Checkpoints,
    ) -> Result<(u64, u64), Error> {
        cache.reset(self.snapshot.revision());
        let (start, end) = self.line_bounds(line)?;
        let (mut offset, mut column) = cache.best(line, byte, cell).unwrap_or((start, 0));
        let mut checkpoint = offset;
        while offset < end {
            if byte.is_some_and(|target| offset >= target)
                || cell.is_some_and(|target| column >= target)
            {
                break;
            }
            // Printable ASCII runs have one cell per byte. Leave their last byte
            // for the grapheme cursor when following Unicode could attach to it.
            if offset < self.start as u64 || offset >= (self.start + self.chunk.len()) as u64 {
                self.load(offset as usize)?;
            }
            let within = offset as usize - self.start;
            let ascii = self.chunk.as_bytes()[within..]
                .iter()
                .take_while(|byte| matches!(byte, b' '..=b'~'))
                .count() as u64;
            let available = ascii.min(end - offset);
            let safe_run = if offset + available == end {
                available
            } else {
                available.saturating_sub(1)
            };
            let run = safe_run
                .min(byte.map_or(u64::MAX, |target| target.saturating_sub(offset)))
                .min(cell.map_or(u64::MAX, |target| target.saturating_sub(column)));
            if run > 0 {
                offset += run;
                column = column.saturating_add(run);
                if offset - checkpoint >= WINDOW as u64 {
                    cache.insert(line, offset, column);
                    checkpoint = offset;
                }
                continue;
            }
            let next = self.next(offset)?.min(end);
            let glyph = self.glyph(offset, next, column)?;
            if let Some(target) = cell
                && column + glyph.width > target
            {
                return Ok(if (target - column) * 2 <= glyph.width {
                    (offset, column)
                } else {
                    (next, column + glyph.width)
                });
            }
            column = column.saturating_add(glyph.width);
            offset = next;
            if offset - checkpoint >= WINDOW as u64 {
                cache.insert(line, offset, column);
                checkpoint = offset;
            }
        }
        Ok((offset, column))
    }
    /// Cell coordinate of a valid caret, with a bounded checkpoint cache.
    pub(crate) fn grapheme_coordinates(&mut self, offset: u64) -> Result<(u64, u64), Error> {
        let line = self.snapshot.line_of_offset(ByteOffset(offset))?;
        Ok((line, self.scan_graphemes(line, Some(offset), None)?.1))
    }
    /// Clamp a logical grapheme ordinal to a line without depending on terminal cell widths.
    pub(crate) fn at_grapheme(&mut self, line: u64, ordinal: u64) -> Result<u64, Error> {
        Ok(self.scan_graphemes(line, None, Some(ordinal))?.0)
    }
    /// Count long ASCII runs in bulk and stream all other extended grapheme boundaries.
    fn scan_graphemes(
        &mut self,
        line: u64,
        byte: Option<u64>,
        ordinal: Option<u64>,
    ) -> Result<(u64, u64), Error> {
        let (mut offset, end) = self.line_bounds(line)?;
        let mut count = 0u64;
        while offset < end {
            if byte.is_some_and(|target| offset >= target)
                || ordinal.is_some_and(|target| count >= target)
            {
                break;
            }
            if offset < self.start as u64 || offset >= (self.start + self.chunk.len()) as u64 {
                self.load(offset as usize)?;
            }
            let within = offset as usize - self.start;
            let available = self.chunk.as_bytes()[within..]
                .iter()
                .take_while(|byte| matches!(byte, b' '..=b'~'))
                .count() as u64;
            let available = available.min(end - offset);
            let safe = if offset + available == end {
                available
            } else {
                available.saturating_sub(1)
            };
            let run = safe
                .min(byte.map_or(u64::MAX, |target| target.saturating_sub(offset)))
                .min(ordinal.map_or(u64::MAX, |target| target.saturating_sub(count)));
            if run != 0 {
                offset += run;
                count += run;
                continue;
            }
            let next = self.next(offset)?.min(end);
            if next <= offset {
                return Err(Error::CorruptStorage);
            }
            offset = next;
            count += 1;
        }
        Ok((offset, count))
    }
    /// Cell coordinate of a valid caret, with a bounded checkpoint cache.
    pub fn coordinates(
        &mut self,
        offset: u64,
        cache: &mut Checkpoints,
    ) -> Result<(u64, u64), Error> {
        let line = self.snapshot.line_of_offset(ByteOffset(offset))?;
        Ok((line, self.scan(line, Some(offset), None, cache)?.1))
    }
    /// Logical boundary closest to the requested cell on a line.
    pub fn at_column(
        &mut self,
        line: u64,
        column: u64,
        cache: &mut Checkpoints,
    ) -> Result<u64, Error> {
        Ok(self.scan(line, None, Some(column), cache)?.0)
    }
    /// Clamp an offset to the visible lines' actual ends, independent of a disposable layout job.
    pub fn clamp_left(
        &mut self,
        top: u64,
        height: u16,
        left: u64,
        cache: &mut Checkpoints,
    ) -> Result<u64, Error> {
        if left == 0 || height == 0 {
            return Ok(left);
        }
        let mut furthest = 0;
        for line in top..top
            .saturating_add(u64::from(height))
            .min(self.snapshot.line_count())
        {
            let (_, end) = self.line_bounds(line)?;
            let (byte, column) = self.scan(line, None, Some(left), cache)?;
            if column >= left || byte < end {
                return Ok(left);
            }
            furthest = furthest.max(column);
        }
        Ok(left.min(furthest))
    }
    /// Build only visible rows and spans, charging retained strings and descriptors.
    pub fn view(
        &mut self,
        request: ViewRequest,
        cache: &mut Checkpoints,
        layouts: &Arc<LayoutBudget>,
    ) -> Result<View, Error> {
        self.view_revealing_match(request, cache, None, layouts)
    }

    /// Reveal a match above the window while preparing the full document viewport.
    pub fn view_revealing_match(
        &mut self,
        request: ViewRequest,
        cache: &mut Checkpoints,
        search: Option<(u16, u64)>,
        layouts: &Arc<LayoutBudget>,
    ) -> Result<View, Error> {
        let mut lease = LayoutLease::acquire(self.cancel, layouts)?;
        let ViewRequest {
            position,
            mut top,
            mut left,
            width: full_width,
            height,
            reveal,
            generation,
            gutter,
        } = request;
        let gutter = gutter.min(full_width);
        // Text uses the columns right of the gutter.
        let width = full_width - gutter;
        cache.reset(self.snapshot.revision());
        let (line, column) = self.coordinates(position.caret, cache)?;
        if let Reveal::Context { cover } = reveal {
            let visible = height.saturating_sub(cover).max(1);
            let rows = u64::from(visible);
            let margin = (rows - 1 + 2) / 5;
            if line < top {
                top = line.saturating_sub(margin);
            } else if line >= top.saturating_add(rows) {
                top = line.saturating_sub(rows - 1 - margin);
                // Never scroll past what shows the last line.
                top = top.min(self.snapshot.line_count().saturating_sub(rows));
            }
        }
        if matches!(reveal, Reveal::Context { .. } | Reveal::Columns) {
            if column < left {
                left = column;
            } else if column >= left.saturating_add(width as u64) {
                left = column.saturating_sub(width.saturating_sub(1) as u64);
            }
        }
        if reveal == Reveal::Caret {
            let (visible, last) = if let Some((covered, last_byte)) = search {
                let visible = height.saturating_sub(covered).max(1);
                let last_byte = self.snapshot.floor_scalar(ByteOffset(last_byte))?;
                let last = self.snapshot.line_of_offset(last_byte)?;
                let last = if last.saturating_sub(line) < u64::from(visible) {
                    last.max(line)
                } else {
                    line
                };
                (visible, last)
            } else {
                (height, line)
            };
            if line < top {
                top = line;
            } else if last >= top.saturating_add(u64::from(visible)) {
                top = last.saturating_sub(u64::from(visible.saturating_sub(1)));
            }
            if column < left {
                left = column;
            } else if column >= left.saturating_add(width as u64) {
                left = column.saturating_sub(width.saturating_sub(1) as u64);
            }
        }
        top = top.min(self.snapshot.line_count().saturating_sub(1));
        let mut rows = Vec::new();
        let mut budget = 3 << 20;
        let mut furthest_column = 0;
        for number in top..top
            .saturating_add(height as u64)
            .min(self.snapshot.line_count())
        {
            let (_, end) = self.line_bounds(number)?;
            let (mut offset, mut col) = self.scan(number, None, Some(left), cache)?;
            furthest_column = furthest_column.max(col);
            // A nearest-boundary hit may choose the end of a partly clipped glyph.
            if col > left && offset > 0 {
                offset = self.previous(offset)?;
                col = self.scan(number, Some(offset), None, cache)?.1;
            }
            let mut spans: Vec<Span> = Vec::new();
            while offset < end && col < left.saturating_add(width as u64) {
                if offset < self.start as u64 || offset >= (self.start + self.chunk.len()) as u64 {
                    self.load(offset as usize)?;
                }
                let within = offset as usize - self.start;
                let ascii = self.chunk.as_bytes()[within..]
                    .iter()
                    .take_while(|byte| matches!(byte, b' '..=b'~'))
                    .count() as u64;
                let available = ascii.min(end - offset);
                let safe_run = if offset + available == end {
                    available
                } else {
                    available.saturating_sub(1)
                };
                let run = safe_run.min(left.saturating_add(width as u64).saturating_sub(col));
                let (next, glyph) = if run > 0 {
                    let next = offset + run;
                    (
                        next,
                        Span {
                            bytes: offset..next,
                            column: col,
                            width: run,
                            text: self.chunk[within..within + run as usize].to_owned(),
                            unit: Some((1, 1)),
                        },
                    )
                } else {
                    let next = self.next(offset)?.min(end);
                    (next, self.glyph(offset, next, col)?)
                };
                let merge = spans.last().is_some_and(|previous| {
                    let Some((bytes, cells)) =
                        previous.unit.filter(|unit| Some(*unit) == glyph.unit)
                    else {
                        return false;
                    };
                    // UnicodeWidthStr has cross-grapheme ligature rules (e.g.
                    // Arabic lam-alef). Joining runs must not change the map.
                    let bytes = usize::from(bytes);
                    let pair = format!(
                        "{}{}",
                        &previous.text[previous.text.len() - bytes..],
                        &glyph.text[..bytes]
                    );
                    pair.width() == usize::from(cells) * 2
                });
                let charge = if merge {
                    let previous = spans.last().expect("matching run");
                    let required = previous.text.len() + glyph.text.len();
                    if required > previous.text.capacity() {
                        // String's amortized byte allocation has an eight-byte minimum.
                        required.max(previous.text.capacity() * 2).max(8) - previous.text.capacity()
                    } else {
                        0
                    }
                } else {
                    reserve_slot(&mut spans, &mut budget, &mut lease)?;
                    glyph.text.capacity()
                };
                if charge > budget {
                    return Err(Error::ResourceLimit("visible layout budget"));
                }
                budget -= charge;
                lease.charge(charge);
                col = col.saturating_add(glyph.width);
                offset = next;
                if merge {
                    let previous = spans.last_mut().expect("matching run");
                    previous.bytes.end = glyph.bytes.end;
                    previous.width += glyph.width;
                    previous.text.push_str(&glyph.text);
                } else {
                    spans.push(glyph);
                }
            }
            // A row need not retain the Vec's spare descriptor slots. Packing
            // avoids a large terminal wasting most of its UI budget on capacity.
            let credit = (spans.capacity() - spans.len()) * std::mem::size_of::<Span>();
            let spans = spans.into_boxed_slice();
            budget += credit;
            lease.release(credit);
            reserve_slot(&mut rows, &mut budget, &mut lease)?;
            rows.push(Row { end, spans });
        }
        // If every visible line ended before the requested offset, the rows are
        // empty and remain correct at their furthest end. Clamp without scanning
        // unseen portions of long lines just to discover a global maximum width.
        if rows.iter().all(|row| row.spans.is_empty()) {
            left = left.min(furthest_column);
        }
        let cursor = (line >= top
            && line < top + height as u64
            && column >= left
            && column < left + width as u64)
            .then_some((
                (column.saturating_sub(left)) as u16,
                (line.saturating_sub(top)) as u16,
            ));
        Ok(View {
            _lease: lease,
            revision: self.snapshot.revision(),
            generation,
            width: full_width,
            height,
            top,
            left,
            rows,
            cursor,
            line,
            column,
            gutter,
        })
    }
}
/// One viewport request; revealing the caret is explicit so wheel scrolling stays put.
pub(crate) struct ViewRequest {
    pub position: Position,
    pub top: u64,
    pub left: u64,
    /// Cells of the whole document area, gutter included.
    pub width: u16,
    pub height: u16,
    pub reveal: Reveal,
    pub generation: u64,
    /// Cells taken by the line-number gutter at the left of `width`, from
    /// [`gutter_width`]; zero when no gutter is shown.
    pub gutter: u16,
}

/// How a layout scrolls to show the caret.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Reveal {
    /// Keep `top` and `left` (clamped to the document).
    #[default]
    None,
    /// Scroll as little as needed to show the caret, as caret movement does.
    Caret,
    /// Go To: a caret above the view lands about 20% down and one below it
    /// about 80% down, leaving context rows; a visible caret does not move
    /// the view vertically. `cover` rows at the bottom are hidden by an
    /// expanded Find window. Horizontally this is the same as [`Self::Caret`].
    Context { cover: u16 },
    /// Keep a caret that was visible in view horizontally, without scrolling
    /// vertically. Used when the gutter changes width.
    Columns,
}

impl Reveal {
    /// The stronger of two requests, so a deferred reveal is never weakened
    /// by a later, plainer one. Context beats Caret, which beats Columns.
    pub(crate) fn max(self, other: Self) -> Self {
        let rank = |reveal: Self| match reveal {
            Self::None => 0,
            Self::Columns => 1,
            Self::Caret => 2,
            Self::Context { .. } => 3,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// Fewest text columns the document keeps beside a line-number gutter; with
/// less room the gutter is hidden. The folder panel leaves the document the
/// same minimum.
pub(crate) const MIN_TEXT_COLUMNS: u16 = 20;

/// Digits a gutter reserves for a document of `lines` lines: at least 3, so
/// typing up to line 999 never shifts the text.
pub(crate) fn gutter_digits(lines: u64) -> u16 {
    (lines.max(1).ilog10() as u16 + 1).max(3)
}

/// Cells of the line-number gutter for a document of `lines` lines shown
/// `width` cells wide: the digits and one blank column, or zero when numbers
/// are off or fewer than [`MIN_TEXT_COLUMNS`] would remain for text.
pub(crate) fn gutter_width(lines: u64, width: u16, enabled: bool) -> u16 {
    let gutter = gutter_digits(lines) + 1;
    if enabled && width >= gutter.saturating_add(MIN_TEXT_COLUMNS) {
        gutter
    } else {
        0
    }
}
/// A bounded LRU of logical line/cell bookmarks, invalidated by content changes.
#[derive(Default)]
pub(crate) struct Checkpoints {
    revision: Option<Revision>,
    entries: VecDeque<(u64, u64, u64)>,
}
impl Checkpoints {
    /// Forget coordinates belonging to a previous content revision.
    pub fn reset(&mut self, revision: Revision) {
        if self.revision != Some(revision) {
            self.entries.clear();
            self.revision = Some(revision);
        }
    }
    /// Preserve bookmarks strictly before a committed replacement; later byte/line/cell mappings may change.
    pub fn edited(&mut self, expected: Revision, revision: Revision, start: u64) {
        // A cancelled/failed layout may never have populated this prior epoch.
        // Only bookmarks from the actual edit base can transfer to the result.
        self.reset(expected);
        self.entries.retain(|(_, byte, _)| *byte < start);
        self.revision = Some(revision);
    }
    /// Find the nearest earlier checkpoint without retaining metadata per line.
    fn best(&self, line: u64, byte: Option<u64>, cell: Option<u64>) -> Option<(u64, u64)> {
        self.entries
            .iter()
            .filter(|(l, b, c)| {
                *l == line && byte.is_none_or(|v| *b <= v) && cell.is_none_or(|v| *c <= v)
            })
            .max_by_key(|(_, b, _)| *b)
            .map(|(_, b, c)| (*b, *c))
    }
    /// Retain at most 256 sparse bookmarks.
    fn insert(&mut self, line: u64, byte: u64, column: u64) {
        if self.entries.len() == 256 {
            self.entries.pop_front();
        }
        self.entries.push_back((line, byte, column));
    }
}

/// `1234567` as `1,234,567`.
pub(crate) fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}

/// Escape terminal controls and bidi formatting without modifying underlying bytes.
pub(crate) fn safe(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch.is_control() || is_bidi_format(ch) {
            result.push_str(&format!("<U+{:04X}>", ch as u32));
        } else {
            result.push(ch);
        }
    }
    result
}

/// Direction-changing formatting that the editor displays as escaped text.
pub(crate) fn is_bidi_format(ch: char) -> bool {
    matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_numbers() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_240), "1,240");
        assert_eq!(grouped(100_000), "100,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    fn at(anchor: u64, caret: u64) -> Position {
        Position { anchor, caret }
    }

    /// A4: the three merge rules, touching selections staying apart, and the
    /// merged selection's extent, caret side and primary flag.
    #[test]
    fn selections_merge_only_when_they_meet() {
        // Two bare carets at one offset.
        let (set, sources) = Selections::normalized(&[at(3, 3), at(3, 3)], 1);
        assert_eq!((set.primary, set.len()), (at(3, 3), 1));
        assert_eq!(sources.len(), 1);
        // Sharing a byte: the union, with the primary's caret side.
        let (set, _) = Selections::normalized(&[at(0, 4), at(6, 2)], 1);
        assert_eq!((set.primary, set.len()), (at(6, 0), 1));
        let (set, _) = Selections::normalized(&[at(4, 0), at(2, 6)], 0);
        assert_eq!((set.primary, set.len()), (at(6, 0), 1));
        // Neither primary: the first selection's side.
        let (set, _) = Selections::normalized(&[at(4, 0), at(2, 6), at(9, 9)], 2);
        assert_eq!(set.extra.as_ref(), [at(6, 0)]);
        assert_eq!(set.primary, at(9, 9));
        // A bare caret inside or at either edge joins and takes the other's side.
        for caret in [2, 4, 6] {
            let (set, sources) = Selections::normalized(&[at(6, 2), at(caret, caret)], 1);
            assert_eq!((set.primary, set.len()), (at(6, 2), 1), "caret {caret}");
            assert_eq!(sources, [0]);
        }
        // Touching non-empty selections stay separate, in document order.
        let (set, sources) = Selections::normalized(&[at(2, 4), at(0, 2)], 0);
        assert_eq!(set.primary, at(2, 4));
        assert_eq!(set.extra.as_ref(), [at(0, 2)]);
        assert_eq!(sources, [1, 0]);
        assert_eq!(set.ordered(), (vec![at(0, 2), at(2, 4)], 1));
        // A chain collapses into one and stays primary.
        let (set, _) = Selections::normalized(&[at(0, 3), at(2, 5), at(4, 8), at(8, 8)], 3);
        assert_eq!((set.primary, set.len()), (at(0, 8), 1));
    }

    /// Lookup helpers used by the add-caret click and occurrence search.
    #[test]
    fn selections_report_containment_and_overlap() {
        let (set, _) = Selections::normalized(&[at(2, 4), at(8, 8)], 1);
        assert_eq!(set.containing(2), Some(0));
        assert_eq!(set.containing(4), Some(0));
        assert_eq!(set.containing(5), None);
        assert_eq!(set.containing(8), Some(1));
        assert!(set.overlaps(&(3..5)));
        assert!(!set.overlaps(&(4..8)));
        assert!(!set.overlaps(&(8..9)), "a bare caret holds no byte");
    }
    use crate::document::{Document, Edit, OpenOptions, TextRange};
    use unicode_segmentation::UnicodeSegmentation;
    /// Build a real disk-backed snapshot without normalizing any bytes.
    fn document(text: &str) -> Document {
        let mut doc = Document::new(OpenOptions::default()).unwrap();
        doc.apply(
            doc.revision(),
            [Edit {
                range: TextRange::new(0, 0).unwrap(),
                text,
            }],
            &Cancellation::default(),
        )
        .unwrap();
        doc
    }
    /// Chunk boundaries, reverse context, CRLF and long clusters agree with a contiguous oracle.
    #[test]
    fn chunked_graphemes_match_unicode_oracle() {
        for text in [
            "e\u{301}界👩‍👩‍👧‍👦\r\n\r\t🇺🇸🇨🇦".into(),
            format!("{}{}\r\nx", "a".repeat((64 << 10) - 1), "🇺🇸🇨🇦"),
            format!("a{}b", "\u{301}".repeat(40_000)),
        ] {
            let doc = document(&text);
            let snapshot = doc.snapshot().unwrap();
            let cancel = Cancellation::default();
            let mut reader = Text::new(&snapshot, &cancel);
            let boundaries: Vec<u64> = text
                .grapheme_indices(true)
                .map(|(i, _)| i as u64)
                .chain(std::iter::once(text.len() as u64))
                .collect();
            for pair in boundaries.windows(2) {
                assert_eq!(reader.next(pair[0]).unwrap(), pair[1]);
                assert_eq!(reader.previous(pair[1]).unwrap(), pair[0]);
            }
        }
    }
    /// Tab/wide/escaped glyph hits, preferred columns and line terminators share one mapping.
    #[test]
    fn cell_mapping_and_line_bounds() {
        let doc = document("a\t界e\u{301}\x1b\r\nshort\n");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let mut text = Text::new(&snapshot, &cancel);
        let mut cache = Checkpoints::default();
        assert_eq!(text.line_bounds(0).unwrap(), (0, 9));
        assert_eq!(text.at_column(0, 2, &mut cache).unwrap(), 1); // nearer before three-cell tab
        assert_eq!(text.at_column(0, 3, &mut cache).unwrap(), 2);
        assert_eq!(text.at_column(0, 5, &mut cache).unwrap(), 2); // wide glyph tie before
        assert_eq!(text.coordinates(5, &mut cache).unwrap(), (0, 6));
        assert_eq!(
            text.line_bounds(2).unwrap(),
            (snapshot.len(), snapshot.len())
        );
        let view = text
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 3,
                    width: 8,
                    height: 3,
                    reveal: Reveal::None,
                    gutter: 0,
                    generation: 7,
                },
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].hit(5), 2);
        assert!(view.rows[0].spans.iter().all(|g| !g.text.contains('\x1b')));
    }
    /// A2: the gutter reserves at least three digits and one blank cell,
    /// grows with the line count, and hides when fewer than 20 text columns
    /// would remain or numbers are off.
    #[test]
    fn gutter_width_follows_digits_and_room() {
        assert_eq!(gutter_width(1, 80, true), 4);
        assert_eq!(gutter_width(999, 80, true), 4);
        assert_eq!(gutter_width(1_000, 80, true), 5);
        assert_eq!(gutter_width(10_000_000, 80, true), 9);
        assert_eq!(gutter_width(5, 80, false), 0);
        assert_eq!(
            gutter_width(5, 24, true),
            4,
            "exactly 20 text columns remain"
        );
        assert_eq!(gutter_width(5, 23, true), 0, "19 would remain");
        assert_eq!(gutter_width(1_000, 24, true), 0);
        assert_eq!(gutter_width(0, 80, true), 4);
    }

    /// A3: a view with a gutter lays text out in the columns right of it:
    /// the caret, horizontal reveal and row spans use the text width.
    #[test]
    fn views_lay_text_out_beside_the_gutter() {
        let doc = document("abcdefghijklmnopqrstuvwxyz");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let mut text = Text::new(&snapshot, &cancel);
        let mut cache = Checkpoints::default();
        let request = |caret: u64, reveal: Reveal| ViewRequest {
            position: Position {
                caret,
                anchor: caret,
            },
            top: 0,
            left: 0,
            width: 14,
            height: 2,
            reveal,
            generation: 1,
            gutter: 4,
        };
        let view = text
            .view(
                request(3, Reveal::None),
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!((view.width, view.gutter), (14, 4));
        assert_eq!(view.cursor, Some((3, 0)), "relative to the text columns");
        let shown: u64 = view.rows[0].spans.iter().map(|span| span.width).sum();
        assert_eq!(shown, 10, "only the 10 text columns are prepared");
        // Revealing column 12 scrolls so it is the last of 10 text columns.
        let view = text
            .view(
                request(12, Reveal::Caret),
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.left, 3);
        assert_eq!(view.cursor, Some((9, 0)));
        // Columns keeps a caret in view horizontally without other changes.
        let view = text
            .view(
                request(12, Reveal::Columns),
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!((view.left, view.top), (3, 0));
    }

    /// Deferred reveals only ever strengthen: Context beats Caret beats Columns.
    #[test]
    fn reveal_max_keeps_the_stronger_request() {
        let context = Reveal::Context { cover: 2 };
        assert_eq!(Reveal::None.max(Reveal::Columns), Reveal::Columns);
        assert_eq!(Reveal::Columns.max(Reveal::Caret), Reveal::Caret);
        assert_eq!(Reveal::Caret.max(context), context);
        assert_eq!(context.max(Reveal::Caret), context);
        assert_eq!(Reveal::Caret.max(Reveal::None), Reveal::Caret);
    }

    /// A four-byte scalar immediately before LF needs five bytes of aligned tail context.
    #[test]
    fn supplementary_scalar_before_newline() {
        let doc = document("👩\n🇺\r\nlast");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let text = Text::new(&snapshot, &cancel);
        assert_eq!(text.line_bounds(0).unwrap(), (0, 4));
        assert_eq!(text.line_bounds(1).unwrap(), (5, 9));
        assert_eq!(text.line_bounds(2).unwrap(), (11, 15));
    }
    /// Bookmarks beyond 256 evict the oldest first, and lookups stay exact for the rest.
    #[test]
    fn checkpoints_evict_the_oldest_bookmarks_beyond_their_bound() {
        let mut cache = Checkpoints::default();
        for line in 0..300 {
            cache.insert(line, line * 1000 + 10, 7);
            cache.insert(line, line * 1000 + 20, 14);
        }
        assert_eq!(cache.entries.len(), 256);
        for line in 0..172 {
            assert_eq!(
                cache.best(line, None, None),
                None,
                "line {line} was evicted"
            );
        }
        for line in 172..300 {
            let base = line * 1000;
            assert_eq!(cache.best(line, None, None), Some((base + 20, 14)));
            assert_eq!(
                cache.best(line, Some(base + 19), None),
                Some((base + 10, 7))
            );
            assert_eq!(cache.best(line, None, Some(13)), Some((base + 10, 7)));
            assert_eq!(cache.best(line, Some(base + 9), None), None);
        }
    }
    /// A direct lookup and a later edit cannot reuse a cancelled layout's older revision.
    #[test]
    fn stale_checkpoints_cannot_survive_revision_changes() {
        let mut doc = document(&("\t".to_owned() + &"x".repeat(100_000)));
        let old = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let mut cache = Checkpoints::default();
        Text::new(&old, &cancel)
            .at_column(0, 90_000, &mut cache)
            .unwrap();
        assert!(!cache.entries.is_empty());
        doc.apply(
            doc.revision(),
            [Edit {
                range: TextRange::new(0, 1).unwrap(),
                text: "",
            }],
            &cancel,
        )
        .unwrap();
        let intermediate = doc.snapshot().unwrap();
        assert_eq!(
            Text::new(&intermediate, &cancel)
                .at_column(0, 90_000, &mut cache)
                .unwrap(),
            90_000
        );
        // Recreate a stale cache as if that revision's layout never began.
        Text::new(&old, &cancel)
            .at_column(0, 90_000, &mut cache)
            .unwrap();
        let expected = doc.revision();
        doc.apply(
            expected,
            [Edit {
                range: TextRange::new(100_000, 100_000).unwrap(),
                text: "!",
            }],
            &cancel,
        )
        .unwrap();
        cache.edited(expected, doc.revision(), 100_000);
        let latest = doc.snapshot().unwrap();
        assert_eq!(
            Text::new(&latest, &cancel)
                .at_column(0, 90_000, &mut cache)
                .unwrap(),
            90_000
        );
    }
    /// Scroll offsets clamp at actual text and cannot overflow hit/cursor arithmetic.
    #[test]
    fn horizontal_overscroll_clamps_without_losing_clipped_glyphs() {
        let doc = document("ab界\nshort");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        for (left, expected) in [(u64::MAX, 5), (3, 3)] {
            let view = Text::new(&snapshot, &cancel)
                .view(
                    ViewRequest {
                        position: Position::default(),
                        top: 0,
                        left,
                        width: 8,
                        height: 2,
                        reveal: Reveal::None,
                        gutter: 0,
                        generation: 1,
                    },
                    &mut Checkpoints::default(),
                    &LayoutBudget::shared(),
                )
                .unwrap();
            assert_eq!(view.left, expected);
            if left == 3 {
                assert_eq!(view.rows[0].spans[0].text, "界");
                assert_eq!(view.rows[0].hit(3), 2);
            }
        }
    }
    /// A read window inside one long line does not prevent later document lines filling the viewport.
    #[test]
    fn viewport_skips_the_offscreen_remainder_of_a_long_line() {
        let doc = document(&format!("{}\nnext\nlast", "x".repeat(1 << 20)));
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let mut cache = Checkpoints::default();
        let view = Text::new(&snapshot, &cancel)
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: 40,
                    height: 3,
                    reveal: Reveal::None,
                    gutter: 0,
                    generation: 1,
                },
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].spans.iter().map(|g| g.width).sum::<u64>(), 40);
        assert_eq!(
            view.rows[1]
                .spans
                .iter()
                .map(|g| g.text.as_str())
                .collect::<String>(),
            "next"
        );
        assert_eq!(
            view.rows[2]
                .spans
                .iter()
                .map(|g| g.text.as_str())
                .collect::<String>(),
            "last"
        );
    }

    /// A large ordinary terminal retains spans per row, rather than a record per ASCII character.
    #[test]
    fn large_viewport_uses_compact_ascii_spans() {
        let body = ("x".repeat(240) + "\n").repeat(80);
        let doc = document(&body);
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let view = Text::new(&snapshot, &cancel)
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: 240,
                    height: 80,
                    reveal: Reveal::None,
                    gutter: 0,
                    generation: 1,
                },
                &mut Checkpoints::default(),
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.rows.len(), 80);
        assert!(
            view.rows
                .iter()
                .all(|row| row.spans.len() == 1 && row.spans[0].width == 240)
        );
        assert_eq!(view.rows[40].hit(239), 40 * 241 + 239);
    }
    /// Large Unicode views retain runs, and every visible cell agrees with navigation.
    #[test]
    fn compact_unicode_runs_preserve_cell_mapping() {
        for unit in ["é", "e\u{301}", "界", "👩‍👧"] {
            let body = (unit.repeat(300) + "\n").repeat(100);
            let doc = document(&body);
            let snapshot = doc.snapshot().unwrap();
            let cancel = Cancellation::default();
            let mut text = Text::new(&snapshot, &cancel);
            let mut cache = Checkpoints::default();
            let view = text
                .view(
                    ViewRequest {
                        position: Position::default(),
                        top: 0,
                        left: 1,
                        width: 300,
                        height: 100,
                        reveal: Reveal::None,
                        gutter: 0,
                        generation: 1,
                    },
                    &mut cache,
                    &LayoutBudget::shared(),
                )
                .unwrap();
            assert!(view.rows.iter().all(|row| row.spans.len() == 1));
            for column in 1..301 {
                assert_eq!(
                    view.rows[0].hit(column),
                    text.at_column(0, column, &mut cache).unwrap(),
                    "{unit:?} column {column}"
                );
            }
        }
        let doc = document("لا");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let layouts = LayoutBudget::shared();
        let view = Text::new(&snapshot, &cancel)
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: 40,
                    height: 1,
                    reveal: Reveal::None,
                    gutter: 0,
                    generation: 1,
                },
                &mut Checkpoints::default(),
                &layouts,
            )
            .unwrap();
        assert_eq!(
            view.rows[0].spans.len(),
            2,
            "cross-grapheme ligature must not collapse cell widths"
        );
        assert!(layouts.high_water() <= 6 << 20);
    }
    /// One window holds at most two live layouts; a third waits until one is
    /// dropped. A separate window's budget is independent of the first.
    #[test]
    fn layout_budget_admits_two_live_views_per_window() {
        use std::sync::mpsc;
        let doc = document("one\ntwo\n");
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let request = || ViewRequest {
            position: Position::default(),
            top: 0,
            left: 0,
            width: 10,
            height: 2,
            reveal: Reveal::None,
            gutter: 0,
            generation: 1,
        };
        let view = |layouts: &Arc<LayoutBudget>| {
            Text::new(&snapshot, &cancel)
                .view(request(), &mut Checkpoints::default(), layouts)
                .unwrap()
        };
        let window = LayoutBudget::shared();
        let first = view(&window);
        let second = view(&window);
        // Another window is not blocked by the full one.
        drop(view(&LayoutBudget::shared()));
        let (done, finished) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let third = view(&window);
                done.send(()).unwrap();
                drop(third);
            });
            assert!(
                finished.recv_timeout(Duration::from_millis(100)).is_err(),
                "a third live layout was admitted"
            );
            drop(first);
            finished
                .recv_timeout(crate::test_support::timeout())
                .expect("dropping a view must release its slot");
        });
        drop(second);
        assert_eq!(window.live.load(Ordering::Acquire), 0);
    }

    /// Count real retained capacities independently, including tiny per-row vectors and mixed strides.
    #[test]
    fn retained_layout_allocations_are_fully_charged() {
        for (body, width, height) in [
            (("aé".repeat(150) + "\n").repeat(100), 300, 100),
            ("x\n".repeat(4096), 1, 4096),
        ] {
            let doc = document(&body);
            let snapshot = doc.snapshot().unwrap();
            let cancel = Cancellation::default();
            let view = Text::new(&snapshot, &cancel)
                .view(
                    ViewRequest {
                        position: Position::default(),
                        top: 0,
                        left: 0,
                        width,
                        height,
                        reveal: Reveal::None,
                        gutter: 0,
                        generation: 1,
                    },
                    &mut Checkpoints::default(),
                    &LayoutBudget::shared(),
                )
                .unwrap();
            assert_eq!(view.rows.len(), height as usize);
            let retained = view.rows.capacity() * std::mem::size_of::<Row>()
                + view
                    .rows
                    .iter()
                    .map(|row| {
                        row.spans.len() * std::mem::size_of::<Span>()
                            + row
                                .spans
                                .iter()
                                .map(|span| span.text.capacity())
                                .sum::<usize>()
                    })
                    .sum::<usize>();
            assert!(
                retained <= view._lease.charged,
                "{retained} > {}",
                view._lease.charged
            );
            assert!(view._lease.charged <= 3 << 20);
        }
    }

    /// Huge graphemes remain navigable and are represented by one bounded labeled glyph.
    #[test]
    fn huge_cluster_placeholder_and_cancellation() {
        let doc = document(&format!("a{}\nnext", "\u{301}".repeat(40_000)));
        let snapshot = doc.snapshot().unwrap();
        let cancel = Cancellation::default();
        let mut cache = Checkpoints::default();
        let view = Text::new(&snapshot, &cancel)
            .view(
                ViewRequest {
                    position: Position::default(),
                    top: 0,
                    left: 0,
                    width: 40,
                    height: 4,
                    reveal: Reveal::None,
                    gutter: 0,
                    generation: 1,
                },
                &mut cache,
                &LayoutBudget::shared(),
            )
            .unwrap();
        assert_eq!(view.rows[0].spans.len(), 1);
        assert_eq!(view.rows[0].spans[0].text, "[cluster]");
        assert!(view.rows[0].spans[0].bytes.end > 64 << 10);
        cancel.cancel();
        assert!(matches!(
            Text::new(&snapshot, &cancel).next(0),
            Err(Error::Cancelled)
        ));
    }
}
