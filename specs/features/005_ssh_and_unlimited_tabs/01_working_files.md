# 01 — Working files in ede's own folder

Stage version `0.5.0-dev.1`. Base `feat/ssh-and-unlimited-tabs`. Implementation
branch `stage/working_files`.

## Outcome

Nothing changes on screen. Every file ede creates for its own use while it
runs now lives in the Instance's own folder inside the profile instead of the
system's temporary folder. The folder is private to the user, is removed when
the Instance quits, and is removed at the next start of ede 0.5.0 with that
profile if the Instance crashed or was killed.

This stage comes first because [stage 03](03_sleeping_tabs.md) closes the
working files of Tabs that are not in use. Today an open file keeps its data
alive even when a cleaner removes its name. Linux removes entries in `/tmp`
that have not been touched for 10 days, so a closed working file there would
be gone when its Tab wakes.

## What moves

"Working files" are all of the following. Today each is created in the
system's temporary folder (`TMPDIR`, else `/tmp`).

| Files | Created in | Today |
| --- | --- | --- |
| A document's folder `ede-XXXXXX` with `text`, `lines`, `tree`, `history` and `fork-tree`, and the unnamed files made inside it (staged transactions, history budget bitmaps, compaction maps, the history of a restored scratch and of an adopted capture) | `Store::empty` in [`src/document/source.rs`](../../../src/document/source.rs), and `bitmap.rs`, `compact.rs`, `live.rs`, `model.rs` beside it | `tempdir()` when `OpenOptions::working_directory` is `None`, which is what the editor passes |
| The folders of a refresh, a prepared batch edit and a compaction | `refresh.rs`, `prepared_edit.rs`, `compact.rs` | The parent of the document's folder, so they follow it |
| Captures of Stdin, followed files and HTTP(S) downloads | `CaptureFactory` in [`src/document/live.rs`](../../../src/document/live.rs) | Same `OpenOptions`, so they follow too |
| The paste and clipboard spool | `Spool::new` in [`src/spool.rs`](../../../src/spool.rs), called from the terminal input thread ([`src/ingress.rs`](../../../src/ingress.rs)) for a paste through the terminal, from `read_helper` in [`src/clipboard.rs`](../../../src/clipboard.rs) for the output of the desktop clipboard's helper process, and from the editor ([`src/editor/clipboard.rs`](../../../src/editor/clipboard.rs)) for a copy | `tempfile::tempfile()` |
| The spooled result list of a search | `Writer::new` in [`src/editor/search/results.rs`](../../../src/editor/search/results.rs) | `tempfile::tempfile()` |

Not working files, and unchanged: the staging file of a Save, which is
written beside its destination; the staging file of the settings file; and
everything already in the profile (`catalog`, `objects`, `registry.lock`).

## Layout

```text
<profile>/instances/<instance id>/     0700, exists today
├── lease                               exists today
├── state                               exists today
└── work/                               0700, new
    ├── ede-XXXXXX/                     0700, one per document generation
    │   ├── text  lines  tree  history  0600
    │   └── …
    └── (unnamed files: spool, search results)
```

- `<profile>` is the recovery profile: `EDE_STATE_DIR`, else
  `$XDG_STATE_HOME/ede`, else `$HOME/.local/state/ede`; on macOS
  `$HOME/Library/Application Support/ede`.
- `work` is created by the Instance right after its `lease`, under the
  registry lock, with mode 0700 (`maintenance::create_work`), before the
  sweep runs. Creation that fails stops startup the way an unusable
  profile does today: `Recovery profile at ROOT is unusable: ERROR`, exit
  status as today, the catalog untouched. The half-made folder with its
  `lease` stays behind. Its `lease` is not locked, so the next start
  removes it.
- Names inside `work` are random, as `tempfile` makes them today. Files keep
  mode 0600 and folders 0700 (`private_file`, `platform::secure_directory`).
- Unnamed files are created in `work` and unlinked at once, as
  `tempfile::tempfile_in` does. They need no cleanup.

## How the editor gets the folder

- The profile must be open before the storage service starts, because the
  folder's name contains the Instance's ID. In 0.4.0
  `Editor::with_options` in [`src/editor.rs`](../../../src/editor.rs)
  created `StorageService::with_stop_flag` first and `shared::Shared::new`
  (which opens the profile) second. The editor thread now opens the
  profile first. A profile that cannot be opened is still reported with
  `Event::ProfileUnavailable` and the same text as in 0.4.0.
