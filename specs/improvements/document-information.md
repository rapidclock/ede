# Improvement Spec — Document information

**Branch** — `enhance/document-information`, based on `main` at `27bd8ed`.
**Release** — The user approved a patch increment from 0.1.6 to 0.1.7.
The user approved finalizing 0.1.7 after reviewing 0.1.7-dev.1.

## Current behavior and scope

The black-and-white footer gives existing feedback priority and fits the active
cursor in the remaining space. Tab Details shows the inspected cursor, resolved
language, and line-ending information where available. Extend those views with
shared document information. Preserve controls and feedback behavior from 0.1.6.

## Acceptance criteria

- A1. Use the current buffer's logical line count and UTF-8 byte length,
  including unsaved edits, after edit, undo, and tab switches. An empty
  buffer has one line, and a trailing newline starts another. Use `B` below
  1,024 bytes, grouping thousands as in `1,023 B`, and use one decimal place
  for binary units (`KiB`, `MiB`, and larger).
  Read counts from document state without scanning text during rendering.
- A2. Show the newline Enter will insert (`LF` or `CRLF`), including for
  mixed files. Use the resolved language, including custom associations and
  Plain Text. Suppress unknown document fields in the footer and keep the
  existing cursor placeholder. Tab Details indicates values that are pending
  or unavailable. Read-only streams have no insertion ending.
- A3. On a wide footer, display
  `Messages │ Ln 12, Col 8 │ 248 lines · 6.2 KiB │ LF │ Rust`.
  Right-align the document fields using only space left by feedback. Hide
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
- A6. Separate the document from the footer with a thin horizontal rule in
  its own terminal row, along the lower edge closest to the status text. Keep
  the 40×8 minimum and the status row's full width. The document viewport and
  pointer targets end above the rule. Find and Find & Replace still expose their
  existing controls and results at minimum size. Modal dialogs may cover
  the rule where they need the row for their borders or controls.

## Validation record

- A1–A4. The new PTY check failed on 0.1.6 because the footer only showed
  the cursor. It passed on `9e528ca`, including active Details during an
  unsaved edit, exact saved CRLF bytes, UTF-8 byte counts, both Undo steps,
  custom association, parked Details, and scrolling at 40×8. The cross-tab
  Find regression reproduced missing CRLF before the fix and passed with
  detection on the Find viewport's snapshot. The footer unit checks passed
  for every field-width boundary and the existing 0.1.6 feedback fixtures,
  including dedicated save-wait, paste, clipboard, simultaneous notices,
  Unicode warnings, and minimized search.
- Independent review against `27bd8ed` identified stale newline metadata in
  cross-tab Find, retry behavior after document-buffer budget pressure, and
  the inapplicable insertion-ending label on streams. The reviewer rechecked
  the fixes and reran six focused tests on `9e528ca` with no remaining findings.
