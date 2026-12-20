//! The side panel's inline name field and the rules names must follow.
//!
//! New File, New Folder and Rename edit a name in place in the tree. The
//! field is single-line text with a caret and an optional selection (Rename
//! starts with the stem selected). [`validate`] checks a name before
//! anything touches the disk. Whether the name already exists, and whether
//! it or the path it makes is too long, is left to the file system, which
//! knows its own case rules and limits.

use crate::{picker::FieldEdit, text::safe};
use std::{ffi::OsString, ops::Range};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The most text the field holds; longer input is refused, not truncated.
/// This bounds the field's memory, not the name: file systems judge length.
const MAX_FIELD_BYTES: usize = 4096;

/// Check a typed name and return it ready for the file system.
///
/// Leading and trailing whitespace is trimmed first. The error is the
/// message shown under the field.
///
/// Length is not checked. Limits differ between file systems (most Linux
/// ones allow 255 bytes, eCryptfs about 143), and a name that is not UTF-8
/// is longer here, as text with a three-byte U+FFFD for each invalid
/// sequence (often a single byte), than the bytes [`splice_lossy`] writes.
/// The editor reports a name or path the file system finds too long.
pub(crate) fn validate(text: &str) -> Result<OsString, &'static str> {
    let name = text.trim();
    if name.is_empty() {
        return Err("Enter a name.");
    }
    if name == "." || name == ".." {
        return Err("\u{201c}.\u{201d} and \u{201c}..\u{201d} cannot be used as names.");
    }
    if name.contains('/') {
        return Err("Names cannot contain /.");
    }
    if name.contains('\0') {
        return Err("Names cannot contain NUL.");
    }
    if name.chars().any(char::is_control) {
        return Err("Names cannot contain control characters.");
    }
    Ok(name.into())
}

/// The name a Rename writes when the old name is not UTF-8: the field
/// showed it with U+FFFD for each invalid sequence, so the unchanged start
/// and end of the edited text keep the original bytes, and only the edited
/// middle is new.
pub(crate) fn splice_lossy(original: &std::ffi::OsStr, edited: &std::ffi::OsStr) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = original.as_bytes();
    let Some(edited) = edited.to_str() else {
        return edited.to_os_string();
    };
    // The original as shown: each character with the bytes it stands for.
    let mut shown: Vec<(char, Range<usize>)> = Vec::new();
    let mut at = 0;
    for chunk in bytes.utf8_chunks() {
        for (offset, ch) in chunk.valid().char_indices() {
            shown.push((ch, at + offset..at + offset + ch.len_utf8()));
        }
        at += chunk.valid().len();
        if !chunk.invalid().is_empty() {
            shown.push(('\u{FFFD}', at..at + chunk.invalid().len()));
            at += chunk.invalid().len();
        }
    }
    let typed: Vec<char> = edited.chars().collect();
    let prefix = shown
        .iter()
        .zip(&typed)
        .take_while(|((shown, _), typed)| shown == *typed)
        .count();
    let suffix = shown[prefix..]
        .iter()
        .rev()
        .zip(typed[prefix..].iter().rev())
        .take_while(|((shown, _), typed)| shown == *typed)
        .count();
    let head = shown
        .get(prefix)
        .map_or(bytes.len(), |(_, range)| range.start);
    let tail = shown
        .len()
        .checked_sub(suffix)
        .and_then(|index| shown.get(index))
        .map_or(bytes.len(), |(_, range)| range.start);
    let middle: String = typed[prefix..typed.len() - suffix].iter().collect();
    let mut name = bytes[..head].to_vec();
    name.extend_from_slice(middle.as_bytes());
    name.extend_from_slice(&bytes[tail..]);
    OsString::from_vec(name)
}

/// The part of `name` Rename selects first: before the last `.`, or all of
/// it for folders and dot-files (any name starting with `.`, such as
/// `.env.local`).
pub(crate) fn stem(name: &str, folder: bool) -> Range<usize> {
    match name.rfind('.') {
        Some(dot) if !folder && !name.starts_with('.') => 0..dot,
        _ => 0..name.len(),
    }
}

