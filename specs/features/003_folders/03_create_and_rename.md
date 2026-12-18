# 03 — Create and rename

Final stage version `0.3.0-stage3`. Base `feat/folders` with stages 01–02
merged. Implementation branch `stage/folders_create_rename` when authorized.

## Outcome

Right-click on the panel, Shift+F10, or the action buttons offer New File, New
Folder, Rename and Delete. New File, New Folder and Rename work with an inline
name field in the tree. Names are validated before anything touches the disk.
Rename keeps open tabs pointing at the renamed file. Delete is shown here and
enabled in [stage 04](04_delete.md).

## Right-click routing

- Route right-button press and release through the same hit testing as the
  left button. A right-click is a press and release on the same still-valid
  target, like a left click.
- Outside the panel, right-click does nothing in this release; it must not move
  the caret or change a selection.
- On a panel row, select the row and open the context menu at the pointer,
  shifted to fit on screen. On empty space below the tree, open it for the root.
- On the header and action rows, right-click does nothing.

## Context menu

- Items: **New File**, **New Folder**, **Rename**, **Delete**. Rename and
  Delete are disabled (dim) for the root. Item labels use the role colors
  from the overview: New items green, Rename yellow, Delete red. The
  highlighted item uses reverse video.
- Keyboard: Shift+F10 (`folder_context_menu`) opens it for the selected row
  below that row. Up, Down, Enter, Escape. Escape or an outside click closes it
  with no effect.
- Action row buttons and keys act on the selected row without opening the
  menu: **+File**, **+Dir**, **Ren** (Ctrl+R, `rename_folder_entry`; see amendments), **Del**
  (Delete, `delete_folder_entry`). New File and New Folder also get commands
  `new_folder_file` and `new_folder_directory` without default keys.

## Target folder

| Selected | New File / New Folder creates in |
| --- | --- |
| A folder (expanded or not) | That folder. It is expanded. |
| A file | The file's parent folder. |
| Nothing, or empty space | The root. |

## Inline name field

- New: insert a temporary row at the top of the target folder's children,
  with its indicator and an empty single-line field. Rename: replace the row's
  name with a field holding the current name, with the stem selected (the
  part before the last `.`, or all of it for folders and dot-files).
- Field editing uses the existing single-line field behavior (caret, select,
  paste, clipboard). The field scrolls horizontally if the name is long.
- Enter commits. Escape, or focus leaving the panel, cancels with no effect.
  A click elsewhere in the panel commits if the name is valid, otherwise
  cancels.
- Validation errors appear on the row below the field in red and keep the
  field open.

## Name rules

Reject, with a specific message:

- empty or whitespace-only names;
- `.` and `..`;
- names containing `/` or NUL;
- names longer than 255 bytes in their native encoding;
- control characters (macOS and Linux allow them, but they break display);
- a name that already exists in the target folder. On macOS compare using the
  file system's own answer, because APFS is usually case-insensitive: attempt
  the create and report `NAME already exists.` from the error, rather than
  guessing case rules. Renaming only the letter case of an entry
  (`readme` → `README`) is allowed and must work on a case-insensitive
  volume.

Leading or trailing spaces are allowed but trimmed from the field before
validation. A name starting with `.` is allowed; if hidden files are off, the
new entry is still selected and shown until the folder is collapsed.

## Create

- New File creates an empty file with create-new semantics (fails if it
  exists) and mode from the umask. It is then opened in a tab and focused.
- New Folder creates the folder and selects it, expanded.
- Errors from the OS (permission, read-only file system, disk full) appear
  under the field and nothing is created.

## Rename

- Use a no-replace rename (`renameat2(RENAME_NOREPLACE)` on Linux,
  `renamex_np(RENAME_EXCL)` on macOS) so an entry that appeared meanwhile is
  never overwritten. Fall back to a link-and-unlink sequence only where the
  file system does not support it, and report an error if neither is possible.
- Rename never moves an entry to another folder.
- After success, retarget every tab in every session of this profile whose
  path is the renamed file, or lies inside the renamed folder, to the new
  path. Commit membership changes in one catalog generation. Unsaved edits,
  undo history and caret stay with the tab. Move the save baseline's supplied
  and resolved paths to the new location, keeping its file identity and
  version, so the next Save passes the baseline check without a conflict. Other windows apply
  the change through the normal catalog poll.
- Expanded-folder state and the selection follow the rename.
- A tab whose file is being saved or has an unresolved save blocks the rename
  with `Wait for NAME to finish saving.`

## Acceptance and checks

- **C1.** Right-click on a file, folder and empty space opens the menu at the
  pointer, fitted to the screen. Right-click on the document does not move the
  caret. Shift+F10 opens it for the selection.
- **C2.** New File and New Folder target table for each selection case, by
  menu, buttons and commands. The new file opens in a tab.
- **C3.** Every name rule, including a 255-byte boundary, multi-byte names,
  an existing name, and a case-only rename on a case-insensitive volume
  (live on macOS) and a case-sensitive one (Linux).
- **C4.** Rename a file open with unsaved edits in two windows and in a second
  session, and a folder containing open files. Tabs retarget with edits,
  history and baselines intact; Save writes to the new path. A rename racing
  a new entry of the same name does not overwrite it.
- **C5.** Cancel by Escape, focus loss, and outside click with an invalid
  name. Nothing changes on disk.
- **Live (pending).** Right-click delivery in macOS Terminal with mouse
  reporting on and in Ubuntu Ptyxis; case-only rename on APFS.

## Implementation notes and amendments

