# 04 — Delete

Final stage version `0.3.0-stage4`. Base `feat/folders` with stages 01–03
merged. Implementation branch `stage/folders_delete` when authorized.

## Outcome

Delete removes a file or a folder with its contents permanently, after a
confirmation. When the deletion would remove a file with unsaved edits in any
open tab, a second confirmation names those tabs. Afterwards, affected tabs
remain open and show the existing missing-file error.

## Starting a delete

Delete is available from the context menu, the **Del** button and the Delete
key in the panel. It is unavailable for the root.

## Confirmations

1. **Confirm delete.** A dialog in the existing destructive-confirmation style,
   with **Cancel** focused and **Delete** in red:
   - File: `Delete NAME permanently?`
   - Folder: `Delete folder NAME and everything in it permanently?` followed by
     a count, `N files and M folders`, computed before the dialog opens. If
     counting takes longer than 200 ms, show `Counting…` and keep updating;
     **Delete** is enabled only when counting has finished. Counting does not
     follow symlinks. If the count exceeds 100,000 entries, stop and show
     `more than 100,000 items`.
2. **Unsaved edits.** If any tab in any session of this profile has unsaved
   edits for a file inside the target, show a second dialog listing up to five
   of them (`notes.md in src`, `… and N more`) with **Cancel** focused and
   **Delete Anyway** in red. A save in progress for one of those files blocks the
   delete with `Wait for NAME to finish saving.`

Escape, Cancel or an outside click backs out at either step with no change.

## Deleting

- Recheck at commit that the target is the same entry the user confirmed
  (device and inode, and still not a symlink if it was not one). If it changed,
  stop with `NAME changed. Review Delete again.`
- Delete a folder depth-first without following symlinks inside it. A symlink
  is removed, never its target. A symlinked folder selected for delete removes
  the link only, and the dialog says `Delete link NAME?`.
- Stop at the first error and report it, for example
  `Could not delete build/out.o: Permission denied. 12 items were deleted.`
  Leave what remains on disk.
- Run deletion off the input thread with a progress line in the status bar
  for long deletions. It cannot be cancelled once started.

## Open tabs afterwards

- Tabs whose files were deleted stay open. Clean tabs show the existing
  missing-file error when viewed; Retry refresh and Close work as today.
- Tabs with unsaved edits keep their text and undo history and show the same
  error. Save follows today's rule for a missing target: the baseline check
  reports a save conflict and offers the existing conflict actions, so the
  file is not silently recreated. Save As works.
- The tree removes the deleted rows and selects the next sibling, else the
  previous one, else the parent.

## Acceptance and checks

- **D1.** Delete a file and a nested folder by menu, button and key. Exact
  counts in the dialog. Cancel at each step changes nothing.
- **D2.** Unsaved edits in this window, another window and another session
  trigger the second dialog; clean open files do not. A save in progress
  blocks.
- **D3.** Replace the target between confirm and commit and verify the stop.
  Symlinks inside a folder and a symlinked folder: only links are removed;
  targets outside the folder are untouched. Break the no-follow guard and
  verify the intended assertion fails.
- **D4.** Permission error part-way: message, partial result, remaining files
  intact.
- **D5.** Affected tabs: clean tab error and Retry refresh; dirty tab keeps
  text, undo, Save As.
- **Live (pending).** Confirmation focus and dismissal by mouse and keyboard at
  40×8 in macOS Terminal and Ubuntu Ptyxis.

## Validation record

Pending. The stage is a design draft.
