//! Go To input: parsing `[LINE][:CELL]`, checking it against what the window
//! knows, and resolving it against the editor's caret and document.
//!
//! Each part is either a plain number counted from 1 or a signed offset
//! (`+N`, `-N`) counted from the caret. Either part may be left out, but not
//! both. The window parses and checks the field so errors stay in the prompt;
//! the editor resolves the same [`Target`] against its own caret and document,
//! because only it knows them exactly when the move happens.
//!
//! Lines are strict: a line that does not exist is refused in the prompt
//! ([`check`]) and clamped with a status message if it only goes out of range
//! later ([`resolve_line`]). Cells always clamp, in the editor.

/// The line a Go To moves to, zero-based where it is absolute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Line {
    /// A plain line number (zero-based). Numbers too large to count saturate.
    At(u64),
    /// This many lines below the caret's line.
    Down(u64),
    /// This many lines above the caret's line.
    Up(u64),
    /// The caret's own line (the line part was left out).
    Caret,
}

/// The cell a Go To moves to on its target line, zero-based where absolute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cell {
    /// A plain cell (zero-based).
    At(u64),
    /// This many cells right of the caret's cell.
    Right(u64),
    /// This many cells left of the caret's cell.
    Left(u64),
    /// Cell 1: a plain line without a cell starts at the line's beginning.
    Start,
    /// The column Up and Down keep: a signed or omitted line without a cell.
    Keep,
}

/// A parsed Go To field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Target {
    pub line: Line,
    pub cell: Cell,
}

/// The message for a field that is not `[LINE][:CELL]`.
pub(crate) const MALFORMED: &str = "Use LINE[:CELL]; ± for relative";
/// The message for an empty field.
pub(crate) const EMPTY: &str = "Enter a line number";

/// One part of the field: plain, signed or absent.
enum Part {
    Absent,
    Plain(u64),
    Plus(u64),
    Minus(u64),
}

/// Digits only, saturating past `u64::MAX` (too large to count is out of range).
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(text.parse().unwrap_or(u64::MAX))
}

fn part(text: &str) -> Option<Part> {
    if text.is_empty() {
        return Some(Part::Absent);
    }
    if let Some(digits) = text.strip_prefix('+') {
        return number(digits).map(Part::Plus);
    }
    if let Some(digits) = text.strip_prefix('-') {
        return number(digits).map(Part::Minus);
    }
    number(text).filter(|n| *n > 0).map(Part::Plain)
}

/// Parse a Go To field. Leading and trailing spaces are ignored.
///
/// Returns [`EMPTY`] or [`MALFORMED`] as the error message.
pub(crate) fn parse(field: &str) -> Result<Target, &'static str> {
    let field = field.trim_matches(' ');
    if field.is_empty() {
        return Err(EMPTY);
    }
    let (line, cell) = match field.split_once(':') {
        Some((line, cell)) => {
            if cell.is_empty() {
                return Err(MALFORMED);
            }
            (line, Some(cell))
        }
        None => (field, None),
    };
    let line = part(line).ok_or(MALFORMED)?;
    let cell = match cell {
        Some(text) => Some(part(text).ok_or(MALFORMED)?),
        None => None,
    };
    let signed_line = !matches!(line, Part::Plain(_));
    let line = match line {
        Part::Absent => Line::Caret,
        Part::Plain(n) => Line::At(n - 1),
        Part::Plus(n) => Line::Down(n),
        Part::Minus(n) => Line::Up(n),
    };
    let cell = match cell {
        None if signed_line => Cell::Keep,
        None => Cell::Start,
        Some(Part::Absent) => return Err(MALFORMED),
        Some(Part::Plain(n)) => Cell::At(n - 1),
        Some(Part::Plus(n)) => Cell::Right(n),
        Some(Part::Minus(n)) => Cell::Left(n),
    };
    Ok(Target { line, cell })
}

/// `1 line` or `N lines`.
fn lines_phrase(count: u64) -> String {
    if count == 1 {
        "1 line".into()
    } else {
        format!("{count} lines")
    }
}