- The storage service, the capture factory, the spool and the search result
  writer all use the one `work` path. `OpenOptions::working_directory`
  carries it for documents and captures; `Editor::with_options` sets it
  and ignores a value the caller put there. The editor's own spools and
  the result list ask the storage service for the same path
  (`Coordinator::working_folder`). `Spool::new` and the result list's
  `Writer::new` take the folder as an argument.
- **The one thread that starts before the profile is open** is the
  terminal input thread, and it creates the spool of a paste. It shares a
  cell with the editor thread: `WorkingFolder` in
  [`src/working_folder.rs`](../../../src/working_folder.rs). The cell is
  set once and read-only after that. The editor thread fills it with the
  `work` path as soon as the profile is open (`set`), or marks it failed
  when the profile cannot be opened (`fail`). A paste that begins while
  the cell is still empty is reported first. Its next byte then waits for
  the cell (`wait`) and checks the thread's stop flag every 5 ms. With the
  cell marked failed the paste is rejected with `No folder for working
  files`. A thread that is told to stop while it waits rejects the paste
  too.
- **A paste that starts before the profile is open** is reported to the
  app at once, so the app chooses its target from what is on screen when
  the paste starts, as in 0.4.0. The paste's file is made in `work` with
  the paste's next byte, and that byte waits until the folder is known.
  The paste does not land in a Tab: 0.4.0 already refuses a paste that
  starts while no Tab is on screen, with `Paste requires editor or path
  field focus`, and that is unchanged. The paste is staged, refused, and
  its file closed. The next paste is taken.
- **The desktop clipboard has no thread of its own that creates spools.**
  A desktop paste is read on behalf of the editor thread
  (`Coordinator::native_paste` in
  [`src/editor/clipboard.rs`](../../../src/editor/clipboard.rs)), which
  runs only after the profile is open. It hands the `work` path to
  `Backend::read`, and `read_helper` stages the helper process's output
  there. Without a folder the paste fails with `Could not stage desktop
  text`.
- A result list whose file cannot be created only loses the list, not the
  search, as in 0.4.0.
- `Startup::Legacy` (test fixtures only) has no Instance folder. It uses
  its store's own profile folder for working files and fills the cell
  with it. It does not use the system's temporary folder.
- `OpenOptions::working_directory: None` keeps its meaning (the system's
  temporary folder) in one place only, `Store::empty`, for tests,
  benchmarks and users of the library. No code path of a running editor
  may fall back to it: when the `work` path is missing the operation
  fails instead. Tests that only need some folder build their cell and
  their spools on the temporary folder with helpers that exist only
  under `#[cfg(test)]` (`WorkingFolder::temporary`, `Spool::temporary`).

## Removal

1. **A document's folder** is removed when its last user goes, as today
   (`Drop for Store` hands it to the `ede-reclaim` thread). Nothing changes.
2. **Normal exit**, in this order:
   1. The storage workers stop. `Shutdown::wait` joins them without a time
      limit, as today. Capture threads get their existing bounded wait.
   2. The Instance removes `work` and everything in it
      (`maintenance::remove_work`, called by `Drop for Registry`). It
      does **not** hold the registry lock for this: the folder is its
      own, its `lease` is still locked, and no other Instance touches it.
      A large `work` therefore never delays another Instance.
   3. Under the registry lock (tried once, as `Drop for Registry` did in
      0.4.0; [stage 02](02_saved_tab_list.md) makes it a wait of up to one
      second) it removes `state`, `lease` and the folder, which is empty
      by then. `maintenance::remove_instance` in
      [`registry/maintenance.rs`](../../../src/recovery/catalog/registry/maintenance.rs)
      does this, as in 0.4.0. It does not remove a folder that still
      holds something.

   An ede that shuts down during startup, after a file monitor error or
   a failed attach, closes in the same order (`Coordinator::close`).
   When the storage service cannot start, the profile is closed and the
   folder removed as well.

   Cases that leave the folder for the next start: the lock was not got
   (`work` is gone by then, `state` and `lease` stay); a
   capture thread that was abandoned after its bounded wait created a file
   while `work` was being removed (the removal then fails with "not empty"
   and the error is ignored); and an exit after Stdin was read or the
   terminal's output was lost, where the editor thread is given 250 ms to
   end ([`runtime.rs`](../../../src/runtime.rs)) and the process ends
   without it when it does not.
