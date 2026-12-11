# Improvement Spec — Mouse selection

**Branch** — `enhance/mouse-selection`, based on `main` at `a63e40b`.
**Release** — The user selected a patch increment from 0.1.7 to 0.1.8.
Initial review used 0.1.8-dev.1. The alternate endpoint gesture was
developed on 0.1.8-dev.2. The user approved finalizing 0.1.8.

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
  Shift-click the other endpoint when the terminal forwards that gesture.
  Ptyxis and Windows Terminal reserve Shift-click for terminal selection.
  Accept Alt-click in editor text as a second way to extend the range.
  A further modified click moves the endpoint while retaining the original
  anchor. Check both directions and the exact copied text, including
  off-screen lines, for both modifiers.
- A5. Run deterministic normal-input regression checks and live terminal
  checks for A1–A4. Build the same revision on macOS and Ubuntu 26.10
  in the local UTM guest. Use the terminal's mouse input and copy and
  paste the selections into a scratch document to check their boundaries.
  Record the revision, OS, terminal, observed results, and any pending checks.

## Validation record

- A1–A3. The new PTY word check failed on `a63e40b` with “No selection.”
  The candidate copied exact bytes for each cell of `my-file_name`,
  adjacent words, separator clicks, both cells of a wide grapheme, a
  decomposed accent, LF and CRLF lines, a blank line, and an
  unterminated final line. Further checks passed for a different cell,
  drag interruption, tab changes, the 400 ms boundary and timeout with
  an explicit clock, and the existing drag, tab, and picker behavior.
- A4. The PTY check passed on both the baseline and the candidate.
  It wheeled 90 rows from the caret in each direction and verified the
  exact copied CRLF bytes after the initial Shift-click and the endpoint
  adjustment. The original anchor was off-screen in both directions.
- Independent review against `a63e40b` found that a queued wheel event
  could cancel a completed selection while superseding its redraw.
  A deterministic worker regression reproduced an empty range before the
  fix and confirmed the selected range survived the wheel event afterward.
  Removing the accepted-press check for multi-click selection in an isolated
  copy compiled and failed the intended range assertion (`20..24` instead
  of `5..5`). Review of `248f84d` found no remaining issues.
- Rust 1.100.0, arm64. The locked suite passed with 432 passed and 16 ignored
  on macOS and 435 passed and 17 ignored on Ubuntu. On Ubuntu, the existing
  Find settings stepper test failed on the first full run and passed in
  isolation and on the full rerun. Formatting, all-target Clippy with warnings
  denied, and `git diff --check` passed on macOS.

### Live terminals

Built `248f84db7e40c64400b3121487f02e2ab9a72896` on both systems.
The graphical gesture and scratch-paste acceptance checks remain pending.

| Platform | Terminal | Observation |
| --- | --- | --- |
| macOS 27.2.1 (26B131), arm64 | Apple Terminal 2.15, tmux 3.8, `xterm-256color` | Ede displayed the fixtures. The computer-use tool blocked mouse input in Apple Terminal and iTerm2. A1–A4 live checks pending. |
| Ubuntu 26.10, arm64, local UTM guest | Ptyxis 50.1, VTE 0.84.1, tmux 3.7b, `xterm-256color` | Ede displayed the fixtures and accepted keyboard input. Mouse targeting through UTM repeatedly returned `noWindowsAvailable`, and the required copy and paste results could not be verified. A1–A4 live checks pending. |

### Terminal modifier override

- The user reproduced A4 failing in Ubuntu and Windows Terminal running
  WSL. In the Ubuntu screenshot, the terminal painted a range over the
  rest of the viewport beside the separate editor selection. VTE 0.84.1
  consumes Shift-left-click while mouse reporting is active, and Windows
  Terminal documents the same override. PTY tests that inject Shift-click
  check editor handling after delivery. [VTE source](https://github.com/GNOME/vte/blob/0.84.1/src/vte.cc#L6877-L6897)
  · [Windows Terminal documentation](https://learn.microsoft.com/en-us/windows/terminal/tips-and-tricks)
- Before the fix, the new Alt-click PTY test reported “No selection”
  while the Shift-click test passed. On `06bfc60`, both modifiers copied
  the exact range after scrolling 90 rows forward and backward, including
  after a second modified click adjusted the endpoint. The separately
  enabled attached-client test verified Alt-click forwarding and exact
  copy through tmux 3.8 on macOS and 3.7b on Ubuntu.
- The locked suite on `06bfc60` passed with 433 passed and 16 ignored on
  macOS and 436 passed and 17 ignored on Ubuntu. The macOS rerun used two
  startup files and waited for an active tab after an intermittent setup
  failure in the click-sequence test. Formatting, all-target Clippy with
  warnings denied, and `git diff --check` passed.
- The 0.1.8-dev.2 implementation revision `e5d703f` ran in Ptyxis 50.1
  in the Ubuntu 26.10 guest. The computer-use tool again returned
  `noWindowsAvailable` for a mouse click on the fixture. Graphical
  Alt-click and scratch-paste verification in Ptyxis and Windows Terminal
  running WSL remains pending.

### Final version

GitHub `main` was rechecked at `a63e40b` with version 0.1.7.
The branch uses 0.1.8 in both `Cargo.toml` and `Cargo.lock`. The live
gesture and scratch-paste checks remain pending as recorded above.

On `adfef47`, the normal locked suite passed with 433 passed and 16
ignored on macOS and 436 passed and 17 ignored on Ubuntu 26.10. The
locked publish dry run verified the 0.1.8 package on both systems.
Formatting and all-target Clippy with warnings denied passed on macOS.