/// Check a target's line against the window's view of the document: the
/// caret's zero-based line and the line count, either of which may be
/// unknown. An unknown value skips the checks that need it.
///
/// Returns the message the prompt shows when the line does not exist.
pub(crate) fn check(target: Target, caret: Option<u64>, lines: Option<u64>) -> Result<(), String> {
    let Some(lines) = lines else {
        return Ok(());
    };
    let last = lines.saturating_sub(1);
    match target.line {
        Line::At(line) if line > last => Err(format!("Last line is {lines}")),
        Line::Down(count) => match caret {
            Some(caret) if caret.saturating_add(count) > last => {
                let room = last.saturating_sub(caret);
                Err(if room == 0 {
                    "No lines below".into()
                } else {
                    format!("Only {} below", lines_phrase(room))
                })
            }
            _ => Ok(()),
        },
        Line::Up(count) => match caret {
            Some(caret) if count > caret => Err(if caret == 0 {
                "No lines above".into()
            } else {
                format!("Only {} above", lines_phrase(caret))
            }),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Resolve a target's line in the editor against the caret's line and the
/// document's line count (at least 1). A line out of range moves to the
/// nearest line and returns the status message explaining why.
pub(crate) fn resolve_line(line: Line, caret: u64, lines: u64) -> (u64, Option<String>) {
    let last = lines.max(1) - 1;
    let past_end = || (last, Some(format!("Last line is {}", last + 1)));
    match line {
        Line::At(line) if line > last => past_end(),
        Line::At(line) => (line, None),
        Line::Down(count) => match caret.checked_add(count) {
            Some(line) if line <= last => (line, None),
            _ => past_end(),
        },
        Line::Up(count) if count > caret => (0, Some("First line is 1".into())),
        Line::Up(count) => (caret - count, None),
        Line::Caret => (caret.min(last), None),
    }
}

/// Resolve a target's cell (zero-based) from the caret's cell and the kept
/// column Up and Down remember. The editor clamps the result to the line.
pub(crate) fn resolve_cell(cell: Cell, caret: u64, kept: Option<u64>) -> u64 {
    match cell {
        Cell::At(cell) => cell,
        Cell::Right(count) => caret.saturating_add(count),
        Cell::Left(count) => caret.saturating_sub(count),
        Cell::Start => 0,
        Cell::Keep => kept.unwrap_or(caret),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(line: Line, cell: Cell) -> Target {
        Target { line, cell }
    }

    /// Every form in the spec's B1 table parses to its line and cell.
    #[test]
    fn parses_plain_signed_and_omitted_parts() {
        for (field, expected) in [
            ("40", target(Line::At(39), Cell::Start)),
            ("40:10", target(Line::At(39), Cell::At(9))),
            ("40:+3", target(Line::At(39), Cell::Right(3))),
            ("+5", target(Line::Down(5), Cell::Keep)),
            ("+5:10", target(Line::Down(5), Cell::At(9))),
            ("+5:-3", target(Line::Down(5), Cell::Left(3))),
            ("-5:+2", target(Line::Up(5), Cell::Right(2))),
            (":10", target(Line::Caret, Cell::At(9))),
            (":+10", target(Line::Caret, Cell::Right(10))),
            ("+0", target(Line::Down(0), Cell::Keep)),
            (":-0", target(Line::Caret, Cell::Left(0))),
            ("  12  ", target(Line::At(11), Cell::Start)),
            (
                "99999999999999999999999",
                target(Line::At(u64::MAX - 1), Cell::Start),
            ),
        ] {
            assert_eq!(parse(field), Ok(expected), "{field:?}");
        }
    }

    /// Empty input asks for a line; everything else that is not the grammar
    /// is malformed, including zero as a plain line or cell.
    #[test]
    fn rejects_empty_and_malformed_fields() {
        assert_eq!(parse(""), Err(EMPTY));
        assert_eq!(parse("   "), Err(EMPTY));
        for field in [
            "0", "0:1", "1:0", "+", "-", "5:", ":", "+-3", "a", "1 2", "+ 5", "999:abc", "1:2:3",
            "−5", "1.5", "::1",
        ] {
            assert_eq!(parse(field), Err(MALFORMED), "{field:?}");
        }
    }

    /// The prompt refuses lines outside the document with the stated
    /// messages and skips checks it has no values for.
    #[test]
    fn checks_lines_against_the_window_view() {
        let check = |field: &str, caret: Option<u64>, lines: Option<u64>| {
            super::check(parse(field).unwrap(), caret, lines)
        };
        assert_eq!(check("201", Some(19), Some(201)), Ok(()));
        assert_eq!(
            check("202", Some(19), Some(201)),
            Err("Last line is 201".into())
        );
        assert_eq!(
            check("99999999999999999999", Some(0), Some(201)),
            Err("Last line is 201".into())
        );
        assert_eq!(check("+181", Some(19), Some(201)), Ok(()));
        assert_eq!(
            check("+182", Some(19), Some(201)),
            Err("Only 181 lines below".into())
        );
        assert_eq!(
            check("+2", Some(199), Some(201)),
            Err("Only 1 line below".into())
        );
        assert_eq!(
            check("+1", Some(200), Some(201)),
            Err("No lines below".into())
        );
        assert_eq!(
            check("+99999999999999999999", Some(19), Some(201)),
            Err("Only 181 lines below".into())
        );
        assert_eq!(check("-19", Some(19), Some(201)), Ok(()));
        assert_eq!(
            check("-20", Some(19), Some(201)),
            Err("Only 19 lines above".into())
        );
        assert_eq!(
            check("-2", Some(1), Some(201)),
            Err("Only 1 line above".into())
        );
        assert_eq!(
            check("-1", Some(0), Some(201)),
            Err("No lines above".into())
        );
        assert_eq!(check("+0", Some(0), Some(1)), Ok(()));
        // Unknown values skip what needs them.
        assert_eq!(check("500", Some(0), None), Ok(()));
        assert_eq!(check("+500", None, Some(201)), Ok(()));
        assert_eq!(
            check("500", None, Some(201)),
            Err("Last line is 201".into())
        );
    }

    /// The editor clamps a line that went out of range and says why.
    #[test]
    fn resolves_lines_with_clamps() {
        assert_eq!(resolve_line(Line::At(39), 19, 201), (39, None));
        assert_eq!(
            resolve_line(Line::At(500), 19, 201),
            (200, Some("Last line is 201".into()))
        );
        assert_eq!(resolve_line(Line::Down(5), 19, 201), (24, None));
        assert_eq!(
            resolve_line(Line::Down(u64::MAX), 19, 201),
            (200, Some("Last line is 201".into()))
        );
        assert_eq!(resolve_line(Line::Up(5), 19, 201), (14, None));
        assert_eq!(
            resolve_line(Line::Up(30), 19, 201),
            (0, Some("First line is 1".into()))
        );
        assert_eq!(resolve_line(Line::Caret, 19, 201), (19, None));
        assert_eq!(resolve_line(Line::Caret, 19, 10), (9, None));
    }

    /// Cells come from the caret's cell or the kept column; the editor
    /// clamps them to the line afterwards.
    #[test]
    fn resolves_cells_from_the_caret() {
        assert_eq!(resolve_cell(Cell::At(9), 11, None), 9);
        assert_eq!(resolve_cell(Cell::Right(3), 11, None), 14);
        assert_eq!(resolve_cell(Cell::Left(50), 11, None), 0);
        assert_eq!(resolve_cell(Cell::Right(u64::MAX), 11, None), u64::MAX);
        assert_eq!(resolve_cell(Cell::Start, 11, Some(30)), 0);
        assert_eq!(resolve_cell(Cell::Keep, 11, None), 11);
        assert_eq!(resolve_cell(Cell::Keep, 11, Some(30)), 30);
    }
}
