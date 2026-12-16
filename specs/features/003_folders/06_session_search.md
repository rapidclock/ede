# 06 — Session search

Final stage version `0.3.0-stage6`. Base `feat/folders` with stages 01–05
merged. Implementation branch `stage/folders_session_search` when authorized.

## Outcome

Find and Find & Replace offer two scopes, **Current tab** and **Current
session**. In an ordinary session, Current session searches every tab in the
session, as **All open tabs** does today. In a folder session it also searches
the folder's files that are not open. Results from unopened files open the file
at the match. Replace All can change unopened files by opening them as tabs
with the change unsaved.

## Scope option

- Rename the **All open tabs** option to **Current session** in the Find and
  Find & Replace options, Search Details, the Replace All confirmation, the
  README and `toggle_search_scope`'s description. The command ID stays the
  same so existing key bindings keep working. The scope is not a saved
  setting today, and stays per search window.
- Current session includes, in tab order: every tab in the session (named
  files inside and outside the folder, scratches, and read-only stream tabs
  as today), then, in a folder session, unopened folder files in tree order
  (folders first, case-insensitive), depth-first.
- An open tab's unsaved text is searched, never the file on disk, so a file
  open in a tab is never searched twice.
- The skip rules below apply only to the scan of unopened folder files. Open
  tabs are always searched in both scopes, whatever their name, location or
  size: a hidden file, a file under `.git` or a large file that is open in a
  tab is searched and replaced like any other tab.

## Folder file scan

- Walk the folder from the root on a background thread, using the stage 05
  rules for symlinks (three-hop chains, loop guard, targets outside the root
  allowed) and **Show hidden files**.
- Always skip the `.git` folder at any depth.
- Skip files that are not regular files, files over 16 MiB, files whose first
  8 KiB contain a NUL byte, and files that are not valid in the encodings ede
  opens. Count skipped and unreadable files by reason.
- Stop the walk after 100,000 files and say so in the status and Search
  Details (`Searched the first 100,000 files`).
- Read each file once and stream it through the existing matcher with the
  same Match case, Whole word and literal rules. Do not keep file contents
  after scanning; keep only match positions, a short line preview and the
  file's version (device, inode, size, modified time).
- Results appear progressively. The status bar shows progress
  (`Searching 1,240 files…`) and Cancel or Escape stops the scan, keeping the
  results found so far.

## Results

- Results from tabs appear first, grouped as today. Results from unopened
  files follow, grouped by root-relative path.
- Selecting a result from an unopened file opens it in this session (subject
  to the 64-tab limit) and moves to the match. If the file changed since it
  was scanned and the match is no longer at that position, open it at the
  line and show `NAME changed since the search. Search again to update.`
- Once a file is opened from the results, its remaining results continue
  to work against the tab's text, as for any open tab.
- **Summary** (Search Details) lists per-file counts and the skipped and
  unreadable counts by reason.

## Replace

- **Replace Next** on an unopened file's result opens the file and replaces
  in the tab, as for an open tab.
- **Replace All** with unopened files in scope:
  - The confirmation shows how many open tabs and how many unopened files will
    change, for example `Replace 42 matches in 3 tabs and 7 unopened files?`.
    **Cancel** is focused.
  - On confirm, each affected unopened file is opened as a tab and the change
    is applied there as one Undo step, unsaved. Nothing is written to disk.
    The user reviews and saves as usual.
  - Before opening anything, check that the new tabs fit in the session's
    64-tab limit. If not, refuse the whole Replace All with
    `Replace All would open N files, more than the M free tabs. Narrow the search or close tabs.`
  - Files that changed since the scan are rescanned when opened; matches
    that no longer exist are not replaced and are reported in the Summary.

## Ordinary sessions

In a session without a folder, Current session behaves exactly as **All open
tabs** does in `0.2.8`, apart from the label. Existing search tests continue to
pass with only label changes.

## Acceptance and checks

- **S1.** Labels everywhere, and a config that binds `toggle_search_scope`
  still toggles the scope.
