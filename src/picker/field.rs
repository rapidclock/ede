//! Editable path text and cursor positions, using grapheme boundaries for navigation.

use crate::text::safe;
use std::{ops::Range, path::Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const MAX_BYTES: usize = 4096;

/// Edits can be queued behind a bracketed paste in terminal input order.
pub(crate) enum FieldEdit {
    Text(String),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    SelectAll,
    Click(usize),
}

/// An editable draft or the safe representation of a non-editable native path.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    pub text: String,
    pub caret: usize,
    pub selected: bool,
    pub native_only: bool,
    supplied: bool,
    /// The most characters it holds, besides `MAX_BYTES`.
    max_chars: usize,
}

impl Field {
    /// An empty field for at most `max_chars` characters of plain text.
    pub fn empty(max_chars: usize) -> Self {
        Self {
            text: String::new(),
            caret: 0,
            selected: false,
            native_only: false,
            supplied: false,
            max_chars,
        }
    }

    /// Prepare an exact path for display, falling back to a marked native representation.
    pub fn from_path(path: &Path, directory: bool) -> Self {
        let mut text = path.to_string_lossy().into_owned();
        if directory && !text.ends_with('/') {
            text.push('/');
        }
        Self {
            native_only: path.to_str().is_none() || text.len() > MAX_BYTES,
            caret: text.len(),
            text,
            selected: false,
            supplied: true,
            max_chars: usize::MAX,
        }
    }

