# Improvement Spec — Mouse selection

**Branch** — `enhance/mouse-selection`, based on `main` at `a63e40b`.
**Release** — The user selected a patch increment from 0.1.7 to 0.1.8.
Develop on 0.1.8-dev.1. Finalize after review and explicit user approval.

## Current behavior and scope

A click in the editor places the caret, Shift-click extends from the
selection anchor, and dragging extends the selection. The wheel scrolls
the viewport independently of the caret. The picker recognizes two
completed clicks on the same row in the same listing, up to 400 ms apart.
Add double-click and triple-click selection to editor text and verify the
existing wheel and Shift-click interaction across multiple screens.

## Acceptance criteria

- A1. Double-click a letter, number, or internal underscore or hyphen to
  select the word. Every cell of `my-file_name` selects exactly that word.
  Exclude surrounding punctuation, whitespace, and line endings. Spaces
  separate adjacent words. Use the editor's rendered grapheme boundaries;
  every cell of a wide grapheme targets that grapheme. A double-click on
  a separator leaves an empty selection.
- A2. A third completed click in the same sequence selects the logical
  line, including indentation and trailing spaces. Exclude LF and CRLF.
  Include the last byte of an unterminated final line. An empty line yields
  an empty selection.
- A3. Count unmodified left clicks completed in the same editor cell and
  document, up to 400 ms apart. A different position or expired interval
  starts a fresh sequence. A drag, wheel scroll, other input, or document
  change interrupts the sequence. Preserve single-click positioning,
  Shift-click extension, editor drag selection, tab dragging, and
  picker activation.
- A4. A click anchors the selection. Wheel-scroll several screens and
  Shift-click the other endpoint. A further Shift-click moves that
  endpoint while retaining the original anchor. Check both directions
  and the exact copied text, including off-screen lines.
- A5. Run deterministic normal-input regression checks and live terminal
  checks for A1–A4. Build the same revision on macOS and Ubuntu 26.10
  in the local UTM guest. Use the terminal's mouse input and copy and
  paste the selections into a scratch document to check their boundaries.
  Record the revision, OS, terminal, observed results, and any pending checks.

## Validation record

- A1–A3. Deterministic click sequences and exact selected-text checks
  through application input pending. Terminal input and clipboard
  verification pending.
- A4. Forward and backward wheel/Shift-click checks, including endpoint
  adjustment and exact clipboard contents, pending on the baseline.
- A5. Live macOS and Ubuntu 26.10 terminal checks pending.
- Independent review, formatting, Clippy, and locked tests pending.
