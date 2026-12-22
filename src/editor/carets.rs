//! Several carets in one tab: the add-caret click, pasting at every caret,
//! the occurrence commands, and the underlines on other occurrences.
//!
//! The selection set itself is [`Selections`]; movement and editing over it
//! live in the parent module. Everything here runs on the editor worker.
use super::*;
use crate::search::{FIELD_BYTES, Query, ScanOptions, Verdict};
use std::ops::Range;

/// Status shown when an action would exceed [`MAX_SELECTIONS`].
const CARET_LIMIT: &str = "Caret limit reached (1,000)";
/// Status shown when an occurrence search finds nothing new.
const NO_MORE: &str = "No more occurrences";
/// Longest selected word, in bytes, whose other occurrences are underlined.
const HINT_NEEDLE_BYTES: u64 = 200;
/// Most underlined occurrences kept for one view, as for Find's highlights.
const HINT_LIMIT: usize = 256;
/// Largest visible text, in bytes, scanned for occurrences to underline.
/// Rows are whole lines, so a few very long lines could otherwise make
/// every layout scan megabytes.
const HINT_SCAN_BYTES: u64 = 1 << 20;

/// The three occurrence commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Occurrence {
    /// Add the next occurrence of the primary's text to the selections.
    Next,
    /// Replace the primary with the next occurrence.
    Skip,
    /// Select every occurrence in the document.
    All,
}

/// What decides the underlined occurrences, kept to skip recomputing it
/// when only the viewport moved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HintKey {
    revision: document::Revision,
    selections: Selections,
}

/// The selected word behind the current hints, if the selections qualify.
#[derive(Default)]
pub(super) struct HintState {
    key: Option<HintKey>,
    /// The word every selection holds, when hints apply to this key.
    needle: Option<String>,
}

impl Coordinator {
    /// Add a bare caret at `offset` and make it primary, or remove the
    /// selection that contains `offset` (edges included). The last selection
    /// is never removed, and the set never exceeds [`MAX_SELECTIONS`].
    ///
    /// Returns whether the primary was removed, so another selection, which
    /// may be off screen, took over and should be revealed.
    pub(super) fn toggle_caret(&mut self, offset: u64) -> bool {
        let set = self.tab.selections();
        let (mut all, primary) = set.ordered();
        let mut handed_over = false;
        let primary = match set.containing(offset) {
            Some(_) if all.len() == 1 => return false,
            Some(index) => {
                all.remove(index);
                handed_over = index == primary;
                // The selection before a removed primary takes over, or the
                // one after it when it was first.
                match index.cmp(&primary) {
                    std::cmp::Ordering::Less => primary - 1,
                    std::cmp::Ordering::Equal => index.saturating_sub(1),
                    std::cmp::Ordering::Greater => primary,
                }
            }
            None if all.len() >= MAX_SELECTIONS => {
                self.tab.screen.message = CARET_LIMIT.into();
                return false;
            }
            None => {
                all.push(Position {
                    caret: offset,
                    anchor: offset,
                });
                all.len() - 1
            }
        };
        let (set, _) = Selections::normalized(&all, primary);
        self.tab.set_selections(set);
        handed_over
    }

    /// Paste `spool` at every selection in one edit.
    ///
    /// With more than one selection and exactly as many pasted lines as
    /// selections, each selection receives one line, in document order,
    /// without its line ending. Otherwise every selection receives the whole
    /// text with its line endings converted to the document's.
    pub(super) fn paste(
        &mut self,
        spool: &Spool,
        authority: Option<(clipboard::Target, Cancellation)>,
    ) -> Result<(), Error> {
        let (ranges, primary) = self.selection_ranges();
        let replacement = match self.pasted_lines(spool, ranges.len())? {
            Some(lengths) => Replacement::Lines(spool, lengths),
            None => Replacement::Paste(spool),
        };
        self.edit_authorized(replacement, ranges, primary, authority)
    }

    /// The byte length of each pasted line when `spool` holds exactly
    /// `count` lines and `count` is at least two; `None` otherwise.
    ///
    /// Lines end at LF, CRLF or a bare CR, as terminal paste delivers them,
    /// and one final line ending is ignored. The spool is streamed, and the
    /// scan stops as soon as it holds too many lines.
    fn pasted_lines(&self, spool: &Spool, count: usize) -> Result<Option<Vec<u64>>, Error> {
        use std::io::Read;
        if count < 2 {
            return Ok(None);
        }
        let mut reader = spool.paste_reader(document::Newline::Lf);
        let mut buffer = vec![0; 64 << 10];
        let mut lengths = vec![0u64];
        loop {
            self.cancel.check()?;
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            let mut rest = &buffer[..read];
            while let Some(at) = memchr::memchr(b'\n', rest) {
                *lengths.last_mut().expect("line") += at as u64;
                lengths.push(0);
                if lengths.len() > count + 1 {
                    return Ok(None);
                }
                rest = &rest[at + 1..];
            }
            *lengths.last_mut().expect("line") += rest.len() as u64;
        }
        // An empty last entry means the text ended with a line ending.
        if lengths.len() > 1 && lengths.last() == Some(&0) {
            lengths.pop();
        }
        Ok((lengths.len() == count).then_some(lengths))
    }

    /// Read `range` of `snapshot` as text. The caller bounds its length.
    fn read_range(
        snapshot: &Snapshot,
        range: &Range<u64>,
        cancel: &Cancellation,
    ) -> Result<String, Error> {
        let mut text = String::with_capacity((range.end - range.start) as usize);
        let mut offset = range.start;
        while offset < range.end {
            let window = snapshot.read_window_with_cancel(
                ByteOffset(offset),
                (range.end - offset).clamp(4, 64 << 10) as usize,
                cancel,
            )?;
            let count = (range.end - offset).min(window.text().len() as u64) as usize;
            if count == 0 || !window.text().is_char_boundary(count) {
                return Err(Error::CorruptStorage);
            }
            text.push_str(&window.text()[..count]);
            offset += count as u64;
        }
        Ok(text)
    }

