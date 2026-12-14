# Improvement Spec — Settings layout

**Status** — Complete; CI green on Linux and macOS. Version finalized as `0.2.3`.
**Release** — Final package version `0.2.3`, approved by the user as a patch
from `0.2.2` on `main`.
**Branch** — `enhance/settings_layout`, based on `main` at `cd878ea`.

This is the first of four patches that add read-only remote files. It only
reorganizes the Settings pane so the later Remote Files section has a defined
place.

## Current behavior

The Settings sidebar lists **Recovery**, **Highlighting Limits**, **Editor**,
**Clipboard**, and **Keyboard Shortcuts**, in that order. Narrow layouts label
them **Rec**, **Limits**, **Editor**, **Clip**, and **Keys**. The order follows
no user-facing logic: Recovery holds a single row and opens first.

`src/app/settings_ui.rs` positions the general rows with chained index
constants (`EDITOR_ROW`, `FIND_MATCH_ROWS`, `COPY_SIZE`, `TMUX_TIMEOUT`,
`TMUX_COPY_ALL`, `GENERAL_ROWS`). Section membership, numeric fields, and
activation dispatch each re-derive positions from those constants. Adding or
moving a row means renumbering several of them, and the order of the
`Scalar` enum leaks into the display order.

## Requested outcome

1. Show sections in this order: **Editor**, **Highlighting**, **Clipboard**,
   **Recovery**, **Keyboard Shortcuts**. Everyday editing comes first, the
   long shortcut list last.
2. Rename **Highlighting Limits** to **Highlighting**. Its compact label
   becomes **Syntax**. Other labels are unchanged.
3. Rows within each section keep their current order:
   - Editor: Default line ending, Find match rows.
   - Highlighting: Document limit, Line limit, Parse timeout.
   - Clipboard: Remote copy limit, tmux clipboard timeout, Copy to all tmux
     clients.
   - Recovery: Checkpoint interval.
4. Opening Settings selects the first row of the first section (Default line
   ending under Editor).
5. Replace the index constants with one declarative table of general rows.
   Each entry names its section and, for numeric rows, its `Scalar`. Section
   ranges, labels, numeric lookup, and activation all derive from that table.
   A new row is added by adding one variant and one table entry.

## Scope and constraints

- No setting is added, removed, or renamed. `config.toml` tables and keys are
  unchanged, so existing files load and save byte-for-byte as before.
- Keyboard and mouse behavior is unchanged apart from the new order: Up/Down in
  the sidebar, Left/Right in the compact layout, Tab/Shift+Tab, clicks, the
  Find match rows stepper, clipboard unit dropdowns, and inline numeric fields.
- The `Scalar` enum and its persistence order are untouched; only display
  order moves out of it.
- Update README section names and the 40×8 note.
- Later remote-file patches add a **Remote Files** section between Recovery
  and Keyboard Shortcuts. The compact header must still fit at 40 columns then;
  that is checked in the patch that adds it.

## Acceptance criteria

- A1. `Section::ALL` is Editor, Highlighting, Clipboard, Recovery, Keyboard.
- A2. Every general row belongs to exactly one section; each section's rows are
  contiguous and appear in the order listed above.
- A3. Settings opens on Editor with Default line ending selected.
- A4. Sidebar and compact labels match the requested names.
- A5. Editing each numeric row, toggling line ending and tmux sharing, the
  Find match rows stepper, and the clipboard unit dropdowns behave as before.
- A6. A config file with every general setting overridden round-trips
  unchanged.
- A7. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and
  `cargo test` pass locally and in CI on Linux and macOS.

## Validation record

Validated as `0.2.3-dev.1`, then finalized to `0.2.3` with CI green (per the user's standing approval). Local environment: Ubuntu container,
Rust 1.100.0.

| Check | Result |
| --- | --- |
| A1, A3, A4 — `sections_and_general_rows_follow_the_documented_order` (new) | Failed before the change (old order), passes after. |
| A2 — `general_row_table_is_indexed_and_grouped_by_section` (new) | Passes; asserts row indices match the table, sections are contiguous and in `Section::ALL` order, and every `Scalar` has exactly one row. |
| A2, A3 — `settings_section_geometry_and_footer_colors` | Updated for Editor first; passes at 40×8, 64×8 and 80×8. |
| A5 — terminal tests for Settings editing, stepper, unit dropdowns, line ending, capture, diagnostics, Save/Discard/Exit | 10 PTY tests that assumed Recovery opens first now select it with a `show_recovery` helper or use the Editor row as the open marker; all pass. |
| A5 — 40×8 utilities | Reload and Restore Defaults appear in every section except Keyboard Shortcuts (checked with a throwaway probe); README updated. |
| A6 — persistence | `settings/file.rs` and `Scalar` are unchanged; existing round-trip tests pass. |
| A7 — `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -D warnings`, `cargo test --workspace --locked` | Pass locally (lib 375, terminal 127, other suites green; ignored tmux/X11 tests not run locally). |
| CI (ubuntu-latest, macos-latest) on `0.2.3-dev.1` (`03415fc`) | Both jobs pass, including the Linux tmux/X11 step. |

Review: self-review following REVIEW.md (no separate reviewer used for this
small refactor). Traced every former index constant to its replacement:
numeric-field lookup still excludes Find match rows, unit dropdowns and the
tmux toggle dispatch by row identity, and compact header width is unchanged
(`Syntax` replaces `Limits`, same length). No findings.
