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

## Validation record

Pending. The stage is a design draft.