- **S2.** Folder scan: hidden toggle, `.git` skipped, binary, oversize,
  undecodable, unreadable and non-regular files skipped with counts, symlink
  rules, loop guard, and the 100,000 file limit.
- **S3.** An open file with unsaved edits is matched on its tab text and not
  on disk; it is not listed twice. An open hidden file, an open file under
  `.git` and an open file over 16 MiB are searched and replaced in both
  scopes with **Show hidden files** off.
- **S4.** Opening a result from an unopened file, including after the file
  changed on disk.
- **S5.** Replace All across tabs and unopened files: confirmation counts,
  opened tabs with unsaved changes and one Undo step each, nothing written to
  disk, capacity refusal leaves everything unchanged. Break the capacity
  check deliberately and verify the intended assertion fails.
- **S6.** Cancel a long scan; input stays responsive during a scan of a large
  folder.
- **Live (pending).** Search and Replace All in a folder session in macOS
  Terminal and Ubuntu Ptyxis at 40×8 and a normal size.

## Decisions made during implementation

Where this spec was silent, the implementation chose the following. Each is
easy to change if the user prefers otherwise.

- **Previous and Next** move through matches in open tabs only, as before.
  Matches in unopened files are reached from the results list, so stepping
  through results never opens files by itself. Find (and the Replace All
  count) scan the folder afresh; Previous and Next reuse the scan of the same
  query and scope.
- **Replace All count.** In a folder session with Current session, pressing
  Replace All opens the confirmation at once and counts in the background
  (`Counting matches… N so far`). **Replace All** in the dialog does nothing
  until the count has finished; a cancelled or failed count shows
  `Counting stopped; search again before replacing`. The confirmation's last
  line reads `Unopened files open as tabs; one undo step each; no disk save.`
  Ordinary sessions and Current tab keep the old confirmation, which now says
  `Current session` or `Current tab`.
- **Results list bound.** Previews are kept for the first 10,000 matches in
  unopened files; counts stay exact beyond that and Search Details says
  `The list shows the first 10,000 matches in unopened files`.
- **Column** of an unopened file's row counts cells with tabs every four
  columns, which matches the editor for ordinary text.
- **Opened results.** A match is checked by its exact text at the scanned
  position when its file opens. Selecting another row of a file that is now
  open does the same check against the tab's text. The next Find, Previous or
  Next lists that file from its tab and drops its folder rows.
- **Skip reasons** in Search Details: binary, larger than 16 MiB, not UTF-8
  text, not regular files (sockets, FIFOs, devices), and unreadable (files,
  folders and links that cannot be read or followed). A NUL anywhere in a
  file counts as binary, since ede cannot open such a file.
- **Missing root.** The scan reports the side panel's message
  (`Folder not found: PATH`) after the tab results and searches no files.
- **Replace All and changed files.** A file whose match count differs from
  the scan when it is replaced is listed in Search Details as
  `NAME changed since the search: replaced X of Y matches`; a file that could
  not be opened as `NAME was not changed: it could not be opened`.
- **Cancelling** the Replace All opening phase (Cancel search, editing the
  Replace field) shows `Replace All cancelled; opened files are unchanged`
  and leaves the files that already opened as unchanged tabs. Closing a tab
  or quitting during that phase drops the Replace All and goes ahead at once.
- **One file, two paths.** A file reached again through a link (same device
  and inode) is searched once, at its first path in tree order, so counts and
  Replace All never cover it twice.
- Files are opened non-blocking, so a FIFO that replaced a listed file cannot
  stall the scan or quitting.

## Validation record

