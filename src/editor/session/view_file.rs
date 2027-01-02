//! What the editor writes beside the working files of a sleeping tab.
//!
//! Only the window that wrote it reads it, and only while it runs, so the
//! encoding carries no version: a sequence of little-endian 64-bit numbers.

use super::{undo_views::UndoViews, *};

/// The part of a tab's state that can be large, and that waking has to bring
/// back: the carets beside the primary one, and where the carets were before
/// and after every undo step. The primary caret and the scroll position are
/// saved with the session and stay in memory.
#[derive(Debug, Default, PartialEq)]
pub(super) struct ViewFile {
    extra: Arc<[Position]>,
    whole_word: bool,
    preferred_all: Vec<u64>,
    undo_views: UndoViews,
}

impl ViewFile {
    pub(super) fn of(state: &TabState) -> Self {
        Self {
            extra: state.screen.extra.clone(),
            whole_word: state.whole_word,
            preferred_all: state.preferred_all.clone(),
            undo_views: state.undo_views.clone(),
        }
    }

    pub(super) fn restore(self, state: &mut TabState) {
        state.screen.extra = self.extra;
        state.whole_word = self.whole_word;
        state.preferred_all = self.preferred_all;
        state.undo_views = self.undo_views;
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        out.positions(&self.extra);
        out.number(self.whole_word.into());
        out.number(self.preferred_all.len() as u64);
        for column in &self.preferred_all {
            out.number(*column);
        }
        let (steps, done, unseen) = self.undo_views.parts();
        out.number(done as u64);
        out.number(unseen as u64);
        out.number(steps.len() as u64);
        for (before, after) in steps {
            out.selections(before);
            out.selections(after);
        }
        out.0
    }

    /// Read what [`Self::encode`] wrote, for a document of `len` bytes. `None`
    /// when it is cut short, has something behind its end, or places a caret
    /// behind the end of the text.
    pub(super) fn decode(bytes: &[u8], len: u64) -> Option<Self> {
        let mut input = Reader(bytes);
        let extra = input.positions()?;
        let inside = |at: &Position| at.caret <= len && at.anchor <= len;
        if !extra.iter().all(inside) {
            return None;
        }
        let whole_word = input.flag()?;
        let columns = input.count(1)?;
        let preferred_all = (0..columns)
            .map(|_| input.number())
            .collect::<Option<_>>()?;
        let done = usize::try_from(input.number()?).ok()?;
        let unseen = usize::try_from(input.number()?).ok()?;
        // A step has two selection sets of at least four numbers each.
        let count = input.count(8)?;
        let steps = (0..count)
            .map(|_| Some((input.selections()?, input.selections()?)))
            .collect::<Option<_>>()?;
        let undo_views = UndoViews::from_parts(steps, done, unseen)?;
        input.0.is_empty().then_some(Self {
            extra,
            whole_word,
            preferred_all,
            undo_views,
        })
    }
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn number(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn position(&mut self, at: Position) {
        self.number(at.caret);
        self.number(at.anchor);
    }

    fn positions(&mut self, all: &[Position]) {
        self.number(all.len() as u64);
        for at in all {
            self.position(*at);
        }
    }

    fn selections(&mut self, set: &Selections) {
        self.position(set.primary);
        self.number(set.whole_word.into());
        self.positions(&set.extra);
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn number(&mut self) -> Option<u64> {
        let (value, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u64::from_le_bytes(*value))
    }

    fn flag(&mut self) -> Option<bool> {
        match self.number()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    /// The length of a list whose items take at least `numbers` numbers each.
    /// One that does not fit in the rest of the file is an error, found before
    /// anything is reserved for it.
    fn count(&mut self, numbers: usize) -> Option<usize> {
        let count = usize::try_from(self.number()?).ok()?;
        (count <= self.0.len() / 8 / numbers).then_some(count)
    }

    fn position(&mut self) -> Option<Position> {
        Some(Position {
            caret: self.number()?,
            anchor: self.number()?,
        })
    }

    fn positions(&mut self) -> Option<Arc<[Position]>> {
        let count = self.count(2)?;
        (0..count).map(|_| self.position()).collect()
    }

    fn selections(&mut self) -> Option<Selections> {
        Some(Selections {
            primary: self.position()?,
            whole_word: self.flag()?,
            extra: self.positions()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(caret: u64) -> Position {
        Position { caret, anchor: 1 }
    }

    fn sample() -> ViewFile {
        let mut undo_views = UndoViews::default();
        for step in 0..3 {
            let after = Selections {
                primary: at(step + 10),
                extra: [at(step + 20), at(step + 30)].into(),
                whole_word: step == 1,
            };
            undo_views.record(at(step).into(), after, 0);
        }
        undo_views.undo();
        ViewFile {
            extra: [at(3), at(7)].into(),
            whole_word: true,
            preferred_all: vec![4, 5, 6],
            undo_views,
        }
    }

    /// Everything comes back, including which steps were undone.
    #[test]
    fn a_view_survives_its_file() {
        // One where edits are undone that are older than all that have a view.
        let mut older = sample();
        for _ in 0..4 {
            older.undo_views.undo();
        }
        for view in [ViewFile::default(), sample(), older] {
            let bytes = view.encode();
            assert_eq!(ViewFile::decode(&bytes, 7), Some(view));
        }
    }

    /// A file that is cut short at any place, is longer, says it has more than
    /// there is, or places a caret behind the end of the text is refused.
    #[test]
    fn a_damaged_view_is_refused() {
        let bytes = sample().encode();
        assert!(ViewFile::decode(&bytes, 7).is_some());
        assert_eq!(ViewFile::decode(&bytes, 6), None, "a caret behind the end");
        for end in 0..bytes.len() {
            assert_eq!(ViewFile::decode(&bytes[..end], 7), None, "cut at {end}");
        }
        let longer = [&bytes[..], &[0]].concat();
        assert_eq!(ViewFile::decode(&longer, 7), None);
        for number in 0..bytes.len() / 8 {
            // Must neither panic nor reserve memory for the number it reads.
            let mut wrong = bytes.clone();
            wrong[number * 8..][..8].copy_from_slice(&u64::MAX.to_le_bytes());
            let _ = ViewFile::decode(&wrong, u64::MAX);
        }
        let mut counts = ViewFile::default().encode();
        counts[..8].copy_from_slice(&(1u64 << 40).to_le_bytes());
        assert_eq!(ViewFile::decode(&counts, 7), None);
    }
}
