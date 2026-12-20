# 04 — Delete

Final stage version `0.3.0-stage4`. Base `feat/folders` with stages 01–03
merged. Implemented on `claude/project-thread-ef8okh` (the session's assigned
branch, standing in for `stage/folders_delete`).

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

## Implementation notes and amendments

- **Decisions confirmed by the user.** Delete is permanent (no trash), with
  confirmation. A risky delete is never refused: unsaved edits get the second
  confirmation instead. The only stops are a save in progress for an
  affected file (transient) and an entry that changed after confirmation.
- **Readings of the spec.**
  - The second dialog reads `Unsaved edits will be lost in N files:` followed
    by up to five `NAME in FOLDER` lines (FOLDER is relative to the session
    root, or the root's name for a file in the root) and `… and N more`.
  - A folder's count reads `N files and M folders` with singular forms for 1.
    Symlinks and special files count as files; the target itself is not
    counted. An unreadable subfolder adds `. Some folders could not be read`.
    When counting stops at 100,000 entries, **Delete** is offered.
  - While a delete runs in a window, that panel refuses New, Rename and
    another Delete with `Wait for the delete to finish.`
  - Tabs opened through a symlinked folder count as inside it: deleting the
    link removes their paths too.
  - **Delete Anyway** carries the list the user saw. If another unsaved file
    appeared meanwhile, the dialog asks again with the new list.
  - Escape and outside clicks are ignored for the moment the editor checks a
    confirmed delete (no buttons are shown); its answer always follows.
- **Pieces.**
  - `src/app/folder/delete.rs`: the dialog (`Modal::FolderDelete`) and the
    `Counter` thread that reads the entry's identity (`lstat`) and counts it.
  - `src/editor/shared/delete.rs`: `count`, `delete`, `DeleteRequest`,
    `DeleteReply`, `Coordinator::start_delete` and `poll_deletions`.
  - `src/recovery/catalog/registry/deletion.rs`: `Registry::delete_survey`
    reads other live windows' dirty and Save As claims on rows under the
    target.
- **Matching.** A tab or save is inside the target when its path starts
  with the target's path, or when it resolves (following links) inside the
  target's resolved path. So a tab opened through a symlinked folder or
  another root spelling still asks for the second confirmation. A symlink
  target is matched by its own path only.
- **Ordering.** The coordinator checks this window's tabs and every running
  or queued save of this window (a Save As from any tab into the target
  blocks), takes the profile's file-save lock, surveys peers, rechecks the
  identity (device, inode, link and folder flags) and starts the deletion
  thread, then releases the lock. A running Export Retained Copy or remote
  tab Save As counts as a save. While a deletion runs, a save, export or
  remote copy in this window into the target is refused (`Wait for the
  delete to finish.`). A
  save that another window begins during a long folder removal is not held
  back; the removal then usually stops with `Directory not empty`.
- **Descriptors.** Counting is depth-first and holds one open folder per
  level, so wide folders count exactly under a 256-descriptor limit. Delete
  also holds one per level; a tree deeper than the limit stops with
  `Too many open files` and reports how much was removed.
- **No-follow walk.** Folders are opened with `openat(O_DIRECTORY |
  O_NOFOLLOW)` relative to their parent descriptor, entries are classified
  without following links (`d_type`, else `fstatat(AT_SYMLINK_NOFOLLOW)`),
  and removed with `unlinkat`. A symlink swapped in mid-walk makes the open
  fail rather than be followed. This adds nix's `dir` feature (no new crate).
- **Status line.** The coordinator owns the status text, so it reports
  `Deleting NAME…`, `Deleting NAME… N items deleted` (every 250 ms after the
  first 250 ms) and `Deleted NAME.` or the error, and sends the same answers
  to the panel for the tree update.
- **Tree.** `Tree::removed` drops the row, listings and expanded state under
  it; `Tree::after_removal` picks the next sibling, else the previous, else
  the parent. After a partial failure the parent and every expanded folder
  inside the target are listed again.
- **Limitations.** A folder session whose root lies inside a deleted folder
  is not warned about; that session shows the missing-folder state. A
  symlink being deleted is matched by the spelling it was confirmed with, so
  a tab reaching the same link under another root spelling (`/tmp` and
  `/private/tmp` on macOS) is not listed as unsaved; its edits stay in the
  tab and Save reports the usual conflict. Resolved-path matching for other
  windows' claims shares `Target::contains` with this window's check but
  has no test of its own.

## Validation record

Linux x86_64 container, Rust 1.100.0, version `0.3.0-stage4.dev.1`; the finalized build reports `ede 0.3.0-stage4`.

| Check | Evidence | Result |
| --- | --- | --- |
| D1 | `app::folder::tests::delete_confirms_with_exact_counts_and_backs_out_cleanly` (Delete key, context menu, **Del** button; exact `2 files and 1 folder`; Cancel focused; Cancel, Escape and outside click change nothing; **Delete** appears only after counting; both buttons fit 40×8), `app::folder::delete::tests::*` (text, counting, `Counting…`, five-plus-more list), `the_root_cannot_be_deleted` | Pass |
| D2 | `editor::shared::delete::tests::unsaved_edits_anywhere_ask_again_and_tabs_survive_the_delete` (dirty tabs in this window, a peer window and a second session; a clean open file needs no second step; a shorter confirmed list asks again), `unsaved_edits_through_another_path_ask_again` (tab opened through a symlinked folder), `a_save_in_progress_blocks_the_delete`, `saves_into_the_target_block_or_wait` (Save As from an outside tab blocks; a save during a running deletion waits) | Pass |
| D3 | `delete_removes_links_never_their_targets` (links inside, a dangling link, a symlinked folder), `a_replaced_entry_stops_the_delete` (replaced by a folder and by a symlink, in the deletion thread), `start_delete_refuses_a_replaced_entry` (the editor's own recheck), `counting_a_wide_folder_is_exact` (1,200 folders under `ulimit -Sn 256`) | Pass |
| D4 | `a_permission_error_stops_part_way` (run as an unprivileged user; root ignores permissions so the test returns early as root) | Pass |
| D5 | `unsaved_edits_anywhere_…` (clean tab shows `File refresh unavailable`; dirty tab keeps text, undo and redo; Save does not recreate the file; Save As writes), `deleted_rows_go_and_the_selection_moves_to_a_neighbour` (next, previous, parent; panel changes wait; partial failure relists) | Pass |
| PTY | `tests/terminal.rs::folder_panel_deletes_after_confirmation` (Delete key, count, Escape, Tab to **Delete**, `Deleted build.`) | Pass |
| Mutation | Dropping `O_NOFOLLOW` and classifying entries with a following `fstatat` makes `delete_removes_links_never_their_targets` fail on `outside/deep/keep.txt` (deleted through the link). Skipping this window's save-destination check fails `saves_into_the_target_block_or_wait`; matching by path only fails `unsaved_edits_through_another_path_ask_again` | Fails as intended |
| Review | Independent review per `REVIEW.md`: a Save As from this window into the target was not blocked, aliased paths skipped the second confirmation, and counting held a descriptor per pending folder. All three were fixed with the tests above. A second pass found exports and remote-tab copies uncovered and the refusal worded as a storage error; both fixed (`saves_into_the_target_block_or_wait`) | Addressed |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256` | Pass |

Pending live checks (macOS Terminal and Ubuntu Ptyxis in UTM): confirmation
focus and dismissal by mouse and keyboard at 40×8, the red **Delete**,
**Delete Anyway** and **Del** in a dark and a light theme, `Counting…` on a
large folder, and a permission error part-way.

### Handoff to stage 05

- Symlink handling for delete is final: links are removed, never followed
  (`editor/shared/delete.rs`). Stage 05's symlink descent work should keep
  `Tree::removed`/`after_removal` in mind when rows come from links.
- External changes: the panel only relists after its own operations.
  Stage 05's watcher should replace the targeted relists in
  `folder_entry_done` and `folder_delete_reply`.
- Running deletions live in `Coordinator::deletions` and are polled from
  `poll_background`; they are not cancelled at Quit (the thread is detached
  and finishes or stops with the process).