    /// Run one occurrence command on the active tab.
    ///
    /// *Expand:* while a selection is a bare caret (for [`Occurrence::All`],
    /// while the primary is), each bare caret grows to the word it is in or
    /// touches and the set enters whole-word mode. `Next` and `Skip` stop
    /// there. A bare caret with no word stays bare; once no caret can grow,
    /// such carets no longer hold up the search, unless the primary itself
    /// is one, which reports `No word at caret`. *Search:* otherwise the primary's text is the needle, matched
    /// exactly and, in whole-word mode, only as a whole word. `Next` and
    /// `Skip` take the first match after the primary that shares no byte
    /// with a selection, wrapping past the end of the document; `All` takes
    /// every match in the document that does not overlap the primary.
    ///
    /// The scan reads the document's current text in bounded chunks and can
    /// be cancelled; a cancelled or failed scan changes nothing.
    pub(super) fn occurrence(&mut self, kind: Occurrence) -> Result<(), Error> {
        if self.tab.screen.document.is_none() {
            return Ok(());
        }
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.navigation.clone(), self.navigation_epoch);
        if let Ok(mut active) = self.view_cancel.lock() {
            *active = cancel.clone();
        }
        let snapshot = self.snapshot()?;
        let mut set = self.tab.selections();
        let (mut all, primary) = set.ordered();
        let expand = match kind {
            Occurrence::All => all[primary].selection().is_empty(),
            _ => all.iter().any(|position| position.selection().is_empty()),
        };
        if expand {
            let mut text = Text::new(&snapshot, &cancel);
            let mut expanded = false;
            for (index, position) in all.iter_mut().enumerate() {
                if !position.selection().is_empty() {
                    continue;
                }
                let line = snapshot.line_of_offset(ByteOffset(position.caret))?;
                let (start, end) = text.line_bounds(line)?;
                let word = text.word_touching(position.caret, start..end)?;
                if !word.is_empty() {
                    *position = Position {
                        anchor: word.start,
                        caret: word.end,
                    };
                    expanded |= kind != Occurrence::All || index == primary;
                }
            }
            if expanded {
                (set, _) = Selections::normalized(&all, primary);
                set.whole_word = true;
                if kind != Occurrence::All {
                    return self.select_occurrences(set, "Ready", Reveal::Caret);
                }
            } else if set.primary.selection().is_empty() {
                self.tab.screen.message = "No word at caret".into();
                return self.layout(false);
            }
            // Otherwise only carets with no word are left bare. They cannot
            // expand, so they must not hold up the search from the primary.
        }
        let needle = set.primary.selection();
        if needle.end - needle.start > FIELD_BYTES as u64 {
            self.tab.screen.message = "Selection too long to match (4,096 bytes)".into();
            return self.layout(false);
        }
        let literal = Query {
            literal: Self::read_range(&snapshot, &needle, &cancel)?,
            match_case: true,
            whole_word: set.whole_word,
        }
        .compile()?;
        let whole_word = set.whole_word;
        if kind == Occurrence::All {
            let mut taken: Vec<Position> = Vec::new();
            let mut over = false;
            literal.scan_range(&snapshot, &cancel, ScanOptions::default(), 0, |found| {
                let (start, end) = (found.start().0, found.end().0);
                if start < needle.end && needle.start < end {
                    return Ok(Verdict::Skip);
                }
                if taken.len() + 1 >= MAX_SELECTIONS {
                    over = true;
                    return Ok(Verdict::Stop);
                }
                taken.push(Position {
                    anchor: start,
                    caret: end,
                });
                Ok(Verdict::Take)
            })?;
            drop(snapshot);
            if over {
                self.tab.screen.message = "More than 1,000 occurrences; use Find & Replace".into();
                return self.layout(false);
            }
            if taken.is_empty() {
                // Nothing to select: the selections stay as they are, apart
                // from a caret this press expanded to its word.
                return self.select_occurrences(set, "No other occurrences", Reveal::None);
            }
            let message = format!("{} occurrences selected", taken.len() + 1);
            taken.push(set.primary);
            let (mut set, _) = Selections::normalized(&taken, taken.len() - 1);
            set.whole_word = whole_word;
            // The primary stays put, so the view does not move.
            return self.select_occurrences(set, &message, Reveal::None);
        }
        if kind == Occurrence::Next && set.len() >= MAX_SELECTIONS {
            self.tab.screen.message = CARET_LIMIT.into();
            return self.layout(false);
        }
        // Forward from the primary to the end, then from the start up to it.
        let mut found: Option<Range<u64>> = None;
        let mut wrapped = false;
        for (from, stop_after) in [(needle.end, None), (0, Some(needle.start))] {
            literal.scan_range(
                &snapshot,
                &cancel,
                ScanOptions {
                    stop_after,
                    ..ScanOptions::default()
                },
                from,
                |candidate| {
                    let range = candidate.start().0..candidate.end().0;
                    if set.overlaps(&range) {
                        return Ok(Verdict::Skip);
                    }
                    found = Some(range);
                    Ok(Verdict::Stop)
                },
            )?;
            if found.is_some() {
                break;
            }
            wrapped = true;
        }
        drop(snapshot);
        let Some(found) = found else {
            self.tab.screen.message = NO_MORE.into();
            return self.layout(false);
        };
        let (mut all, primary) = set.ordered();
        if kind == Occurrence::Skip {
            all.remove(primary);
        }
        // Anchor at the start, caret at the end, so Shift+Right extends it.
        all.push(Position {
            anchor: found.start,
            caret: found.end,
        });
        let (mut set, _) = Selections::normalized(&all, all.len() - 1);
        set.whole_word = whole_word;
        let message = if wrapped {
            "Wrapped to the top"
        } else {
            "Ready"
        };
        self.select_occurrences(
            set,
            message,
            Reveal::Context {
                cover: self.search_cover,
            },
        )
    }

    /// Install the result of an occurrence command and lay the view out.
    fn select_occurrences(
        &mut self,
        set: Selections,
        message: &str,
        reveal: Reveal,
    ) -> Result<(), Error> {
        self.tab.set_selections(set);
        self.tab.pause_follow();
        self.tab.preferred = None;
        self.tab.preferred_all.clear();
        self.tab.screen.message = message.into();
        self.layout_with(reveal)
    }

    /// The word all selections hold, when occurrence hints apply to them.
    ///
    /// Hints need every selection to be non-empty and to hold the same text:
    /// exactly one word of at most [`HINT_NEEDLE_BYTES`] bytes, with no word
    /// character directly before or after any of the selections.
    fn hint_needle(
        snapshot: &Snapshot,
        set: &Selections,
        cancel: &Cancellation,
    ) -> Result<Option<String>, Error> {
        let primary = set.primary.selection();
        let length = primary.end - primary.start;
        if length == 0 || length > HINT_NEEDLE_BYTES {
            return Ok(None);
        }
        let needle = Self::read_range(snapshot, &primary, cancel)?;
        if !needle.chars().all(regex_syntax::is_word_character) {
            return Ok(None);
        }
        for position in std::iter::once(&set.primary).chain(set.extra.iter()) {
            let range = position.selection();
            if range.end - range.start != length {
                return Ok(None);
            }
            // A few bytes either side show the neighbouring characters.
            let start = snapshot
                .floor_scalar(ByteOffset(range.start.saturating_sub(4)))?
                .0;
            let end = (range.end + 4).min(snapshot.len());
            let window = snapshot.read_window_with_cancel(
                ByteOffset(start),
                (end - start) as usize,
                cancel,
            )?;
            let text = window.text();
            let (from, to) = ((range.start - start) as usize, (range.end - start) as usize);
            let Some(own) = text.get(from..to) else {
                return Ok(None);
            };
            let word = |ch: Option<char>| ch.is_some_and(regex_syntax::is_word_character);
            if own != needle
                || word(text[..from].chars().next_back())
                || word(text[to..].chars().next())
            {
                return Ok(None);
            }
        }
        Ok(Some(needle))
    }

    /// Recompute the underlined occurrences for the view just laid out.
    ///
    /// When the selections hold one word (see [`Self::hint_needle`]) and
    /// the setting is on, every whole-word occurrence of it in the visible
    /// rows that is not selected is published in [`Screen::hints`], up to
    /// [`HINT_LIMIT`]. [`Screen::hint_next`] names the one the next Select
    /// Next Occurrence would take, when that is one of them and lies after a
    /// primary that is itself at or below the top of the view.
    ///
    /// Only the visible rows are read, never the whole document. Hints are
    /// decoration: any failure simply shows none.
    pub(super) fn refresh_hints(&mut self) {
        let hints = self.visible_hints().unwrap_or_default();
        if hints.0.is_empty() && self.tab.screen.hints.is_empty() {
            self.tab.screen.hint_next = None;
            return;
        }
        self.tab.screen.hints = hints.0.into();
        self.tab.screen.hint_next = hints.1;
    }

    /// The hinted ranges for the current view, and the next occurrence.
    #[allow(
        clippy::type_complexity,
        reason = "one private pair returned to a single caller"
    )]
    fn visible_hints(&mut self) -> Result<(Vec<Range<u64>>, Option<Range<u64>>), Error> {
        let none = Ok((Vec::new(), None));
        if !self.occurrence_hints {
            return none;
        }
        let Some(view) = self.tab.screen.view.clone() else {
            return none;
        };
        let set = self.tab.selections();
        if set.primary.selection().is_empty() {
            return none;
        }
        let cancel = self
            .cancel
            .for_epoch(self.view_cancel.layout.clone(), self.layout_epoch);
        let snapshot = self.snapshot()?;
        let key = HintKey {
            revision: snapshot.revision(),
            selections: set.clone(),
        };
        if self.tab.hint.key.as_ref() != Some(&key) {
            self.tab.hint.needle = Self::hint_needle(&snapshot, &set, &cancel)?;
            self.tab.hint.key = Some(key);
        }
        let Some(needle) = self.tab.hint.needle.clone() else {
            return none;
        };
        let Some(last) = view.rows.last() else {
            return none;
        };
        let start = Text::new(&snapshot, &cancel).line_bounds(view.top)?.0;
        let end = last.end;
        if end.saturating_sub(start) > HINT_SCAN_BYTES {
            return none;
        }
        let whole = Query {
            literal: needle.clone(),
            match_case: true,
            whole_word: true,
        }
        .compile()?;
        let mut hints = Vec::new();
        // The visible rows are at most [`HINT_SCAN_BYTES`], so this scan
        // takes no search reservation: it must not compete with a running
        // Find or Replace for the shared budget on every layout.
        whole.scan_from(
            &snapshot,
            &cancel,
            ScanOptions {
                stop_after: Some(end),
                ..ScanOptions::default()
            },
            start,
            |found| {
                let range = found.start().0..found.end().0;
                if set.overlaps(&range) {
                    return Ok(Verdict::Skip);
                }
                hints.push(range);
                Ok(if hints.len() >= HINT_LIMIT {
                    Verdict::Stop
                } else {
                    Verdict::Take
                })
            },
            |_| {},
        )?;
        // The next occurrence is known only when the search for it, which
        // starts at the primary's end, runs wholly inside the scanned rows.
        let primary = set.primary.selection();
        let mut next = (primary.end >= start)
            .then(|| hints.iter().find(|hint| hint.start >= primary.end).cloned())
            .flatten();
        if let Some(candidate) = &next
            && !set.whole_word
        {
            // Outside whole-word mode the next press takes the text
            // anywhere: an earlier match inside a longer word wins.
            let anywhere = Query {
                literal: needle,
                match_case: true,
                whole_word: false,
            }
            .compile()?;
            let mut first = None;
            anywhere.scan_from(
                &snapshot,
                &cancel,
                ScanOptions {
                    stop_after: Some(candidate.start + 1),
                    ..ScanOptions::default()
                },
                primary.end,
                |found| {
                    let range = found.start().0..found.end().0;
                    if set.overlaps(&range) {
                        return Ok(Verdict::Skip);
                    }
                    first = Some(range);
                    Ok(Verdict::Stop)
                },
                |_| {},
            )?;
            if first.as_ref() != Some(candidate) {
                next = None;
            }
        }
        Ok((hints, next))
    }
}

#[cfg(test)]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "the tests compare lists of byte ranges, some holding one range"
)]
mod tests {
    use super::*;
    use crate::editor::tests::{contents, coordinator};
    use std::io::Read as _;

    /// A sized worker holding `text`, with one caret at the start.
    fn worker_with(text: &str) -> Coordinator {
        sized(coordinator(OpenOptions::default()), text)
    }

    fn sized(mut worker: Coordinator, text: &str) -> Coordinator {
        worker
            .action(Action::Size {
                width: 80,
                height: 10,
                generation: 0,
                search_cover: 0,
                numbers: false,
            })
            .unwrap();
        worker.action(Action::Insert(text.into())).unwrap();
        key(&mut worker, Command::Move(Movement::Start, false));
        worker
    }

    fn key(worker: &mut Coordinator, command: Command) {
        worker.action(Action::Command(command)).unwrap();
    }

    fn at(anchor: u64, caret: u64) -> Position {
        Position { anchor, caret }
    }

