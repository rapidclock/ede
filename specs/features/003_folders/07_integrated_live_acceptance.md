# 07 — Integrated live acceptance

Final stage version `0.3.0-stage7`. Base `feat/folders` with stages 01–06
merged. Implementation branch `stage/folders_live_acceptance` when authorized.

## Outcome

The complete feature is verified on one candidate revision in real
terminals with native mouse and keyboard input. Defects and small refinements
found during acceptance are fixed in this stage and recorded below.

## Environments

- macOS host: Terminal.app with mouse reporting on, and iTerm2 if available.
  One dark and one light profile.
- Ubuntu 26.10 in the local UTM guest: Ptyxis, with one dark and one light
  palette. These checks are run by the user's local session or the user;
  record who ran each.
- tmux on either platform for the italic fallback.
- Isolated `EDE_STATE_DIR` and fixture folders created by a script kept in
  the stage notes. Fixtures include nested folders, hidden files, non-UTF-8
  names (Linux), symlinks of each kind from stage 05, a read-only folder and a
  folder with more than 5,000 entries.

## Live scenarios

| Check | Behavior to exercise on both platforms |
| --- | --- |
| A1 | Open Folder from the picker by mouse and keyboard, and `ede DIR`. Open the same folder twice; verify `src (2)`. Usage errors for mixed arguments. |
| A2 | Panel layout at 40×8, 80×24 and full screen. Collapse and expand by button, strip and Ctrl+B. Drag the divider and use Alt+Left/Right. Colors readable in dark and light themes. |
| A3 | Browse by mouse and keyboard, double-click and Enter to open, existing-tab focus, wheel scrolling, Folder Options toggles. |
| A4 | Right-click and Shift+F10 menus, action buttons, New File and New Folder targets, inline name errors, Rename with an open dirty tab in two windows. Case-only rename on APFS. |
| A5 | Delete a file and a folder, cancel each step, the unsaved-edits confirmation, tabs afterwards. |
| A6 | Symlink display and following, loops, outside changes from another terminal, root removal and Retry. |
| A7 | Scratches in a folder session; Save As outside the folder; outside file tabs. Quit and relaunch restores tabs, scratches, panel width, collapsed state, options and expanded folders. |
| A9 | Find and Find & Replace with **Current session** in a folder session: matches in unopened files, opening a result, Replace All opening affected files as unsaved tabs, the tab-capacity refusal, skipped files in Summary. **Current session** in an ordinary session behaves as **All open tabs** did. |
| A8 | Remove the folder between runs: Sessions mark, disabled Switch, Close with each scratch choice. Restore the folder and verify the mark clears. Close and reopen starts fresh. |

## Regression and handoff

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
  and `cargo test --locked` on Linux and macOS. The known flaky
  `clipboard_settings_validate_save_and_reload` (issue #38) is reported, not
  skipped.
- Independent review of the integrated feature under `REVIEW.md`.
- Record revision, terminal, inputs, visible results and any blocked case.

## Validation record

Pending. The stage is a design draft.
