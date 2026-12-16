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
  menu: **+File**, **+Dir**, **Ren** (F2, `rename_folder_entry`), **Del**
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

## Validation record

Pending. The stage is a design draft.
