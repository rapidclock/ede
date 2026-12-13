# Improvement Spec — Type and browse file paths

**Status** — Implemented, tested, and independently reviewed in PR
[#22](https://github.com/rapidclock/ede/pull/22).
**Release** — The user confirmed `0.1.3`, the patch release already underway
on `main` at `0.1.3-dev.1`. The branch used `0.1.3-dev.2` for development and
was finalized at `0.1.3` with the user's approval.
**Branch** — `enhance/file-picker-path`, based on `main` at `0dd50c8`.

## Current behavior and scope

Open File and Follow File share a directory list and a path field. The field
accepts literal text or paste, resolves it on Enter, and stays independent of
list selection. Tab changes focus. Save As and Export Retained Copy accept a
destination in a text-only prompt.

Use the same path and list interaction for all four dialogs, including Save As
from an unnamed buffer, a save error, and a guarded close or quit. Open and
Follow select existing files. Save As and Export select new destination paths.
This supersedes the affected path-entry, focus, and Save As behavior in
[Stage 04](../features/001_initial_mvp/04_tabs_and_file_picker.md#open-dialog) and the
destination entry for retained export in
[Stage 08](../features/001_initial_mvp/08_pipes_and_follow.md).

## Path field and listing

- Show an editable, single-line **Path** field alongside the directory list
  and Up, paging, and Cancel controls. Open and Follow start in the active
  file's parent or, for an unnamed tab or empty session, the launch directory.
  Save As and Export start in the launch directory so a bare filename still
  targets the same directory as before. Initially show the starting directory
  with a trailing `/`. Open and Follow start with list focus and preserve
  Enter-to-activate on the first row. Save As and Export start in the field.
- Accept typing and paste into the field, with Left/Right, Home/End,
  Backspace/Delete, select-all, and mouse caret placement. Typing or pasting
  from the list moves focus into the field and edits the displayed path. An initial
  `/` or `~`, typed or pasted at the end of a path supplied by the browser,
  starts a fresh rooted path. Select-all also lets the user replace any draft
  by typing or pasting. Otherwise paste inserts at the caret or replaces the
  selection. Preserve input order when Enter follows a paste. Keep the
  existing 4096-byte typed/pasted field limit and report rejected input.
- Accept absolute paths, bare `~` and `~/` for the user's home, `.` and `..`,
  and relative paths. Resolve relative edits against the directory last
  entered explicitly through the browser, initially the starting directory.
  Live preview of a typed path leaves that base in place, so editing `a/b`
  continues from the original base after the list previews `a/`. Preserve
  native path spelling and symlink traversal, including how the filesystem
  interprets `..` after a symlink. Spaces and shell metacharacters are
  literal. Named-user expansion, variables, globs, and shell evaluation are
  outside scope. Show a diagnostic if the home directory is unavailable.
- While the user types, edits, or pastes, list an exact readable directory as
  soon as it resolves, with or without a trailing `/`. For a partial final
  component, list matching siblings in its resolved parent. An exact file
  selects its row in its parent, including when the row would normally be on
  a later page. A preview never rewrites the user's draft, moves the caret,
  opens a file, or creates a destination. When an intermediate component
  fails, keep or show the deepest readable directory reached. Keep the last
  usable listing if the worker cannot read that directory.
- An explicit highlight change by arrow key, page navigation, or single click
  fills the field with the row's full path, adding `/` to directory rows.
  Wheel scrolling that changes the highlight does the same. Enter or double
  click on a directory row, Enter on a directory path, and Up enter the chosen
  directory and reset the field to its full path with `/`. Replacing the field
  from the list puts the caret at the end for continued typing. Mouse and
  keyboard navigation stay available while the field shows a draft.
- Preserve native row selection for paths that cannot round-trip through the
  editable UTF-8 field, including non-UTF-8 names, and paths beyond its input
  limit. Show a safe path representation with an indication that it cannot
  be edited as displayed. Row activation uses the original native path.
  User input replacing that representation starts a new draft. Escape terminal
  control characters in paths, list rows, and diagnostics.

## Completion and feedback

- Tab with path-field focus completes the current component at the caret.
  Match literal prefixes using the displayed names' exact spelling, including
  hidden entries, across the whole directory. A unique match fills the name
  and adds `/` for a directory when needed. Several matches extend to their
  longest common prefix and are available through the list. If there is no
  extension, keep the draft and show the matches or the no-match feedback.
  Keep other components intact when editing in the middle of a path. Tab
  never activates a file or destination. Outside the field Tab moves focus.
  F6 and Shift+F6 cycle controls in either direction from any control, and
  Shift+Tab still moves focus backward. Expose the completion key in the
  picker and keep focus traversal and paging accessible at `40×8`.
- Color the entire first invalid component red once validation for the latest
  edit finishes. A final component with at least one valid completion is
  pending input and stays uncolored. In `~/work/bogus/notes.txt`, where
  `~/work` exists and `bogus` is absent, color `bogus` and leave the suffix
  editable. A file followed by `/` where a directory is required, an unreadable
  directory, and an unsupported or broken entry report the failing component
  and a short reason. Supply text feedback for invalid paths even without
  color. Editing clears outdated feedback while the new path is checked.
- In Save As and Export, a missing final filename under an existing readable
  parent is a valid candidate and stays uncolored. Missing parents and a
  trailing `/` on a missing directory are errors. Existing files and other
  occupied destinations cannot be chosen. Direct users to a new name and
  keep their draft available for correction.

## Submission and failures

- Enter in the field submits the current draft. An empty draft prompts for a
  path and keeps the picker open. Enter or double click in the
  list submits its selected row. The mode's primary button uses the same
  target as the last field or list interaction. A directory submission always
  browses. A valid file submission opens or follows that file through the
  existing document route. A valid new destination submits Save As or Export
  to the original tab. Preserve the guarded tab identity, the close or quit
  decision flow, and the retained-copy extent and its explanatory text.
- Treat preview and completion as advisory. Recheck the submitted path and
  use the existing busy-path, no-overwrite, source-protection, and storage
  checks at admission and publication. If the path changes between preview
  and submission, report the failure through the existing error route and
  keep the original file and editor contents safe. A cancelled browse creates
  no file and returns through the invoking dialog's existing cancellation flow.
- Run path and directory I/O off the UI thread. Keep the listing paged and
  bound retained completion data. Escape remains responsive while a request
  is pending. An edit, selection, directory change, cancellation, or new
  dialog revokes older results that would change the current field, listing,
  feedback, or submitted target. At terminal sizes below `40×8`, preserve
  the draft and inhibit activation until the dialog fits again.

## Acceptance criteria

| ID | Observable check |
| --- | --- |
| A1 | In Open and Follow, paste a full path containing spaces and verify the file row is selected without opening it. Enter opens or follows it. Pasting a directory enters its preview and leaves the picker available. Test `~`, `~/`, `.`, `..`, a nested relative path whose preview changes directories, and a symlink path with `..`. |
| A2 | Type through several directories, break an intermediate component, verify the red component and text feedback, then fix it in place. Also check an unmatched final component, a valid partial component, an inaccessible directory, and a disappeared entry. |
| A3 | Verify Tab completes a unique directory and file, extends a shared prefix, leaves a no-extension draft intact, and finds a matching entry beyond the first page. Check middle-component completion, hidden entries, and a path with Unicode. |
| A4 | Alternate arrow keys, paging, clicks, typing, and paste in one picker. Verify single-click and keyboard highlight mirroring, typing after a selected directory, Up, double click, and activation of a native row whose name cannot be edited as UTF-8. At `40×8`, reach the field, list, paging, and Cancel by keyboard and mouse. Resize below the minimum and back. |
| A5 | Browse and create a new destination through Save As and Export. Exercise ordinary and guarded Save As, including an inactive target, and verify they affect the original tab. Verify bare destination names initially resolve from the launch directory. Check retained export content and reject a missing parent, an occupied or protected path, and a destination that appears before publication. Cancel and verify no save, export, or guarded close occurs. |
| A6 | Gate an older filesystem request while editing, selecting a different row, submitting a newer target, or closing and reopening the picker. Verify late results cannot change the active dialog or act on the older target. Verify Enter immediately following a paste submits the pasted path once. |

## Validation record

- Draft basis — Inspected upstream `main` at `0dd50c8`, including the picker,
  dialog routing, key bindings, save and export paths, and existing terminal
  regressions. The user selected all four dialogs, highlight mirroring, and
  longest-common-prefix completion.
- Test-first baseline — `picker_completes_a_path_and_previews_without_opening`
  failed on macOS before implementation because Tab did not reveal the completed
  directory's contents.
- A1–A3 — PTY tests exercised Open and Follow through field preview, completion,
  correction, and explicit submission. Filesystem fixtures covered relative and
  home path resolution, symlink traversal, unreadable and unsupported entries,
  an exact selection past the first page, and hidden, Unicode, and
  middle-component completion. The exact-spelling fallback was exercised on
  the case-insensitive macOS filesystem.
- A4 — PTY tests covered keyboard navigation, paging, mouse caret placement,
  primary-button routing, double-clicks, and resize below and back to 40×8.
  The Ubuntu suite exercised native non-UTF-8 rows. Keymap tests verified
  traversal and existing custom assignments.
- A5 — PTY tests covered ordinary and guarded Save As, an inactive target,
  occupied-path rejection, and cancellation and publication of a retained
  copy. Unit checks exercised launch-directory resolution, source protection,
  and publication races. Independent review deliberately bypassed the occupied
  destination guard in an isolated copy. The focused check compiled and failed
  on the expected destination diagnostic assertion.
- A6 — Two explicit worker gates verified that a superseded request could
  neither publish a reply nor survive a cancellation ahead of the latest
  request. App tests verified stale-reply revocation and delayed completion
  below 40×8. PTY tests covered paste followed immediately by Enter.
- Local macOS 27.2.1 ARM64 — Formatting, strict all-targets Clippy, and the
  locked workspace suite passed on Rust 1.100.0. The suite passed 412 tests
  and left 13 ignored.
- Ubuntu 26.10 ARM64 on UTM — Formatting, strict all-targets Clippy, and the
  locked workspace suite passed on Rust 1.100.0 with tmux 3.7b. The suite
  passed 415 tests and left 14 ignored.
- Review — A separate reviewer verified the fixes against A1–A6, reran focused
  macOS checks and the publication-race check, and reported no open findings.
- Scope of checks — The default suite leaves stress benchmarks ignored.
  The Ubuntu count also excludes the optional Xvfb clipboard check.
- Version finalization — Verified the manifest and lockfile agree on
  `0.1.3` and both compiled binaries report `ede 0.1.3`. Formatting,
  strict Clippy, and both locked workspace suites passed again with the
  same counts.

END