- **Rename key.** F2 is the global Actions key and a panel chord that
  shadows a global one fails keymap validation, so (confirmed by the user) Rename defaults to
  Ctrl+R in the `folder` context. It is rebindable like every command.
- **Delete.** `delete_folder_entry` (Delete), the **Del** button and the
  menu item are registered and drawn but disabled until stage 04.
- **Catalog.** `Change::RetargetPaths { from, to }` rewrites every tab row
  whose path is `from` or lies under it, in every session, in one
  generation. Rows keep their membership, so peer dirty claims stay valid
  and peer windows retarget the loaded tab in place on their next poll,
  unsaved edits included. The change is refused (`A tab for NAME is
  already open.`) when the same session already has a tab for a new path.
- **Ordering.** The rename runs under the profile's file-save lock after a
  catalog precheck. If the catalog commit then fails, the entry is renamed
  back. A local tab that is saving, queued or uncertain, or still opening,
  and a peer Save As transition into the renamed path, block the rename
  with `Wait for NAME to finish saving.` (or `…finish opening.`).
- **Baseline.** The document's supplied and resolved paths move to the new
  location. The baseline version is refreshed only when the file's identity
  and content are unchanged apart from the rename (ctime may move), so a
  file that changed on disk meanwhile still raises the normal conflict.
- **No-replace rename.** `renameat2(RENAME_NOREPLACE)` on Linux,
  `renamex_np(RENAME_EXCL)` on macOS; on `EINVAL`, `ENOSYS` or `ENOTSUP` a
  file falls back to hard link plus unlink, and a folder is refused. A
  case-only rename is allowed when the existing name is the same inode.
- **Keys while naming.** Field keys edit the name; Copy, Cut and Paste act
  on the field; any other command (Quit, Ctrl+E, Tab) leaves the field
  and runs as usual. macOS CI caught Ctrl+Q being swallowed while a New
  File name was still waiting for its answer.
- **Hidden entries.** A new dot-entry stays shown while hidden files are off
  until its parent is collapsed.
- **Limitation.** A folder session whose root lies inside a renamed folder
  keeps its old root; that session shows the missing-folder state.

## Validation record

Linux x86_64 container, Rust 1.100.0, version `0.3.0-stage3.dev.1`; the
finalized build reports `ede 0.3.0-stage3`. Draft CI on macOS passed.

| Check | Evidence | Result |
| --- | --- | --- |
| C1 | `app::folder::tests::context_menu_opens_by_right_click_and_shift_f10` (file, folder and empty space at the pointer, fitted near the right and bottom edges; right-click on the document leaves caret and selection; Shift+F10 below the selection; header and action rows ignored; Escape and outside click close) | Pass |
| C2 | `new_entries_go_where_the_selection_says` (folder, file, nothing; menu, buttons, commands), `editor::shared::entries::tests::create_makes_files_and_folders_once` (new file opens in a tab) | Pass |
| C3 | `app::folder::name::tests::*` (every rule, 255-byte boundary with multi-byte names), `names_are_checked_inline_and_cancelled_cleanly` (existing name reported from the OS), `entries::tests::case_only_rename_works_on_either_kind_of_volume`, `no_replace_rename_refuses_an_existing_name` | Pass (APFS live pending) |
| C4 | `entries::tests::rename_retargets_tabs_in_every_window_and_session` (local and peer dirty tabs, second session, undo and redo, Save to the new path, folder rename then file rename), `rename_onto_an_existing_name_changes_nothing`, `rename_waits_for_a_queued_save`, `rename_edits_in_place_and_follows_the_entry` (expanded state and selection follow) | Pass |
| C5 | `names_are_checked_inline_and_cancelled_cleanly` (Escape, focus loss, outside click with an invalid name; disk unchanged) | Pass |
| PTY | `tests/terminal.rs::folder_panel_renames_and_creates_entries` (Ctrl+R rename with stem selected, Shift+F10 New File opens a tab) | Pass |
| Mutation | Skipping the baseline refresh in `Document::retarget` fails the rename test with "b.txt changed on disk"; dropping the revision bump in `Tree::set_draft` fails `rename_edits_in_place_and_follows_the_entry` (the PTY test caught this as a real bug: the field never got focus) | Fails as intended |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256` | Pass |

Pending live checks (macOS Terminal and Ubuntu Ptyxis in UTM): right-click
delivery with mouse reporting on, Shift+F10 and Ctrl+R delivery, case-only
rename on APFS, role colors and the dim Delete item in a dark and a light
theme.

### Handoff to stage 04

- Entry operations run on the coordinator in
  `src/editor/shared/entries.rs` (`EntryRequest`, `EntryKind`,
  `Coordinator::folder_entry`), answered by `Event::FolderEntry`. Add an
  `EntryKind::Delete` there; reuse the affected-tab scan and the file-save
  lock from `rename_entry`.
- Panel side: `src/app/folder.rs` (`Sent`, `folder_entry_done`,
  `folder_command`). `Command::DeleteFolderEntry` is a no-op and
  `Menu::enabled(3)` returns false; the **Del** button is drawn dim in
  `ui/folder.rs::render`. Enable all three.
- `Tree::set_draft` must bump the revision whenever the draft changes; any
  new inline state that adds a layout target needs the same, because the
  runtime rebuilds the layout only when `LayoutSnapshot::signature` changes.
- Catalog path rewrite is in `recovery/catalog/registry/retarget.rs`
  (`rebase`, `check_retarget`); peer claim checks in `registry/work.rs`.