3. **Exit on a signal** (SIGINT, SIGTERM, SIGHUP) uses the same path, best
   effort, as today's cleanup does.
4. **After a crash or SIGKILL.** `maintenance::sweep`, which every start runs
   under the registry lock, already finds Instances whose `lease` is not
   locked. What it does with each:
   - Under the lock it calls `remove_instance`: `state`, `lease`, then the
     folder if it is empty. A dead Instance that left nothing else is
     gone at once.
   - When that fails, because the folder is not empty or for any other
     reason, the sweep notes the folder. After the lock is released, the
     background thread `ede-sweep` removes each noted folder whole
     (`maintenance::remove_dead`). So removal of a large `work` never
     holds the registry lock or the start.
   - The thread removes the whole dead folder, not only `work`. An
     Instance that was killed while it replaced its `state` leaves a
     temporary state file next to `work`, and that must go too.
   - A folder without a `lease` is dead for every later sweep, so a
     removal that is interrupted, also because ede ends first, is
     finished by the next start.
5. **Never removed:** anything of an Instance whose `lease` is locked;
   anything outside `<profile>/instances/<id>/`. Removal does not follow
   symbolic links: a link found inside a dead folder or inside `work` is
   unlinked, not entered, also when `work` itself is a link. An entry in
   `instances/` that is a symbolic link is no Instance: the sweep skips
   it entirely and removes nothing behind it.
6. A removal error is ignored and retried at the next start. It never stops
   startup or Quit and is not shown.

Leftovers of ede 0.4.x and older in the system's temporary folder are not
touched: they cannot be told from another user's or a running older ede's
files.

An ede 0.4.x that starts with the same profile and sweeps a dead 0.5.0
Instance removes `state` and `lease` and fails to remove the folder because
`work` is in it. It ignores that error. The next 0.5.0 start removes the
rest.

## Disk space

- Working files now count against the profile's file system, beside the
  saved list and the stored texts.
- **What ede writes leaves as much free again as it takes.** So it takes
  no more than half of what is left. At least 8 MiB stay free beside
  working files and pastes, and at least 1 MiB beside the saved list and
  the stored texts. 512 MiB (`disk_reserve_bytes`) are enough beside
  anything. What one piece of work writes in many steps (an edit, a
  download, a paste) counts as a whole. A save asks the disk of the
  user's file for the length of the text and 1 MiB, as it does on a
  server.
- **On a disk that fills up, what needs least is refused last.** First a
  large file can not be opened any more, or a Replace All over much text
  not be made. Then the next letter is refused. What was typed until then
  can still be saved, a text without a file can still be stored, and ede
  can still be ended: they ask for less than a letter does.
- The messages stay: `insufficient working disk space` from the document
  store, `Insufficient temporary disk space` from the spool and
  `Insufficient recovery disk space` from the recovery store. On a disk
  with nothing left at all the system's own words can come first.
- When the temporary folder and the profile were on different file systems,
  a full temporary folder used to leave recovery checkpoints unaffected. Now
  one disk is enough to stop both. This is accepted; the README says where
  the files are and that `EDE_STATE_DIR` moves them.
- What a profile's disk shows when less than that is free:
  - Opening a further file is refused with `Insufficient recovery disk
    space`, because listing the Tab in the catalog comes first. When
    only the check of a working file fails, the Tab reports
    `insufficient working disk space`.
  - Tabs that are loaded stay as they are and can be read. Showing a
    loaded Tab again can report `insufficient working disk space`,
    because comparing it with the file on disk needs a working file.
  - An edit is refused with `insufficient working disk space` and
    changes nothing.
  - With less than 1 MiB Quit is refused with `Insufficient recovery disk
    space` while a scratch has something to save or a caret has moved.
    SIGTERM still ends ede, restores the terminal and removes the
    Instance's folder.
  - Nothing is lost: with room again, edits and Save work, and a
    scratch's last checkpoint is there after a relaunch.

## Speed