/// Editable name text with a caret and a selection, in byte offsets on
/// grapheme boundaries. The selection runs between `anchor` and `caret`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NameField {
    pub(crate) text: String,
    pub(crate) caret: usize,
    anchor: usize,
}

impl NameField {
    /// A field holding `text` with `selected` selected and the caret at its end.
    pub(crate) fn new(text: &str, selected: Range<usize>) -> Self {
        Self {
            text: text.to_owned(),
            caret: selected.end,
            anchor: selected.start,
        }
    }

    /// The selected byte range; empty when nothing is selected.
    pub(crate) fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn previous(&self, at: usize) -> usize {
        self.text[..at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..]
            .graphemes(true)
            .next()
            .map_or(at, |part| at + part.len())
    }

    /// Apply one edit. Typing or deleting replaces a selection.
    pub(crate) fn edit(&mut self, edit: FieldEdit) -> Result<(), &'static str> {
        let selection = self.selection();
        let (range, text) = match edit {
            FieldEdit::Text(text) => (selection, text),
            FieldEdit::Backspace if selection.is_empty() => {
                (self.previous(self.caret)..self.caret, String::new())
            }
            FieldEdit::Delete if selection.is_empty() => {
                (self.caret..self.next(self.caret), String::new())
            }
            FieldEdit::Backspace | FieldEdit::Delete => (selection, String::new()),
            FieldEdit::SelectAll => {
                self.anchor = 0;
                self.caret = self.text.len();
                return Ok(());
            }
            movement => {
                self.caret = match movement {
                    FieldEdit::Left if !selection.is_empty() => selection.start,
                    FieldEdit::Right if !selection.is_empty() => selection.end,
                    FieldEdit::Left => self.previous(self.caret),
                    FieldEdit::Right => self.next(self.caret),
                    FieldEdit::Home => 0,
                    FieldEdit::End => self.text.len(),
                    FieldEdit::Click(offset) => self
                        .text
                        .grapheme_indices(true)
                        .map(|(index, _)| index)
                        .chain(std::iter::once(self.text.len()))
                        .take_while(|&index| index <= offset)
                        .last()
                        .unwrap_or(0),
                    _ => unreachable!("edits handled above"),
                };
                self.anchor = self.caret;
                return Ok(());
            }
        };
        if text.contains('\0') || self.text.len() - range.len() + text.len() > MAX_FIELD_BYTES {
            return Err("Invalid or oversized field paste/input");
        }
        self.text.replace_range(range.clone(), &text);
        let caret = range.start + text.len();
        // An inserted combining mark can join the following grapheme.
        self.caret = self
            .text
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .find(|&index| index >= caret)
            .unwrap_or(self.text.len());
        self.anchor = self.caret;
        Ok(())
    }

    /// The first byte shown in `width` cells, keeping the caret visible.
    pub(crate) fn scroll(&self, width: usize) -> usize {
        let width = width.max(1);
        let mut start = 0;
        while start < self.caret && safe(&self.text[start..self.caret]).width() >= width {
            start = self.next(start);
        }
        start
    }

    /// The byte offset under cell `cell` when the field shows from `start`.
    pub(crate) fn hit(&self, start: usize, cell: usize) -> usize {
        let mut cells = 0;
        for (index, part) in self.text[start..].grapheme_indices(true) {
            let next = cells + safe(part).width();
            if next > cell {
                return start + index;
            }
            cells = next;
        }
        self.text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_linux_and_macos_rules() {
        assert_eq!(validate("  notes.md "), Ok("notes.md".into()));
        assert_eq!(validate(".env"), Ok(".env".into()));
        assert_eq!(validate("   "), Err("Enter a name."));
        assert!(validate(".").is_err());
        assert!(validate("..").is_err());
        assert_eq!(validate("a/b"), Err("Names cannot contain /."));
        assert_eq!(validate("a\0b"), Err("Names cannot contain NUL."));
        assert_eq!(
            validate("a\u{7}b"),
            Err("Names cannot contain control characters.")
        );
        assert!(validate("日本語のファイル.txt").is_ok());
    }

    /// Length is the file system's to judge: its limits differ (eCryptfs
    /// allows about 143 bytes), and a name shown lossily is longer as text
    /// than the bytes it writes. The field only caps how much text it
    /// holds.
    #[test]
    fn length_is_left_to_the_file_system() {
        assert_eq!(validate(&"a".repeat(256)), Ok("a".repeat(256).into()));
        assert!(validate(&"é".repeat(128)).is_ok());
        assert!(validate(&"日".repeat(100)).is_ok());
        assert!(validate(&"\u{FFFD}".repeat(100)).is_ok());
        assert!(validate(&"a".repeat(MAX_FIELD_BYTES)).is_ok());
        let mut field = NameField::new(&"a".repeat(MAX_FIELD_BYTES - 1), 0..0);
        field.edit(FieldEdit::End).unwrap();
        assert!(
            field.edit(FieldEdit::Text("é".into())).is_err(),
            "over the field cap"
        );
        field.edit(FieldEdit::Text("b".into())).unwrap();
        assert_eq!(field.text.len(), MAX_FIELD_BYTES);
        assert!(field.edit(FieldEdit::Text("c".into())).is_err());
    }

    #[test]
    fn rename_selects_the_stem() {
        assert_eq!(stem("notes.md", false), 0..5);
        assert_eq!(stem("archive.tar.gz", false), 0..11);
        assert_eq!(stem(".env", false), 0..4);
        // A dot-file is selected whole, however many dots it has (F19).
        assert_eq!(stem(".env.local", false), 0..10);
        assert_eq!(stem(".config.tar.gz", false), 0..14);
        assert_eq!(stem("src.old", true), 0..7);
        assert_eq!(stem("README", false), 0..6);
    }

    #[test]
    fn the_field_edits_its_selection_and_scrolls() {
        let mut field = NameField::new("notes.md", 0..5);
        field.edit(FieldEdit::Text("todo".into())).unwrap();
        assert_eq!(field.text, "todo.md");
        assert_eq!(field.caret, 4);
        field.edit(FieldEdit::End).unwrap();
        field.edit(FieldEdit::Backspace).unwrap();
        assert_eq!(field.text, "todo.m");
        field.edit(FieldEdit::Home).unwrap();
        field.edit(FieldEdit::Delete).unwrap();
        assert_eq!(field.text, "odo.m");
        field.edit(FieldEdit::SelectAll).unwrap();
        field.edit(FieldEdit::Backspace).unwrap();
        assert_eq!(field.text, "");
        assert!(field.edit(FieldEdit::Text("a\0".into())).is_err());
        let mut long = NameField::new(&"x".repeat(30), 30..30);
        assert_eq!(long.scroll(10), 21);
        long.edit(FieldEdit::Home).unwrap();
        assert_eq!(long.scroll(10), 0);
        assert_eq!(long.hit(0, 3), 3);
        long.edit(FieldEdit::Click(long.hit(21, 2))).unwrap();
        assert_eq!(long.caret, 23);
    }

    /// Editing a name that is not UTF-8 keeps its original bytes where the
    /// text was not changed.
    #[test]
    fn lossy_names_keep_their_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let original = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        let spliced = |text: &str| splice_lossy(original, std::ffi::OsStr::new(text));
        assert_eq!(spliced("caf\u{FFFD}.md").as_bytes(), b"caf\xe9.md");
        assert_eq!(spliced("my caf\u{FFFD}.txt").as_bytes(), b"my caf\xe9.txt");
        assert_eq!(spliced("latin.txt").as_bytes(), b"latin.txt");
        assert_eq!(spliced("caf\u{FFFD}").as_bytes(), b"caf\xe9");
        let two = std::ffi::OsStr::from_bytes(b"\xff-\xfe");
        assert_eq!(
            splice_lossy(two, std::ffi::OsStr::new("\u{FFFD}+\u{FFFD}")).as_bytes(),
            b"\xff+\xfe"
        );
    }
}
