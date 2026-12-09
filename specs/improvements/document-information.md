# Improvement Spec — Document information

**Branch** — `enhance/document-information`, based on `main` at `27bd8ed`.
**Release** — The user approved a patch increment from 0.1.6 to 0.1.7.
Use 0.1.7-dev.1 for review. Finalize the version after explicit approval.

## Current behavior and scope

The black-and-white footer gives existing feedback priority and fits the active
cursor in the remaining space. Tab Details shows the inspected cursor, resolved
language, and line-ending information where available. Extend those views with
shared document information. Preserve controls and feedback behavior from 0.1.6.

## Acceptance criteria

- A1. Use the current buffer's logical line count and UTF-8 byte length,
  including unsaved edits, after edit, undo, and tab switches. An empty
  buffer has one line, and a trailing newline starts another. Use `B` below
  1,024 and one decimal place for binary units (`KiB`, `MiB`, and larger).
  Read counts from document state without scanning text during rendering.
- A2. Show the newline Enter will insert (`LF` or `CRLF`), including for
  mixed files. Use the resolved language, including custom associations and
  Plain Text. Suppress unknown footer values. Tab Details indicates values
  that are pending or unavailable.
- A3. On a wide footer, display `Messages │ Ln 12, Col 8 │ 248 lines · 6.2 KiB │ LF │ Rust`,
  with document fields right-aligned using only space left by feedback. Hide
  size, lines, file type, ending, then cursor as space runs out, in that order.
  Keep visible fields whole and remove their unused separators. If the complete
  cursor and message cannot coexist, give the message the full available row.
  Preserve the visibility, timing, and precedence of 0.1.6 feedback, including
  simultaneous notices, progress, warnings, and messages with action hints.
- A4. Tab Details shows the same values and formatting for the inspected tab,
  including inactive tabs, without switching documents. All fields remain
  reachable at minimum terminal width, including fields omitted by the footer.
- A5. Verify A1–A4 in live terminals on macOS and Ubuntu 26.10 in the local
  UTM guest, using the same revision. Exercise multibyte edits and undo,
  1,023 B to 1.0 KiB, mixed endings, custom associations, inactive details,
  and each footer hiding threshold. Compare feedback with 0.1.6 in matching
  states and confirm hidden fields remain available in Details. Record the
  revision, OS, terminal, observations, and any pending checks below.

## Validation record

- A1–A4. Focused regression checks pending. Cover document counts and units,
  active and parked metadata, newline insertion, the footer layout and its
  feedback fixtures, and access to Details at the minimum terminal width.
- A5. Live macOS and Ubuntu checks pending.