`/tmp` is often memory-backed on Linux and the profile is on disk. Measure,
with a release build, on the same machine, before and after: opening a
200 MiB file to `Ready`, typing a character in it, Save, and a 64 MiB paste.
Record the numbers in the validation record. The interaction budgets that
the terminal tests enforce and the memory-capped CI benchmarks must pass
unchanged. If a number is more than 1.5 times worse on a profile on local
disk, find the cause (the 8 MiB `sync_data` step of `Source::append` is the
first suspect) and record the decision; do not change durability of files
that the user saves. The numbers and the decision are under
[Speed and the 8 MiB sync](#speed-and-the-8-mib-sync).

Copy-on-write clones (`platform::clone_file`) work only inside one file
system. They now succeed for files on the profile's file system and fail
over to a copy elsewhere, as today.

## README

- The paragraph that names `TMPDIR` for the working files of Stdin, followed
  files and downloads names the profile instead.
- "Storage and architecture": temporary files are in the profile under
  `instances/`, private, removed on exit and, after a crash, at the next
  start. `EDE_STATE_DIR` moves them together with the profile.
- No mention of specifications or stages.

## Acceptance and checks

Terminal tests run the real binary with `EDE_STATE_DIR` and `TMPDIR` set to
two empty folders of the test.

| Check | Criterion |
| --- | --- |
| C1 | A run of the real binary that opens files, edits, pastes more than 64 KiB through the terminal, searches with a spooled result list, follows a file, opens an HTTP address from a local test server, refreshes a changed file, runs Replace All over several Tabs and saves, never creates an entry in `TMPDIR`. Checked while running and after Quit. A second run does the same with text read from Stdin. Unnamed files leave no entry anywhere, so they are checked through the process's open files: on Linux every target of `/proc/PID/fd` that is a regular file lies inside `<profile>` or the folder of the test's own files (an unlinked file still shows the folder it was made in); the check is made while the paste spool exists and while the result list exists. A paste that starts before the profile is open is staged in `work` as well, and is then refused with `Paste requires editor or path field focus` as in 0.4.0. The test needs no hook in the product for this: it holds an exclusive `flock` on `<profile>/registry.lock`, which holds the opening of the profile back. Unit tests cover the waiting, failed and stopped cell, and the desktop clipboard: the helper process's output is staged in the folder that is given and refused when that folder is missing. |
| C2 | While that run is going, `work` exists with mode 0700, every folder in it is 0700 and every file 0600. |
| C3 | After Quit the Instance's folder is gone and `instances/` is empty. `catalog`, `objects` and `registry.lock` are as a 0.4.0 run leaves them. |
| C4 | ede is killed with SIGKILL at each of these points: right after start with no Tab loaded (as soon as `No open tabs` shows, which can be before its settings are loaded); with 20 Tabs loaded; in the middle of loading a 64 MiB file; in the middle of a Save of a 64 MiB file; during a Replace All across 20 Tabs; while following a file. After each kill the dead Instance's folder with its `work` is still there. The next start shows the same Tabs as 0.4.0 would (the Tabs of named files in their Session; the Tab of a followed file ends with its Instance), no file of the user is damaged, and within 5 seconds the dead Instance's folder is gone. |
| C5 | A second Instance starts while the first is running with Tabs loaded. The first Instance's `work` is untouched, its Tabs still read, edit and save, and after the second quits the first one's folder is still complete. |
| C6 | A dead Instance's `work` contains a symbolic link to a folder outside the profile with a file in it. After the sweep the link is gone and the outside folder and file are intact. |
| C7 | Removing a dead Instance's folder that holds 2 GiB in 2,000 files does not delay the start: first text appears at most 100 ms later than with an empty profile, and opening a Tab in another Instance (a catalog change) during the removal takes at most 100 ms longer than usual. The same bound holds for another Instance while an Instance quits whose `work` holds 2 GiB that belong to no document (the test writes them into `work` itself; removing them took 1.6 s in a trial). This run is on demand, with a release build. Two unit tests control the order without the 2 GiB: they hold the removal with the fault `IoPoint::WorkRemoval`, once in the sweep's thread and once at an Instance's exit, and check that meanwhile a start completes and another Instance changes the catalog. |
| C8 | With the profile and the user's files on a small file system of the test (100 MB of tmpfs, named by `EDE_TEST_SMALL_DISK`; the test is on demand): what "Disk space" lists. With its 90 MB free, ede starts, types, pastes, stores a scratch, saves and quits. With 4 MiB a letter is refused with `insufficient working disk space` and changes nothing, and what was typed before is saved, and ede quits. With half a MiB opening a further file is refused with `Insufficient recovery disk space`; the loaded Tabs read; Quit with something to store is refused with `Insufficient recovery disk space`; with room again, edit and Save work; SIGTERM ends ede, restores the terminal and leaves no Instance folder; the scratch's last checkpoint is there after relaunch. Unit tests cover how much stays free beside an edit, an open, a download, a paste, a stored text and a save. A unit test covers the reserve check of `Source::append` alone, with the fault `IoPoint::Reserve` (a failed write is a different path and does not count): opening a file reports `insufficient working disk space` on that Tab, the open Tab reads, an edit is refused, and everything works again with room. |
| C9 | `work` cannot be created (the fault `IoPoint::WorkFolder` refuses it between `lease` and `work`): opening the profile fails with that error, the catalog is unchanged, and the next start removes the half-made folder. The failure takes the path of every profile that cannot be opened: startup stops with `Recovery profile at ROOT is unusable: …` after the terminal is restored. |
| C10 | A unit test over `src` reads every line that is compiled outside tests (it skips `#[cfg(test)]` items and the files of modules that exist only for tests) and finds none of `tempfile::tempfile` (with or without call brackets; `tempfile::tempfile_in` is allowed), `tempfile::{`, `tempdir()`, `.tempfile()`, `NamedTempFile::new()`, `temp_dir()` and `spooled`, except one line: the documented fallback in `Store::empty`. `Startup::Legacy` is no exception. |
| C11 | An ede 0.4.0 `maintenance::sweep` (run from the fixture of its code path: remove `state`, `lease`, then `remove_dir`) over a dead 0.5.0 Instance leaves `work`; the next 0.5.0 start removes it. |
| C12 | The speed measurements above are recorded, and the budgets hold. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux and desktop clipboard tests as CI runs them, and the CI benchmarks. `quitting_while_following_leaves_no_working_directory` is updated to look in the profile. |

Mutation checks:

- With the liveness test in the sweep skipped (every other Instance
  treated as dead), C5 fails.
- With recursive removal replaced by 0.4.0's `remove_dir`, C4 fails.
- With symbolic links followed during removal, C6 fails.
- With the storage service started on `working_directory: None`, C1 fails.
- With `Spool::new` creating its file in the system's temporary folder, C1
  fails on its open-files check.
- With the search result writer doing the same, C1 fails on its open-files
  check.
- With `work` removed under the registry lock at exit, C7's unit test for
  an ending Instance fails: a start has to wait. The test holds the
  removal with the fault `IoPoint::WorkRemoval` and puts a file directly
  in `work`, outside any document's folder: the folders of documents are
  already gone when step 2 starts, because `Shutdown::wait` removes them.

## Implementation notes and amendments

No approved rule of the [overview](overview.md#approved-rules) changed.
Each item says what the first text of this stage said, what is built, and
why. Measurements are from a release build in a Linux container (4 cores,
Rust 1.100.0) unless they say otherwise.

### Amendments

- **Desktop clipboard.** The first text said that a desktop clipboard
  thread exists before the profile is open and creates spools. There is
  no such thread. A desktop paste is read on behalf of the editor thread,
  after the profile is open, and gets the folder as an argument. Only the
  terminal input thread starts earlier, so only it uses the shared cell.
- **The shared cell.** It is `WorkingFolder` in the new
  `src/working_folder.rs`, with `set`, `fail` and `wait(stopped)`. A
  waiting paste looks at the stop flag every 5 ms; the first text allowed
  20 ms. A failed cell rejects the paste with `No folder for working
  files`. The first text promised "the error text that a failed
  `Spool::new` gives today", which is whatever the system reports and
  names no cause.
- **Early paste.** The first text said that a paste that starts before
  the profile is open "ends up in `work`", which reads as if it reached
  a Tab. It is staged in `work`, and then refused with `Paste requires
  editor or path field focus`, because 0.4.0 already refuses a paste that
  starts while no Tab is on screen. That rule is not part of this stage
  and was left alone. A review found one more point. The first build waited
  for the folder before it reported the start of the paste, so the app
  chose the paste's target only after the folder was known. Now the start
  is reported at once, and the file is made with the paste's next byte
  (`Parser::stage` in `src/ingress.rs`).
- **`Startup::Legacy`.** The first text let tests and `Startup::Legacy`
  fill the cell with the system's temporary folder. `Startup::Legacy`
  now uses its store's own profile folder, so no shipped code names the
  temporary folder except the fallback in `Store::empty`, and C10 allows
  that one place only. Tests use helpers that exist only in test builds.
- **The sweep removes the whole dead folder.** The first text said: under
  the lock remove `state` and `lease`, then remove the `work` trees in
  the background, "and the emptied folders after them". An Instance that
  is killed while it replaces its `state` leaves a temporary state file
  next to `work`, so its folder would never be empty. The sweep now
  tries `remove_instance` under the lock, and what that cannot remove
  goes whole to `ede-sweep`. A dead folder that holds only `state` and
  `lease` still goes at once, under the lock.
- **Links in `instances/`.** New: an entry there that is a symbolic link
  is skipped, so that nothing behind it is ever removed.
- **Shutdown after a startup error.** New: an ede that stops after a file
  monitor error or a failed attach at startup now closes its storage in
  the same order as a normal end (`Coordinator::close`), so that `work`
  is removed only after the storage workers have stopped.
- **C1.** No test hook in the product holds the profile's opening back.
  The test holds `registry.lock` itself. The desktop clipboard is checked
  by a unit test of the helper's staging, since no thread of its own
  exists to race the profile. HTTPS is not part of the run; the local
  test server speaks HTTP, and both use the same capture.
- **C4.** The cases are named exactly, and the criterion says what 0.4.0
  shows after a kill: a followed file's Tab ends with its Instance.
- **C7.** The 2 GiB are written by the test from outside, not planted by
  a hook. The second half is controlled by a unit test that holds the
  removal with a fault; the 2 GiB run measures it. "Not delayed by more
  than 100 ms" is measured as the slowest opening of a Tab against the
  slowest one in an idle profile.
- **C8.** The first text expected `insufficient working disk space` on
  the Tab being opened and said the other Tabs "read, edit and quit
  normally". On a really full disk the catalog's own reserve refuses the
  open first, edits are refused, and Quit is refused while a scratch has
  something to save. This is what 0.4.0 does when its temporary folder
  and its profile share a disk; no limit and no text changed. "Disk
  space" and C8 now say so.
- **C9.** The folder is not made read-only. The fault
  `IoPoint::WorkFolder` refuses the creation, which is the same error
  path and runs on every platform.
- **C10.** The scan's patterns are listed. `Startup::Legacy` needs no
  exception.

### Speed and the 8 MiB sync

`working_files_benchmark`, 200 MiB file, median of 5 runs, same machine:

| Step | 0.4.0, `TMPDIR` on the same disk | 0.4.0, `TMPDIR` in memory | 0.5.0-dev.1 |
| --- | --- | --- | --- |
| Open to `Ready` | 290 ms | 187 ms | 292 ms |
| Type a character | 17.2 ms | 17.3 ms | 17.2 ms |
| Save | 767 ms | 741 ms | 723 ms |
| 64 MiB paste | 7.93 s | 7.84 s | 7.90 s |
| End on SIGTERM | 78 ms | 47 ms | 78 ms |

- Against 0.4.0 with its temporary folder on the same disk nothing
  changed.
- Against 0.4.0 with a memory-backed temporary folder, the file opens
  1.56 times slower now (292 ms against 187 ms). That is past the 1.5
  times of "Speed", so the cause was looked for.
- Cause, measured with `strace`: `Source::append` syncs after every
  8 MiB, 25 times for this file. The syncs take 0.117 s on disk and
  0.001 s in memory. Everything else is equal.
- **Decision: the sync stays.** It bounds the data that is not yet
  written, and the memory-capped benchmarks in CI rely on that bound. It
  costs about 0.1 s for 200 MiB. Computers whose temporary folder is on
  disk (macOS, and many Linux systems) see no change. The durability of
  files that the user saves is not touched either way.

### Removal, measured

`removing_large_working_files_holds_nobody_up`, 2 GiB in 2,000 files:

| Measure | Time |
| --- | --- |
| First text, empty profile | 46 ms |
| First text, profile with the dead 2 GiB | 69 ms |
| Opening a Tab in another Instance, usually | at most 21 ms |
| The same during the sweep (18 Tabs) | at most 36 ms |
| The same while an Instance with 2 GiB quits (20 Tabs in 1.0 s) | at most 36 ms |

### For later stages

- `IoPoint` has three new faults for tests: `Reserve` (the free-space
  check of a working file sees no room), `WorkFolder` (creating `work`)
  and `WorkRemoval` (removing `work`, at exit and in `ede-sweep`; an
  error leaves it for the next start, and a fault that blocks holds the
  removal). There is no hook that plants files and none that holds the
  profile's opening back.
- A test that must act before the profile is open holds an exclusive
  `flock` on `<profile>/registry.lock`.
- Code that needs a file of its own asks `Coordinator::working_folder`.
  A thread that can run before the profile is open takes a
  `WorkingFolder` and waits. `Editor::new` and `Editor::with_options`
  take the cell as their last argument.
- `remove_instance` removes `state`, `lease` and the empty folder,
  nothing else. A stage that adds a file to an Instance's folder (stage
  02's `format`, stage 05's `s` and `ssh-folder`) must remove it at the
  Instance's exit.
- The sweep removes a dead Instance's folder whole, on `ede-sweep`,
  after the lock is released. Whatever a later stage must read from a
  dead Instance's folder (stage 05's `ssh-folder`) must be read under
  the lock, before the folder is handed over.