- Rust 1.100.0 on arm64. The locked suite passed with 426 passed and 16
  ignored on macOS and 429 passed and 17 ignored on Ubuntu. The macOS run
  used controlling-terminal access outside the sandbox for the pipe tests.
  `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  and `git diff --check` passed on macOS.

### Live terminals

Built `9e528ca822e6a03d81cfba6f924f11e75bdf1e1a` and the 0.1.6 baseline
`27bd8edcd6f89eaadbc50b1762e7d724f73677b2` on each OS with Rust 1.100.0.
The checks drove both binaries through attached terminal sessions and
captured the displayed footer and dialog rows.

| Platform | Terminal | Observed |
| --- | --- | --- |
| macOS 27.2.1 (26B131), arm64 | tmux 3.8 on a macOS PTY, `xterm-256color` | Edit and Undo, actual CRLF insertion, Rust custom association, Plain Text, active and inactive Details, and all field drops passed. |
| Ubuntu 26.10, arm64, local UTM guest | Ptyxis in Ubuntu, running tmux 3.7b, `xterm-256color` | The same edit, Undo, CRLF, association, tab inspection, and resize checks passed. |

On both platforms, the mixed file showed `3 lines · 1,023 B │ CRLF │ Rust`.
Typing `x` crossed to `1.0 KiB`. Enter added a fourth line and the saved bytes
confirmed CRLF. Undo restored the original counts in the footer and Details.
The empty Plain Text tab reported `1 line · 0 B`, then `1 line · 2 B` after
typing `é` and `2 lines · 3 B` after Enter inserted LF. The inactive Rust tab's
Details kept its own values while the footer still described the Plain Text tab.

At 96, 81, 71, 61, 54, 47, and 40 columns in the same Ready state, the
footer showed all fields, then dropped size, lines, Rust, CRLF, and cursor.
Every field remained readable in active Details at each width. Inactive
Details exposed all fields by scrolling at 40×8. At every width on both
platforms the baseline and candidate displayed identical feedback for Ready
with notices, simultaneous settings and syntax notices with search guidance,
minimized search, internal clipboard, paste receipt with its signal hint,
working progress during a large-buffer seek, the job-control warning, and
the save-wait hint while closing a clean tab during a save. The displayed
paste PID was specific to the running process. At 40 columns both builds
clipped the save-wait hint at `Escape c` and the working indicator at `wor`.
The wide candidate footer showed `32.0 MiB` during the large-buffer checks.
With no document, the footer displayed the existing cursor placeholder and
omitted the unresolved document fields.

GitHub `main` was rechecked at `27bd8ed` with version 0.1.6 before the approved
release bump. See [Final version](#final-version) for release checks.

### Status bar divider

- A6. The focused PTY check failed on `70b3483` because the divider row
  was blank. It passed on `880ff53`, including full-width white-on-black
  rendering at 80×24 and 40×8, a visible caret above the rule, and an
  inert click on the rule. The search checks confirmed that both floating
  windows stay above the rule and retain their controls and result rows.
  Independent review found no remaining issues.
- Built and live-tested `880ff53590910d7c2c53dee4302de78e5546b99f` on both
  platforms and terminals listed above with Rust 1.100.0. At 96, 81, 71,
  61, 54, 47, and 40 columns, the rule spanned the terminal and the status
  text row matched the pre-divider build. At 40×8, scrolling, editing, Undo,
  and clicking the rule left the divider in place. Find and Find & Replace
  opened above the rule, Find kept its results through minimize and restore,
  and Tab Details remained scrollable.
- The locked suite on the divider revision passed with 427 passed and 16
  ignored on macOS and 430 passed and 17 ignored on Ubuntu. Formatting,
  all-target Clippy, and `git diff --check` passed on macOS.
- The screenshot showed a gap because the previous stroke was centered in its
  terminal cell. The updated PTY check failed against `4603987` and passed on
  `b95b8f5`, which uses a lower one-eighth block for the rule. Live terminal
  checks of `b95b8f59d2e6cdb92e4e0eee13775aee973b11d4` on both platforms above
  confirmed the full-width lower-edge glyph and identical status rows at seven
  widths, plus editing, search, and Tab Details at 40×8. The exact pixel gap
  in the terminal profile from the screenshot remains unverified.
- The locked suite on `b95b8f5` passed with 427 passed on macOS and 430 passed
  on Ubuntu. The same 16 and 17 tests, respectively, were ignored. Formatting,
  all-target Clippy, and `git diff --check` passed on macOS.

### Final version

- On `8636676`, the manifest, lockfile, and `ede --version` all report 0.1.7.
  The locked suite passed with 427 passed and 16 ignored on macOS 27.2.1
  and 430 passed and 17 ignored on Ubuntu 26.10, both arm64 with Rust 1.100.0.
  Formatting and all-target Clippy passed on macOS.
- `cargo publish --dry-run --locked` packaged and verified 0.1.7. The packaged
  lockfile reports 0.1.7. Cargo emitted only the expected dry-run warning.

### GitHub CI follow-up

- The macOS job on `f9a3ab3` received the syntax worker's timeout response
  for a Markdown fixture combining front matter, inline markup, nested HTML,
  JavaScript, CSS, and Rust. Split the assertions across smaller requests
  while retaining the nested offsets, custom query order, and existing
  worker deadline.
- The Ubuntu job passed the locked suite and all earlier benchmarks, then
  reached the 20-minute job limit during the final 1 GiB interactive case.
  Give Ubuntu 30 minutes while keeping all benchmark cases and memory caps.
- The complete macOS workflow commands passed locally with the CI descriptor
  limit of 256. The highlighting suite also passed six additional runs.
  The 1 GiB benchmark uses the GitHub runner because the local guest lacked
  disk space on its disk-backed filesystem. See [PR checks](https://github.com/rapidclock/ede/pull/26/checks)
  for the GitHub runner results.