    /// Install selections directly; `primary` indexes `all`.
    fn select(worker: &mut Coordinator, all: &[Position], primary: usize) {
        let (set, _) = Selections::normalized(all, primary);
        worker.tab.set_selections(set);
        worker.layout(false).unwrap();
    }

    /// The selections in document order and the primary's index.
    fn selections(worker: &Coordinator) -> (Vec<Position>, usize) {
        worker.tab.selections().ordered()
    }

    fn carets(worker: &Coordinator) -> Vec<u64> {
        let (all, _) = selections(worker);
        assert!(all.iter().all(|position| position.selection().is_empty()));
        all.iter().map(|position| position.caret).collect()
    }

    fn ranges(worker: &Coordinator) -> Vec<Range<u64>> {
        selections(worker)
            .0
            .iter()
            .map(|position| position.selection())
            .collect()
    }

    fn click(worker: &mut Coordinator, caret: u64, extend: bool, gesture: PointerGesture) {
        let revision = worker.tab.info.as_ref().unwrap().revision;
        let document = worker.document().unwrap();
        worker
            .action(Action::Hit {
                caret,
                extend,
                generation: 0,
                document,
                revision,
                top: worker.tab.top,
                left: worker.tab.left,
                gesture,
            })
            .unwrap();
    }

    fn spool(text: &str) -> Arc<Spool> {
        let mut spool = Spool::new().unwrap();
        spool.append(text.as_bytes()).unwrap();
        Arc::new(spool)
    }