- A start that is refused after `work` exists must call `remove_work`
  before `remove_instance`, or its folder stays until the next start.
  (This note named stage 02's refusal beside an older ede. Stage 02 made
  that unnecessary: its refusal comes before the Instance's folder
  exists. The start that fails because the catalog can not be confirmed
  is such a start.)

### From the full review

[Stage 12](12_final_checks.md#from-the-full-review):

- **How much stays free depends on what is written.** It was 512 MiB beside
  everything, as in earlier versions, also beside the file that is saved. With less free
  on its disk no file could be saved there, however small, such as on the boot partition
  of a small computer. With less on the disk of the profile `ede FILE` did not start and
  Quit was refused. And since working files are in the profile, no key was taken any
  more, where `0.4.0` typed and saved. Who wants to make room on a full disk needs an
  editor just then. The [rule above](#disk-space) replaces the sentence "Reserve at least
  512 MiB free beyond planned work" of the
  [first version](../001_initial_mvp/02_document_storage.md). Two tests of that rule
  are gone; those under C8 have taken their place.
- **A limit on the size of files does not end ede.** Where one is set (`ulimit -f`), the
  system ends a program that writes past it. ede was gone in the middle of typing, and the
  terminal stayed as it was, as in earlier versions. Now the system is asked for an error
  instead. The letter is refused with `File too large`, and what was typed before can be
  saved (`a_limit_on_the_size_of_files_does_not_end_ede`).

## Validation record

Status: implemented on `stage/working_files` at `0.5.0-dev.1` (`ede
--version` reports `ede 0.5.0-dev.1`), based on `b3253f1` of
`feat/ssh-and-unlimited-tabs`. Checked in a Linux container (Rust 1.100.0,
4 cores).

Tests are in `tests/terminal.rs` unless a file is named.

| Check | Evidence |
| --- | --- |
| C1 | `working_files_stay_in_the_profile`, run 72 times beside 12 to 16 busy loops on 4 cores without a failure (a 240 KiB paste; the early paste behind the held `registry.lock`). Stdin: `piped_input_is_kept_in_the_profile`. Desktop clipboard: `paste_helper_output_is_staged_in_the_given_folder` (`src/clipboard.rs`). The cell: `a_paste_before_the_profile_is_open_waits_for_the_folder` (`src/ingress.rs`; it also checks that the start is reported before the folder is known), `a_waiter_gets_the_folder_once_it_is_known` and `a_waiter_goes_on_without_a_folder` (`src/working_folder.rs`). |
| C2 | The same two terminal tests check the modes at every step; `an_instance_has_a_private_work_folder_until_it_ends` (`src/recovery/catalog/tests.rs`). |
| C3 | `working_files_stay_in_the_profile`: after Quit `instances/` is empty, and the profile holds the entries that a run without Tabs of the same build left, plus `file-save.lock`, which a Save makes as in earlier versions. `quitting_while_following_leaves_no_working_directory` (Quit and SIGTERM, 8 runs). |
| C4 | `a_killed_instance_is_cleared_by_the_next_start`: all six cases. The 5 seconds count from the next start. Also `a_start_removes_the_work_folders_of_dead_instances_only` (`src/recovery/catalog/tests.rs`). |
| C5 | `a_second_instance_leaves_the_working_files_of_the_first`. |
| C6 | `removing_a_work_folder_does_not_follow_links` (`src/recovery/catalog/tests.rs`): a link inside a document's folder, a link to a file, `work` itself as a link, and a link in a running Instance's `work` at its exit. |
| C7 | `removing_a_dead_work_folder_holds_nobody_up` and `an_ending_instance_removes_its_work_without_the_registry` (`src/recovery/catalog/tests.rs`, removal held by a fault). On demand, release: `removing_large_working_files_holds_nobody_up`, numbers under [Removal, measured](#removal-measured). |
| C8 | On demand, on a real tmpfs of 100 MB: `a_full_disk_fails_only_what_needs_space`. Unit: `a_full_disk_refuses_only_what_needs_a_working_file` (`src/editor.rs`, fault `Reserve`), `what_an_edit_writes_decides_how_much_stays_free` and `an_open_without_room_leaves_nothing` (`src/document/model.rs`), `a_stream_leaves_as_much_free_as_it_has` (`src/document/live.rs`), `append_keeps_the_disk_reserve` (`src/spool.rs`), `what_is_stored_decides_how_much_stays_free` (`src/recovery.rs`), `save_needs_length_plus_headroom_beside_the_file` and `save_as_checks_headroom_on_its_destination` (`src/document/save.rs`). |
| C9 | `a_start_without_a_work_folder_is_refused` (`src/recovery/catalog/tests.rs`, fault `WorkFolder`). The message and the restored terminal are those of every profile that cannot be opened (`unusable_profile_root_is_reported_after_restoration`, unchanged). |
| C10 | `no_working_file_goes_to_the_temporary_folder` (`src/working_folder.rs`). |
| C11 | `a_start_finishes_what_an_older_ede_left_of_a_dead_instance` (`src/recovery/catalog/tests.rs`). Once by hand with the real 0.4.0 release binary: it removed `state` and `lease` of a killed 0.5.0 Instance and left `work`; the next 0.5.0 start removed the folder. |
| C12 | `working_files_benchmark` (on demand, release), numbers and decision under [Speed and the 8 MiB sync](#speed-and-the-8-mib-sync). The interaction budgets of the terminal tests hold (regression line). Memory-capped benchmarks: passed in CI on pull request 73, commit `da9ee62`. |

Before the code was written, the new terminal tests and eight unit tests
failed on 0.4.0's code for the expected reasons.

Mutation checks, each in an isolated copy, each noticed by the test that
"Acceptance and checks" names:

- With every other Instance counted as dead, C5 fails: the first
  Instance's `work` is gone.
- With `remove_dir` instead of recursive removal, C4 fails: the dead
  folder stayed.
- With links followed, C6 fails: the outside file is gone.
- With documents on `working_directory: None`, C1 fails. With the spool
  in the temporary folder, and with the result list there, C1 fails on
  its open-files check.
- With the Instance's own `work` removed under the registry lock, C7's
  unit test fails: a start had to wait.

Regression, Linux container: `cargo fmt --all -- --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings` and `cargo test
--workspace --locked` with `ulimit -Sn 256` pass: 1,356 unit, 211 terminal
and 97 other tests, none failed. Ignored tmux and X11 clipboard tests:
7 and 6, all pass (tmux 3.4, Xvfb). Memory-capped benchmarks and macOS:
passed in CI on pull request 73, commit `da9ee62`, with all 20 checks
(macOS: "Format, lint, and test (macos-latest)" and "tmux integration
tests (macOS)"). Pull request 73 is merged as `c8e8b8b`.

Separate review: nothing that endangers a user's file or a running
Instance's files, also under 72 short-lived Instances (some killed) beside
a long-lived one. Two findings were fixed and inspected again: C1's test
could fail on a busy computer, and an early paste chose its target too late
(see "Early paste"). Not covered by a test: the order of shutdown after a
file monitor error or a failed attach at startup.
