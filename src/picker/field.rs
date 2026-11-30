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
}

impl Field {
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
        if text.contains('\0') || self.text.len() - range.len() + text.len() > MAX_BYTES {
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