    fn clipboard(worker: &Coordinator) -> String {
        let mut text = String::new();
        worker
            .clipboard
            .as_ref()
            .unwrap()
            .reader()
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    /// A1: an add-caret click adds a bare primary caret, removes the caret
    /// or selection it lands on, never removes the last one, and is ignored
    /// against a changed view.
    #[test]
    fn add_caret_click_adds_and_removes() {
        let mut worker = worker_with("hello world\nsecond");
        click(&mut worker, 3, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(0, 0), at(3, 3)], 1));
        click(&mut worker, 14, false, PointerGesture::Toggle);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 0), at(3, 3), at(14, 14)], 2)
        );
        // On an existing caret: removed, and the one before takes over.
        click(&mut worker, 14, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(0, 0), at(3, 3)], 1));
        click(&mut worker, 0, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(3, 3)], 0));
        // The last one stays.
        click(&mut worker, 3, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(3, 3)], 0));
        // Anywhere inside a selection, edges included, removes it.
        for inside in [6, 8, 11] {
            select(&mut worker, &[at(0, 0), at(6, 11)], 0);
            click(&mut worker, inside, false, PointerGesture::Toggle);
            assert_eq!(selections(&worker), (vec![at(0, 0)], 0), "{inside}");
        }
        // Removing the first primary hands over to the next.
        select(&mut worker, &[at(2, 2), at(6, 6)], 0);
        click(&mut worker, 2, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(6, 6)], 0));
        // A click computed against an older view changes nothing.
        let document = worker.document().unwrap();
        let revision = worker.tab.info.as_ref().unwrap().revision;
        worker
            .action(Action::Hit {
                caret: 1,
                extend: false,
                generation: 7,
                document,
                revision,
                top: worker.tab.top,
                left: worker.tab.left,
                gesture: PointerGesture::Toggle,
            })
            .unwrap();
        assert_eq!(selections(&worker), (vec![at(6, 6)], 0));
        assert_eq!(
            worker.tab.screen.message,
            "Selection ignored: view changed; retry"
        );
    }

    /// A8: removing the primary hands over to a selection that may be off
    /// screen; the view then reveals it. Adding a caret never scrolls.
    #[test]
    fn removing_the_primary_reveals_the_new_one() {
        let text = (0..200).map(|n| format!("line {n}\n")).collect::<String>();
        let mut worker = worker_with(&text);
        let far = text.len() as u64 - 4;
        select(&mut worker, &[at(2, 2), at(far, far)], 1);
        worker.layout(true).unwrap();
        let top = worker.tab.top;
        assert!(top > 100, "the primary near the end is shown");
        click(&mut worker, far, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(2, 2)], 0));
        assert_eq!(worker.tab.top, 0, "the caret that took over is revealed");
        assert!(worker.tab.screen.view.as_ref().unwrap().cursor.is_some());

        // Adding a caret never scrolls, even where it lands outside the
        // columns: a click on a short line in a view scrolled sideways.
        let mut worker = worker_with(&format!("{}\nab\nab", "x".repeat(300)));
        worker.action(Action::Scroll(0, 40)).unwrap();
        assert_eq!(worker.tab.left, 40);
        click(&mut worker, 303, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(0, 0), at(303, 303)], 1));
        assert_eq!(worker.tab.left, 40, "an added caret does not scroll");
        // Removing a caret that is not the primary does not scroll either.
        click(&mut worker, 0, false, PointerGesture::Toggle);
        assert_eq!(selections(&worker), (vec![at(303, 303)], 0));
        assert_eq!(worker.tab.left, 40);
        // Nor does a click refused at the limit, with the primary off screen.
        let text = "ab\n".repeat(MAX_SELECTIONS + 5);
        let mut worker = worker_with(&text);
        let all: Vec<_> = (0..MAX_SELECTIONS as u64)
            .map(|n| at(n * 3, n * 3))
            .collect();
        select(&mut worker, &all, 0);
        worker.action(Action::Scroll(100, 0)).unwrap();
        let top = worker.tab.top;
        assert_eq!(top, 100);
        click(
            &mut worker,
            MAX_SELECTIONS as u64 * 3 + 1,
            false,
            PointerGesture::Toggle,
        );
        assert_eq!(worker.tab.screen.message, CARET_LIMIT);
        assert_eq!(worker.tab.top, top, "a refused click does not scroll");
    }

    /// P3: the set never grows past the limit, and says so.
    #[test]
    fn add_caret_click_stops_at_the_limit() {
        let mut worker = worker_with(&"ab ".repeat(MAX_SELECTIONS + 5));
        let all: Vec<_> = (0..MAX_SELECTIONS as u64)
            .map(|n| at(n * 3, n * 3))
            .collect();
        select(&mut worker, &all, 0);
        click(
            &mut worker,
            MAX_SELECTIONS as u64 * 3 + 1,
            false,
            PointerGesture::Toggle,
        );
        assert_eq!(worker.tab.selections().len(), MAX_SELECTIONS);
        assert_eq!(worker.tab.screen.message, CARET_LIMIT);
        assert!(CARET_LIMIT.contains("1,000") && MAX_SELECTIONS == 1000);
    }

    /// A plain click, a double-click and a line gesture place one selection;
    /// an extending click keeps the others and merges what it grows over.
    #[test]
    fn plain_gestures_leave_one_selection_and_extending_ones_keep_the_rest() {
        let mut worker = worker_with("one two three four");
        select(&mut worker, &[at(0, 0), at(4, 4), at(8, 8)], 2);
        click(&mut worker, 5, false, PointerGesture::Press(1));
        assert_eq!(selections(&worker), (vec![at(5, 5)], 0));
        select(&mut worker, &[at(0, 0), at(4, 4), at(8, 8)], 2);
        click(&mut worker, 5, false, PointerGesture::Press(2));
        click(
            &mut worker,
            5,
            false,
            PointerGesture::Select(2, ClickSelection::Word),
        );
        assert_eq!(selections(&worker), (vec![at(4, 7)], 0));
        select(&mut worker, &[at(0, 0), at(4, 4), at(8, 8)], 2);
        click(
            &mut worker,
            5,
            false,
            PointerGesture::Lines {
                press: 3,
                start: true,
            },
        );
        assert_eq!(selections(&worker), (vec![at(0, 18)], 0));
        // Shift-click or Alt-click: the primary extends from its anchor.
        select(&mut worker, &[at(0, 0), at(4, 4), at(8, 8), at(16, 16)], 1);
        click(&mut worker, 10, true, PointerGesture::Press(4));
        assert_eq!(
            selections(&worker),
            (vec![at(0, 0), at(4, 10), at(16, 16)], 1),
            "the caret at 8 is inside the grown primary"
        );
    }

    /// The single-caret result of `commands` from `start`, as the oracle
    /// for what each of several carets must do.
    fn alone(text: &str, start: Position, commands: &[Command]) -> Position {
        let mut worker = worker_with(text);
        select(&mut worker, &[start], 0);
        for &command in commands {
            key(&mut worker, command);
        }
        assert!(worker.tab.screen.extra.is_empty());
        worker.tab.screen.position
    }

    /// A3: for every movement, with and without Shift, each caret lands
    /// where a single caret at its position would, and the results merge.
    /// Carets cross line ends, stay at the document's edges, and collapse a
    /// selection to its start or end on Left or Right.
    #[test]
    fn every_caret_moves_as_a_single_caret_would() {
        let text = "ab\tc\r\n界界 x\n\nlonger line here\nend";
        let length = text.len() as u64;
        let starts = [
            at(0, 0),
            at(2, 2),
            at(4, 4),
            at(6, 9),
            at(14, 12),
            at(15, 15),
            at(22, 22),
            at(length, length),
        ];
        let movements = [
            Movement::Left,
            Movement::Right,
            Movement::Up,
            Movement::Down,
            Movement::Home,
            Movement::End,
            Movement::Start,
            Movement::Finish,
            Movement::PageUp,
            Movement::PageDown,
        ];
        for movement in movements {
            for extend in [false, true] {
                let command = Command::Move(movement, extend);
                let mut worker = worker_with(text);
                select(&mut worker, &starts, 3);
                key(&mut worker, command);
                let expected: Vec<_> = starts
                    .iter()
                    .map(|&start| alone(text, start, &[command]))
                    .collect();
                let (expected, _) = Selections::normalized(&expected, 3);
                assert_eq!(
                    selections(&worker),
                    expected.ordered(),
                    "{movement:?} extend {extend}"
                );
            }
        }
    }

    /// A3: each caret keeps its own preferred column over a run of
    /// vertical moves across a shorter line.
    #[test]
    fn each_caret_keeps_its_own_preferred_column() {
        let text = "0123456789\nab\n0123456789\nabcd\n0123456789";
        // One caret on each of three lines, so none meet on the way.
        let starts = [at(9, 9), at(20, 20), at(26, 26)];
        let down = Command::Move(Movement::Down, false);
        let up = Command::Move(Movement::Up, false);
        for run in [
            vec![down, down],
            vec![down, down, up],
            vec![down, down, down, down],
        ] {
            let mut worker = worker_with(text);
            select(&mut worker, &starts, 0);
            for &command in &run {
                key(&mut worker, command);
            }
            let expected: Vec<_> = starts
                .iter()
                .map(|&start| alone(text, start, &run))
                .collect();
            let (expected, _) = Selections::normalized(&expected, 0);
            assert_eq!(selections(&worker), expected.ordered(), "{run:?}");
        }
        // Left and Right turn three selections into carets on that side.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(0, 2), at(11, 13), at(14, 16)], 2);
        key(&mut worker, Command::Move(Movement::Left, false));
        assert_eq!(carets(&worker), [0, 11, 14]);
        select(&mut worker, &[at(0, 2), at(11, 13), at(14, 16)], 2);
        key(&mut worker, Command::Move(Movement::Right, false));
        assert_eq!(carets(&worker), [2, 13, 16]);
        // Document start gathers every caret into one.
        key(&mut worker, Command::Move(Movement::Start, false));
        assert_eq!(selections(&worker), (vec![at(0, 0)], 0));
    }

    /// A3: a movement is all or nothing. Failing each of its reads in turn,
    /// the carets are either all where they were or all moved, never a mix;
    /// and a failure after the first caret's text was read moves none.
    #[test]
    fn a_failed_movement_moves_no_caret() {
        /// Lets `allow` reads through once armed, then fails every read.
        #[derive(Debug, Default)]
        struct Fault {
            armed: AtomicBool,
            allow: AtomicUsize,
            failed: AtomicBool,
        }
        impl document::FaultInjector for Fault {
            fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
                if point != document::IoPoint::Read || !self.armed.load(Ordering::Acquire) {
                    return Ok(());
                }
                let allowed = self
                    .allow
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                        left.checked_sub(1)
                    });
                if allowed.is_ok() {
                    return Ok(());
                }
                self.failed.store(true, Ordering::Release);
                Err(std::io::Error::other("movement read failed"))
            }
        }
        let line = "x".repeat(40_000);
        let text = format!("{line}\n{line}\n{line}\n{line}\n{line}");
        // The carets are far apart, so each needs text the other did not read.
        let starts = [at(5, 5), at(120_010, 120_010)];
        let moved = [40_006, 160_011];
        let attempt = |allow: usize| {
            let fault = Arc::new(Fault::default());
            let mut worker = sized(
                coordinator(OpenOptions {
                    faults: Some(fault.clone()),
                    limits: crate::document::StorageLimits {
                        text_page_bytes: 4096,
                        text_cache_bytes: 8192,
                        ..crate::document::StorageLimits::default()
                    },
                    ..OpenOptions::default()
                }),
                &text,
            );
            select(&mut worker, &starts, 0);
            let before = selections(&worker);
            fault.allow.store(allow, Ordering::Release);
            fault.armed.store(true, Ordering::Release);
            let result = worker.action(Action::Command(Command::Move(Movement::Down, false)));
            fault.armed.store(false, Ordering::Release);
            let unmoved = selections(&worker) == before;
            if result.is_err() {
                assert!(fault.failed.load(Ordering::Acquire));
                // A failure while laying out the finished move leaves every
                // caret moved; anything earlier leaves every caret in place.
                assert!(
                    unmoved || carets(&worker) == moved,
                    "a partial move after {allow} reads: {:?}",
                    selections(&worker)
                );
            }
            (result.is_ok(), unmoved, worker)
        };
        let mut interrupted = 0;
        let mut allow = 0;
        let worker = loop {
            let (done, unmoved, worker) = attempt(allow);
            if done {
                break worker;
            }
            // A failure after at least one read that left every caret in
            // place: the move had started and was abandoned as a whole.
            interrupted += usize::from(unmoved && allow >= 1);
            allow += 1;
            assert!(allow < 10_000, "the move never completed");
        };
        assert!(interrupted >= 1, "no failure landed inside the move");
        assert_eq!(carets(&worker), moved);
    }

    /// A5: typed text, Tab and Enter appear at every caret, as one undo
    /// step that restores the text and the whole set.
    #[test]
    fn typing_acts_at_every_caret_in_one_undo_step() {
        let mut worker = worker_with("ab\r\ncd\r\nef");
        // Two carets on one line, one at each end of the document.
        select(&mut worker, &[at(0, 0), at(4, 4), at(5, 5), at(10, 10)], 1);
        let before = selections(&worker);
        worker.action(Action::Insert("XY".into())).unwrap();
        assert_eq!(contents(&mut worker), "XYab\r\nXYcXYd\r\nefXY");
        assert_eq!(
            selections(&worker),
            (vec![at(2, 2), at(8, 8), at(11, 11), at(18, 18)], 1)
        );
        let after = selections(&worker);
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "ab\r\ncd\r\nef");
        assert_eq!(selections(&worker), before);
        key(&mut worker, Command::Undo);
        assert_eq!(
            contents(&mut worker),
            "",
            "the multi-caret edit was one step"
        );
        key(&mut worker, Command::Redo);
        key(&mut worker, Command::Redo);
        assert_eq!(contents(&mut worker), "XYab\r\nXYcXYd\r\nefXY");
        assert_eq!(selections(&worker), after);
        // Enter uses the document's CRLF; Tab inserts a tab.
        key(&mut worker, Command::Newline);
        assert_eq!(
            contents(&mut worker),
            "XY\r\nab\r\nXY\r\ncXY\r\nd\r\nefXY\r\n"
        );
        key(&mut worker, Command::Tab);
        assert_eq!(
            contents(&mut worker),
            "XY\r\n\tab\r\nXY\r\n\tcXY\r\n\td\r\nefXY\r\n\t"
        );
        // Selections are replaced, and bare carets insert, in one edit.
        let mut worker = worker_with("one two one");
        select(&mut worker, &[at(0, 3), at(7, 7), at(8, 11)], 0);
        worker.action(Action::Insert("1".into())).unwrap();
        assert_eq!(contents(&mut worker), "1 two1 1");
        assert_eq!(selections(&worker), (vec![at(1, 1), at(6, 6), at(8, 8)], 0));
    }

    /// A5: Backspace and Delete remove a grapheme or the selection at each
    /// caret, treat CRLF as one unit, do nothing at the document's edges,
    /// and merge carets that meet.
    #[test]
    fn backspace_and_delete_act_at_every_caret() {
        let mut worker = worker_with("ab\r\ncd\r\nef");
        select(&mut worker, &[at(0, 0), at(4, 4), at(6, 9), at(10, 10)], 0);
        key(&mut worker, Command::Backspace);
        // Nothing at the start, the CRLF before `cd`, the selected
        // `\r\ne`, and `f`. The last two carets meet and merge.
        assert_eq!(contents(&mut worker), "abcd");
        assert_eq!(carets(&worker), [0, 2, 4]);
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "ab\r\ncd\r\nef");
        assert_eq!(ranges(&worker), [0..0, 4..4, 6..9, 10..10]);
        key(&mut worker, Command::Delete);
        // `a`, `c`, the selected `\r\ne`, and nothing at the end.
        assert_eq!(contents(&mut worker), "b\r\ndf");
        assert_eq!(carets(&worker), [0, 3, 4, 5]);
        // Adjacent carets delete adjacent graphemes and then merge.
        let mut worker = worker_with("abcdef");
        select(&mut worker, &[at(2, 2), at(3, 3)], 1);
        key(&mut worker, Command::Backspace);
        assert_eq!(contents(&mut worker), "adef");
        assert_eq!(selections(&worker), (vec![at(1, 1)], 0));
        // Nothing to delete at any caret: no edit and no undo step.
        let mut worker = worker_with("ab");
        key(&mut worker, Command::Move(Movement::Finish, false));
        let steps = worker.tab.undo_views.undoable();
        select(&mut worker, &[at(2, 2)], 0);
        click(&mut worker, 0, false, PointerGesture::Toggle);
        select(&mut worker, &[at(2, 2)], 0);
        key(&mut worker, Command::Delete);
        assert_eq!(worker.tab.undo_views.undoable(), steps);
    }

    /// A plain in-memory text with selections, for ASCII and LF: the edit
    /// and movement rules written out directly, sharing only the merge rule
    /// ([`Selections::normalized`], which has its own tests).
    struct Model {
        text: String,
        /// Selections in document order.
        all: Vec<Position>,
    }

    impl Model {
        fn merge(&mut self) {
            let (set, _) = Selections::normalized(&self.all, 0);
            self.all = set.ordered().0;
        }
        /// Replace each selection, last first so earlier offsets stay valid.
        fn replace(&mut self, ranges: Vec<Range<u64>>, inserted: &str) {
            let mut carets = Vec::new();
            let mut shift: i64 = 0;
            for range in &ranges {
                let caret = (range.start as i64 + shift) as u64 + inserted.len() as u64;
                carets.push(at(caret, caret));
                shift += inserted.len() as i64 - (range.end - range.start) as i64;
            }
            for range in ranges.iter().rev() {
                self.text
                    .replace_range(range.start as usize..range.end as usize, inserted);
            }
            self.all = carets;
            self.merge();
        }
        fn insert(&mut self, inserted: &str) {
            let ranges = self
                .all
                .iter()
                .map(|position| position.selection())
                .collect();
            self.replace(ranges, inserted);
        }
        fn delete(&mut self, backward: bool) {
            let length = self.text.len() as u64;
            let ranges: Vec<_> = self
                .all
                .iter()
                .map(|position| {
                    let range = position.selection();
                    if !range.is_empty() {
                        range
                    } else if backward {
                        range.start.saturating_sub(1)..range.end
                    } else {
                        range.start..(range.end + 1).min(length)
                    }
                })
                .collect();
            if ranges.iter().all(|range| range.is_empty()) {
                return;
            }
            self.replace(ranges, "");
        }
        fn step(&mut self, right: bool, extend: bool) {
            let length = self.text.len() as u64;
            for position in &mut self.all {
                let range = position.selection();
                let caret = if !extend && !range.is_empty() {
                    if right { range.end } else { range.start }
                } else if right {
                    (position.caret + 1).min(length)
                } else {
                    position.caret.saturating_sub(1)
                };
                position.move_to(caret, extend);
            }
            self.merge();
        }
    }

    /// A5: random multi-caret edit sequences, over bare carets and
    /// selections in both directions, match a simple in-memory model.
    #[test]
    fn random_multi_caret_edits_match_a_model() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        for round in 0..24 {
            let initial = "alpha beta\ngamma\n\ndelta epsilon\nzeta";
            let mut worker = worker_with(initial);
            let mut model = Model {
                text: initial.into(),
                all: Vec::new(),
            };
            for _ in 0..1 + random(5) {
                let caret = random(initial.len() as u64 + 1);
                model.all.push(at(caret, caret));
            }
            model.merge();
            select(&mut worker, &model.all, 0);
            for step in 0..60 {
                match random(9) {
                    0 => {
                        let text = ["x", "yz", "\n", " "][random(4) as usize];
                        worker.action(Action::Insert(text.into())).unwrap();
                        model.insert(text);
                    }
                    1 => {
                        key(&mut worker, Command::Newline);
                        model.insert("\n");
                    }
                    2 => {
                        key(&mut worker, Command::Backspace);
                        model.delete(true);
                    }
                    3 => {
                        key(&mut worker, Command::Delete);
                        model.delete(false);
                    }
                    choice => {
                        let (right, extend) = (choice % 2 == 0, choice >= 6);
                        let movement = if right {
                            Movement::Right
                        } else {
                            Movement::Left
                        };
                        key(&mut worker, Command::Move(movement, extend));
                        model.step(right, extend);
                    }
                }
                assert_eq!(
                    contents(&mut worker),
                    model.text,
                    "round {round} step {step}"
                );
                assert_eq!(
                    selections(&worker).0,
                    model.all,
                    "round {round} step {step}"
                );
            }
        }
    }

    /// Fails the next storage write once armed.
    #[derive(Debug, Default)]
    struct WriteFault(AtomicBool);
    impl document::FaultInjector for WriteFault {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point == document::IoPoint::Write && self.0.swap(false, Ordering::AcqRel) {
                Err(std::io::Error::other("injected write failure"))
            } else {
                Ok(())
            }
        }
    }

    /// A6: a failed multi-caret insert, paste or cut leaves the text, the
    /// selections, the undo history and the previous clipboard unchanged;
    /// a read-only tab refuses each and keeps its set.
    #[test]
    fn a_failed_multi_caret_edit_changes_nothing() {
        let fault = Arc::new(WriteFault::default());
        let mut worker = sized(
            coordinator(OpenOptions {
                faults: Some(fault.clone()),
                ..OpenOptions::default()
            }),
            "old one two one",
        );
        select(&mut worker, &[at(0, 3)], 0);
        key(&mut worker, Command::Copy);
        select(&mut worker, &[at(4, 7), at(12, 15)], 1);
        let before = selections(&worker);
        let steps = worker.tab.undo_views.undoable();
        let unchanged = |worker: &mut Coordinator| {
            assert_eq!(contents(worker), "old one two one");
            assert_eq!(selections(worker), before);
            assert_eq!(worker.tab.undo_views.undoable(), steps);
            assert_eq!(clipboard(worker), "old");
        };
        fault.0.store(true, Ordering::Release);
        assert!(worker.action(Action::Insert("X".into())).is_err());
        unchanged(&mut worker);
        fault.0.store(true, Ordering::Release);
        assert!(worker.action(Action::Paste(spool("p\nq"))).is_err());
        unchanged(&mut worker);
        fault.0.store(true, Ordering::Release);
        assert!(worker.action(Action::Command(Command::Cut)).is_err());
        unchanged(&mut worker);
        // Invalid pasted bytes fail while staging the second record.
        assert!(
            worker
                .action(Action::Paste({
                    let mut invalid = Spool::new().unwrap();
                    invalid.append(b"ok\n\xff").unwrap();
                    Arc::new(invalid)
                }))
                .is_err()
        );
        unchanged(&mut worker);
        // Read-only: every edit is refused and the set is kept.
        worker.tab.capability = crate::search::Capability::ReadOnly;
        for action in [
            Action::Insert("X".into()),
            Action::Paste(spool("p\nq")),
            Action::Command(Command::Cut),
            Action::Command(Command::Backspace),
            Action::Command(Command::Newline),
        ] {
            assert!(matches!(worker.action(action), Err(Error::ReadOnly)));
            unchanged(&mut worker);
        }
        key(&mut worker, Command::Copy);
        assert_eq!(clipboard(&worker), "one\none");
    }

    /// A7: Copy joins the non-empty selections top to bottom with the
    /// document's line ending; Cut removes exactly those in one undo step.
    #[test]
    fn copy_and_cut_join_the_selections() {
        let mut worker = worker_with("one two\r\nthree four");
        select(&mut worker, &[at(15, 19), at(0, 3), at(5, 5), at(9, 14)], 0);
        key(&mut worker, Command::Copy);
        assert_eq!(clipboard(&worker), "one\r\nthree\r\nfour");
        let steps = worker.tab.undo_views.undoable();
        key(&mut worker, Command::Cut);
        assert_eq!(clipboard(&worker), "one\r\nthree\r\nfour");
        assert_eq!(contents(&mut worker), " two\r\n ");
        assert_eq!(
            carets(&worker),
            [0, 2, 6, 7],
            "the bare caret kept its place"
        );
        assert_eq!(worker.tab.undo_views.undoable(), steps + 1);
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "one two\r\nthree four");
        // A document without a line ending joins with the default, LF.
        let mut worker = worker_with("one two");
        select(&mut worker, &[at(0, 3), at(4, 7)], 0);
        key(&mut worker, Command::Copy);
        assert_eq!(clipboard(&worker), "one\ntwo");
        // Only bare carets: nothing to copy.
        select(&mut worker, &[at(0, 0), at(4, 4)], 0);
        key(&mut worker, Command::Copy);
        assert_eq!(worker.tab.screen.message, "No selection");
        assert_eq!(clipboard(&worker), "one\ntwo");
    }

    /// A7: Paste gives each selection one line when the line count equals
    /// the selection count, and the whole text otherwise.
    #[test]
    fn paste_distributes_lines_or_repeats_the_text() {
        let paste = |pasted: &str| {
            let mut worker = worker_with("a b c");
            select(&mut worker, &[at(0, 1), at(2, 3), at(4, 5)], 2);
            worker.action(Action::Paste(spool(pasted))).unwrap();
            contents(&mut worker)
        };
        assert_eq!(paste("1\n2\n3"), "1 2 3");
        assert_eq!(
            paste("1\n2\n3\n"),
            "1 2 3",
            "one final line ending is ignored"
        );
        assert_eq!(paste("1\r\n22\r\n333\r\n"), "1 22 333");
        assert_eq!(paste("1\r2\r3"), "1 2 3", "terminal paste sends bare CR");
        assert_eq!(paste("1\n\n3"), "1  3", "an empty middle line is a line");
        assert_eq!(paste("1\n2"), "1\n2 1\n2 1\n2");
        assert_eq!(paste("1\n2\n3\n4"), "1\n2\n3\n4 1\n2\n3\n4 1\n2\n3\n4");
        assert_eq!(paste("1\n2\n3\n\n"), "1\n2\n3\n\n 1\n2\n3\n\n 1\n2\n3\n\n");
        assert_eq!(paste("x"), "x x x");
        // One selection never distributes.
        let mut worker = worker_with("a");
        worker.action(Action::Paste(spool("1\n2"))).unwrap();
        assert_eq!(contents(&mut worker), "1\n2a");
        // The internal clipboard round-trips several selections in place.
        let mut worker = worker_with("one two\nx y");
        select(&mut worker, &[at(0, 3), at(4, 7)], 0);
        key(&mut worker, Command::Copy);
        select(&mut worker, &[at(8, 9), at(10, 11)], 0);
        key(&mut worker, Command::Paste);
        assert_eq!(contents(&mut worker), "one two\none two");
        let steps = worker.tab.undo_views.undoable();
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "one two\nx y");
        assert_eq!(worker.tab.undo_views.undoable(), steps - 1);
    }

    /// A7 guard: a delayed cut or paste is bound to the whole selection set
    /// it was issued for, not only to the primary.
    #[test]
    fn a_clipboard_target_covers_every_selection() {
        let mut worker = worker_with("one two three");
        select(&mut worker, &[at(0, 3), at(4, 7)], 0);
        let target = worker.clipboard_target().unwrap();
        // Same primary, different other selection.
        select(&mut worker, &[at(0, 3), at(8, 13)], 0);
        assert_ne!(worker.clipboard_target(), Some(target.clone()));
        let (ranges, primary) = worker.selection_ranges();
        let stale = worker.edit_authorized(
            Replacement::Text(String::new()),
            ranges,
            primary,
            Some((target, Cancellation::default())),
        );
        assert!(matches!(stale, Err(Error::Cancelled)));
        assert_eq!(contents(&mut worker), "one two three");
        assert_eq!(ranges_of(&worker), [0..3, 8..13]);
    }

    fn ranges_of(worker: &Coordinator) -> Vec<Range<u64>> {
        ranges(worker)
    }

    /// A10: Escape first drops the other selections, then clears the
    /// primary's; Select All and Go To leave one; Undo restores the set.
    #[test]
    fn single_caret_actions_drop_the_other_selections() {
        let mut worker = worker_with("one two\nthree\nfour");
        select(&mut worker, &[at(0, 3), at(4, 7), at(8, 8)], 1);
        worker.action(Action::ClearSelection).unwrap();
        assert_eq!(selections(&worker), (vec![at(4, 7)], 0));
        worker.action(Action::ClearSelection).unwrap();
        assert_eq!(selections(&worker), (vec![at(7, 7)], 0));
        select(&mut worker, &[at(0, 3), at(4, 7), at(8, 8)], 1);
        key(&mut worker, Command::SelectAll);
        assert_eq!(selections(&worker), (vec![at(0, 18)], 0));
        select(&mut worker, &[at(0, 3), at(4, 7), at(8, 8)], 1);
        worker
            .action(Action::GoTo(crate::go_to::parse("+1").unwrap()))
            .unwrap();
        assert_eq!(worker.tab.selections().len(), 1);
        assert_eq!(worker.tab.screen.view.as_ref().unwrap().line, 1);
    }

    /// A10: Find, Find Previous, Replace Next, Replace All and opening a
    /// result drop the other selections as they start, even when nothing
    /// matches; the passes that only highlight or list matches keep them.
    #[test]
    fn find_and_replace_work_from_one_selection() {
        use crate::editor::search::{Operation, SearchRequest};
        let request = |operation, literal: &str| SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: literal.into(),
                ..Query::default()
            },
            replacement: "x".into(),
            all: false,
            operation,
            browse: false,
            expected: None,
            folder: None,
            count: None,
        };
        let three = [at(0, 3), at(4, 7), at(8, 8)];
        for operation in [Operation::Decorate, Operation::List] {
            let mut worker = worker_with("one two three one");
            select(&mut worker, &three, 1);
            worker
                .action(Action::Search(request(operation, "one")))
                .unwrap();
            assert_eq!(worker.tab.selections().len(), 3, "{operation:?}");
        }
        for operation in [
            Operation::First,
            Operation::Next,
            Operation::Previous,
            Operation::ReplaceNext,
            Operation::ReplaceAll,
        ] {
            // No match at all: the others still go, and the primary stays.
            let mut worker = worker_with("one two three one");
            select(&mut worker, &three, 1);
            worker
                .action(Action::Search(request(operation, "absent")))
                .unwrap();
            assert_eq!(
                selections(&worker),
                (vec![at(4, 7)], 0),
                "{operation:?} without a match"
            );
        }
    }

    /// A10: the line jump used for Find results and an Undo that has no
    /// recorded selections both leave the primary alone.
    #[test]
    fn line_jumps_and_unrecorded_undo_keep_one_selection() {
        let mut worker = worker_with("one two\nthree\nfour");
        select(&mut worker, &[at(0, 3), at(4, 7), at(8, 8)], 1);
        worker.go_to_line(2).unwrap();
        assert_eq!(selections(&worker), (vec![at(14, 14)], 0));
        // Storage still holds an undo step, but its selections are gone.
        worker.action(Action::Insert("X".into())).unwrap();
        select(&mut worker, &[at(0, 3), at(4, 7), at(15, 15)], 2);
        worker.tab.undo_views.clear();
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "one two\nthree\nfour");
        assert_eq!(worker.tab.selections().len(), 1);
    }

    /// A10: each tab keeps its own set across a tab switch, and a live tab
    /// that grows keeps every caret.
    #[test]
    fn tabs_keep_their_own_selections() {
        let mut worker = worker_with("one two three");
        select(&mut worker, &[at(0, 3), at(4, 7)], 1);
        let first = worker.tab.screen.tab.unwrap();
        let kept = selections(&worker);
        worker.action(Action::New).unwrap();
        assert_eq!(worker.tab.selections().len(), 1);
        worker.action(Action::Insert("other".into())).unwrap();
        worker.action(Action::Switch(first)).unwrap();
        assert_eq!(selections(&worker), kept);
    }

    /// B1: the first press from a bare caret selects the word it is in or
    /// touches and searches nothing; several carets each take their word.
    #[test]
    fn select_next_expands_bare_carets_to_words() {
        let text = "my-file_name _private  x2 foo";
        for (caret, word) in [
            (0, 0..2),
            (1, 0..2),
            (2, 0..2),
            (3, 3..12),
            (7, 3..12),
            (12, 3..12),
            (13, 13..21),
            (15, 13..21),
            (23, 23..25),
        ] {
            let mut worker = worker_with(text);
            select(&mut worker, &[at(caret, caret)], 0);
            key(&mut worker, Command::SelectNextOccurrence);
            assert_eq!(ranges(&worker), [word], "caret {caret}");
            assert!(worker.tab.whole_word);
        }
        // Between two spaces there is no word.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(22, 22)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(22, 22)], 0));
        assert_eq!(worker.tab.screen.message, "No word at caret");
        assert!(!worker.tab.whole_word);
        // Several bare carets each expand; a selection is left alone.
        let mut worker = worker_with(text);
        select(
            &mut worker,
            &[at(1, 1), at(22, 22), at(24, 24), at(26, 28)],
            2,
        );
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 2), at(22, 22), at(23, 25), at(26, 28)], 2)
        );
        // Skip from a bare caret expands in the same way.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(27, 27)], 0);
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(ranges(&worker), [26..29]);
    }

    /// B2: repeated presses add occurrences after the primary in document
    /// order, wrap with a message, and end with `No more occurrences`.
    #[test]
    fn select_next_adds_occurrences_and_wraps() {
        let text = "foo bar\nfoobar foo_bar foo-bar\nFoo foo";
        let mut worker = worker_with(text);
        // Start on the last `foo`, so the search has to wrap.
        select(&mut worker, &[at(36, 36)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(35, 38)], 0));
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(35, 38)], 0));
        assert_eq!(worker.tab.screen.message, "Wrapped to the top");
        // Whole words only: `foobar` and `foo_bar` are passed over, the
        // `foo` in `foo-bar` is taken, and `Foo` never matches.
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 3), at(23, 26), at(35, 38)], 1)
        );
        assert_eq!(worker.tab.screen.message, "Ready");
        let all = selections(&worker);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), all);
        assert_eq!(worker.tab.screen.message, NO_MORE);
        // A selection the user made matches the text anywhere.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(0, 3)], 0);
        for expected in [8..11, 15..18, 23..26, 35..38] {
            key(&mut worker, Command::SelectNextOccurrence);
            assert_eq!(worker.tab.screen.position.selection(), expected);
            assert!(!worker.tab.whole_word);
        }
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(worker.tab.screen.message, NO_MORE);
        assert_eq!(worker.tab.selections().len(), 5);
    }

    /// B2: needles spanning lines, CRLF pairs, adjacent and overlapping
    /// candidates, an over-long needle and a full set.
    #[test]
    fn select_next_handles_edge_needles() {
        // A needle spanning two lines.
        let mut worker = worker_with("a\nb a\nb");
        select(&mut worker, &[at(0, 3)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [0..3, 4..7]);
        // A match never starts or ends inside a CRLF pair.
        let mut worker = worker_with("x\n \r\n \n");
        select(&mut worker, &[at(1, 2)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(
            ranges(&worker),
            [1..2, 6..7],
            "the LF of the CRLF is not a match"
        );
        // Adjacent occurrences are both selected and stay separate.
        let mut worker = worker_with("aaaa");
        select(&mut worker, &[at(0, 2)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [0..2, 2..4]);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(worker.tab.screen.message, NO_MORE);
        // A candidate that overlaps a selection is passed over.
        let mut worker = worker_with("aaa");
        select(&mut worker, &[at(1, 3)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [1..3]);
        assert_eq!(worker.tab.screen.message, NO_MORE);
        // A single space is a valid needle.
        let mut worker = worker_with("a b c");
        select(&mut worker, &[at(1, 2)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [1..2, 3..4]);
        // Longer than Find's field limit.
        let long = "x".repeat(FIELD_BYTES + 1);
        let mut worker = worker_with(&format!("{long} {long}"));
        select(&mut worker, &[at(0, FIELD_BYTES as u64 + 1)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(worker.tab.selections().len(), 1);
        assert_eq!(
            worker.tab.screen.message,
            "Selection too long to match (4,096 bytes)"
        );
        // A full set adds nothing.
        let mut worker = worker_with(&"ab ".repeat(MAX_SELECTIONS + 5));
        let all: Vec<_> = (0..MAX_SELECTIONS as u64)
            .map(|n| at(n * 3, n * 3 + 2))
            .collect();
        select(&mut worker, &all, MAX_SELECTIONS - 1);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(worker.tab.selections().len(), MAX_SELECTIONS);
        assert_eq!(worker.tab.screen.message, CARET_LIMIT);
    }

    /// B1/B2: a bare caret with no word stays bare and does not hold up
    /// later presses, which search from the primary; only a primary with
    /// no word reports `No word at caret`.
    #[test]
    fn a_caret_without_a_word_does_not_stall_the_search() {
        let text = "foo  foo foo";
        let mut worker = worker_with(text);
        // The second caret sits between the two spaces.
        select(&mut worker, &[at(1, 1), at(4, 4)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(4, 4)], 0));
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 3), at(4, 4), at(5, 8)], 2),
            "the next whole word is added past the bare caret"
        );
        assert!(worker.tab.whole_word);
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 3), at(4, 4), at(9, 12)], 2)
        );
        // The primary itself has no word: nothing to search for.
        select(&mut worker, &[at(0, 3), at(4, 4)], 1);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(4, 4)], 1));
        assert_eq!(worker.tab.screen.message, "No word at caret");
    }

    /// B5: Select all that finds no other occurrence leaves the other
    /// selections alone.
    #[test]
    fn select_all_without_another_occurrence_keeps_the_selections() {
        let mut worker = worker_with("foo bar baz");
        select(&mut worker, &[at(0, 3), at(4, 7)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(4, 7)], 0));
        assert_eq!(worker.tab.screen.message, "No other occurrences");
        // From a bare caret the word is still selected.
        select(&mut worker, &[at(5, 5), at(9, 9)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(selections(&worker), (vec![at(4, 7), at(8, 11)], 0));
        assert_eq!(worker.tab.screen.message, "No other occurrences");
    }

    /// B3: selected occurrences are ordinary selections: Left and Right
    /// turn them into carets, and typing replaces them in one undo step.
    #[test]
    fn selected_occurrences_edit_together() {
        let mut worker = worker_with("cat dog cat bird cat");
        select(&mut worker, &[at(1, 1)], 0);
        for _ in 0..3 {
            key(&mut worker, Command::SelectNextOccurrence);
        }
        assert_eq!(ranges(&worker), [0..3, 8..11, 17..20]);
        key(&mut worker, Command::Move(Movement::Left, false));
        assert_eq!(carets(&worker), [0, 8, 17]);
        assert!(!worker.tab.whole_word, "movement leaves whole-word mode");
        select(&mut worker, &[at(0, 3), at(8, 11), at(17, 20)], 2);
        key(&mut worker, Command::Move(Movement::Right, false));
        assert_eq!(carets(&worker), [3, 11, 20]);
        select(&mut worker, &[at(0, 3), at(8, 11), at(17, 20)], 2);
        let steps = worker.tab.undo_views.undoable();
        worker.action(Action::Insert("emu".into())).unwrap();
        assert_eq!(contents(&mut worker), "emu dog emu bird emu");
        assert_eq!(worker.tab.undo_views.undoable(), steps + 1);
        key(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "cat dog cat bird cat");
        assert_eq!(ranges(&worker), [0..3, 8..11, 17..20]);
    }

    /// B4: Skip replaces the primary with the next occurrence, moves a
    /// lone selection on, and changes nothing when there is none.
    #[test]
    fn skip_replaces_the_primary_with_the_next_occurrence() {
        let mut worker = worker_with("cat dog cat bird cat");
        select(&mut worker, &[at(0, 0)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(8, 11)], 1));
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(17, 20)], 1));
        assert!(worker.tab.whole_word);
        // A skipped occurrence is not remembered: the wrap takes it again.
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3), at(8, 11)], 1));
        assert_eq!(worker.tab.screen.message, "Wrapped to the top");
        // One selection simply moves to the next occurrence.
        select(&mut worker, &[at(0, 3)], 0);
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(selections(&worker), (vec![at(8, 11)], 0));
        // No other occurrence: unchanged.
        let mut worker = worker_with("cat dog");
        select(&mut worker, &[at(0, 3)], 0);
        key(&mut worker, Command::SkipOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 3)], 0));
        assert_eq!(worker.tab.screen.message, NO_MORE);
    }

    /// B5: Select All takes every occurrence, as whole words from a bare
    /// caret and anywhere from a selection, keeps the primary and the view,
    /// and refuses more than the limit.
    #[test]
    fn select_all_occurrences_takes_every_match() {
        let text = "foo bar foobar foo\nfoo";
        let mut worker = worker_with(text);
        select(&mut worker, &[at(16, 16)], 0);
        let top = worker.tab.top;
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 3), at(15, 18), at(19, 22)], 1)
        );
        assert_eq!(worker.tab.screen.message, "3 occurrences selected");
        assert_eq!(worker.tab.top, top);
        assert!(worker.tab.whole_word);
        // From a selection the text matches anywhere, replacing the others.
        select(&mut worker, &[at(4, 7), at(15, 18)], 1);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(
            selections(&worker),
            (vec![at(0, 3), at(8, 11), at(15, 18), at(19, 22)], 2)
        );
        assert_eq!(worker.tab.screen.message, "4 occurrences selected");
        // Nothing else matches.
        select(&mut worker, &[at(4, 7)], 0);
        worker.tab.whole_word = true;
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(selections(&worker), (vec![at(4, 7)], 0));
        assert_eq!(worker.tab.screen.message, "No other occurrences");
        // A caret at the end of a word still names that word.
        select(&mut worker, &[at(3, 3)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(
            ranges(&worker),
            [0..3, 15..18, 19..22],
            "the caret touches the end of foo, which is then selected everywhere"
        );
        let mut worker = worker_with("a  b");
        select(&mut worker, &[at(2, 2)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(worker.tab.screen.message, "No word at caret");
        // Exactly the limit is accepted; one more changes nothing.
        let mut worker = worker_with(&"ab ".repeat(MAX_SELECTIONS));
        select(&mut worker, &[at(0, 2)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(worker.tab.selections().len(), MAX_SELECTIONS);
        let mut worker = worker_with(&"ab ".repeat(MAX_SELECTIONS + 1));
        select(&mut worker, &[at(0, 2)], 0);
        key(&mut worker, Command::SelectAllOccurrences);
        assert_eq!(selections(&worker), (vec![at(0, 2)], 0));
        assert_eq!(
            worker.tab.screen.message,
            "More than 1,000 occurrences; use Find & Replace"
        );
    }

    /// B8: the only other occurrence lies beyond the scan chunk, at the far
    /// end and at the far start of a large document.
    #[test]
    fn select_next_finds_a_distant_occurrence() {
        let filler = "lorem ipsum dolor sit amet\n".repeat(8000);
        assert!(filler.len() > 3 * (64 << 10));
        let text = format!("needle\n{filler}needle");
        let last = text.len() as u64 - 6;
        let mut worker = worker_with(&text);
        select(&mut worker, &[at(2, 2)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 6), at(last, last + 6)], 1));
        // And from the end back to the start.
        select(&mut worker, &[at(last, last + 6)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(selections(&worker), (vec![at(0, 6), at(last, last + 6)], 0));
        assert_eq!(worker.tab.screen.message, "Wrapped to the top");
        let view = worker.tab.screen.view.as_ref().unwrap();
        assert_eq!(view.line, 0, "the new occurrence is revealed");
    }

    fn hints(worker: &Coordinator) -> (Vec<Range<u64>>, Option<Range<u64>>) {
        (
            worker.tab.screen.hints.to_vec(),
            worker.tab.screen.hint_next.clone(),
        )
    }

    /// C1: hints appear for exactly one selected word and for a set of the
    /// same word, and for nothing else; Select Next still works then.
    #[test]
    fn hints_show_only_for_one_selected_word() {
        let text = "foo file_name foo.bar my-file foo bar foo";
        let mut worker = worker_with(text);
        select(&mut worker, &[at(0, 3)], 0);
        assert_eq!(hints(&worker).0, [14..17, 30..33, 38..41]);
        select(&mut worker, &[at(4, 13)], 0);
        assert!(hints(&worker).0.is_empty(), "no other file_name");
        select(&mut worker, &[at(0, 3), at(30, 33)], 1);
        assert_eq!(hints(&worker).0, [14..17, 38..41]);
        let none: [&[Position]; 9] = [
            &[at(0, 0)],             // a bare caret
            &[at(3, 4)],             // a space
            &[at(17, 18)],           // punctuation
            &[at(1, 3)],             // part of a word
            &[at(30, 37)],           // two words
            &[at(22, 29)],           // my-file
            &[at(0, 3), at(34, 37)], // different text
            &[at(0, 3), at(8, 8)],   // a bare caret among them
            &[at(5, 8)],             // inside file_name
        ];
        for all in none {
            select(&mut worker, all, 0);
            assert_eq!(hints(&worker), (Vec::new(), None), "{all:?}");
        }
        // Select Next does not depend on hints.
        select(&mut worker, &[at(3, 4)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [3..4, 13..14]);
        // Over 200 bytes, or spanning lines: no hints.
        let long = "w".repeat(201);
        let mut worker = worker_with(&format!("{long} {long}\nab\nab"));
        select(&mut worker, &[at(0, 201)], 0);
        assert!(hints(&worker).0.is_empty());
        select(&mut worker, &[at(405, 409)], 0);
        assert!(hints(&worker).0.is_empty());
        let short = "w".repeat(200);
        let mut worker = worker_with(&format!("{short} {short}"));
        select(&mut worker, &[at(0, 200)], 0);
        assert_eq!(hints(&worker).0, [201..401]);
    }

    /// C2: hints are whole-word occurrences in both matching modes, and the
    /// next occurrence is named only when Select Next would take a hinted,
    /// visible occurrence after the primary.
    #[test]
    fn hints_mark_whole_words_and_the_next_occurrence() {
        let text = "Tab AllTab Tab\nTab";
        // A selection the user made: Select Next takes `Tab` in `AllTab`
        // first, which is not hinted, so nothing is named as next.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(0, 3)], 0);
        assert_eq!(hints(&worker), (vec![11..14, 15..18], None));
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [0..3, 7..10]);
        assert_eq!(hints(&worker), (vec![], None), "AllTab is not the word Tab");
        // Whole-word mode: the next hinted occurrence is the next one taken.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(1, 1)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(hints(&worker), (vec![11..14, 15..18], Some(11..14)));
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(ranges(&worker), [0..3, 11..14]);
        assert_eq!(hints(&worker), (vec![15..18], Some(15..18)));
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(hints(&worker), (vec![], None));
        // The last occurrence selected: the next is reached by wrapping.
        let mut worker = worker_with(text);
        select(&mut worker, &[at(16, 16)], 0);
        key(&mut worker, Command::SelectNextOccurrence);
        assert_eq!(hints(&worker), (vec![0..3, 11..14], None));
    }

    /// C3: only the visible rows are scanned, at most 256 ranges are kept,
    /// and the setting turns hints off.
    #[test]
    fn hints_stay_within_the_view_and_follow_the_setting() {
        let text = "word\n".repeat(600);
        let mut worker = worker_with(&text);
        select(&mut worker, &[at(0, 4)], 0);
        let (visible, next) = hints(&worker);
        assert_eq!(visible.len(), 9, "ten rows, one of them selected");
        assert_eq!(visible.last(), Some(&(45..49)));
        assert_eq!(next, Some(5..9));
        // Scrolled away from the primary: the next one is unknown.
        worker.action(Action::Scroll(100, 0)).unwrap();
        let (visible, next) = hints(&worker);
        assert_eq!(visible.first(), Some(&(500..504)));
        assert_eq!((visible.len(), next), (10, None));
        // A wide view of many occurrences keeps the first 256.
        let mut worker = worker_with(&"w ".repeat(400));
        select(&mut worker, &[at(0, 1)], 0);
        assert_eq!(hints(&worker).0.len(), HINT_LIMIT);
        // Off: none.
        worker.occurrence_hints = false;
        worker.layout(false).unwrap();
        assert_eq!(hints(&worker), (Vec::new(), None));
    }

    /// C3: a settings change turns the underlines off and on at once,
    /// without waiting for the next input.
    #[test]
    fn the_hints_setting_applies_immediately() {
        let mut worker = worker_with("word word");
        select(&mut worker, &[at(0, 4)], 0);
        assert_eq!(hints(&worker).0, [5..9]);
        let mut values = crate::settings::Values::default();
        let apply = |worker: &mut Coordinator, values| {
            worker
                .action(Action::ApplySettings(
                    values,
                    Arc::new(crate::remote::Policy::default()),
                    1,
                ))
                .unwrap();
        };
        values.occurrence_hints = Some(false);
        apply(&mut worker, values);
        assert_eq!(hints(&worker), (Vec::new(), None));
        values.occurrence_hints = None;
        apply(&mut worker, values);
        assert_eq!(hints(&worker), (vec![5..9], Some(5..9)));
    }

    /// p50 and p95 of `samples`, in milliseconds.
    fn percentiles(mut samples: Vec<f64>) -> (f64, f64) {
        samples.sort_by(f64::total_cmp);
        (
            samples[samples.len() / 2],
            samples[samples.len() * 95 / 100],
        )
    }

    /// L1: one typed character and one Down or Up at 1, 100 and 1,000
    /// carets in a 1 MiB document. The figures are printed for the
    /// validation record. The bounds are for an optimized build and sit
    /// well above the measured figures: they catch a cost that grows out of
    /// proportion to the caret count, not ordinary machine variation.
    #[test]
    #[ignore = "latency benchmark: run with the release test binary"]
    fn a_thousand_carets_type_and_move_within_budget() {
        let line = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do\n";
        let lines = (1 << 20) / line.len() + 1;
        let text = line.repeat(lines);
        assert!(text.len() >= 1 << 20 && lines > 2 * MAX_SELECTIONS);
        let measure = |carets: usize| {
            let mut worker = worker_with(&text);
            // One caret on every other line, in the middle of a word.
            let all: Vec<_> = (0..carets as u64)
                .map(|n| n * 2 * line.len() as u64 + 8)
                .map(|offset| at(offset, offset))
                .collect();
            select(&mut worker, &all, 0);
            let mut typed = Vec::new();
            let mut moved = Vec::new();
            for round in 0..20 {
                let start = std::time::Instant::now();
                worker.action(Action::Insert("x".into())).unwrap();
                typed.push(start.elapsed().as_secs_f64() * 1000.0);
                let movement = if round % 2 == 0 {
                    Movement::Down
                } else {
                    Movement::Up
                };
                let start = std::time::Instant::now();
                key(&mut worker, Command::Move(movement, false));
                moved.push(start.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(worker.tab.selections().len(), carets);
            }
            let (typed, moved) = (percentiles(typed), percentiles(moved));
            println!(
                "multi-caret latency carets={carets} type_p50_ms={:.3} type_p95_ms={:.3} \
                 move_p50_ms={:.3} move_p95_ms={:.3}",
                typed.0, typed.1, moved.0, moved.1
            );
            (typed.1, moved.1)
        };
        measure(1);
        let (typed, moved) = measure(100);
        assert!(typed < 150.0, "typing at 100 carets: p95 {typed:.1} ms");
        assert!(moved < 100.0, "movement at 100 carets: p95 {moved:.1} ms");
        let (typed, moved) = measure(MAX_SELECTIONS);
        assert!(typed < 1000.0, "typing at the limit: p95 {typed:.1} ms");
        assert!(moved < 500.0, "movement at the limit: p95 {moved:.1} ms");
    }

    /// Cancels the active work at the first storage read once armed, and
    /// can queue more input from inside that read.
    #[derive(Default)]
    struct MidScan {
        armed: AtomicBool,
        cancel: AtomicBool,
        activity: Mutex<Option<Arc<Mutex<Cancellation>>>>,
        queue: Mutex<Option<Editor>>,
        queued: Mutex<Option<Action>>,
    }
    impl std::fmt::Debug for MidScan {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("MidScan")
        }
    }
    impl document::FaultInjector for MidScan {
        fn check(&self, point: document::IoPoint) -> std::io::Result<()> {
            if point != document::IoPoint::Read || !self.armed.swap(false, Ordering::AcqRel) {
                return Ok(());
            }
            if let Some(action) = self.queued.lock().unwrap().take() {
                let mut editor = self.queue.lock().unwrap();
                assert!(editor.as_mut().unwrap().submit(action));
            }
            if self.cancel.load(Ordering::Acquire)
                && let Some(activity) = &*self.activity.lock().unwrap()
            {
                activity.lock().unwrap().cancel();
            }
            Ok(())
        }
    }

    /// B6: input queued while a scan runs applies after it, to the set the
    /// scan produced; a scan cancelled part-way changes nothing, and the
    /// input queued after the cancel applies to the original selections.
    #[test]
    fn input_queued_behind_a_scan_applies_to_its_result() {
        for cancel in [false, true] {
            let (editor, inbox) = crate::editor::ordering_tests::bridge();
            let gate = Arc::new(MidScan::default());
            let (events, _) = mpsc::sync_channel(16);
            let (_, receiver) = mpsc::sync_channel(256);
            let mut worker = Coordinator::new(
                StorageService::new(OpenOptions {
                    faults: Some(gate.clone()),
                    limits: crate::document::StorageLimits {
                        text_page_bytes: 4096,
                        ..crate::document::StorageLimits::default()
                    },
                    ..OpenOptions::default()
                })
                .unwrap(),
                receiver,
                events,
                Arc::new(Mutex::new(None)),
                editor.stop.clone(),
                editor.activity.clone(),
                editor.view_cancel.clone(),
            );
            worker.begin();
            worker.add_new().unwrap();
            let filler = "lorem ipsum dolor\n".repeat(4000);
            let text = format!("cat\n{filler}cat");
            let last = text.len() as u64 - 3;
            let mut worker = sized(worker, &text);
            select(&mut worker, &[at(0, 3)], 0);
            *gate.activity.lock().unwrap() = Some(editor.activity.clone());
            *gate.queue.lock().unwrap() = Some(editor);
            *gate.queued.lock().unwrap() = Some(Action::Insert("X".into()));
            gate.cancel.store(cancel, Ordering::Release);
            let submit = |action| {
                let mut editor = gate.queue.lock().unwrap();
                assert!(editor.as_mut().unwrap().submit(action));
            };
            submit(Action::Command(Command::SelectNextOccurrence));
            let envelope = inbox.recv().unwrap();
            worker.begin_envelope(&envelope);
            gate.armed.store(true, Ordering::Release);
            let result = worker.action(envelope.action.clone());
            assert!(
                !gate.armed.load(Ordering::Acquire),
                "the scan read storage, so the gate ran inside it"
            );
            if cancel {
                assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
                assert_eq!(selections(&worker), (vec![at(0, 3)], 0));
            } else {
                result.unwrap();
                assert_eq!(selections(&worker), (vec![at(0, 3), at(last, last + 3)], 1));
            }
            // The character typed during the scan runs next, in order.
            let envelope = inbox.recv().unwrap();
            worker.begin_envelope(&envelope);
            worker.action(envelope.action.clone()).unwrap();
            let expected = if cancel {
                format!("X\n{filler}cat")
            } else {
                format!("X\n{filler}X")
            };
            assert!(contents(&mut worker) == expected, "cancel {cancel}");
        }
    }
}