    /// Apply one input event and report whether the draft text changed.
    pub fn edit(&mut self, edit: FieldEdit) -> Result<bool, &'static str> {
        let left = || {
            self.text[..self.caret]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(at, _)| at)
        };
        let right = || {
            self.text[self.caret..]
                .graphemes(true)
                .next()
                .map_or(self.caret, |part| self.caret + part.len())
        };
        let (range, text) = match edit {
            FieldEdit::Text(text) => {
                let rooted =
                    self.supplied && self.caret == self.text.len() && text.starts_with(['/', '~']);
                let range = if self.selected || self.native_only || rooted {
                    0..self.text.len()
                } else {
                    self.caret..self.caret
                };
                return self.replace(range, &text);
            }
            FieldEdit::Backspace | FieldEdit::Delete if self.selected || self.native_only => {
                (0..self.text.len(), "")
            }
            FieldEdit::Backspace => (left()..self.caret, ""),
            FieldEdit::Delete => (self.caret..right(), ""),
            FieldEdit::SelectAll => {
                self.selected = true;
                return Ok(false);
            }
            movement => {
                self.caret = match movement {
                    FieldEdit::Left if self.selected => 0,
                    FieldEdit::Right if self.selected => self.text.len(),
                    FieldEdit::Left => left(),
                    FieldEdit::Right => right(),
                    FieldEdit::Home => 0,
                    FieldEdit::End => self.text.len(),
                    FieldEdit::Click(offset) => self
                        .text
                        .grapheme_indices(true)
                        .map(|(at, _)| at)
                        .chain(std::iter::once(self.text.len()))
                        .take_while(|&at| at <= offset)
                        .last()
                        .unwrap_or(0),
                    _ => unreachable!(),
                };
                self.selected = false;
                return Ok(false);
            }
        };
        self.replace(range, text)
    }

    /// Replace a validated byte range with text while retaining the previous draft on rejection.
    pub fn replace(&mut self, range: Range<usize>, text: &str) -> Result<bool, &'static str> {
        let bytes = self.text.len() - range.len() + text.len();
        let chars = |text: &str| text.chars().count();
        if text.contains('\0')
            || bytes > MAX_BYTES
            || bytes > self.max_chars
                && chars(&self.text) - chars(&self.text[range.clone()]) + chars(text)
                    > self.max_chars
        {
            return Err("Invalid or oversized field paste/input");
        }
        let changed = self.native_only || self.text[range.clone()] != *text;
        self.caret = range.start + text.len();
        self.text.replace_range(range, text);
        // An inserted combining mark can join the following grapheme.
        self.caret = self
            .text
            .grapheme_indices(true)
            .map(|(at, _)| at)
            .find(|&at| at >= self.caret)
            .unwrap_or(self.text.len());
        self.selected = false;
        self.native_only = false;
        self.supplied = false;
        Ok(changed)
    }

    /// Move the left edge by whole displayed graphemes to keep the caret visible.
    pub fn window(&self, width: usize) -> (usize, usize) {
        let mut suffix = 0;
        for part in self.text[self.caret..].graphemes(true) {
            let next = suffix + safe(part).width();
            if next > width / 3 {
                break;
            }
            suffix = next;
        }
        let mut start = self.caret;
        let mut cells = 0;
        for (at, part) in self.text[..self.caret].grapheme_indices(true).rev() {
            let next = cells + safe(part).width();
            if next + suffix >= width {
                break;
            }
            (start, cells) = (at, next);
        }
        (start, cells)
    }

    /// Translate a terminal cell back to its nearest leading grapheme boundary.
    pub fn hit(&self, cell: usize, width: usize) -> usize {
        let (start, _) = self.window(width);
        let mut remaining = cell;
        for (at, part) in self.text[start..].grapheme_indices(true) {
            let cells = safe(part).width();
            if remaining < cells {
                return start + at;
            }
            remaining -= cells;
        }
        self.text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    fn typed(text: &str) -> Field {
        let mut field = Field::from_path(Path::new(""), false);
        field.edit(FieldEdit::Text(text.into())).unwrap();
        field
    }

    /// The caret, Backspace, Delete and clicks move over whole graphemes,
    /// whether wide or built from a base and a combining mark.
    #[test]
    fn caret_and_deletion_keep_wide_and_combining_graphemes_whole() {
        let accent = "e\u{301}";
        let mut field = typed(&format!("a{accent}界b"));
        let text = field.text.clone();
        let after_accent = 1 + accent.len();
        field.edit(FieldEdit::Left).unwrap();
        field.edit(FieldEdit::Left).unwrap();
        assert_eq!(field.caret, after_accent, "the wide character is one step");
        field.edit(FieldEdit::Left).unwrap();
        assert_eq!(field.caret, 1, "the accented e is one step");
        field.edit(FieldEdit::Right).unwrap();
        assert_eq!(field.caret, after_accent);
        // A click inside the accented e lands on its start.
        field.edit(FieldEdit::Click(2)).unwrap();
        assert_eq!(field.caret, 1);
        assert_eq!(field.edit(FieldEdit::Delete), Ok(true));
        assert_eq!(field.text, "a界b");
        field.text = text;
        field.caret = after_accent;
        assert_eq!(field.edit(FieldEdit::Backspace), Ok(true));
        assert_eq!(field.text, "a界b");
        assert_eq!(field.caret, 1);
        // Two cells for the wide character: a click on its second cell
        // selects its start, and the window counts it as two cells.
        field.caret = field.text.len();
        assert_eq!(field.window(80), (0, 4));
        assert_eq!(field.hit(2, 80), 1);
        assert_eq!(field.hit(9, 80), field.text.len());
    }

    /// NUL and input past 4096 bytes are refused and the draft is kept.
    #[test]
    fn nul_and_oversized_input_keep_the_draft() {
        let mut field = typed("keep");
        for text in ["a\0b".to_owned(), "x".repeat(MAX_BYTES - 3)] {
            assert_eq!(
                field.edit(FieldEdit::Text(text)),
                Err("Invalid or oversized field paste/input")
            );
            assert_eq!((field.text.as_str(), field.caret), ("keep", 4));
        }
        assert_eq!(
            field.edit(FieldEdit::Text("x".repeat(MAX_BYTES - 4))),
            Ok(true)
        );
        assert_eq!(field.text.len(), MAX_BYTES);
    }

    /// A path that is not UTF-8 is shown lossily and cannot be edited in
    /// place: Backspace or typing replaces all of it.
    #[test]
    fn native_only_path_is_replaced_whole() {
        let path = Path::new(OsStr::from_bytes(b"/tmp/bad\xff"));
        let mut field = Field::from_path(path, false);
        assert!(field.native_only);
        assert_eq!(field.edit(FieldEdit::Backspace), Ok(true));
        assert_eq!(field.text, "");
        assert!(!field.native_only);
        let mut field = Field::from_path(path, false);
        field.edit(FieldEdit::Left).unwrap();
        assert_eq!(field.edit(FieldEdit::Text("new".into())), Ok(true));
        assert_eq!(field.text, "new");
        let long = Field::from_path(Path::new(&"/a".repeat(MAX_BYTES)), true);
        assert!(
            long.native_only,
            "an over-long path is not editable in place"
        );
    }
}