Status: implemented in [PR 52](https://github.com/rapidclock/ede/pull/52)
from `claude/project-thread-iudnp1`, finalized at `0.3.0-stage6`
(`ede --version` reports `ede 0.3.0-stage6`). Live checks pending.

| Check | Evidence |
| --- | --- |
| S1 labels and binding | `Current session` in the scope option, Options summary, Replace All confirmation, README; command ID `toggle_search_scope` unchanged. PTY test `tests/terminal.rs` expects `>Current session<`; `app::folder::tests::replace_all_in_a_folder_session_counts_before_confirming` toggles the scope with `ToggleSearchScope`. |
| S2 folder scan | `editor::search::folder::tests::walk_follows_tree_order_and_skips_by_reason` (tree order, hidden on/off, `.git` at any depth, binary, oversize, UTF-16 BOM, invalid UTF-8, FIFO, broken link, BOM offsets); `links_loops_and_the_file_limit` (links outside the root, loop guard, file limit); `missing_root_is_refused_with_the_panel_message`; `hits_describe_lines_columns_and_previews` (row budget). The in-memory matcher is checked against the paged scan on every input of `tests/search.rs`. |
| S3 open tabs | `editor::search::tests::current_session_lists_tabs_then_unopened_files_and_opens_them` (unsaved text searched, file not listed twice); `open_hidden_git_and_large_files_are_searched_as_tabs` (hidden, `.git`, 16 MiB + 15 bytes, both scopes, replaced in tabs only); `folder::tests::open_files_are_not_searched_twice` (path and link alias). |
| S4 open from results | `current_session_lists_tabs_then_unopened_files_and_opens_them`: opens at the match with ordinal, and a file changed on disk opens at its line with the notice. |
| S5 Replace All | `replace_all_opens_unopened_files_with_unsaved_changes` (count, new tabs, unsaved, one Undo each, disk unchanged); `replace_all_reports_files_that_changed_since_the_search`; `replace_all_refuses_past_the_tab_limit`. Deliberate break: disabling the capacity check (`if false && files.len() > free`) fails `replace_all_refuses_past_the_tab_limit` at `no file was opened` (64 tabs instead of 63). |
| S6 cancel and responsiveness | `cancelling_a_scan_keeps_its_results_and_input_stays_responsive` holds the walk after one file, edits while it waits, cancels, and checks the kept results and message. |
| Review fixes | `cancelling_replace_all_while_files_open_changes_nothing`, `closing_a_tab_while_files_open_is_not_deferred`, `invalidating_during_a_scan_clears_busy`, `a_cancelled_count_is_reported_incomplete`; `links_loops_and_the_file_limit` checks a link alias is searched once. |
| Ordinary sessions | `no_folder_scan_outside_current_session_of_a_folder`; all existing search tests pass with only the label change. |
| Live (pending) | Search and Replace All in a folder session in macOS Terminal and Ubuntu Ptyxis at 40×8 and a normal size. |

Linux container: `cargo fmt --check`, `cargo clippy --all-targets`, and
`cargo test --no-fail-fast` with `ulimit -Sn 256` pass (574 unit tests, all
integration suites). `app::folder::tests::polling_is_bounded_and_off_the_input_thread` (stage 05)
failed once on macOS CI at `a check was sent`: the same tick that sends the
check also polls the lister, which can already have answered and cleared
`checking`. The test now asserts the check time instead.

### Review

One independent review pass per `REVIEW.md` found, and this stage fixed:
cancelling or closing a tab during the Replace All opening phase left the
window busy and deferred the close until a later search; editing the query
while only the scan ran left the window busy; a file and a link to it were
counted and replaced twice; a cancelled opening left stale Summary notices;
the opening phase could start before a cancelled run was reaped; a cancelled
count never reported itself; and a FIFO swapped in after listing could block
the scan and quitting.

### Handoff to stage 07

- Live checks for this stage are listed in the PR and above; stage 07 should
  repeat Search and Replace All in a folder session at 40×8 and a normal
  size in macOS Terminal and Ubuntu Ptyxis.
- The scan lives in `src/editor/search/folder.rs` (`Scan`, `Limits`); its
  results join the list through `Results::files` in
  `src/editor/search/results.rs`. File rows are appended without a new page
  generation because they always follow the tab rows.
- `SearchRequest::folder` is filled by `AppState::search_request` from the
  side panel (root and **Show hidden files**). `SearchRequest::count` and
  `Status::counted` carry the Replace All count token.
- Previous and Next intentionally stay within open tabs; see the decisions
  above if the user wants otherwise.

