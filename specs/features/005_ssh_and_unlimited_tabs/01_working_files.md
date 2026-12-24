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
| The paste and clipboard spool | `Spool::new` in [`src/spool.rs`](../../../src/spool.rs), called from the terminal input thread ([`src/ingress.rs`](../../../src/ingress.rs)), the desktop clipboard thread ([`src/clipboard.rs`](../../../src/clipboard.rs)) and the editor ([`src/editor/clipboard.rs`](../../../src/editor/clipboard.rs)) | `tempfile::tempfile()` |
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
  registry lock, with mode 0700. Creation that fails stops startup the way
  an unusable profile does today: `Recovery profile at ROOT is unusable:
  ERROR`, exit status as today, nothing else touched.
- Names inside `work` are random, as `tempfile` makes them today. Files keep
  mode 0600 and folders 0700 (`private_file`, `platform::secure_directory`).
- Unnamed files are created in `work` and unlinked at once, as
  `tempfile::tempfile_in` does. They need no cleanup.

## How the editor gets the folder

- The profile must be open before the storage service starts, because the
  folder's name contains the Instance's ID. Today
  `Editor::with_options` in [`src/editor.rs`](../../../src/editor.rs) creates
  `StorageService::with_stop_flag` first and `shared::Shared::new` (which
  opens the profile) second. The order is reversed for
  `Startup::Profile`. A profile that cannot be opened is still reported with
  `Event::ProfileUnavailable` and the same text as today.
- The storage service, the capture factory, the spool and the search result
  writer all receive the one `work` path. `OpenOptions::working_directory`
  carries it for documents and captures.
- **Threads that start before the profile is open.** The terminal input
  thread and the desktop clipboard thread exist before the editor thread
  has opened the profile, and both create spools. They share one cell with
  the editor (set once, then read-only) that holds the `work` path. The
  editor thread fills it as soon as `work` exists, or marks it failed when
  the profile cannot be opened. `Spool::new` takes the folder as an
  argument. A paste or a clipboard read that begins while the cell is
  still empty waits for it, checking the thread's stop flag at least every
  20 ms; with the cell marked failed the spool is refused with the error
  text that a failed `Spool::new` gives today. Tests and `Startup::Legacy`
  fill the cell with the system's temporary folder.
- `OpenOptions::working_directory: None` keeps its meaning (the system's
  temporary folder). Only tests, benchmarks and the `Startup::Legacy`
  fixtures use it. No code path of a running editor may fall back to it:
  when the `work` path is missing the operation fails instead.

## Removal

1. **A document's folder** is removed when its last user goes, as today
   (`Drop for Store` hands it to the `ede-reclaim` thread). Nothing changes.
2. **Normal exit**, in this order:
   1. The storage workers stop. `Shutdown::wait` joins them without a time
      limit, as today. Capture threads get their existing bounded wait.
   2. The Instance removes `work` and everything in it. It does **not**
      hold the registry lock for this: the folder is its own, its `lease`
      is still locked, and no other Instance touches it. A large `work`
      therefore never delays another Instance.
   3. Under the registry lock (tried once, as `Drop for Registry` does
      today; [stage 02](02_saved_tab_list.md) makes it a wait of up to one
      second) it removes `state`, `lease` and the folder.
      `maintenance::remove_instance` in
      [`registry/maintenance.rs`](../../../src/recovery/catalog/registry/maintenance.rs)
      does this; today it removes only `state`, `lease` and the empty
      folder.

   Cases that leave the folder for the next start: the lock was not got; a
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
   locked. For each it now removes `work` as well. Removal of a large `work`
   must not hold the registry lock: under the lock the sweep removes `state`
   and `lease` as today; the `work` trees of the dead Instances are removed
   afterwards on a background thread (`ede-sweep`), and the emptied folders
   after them. A folder without a `lease` is dead for every later sweep, so a
   removal that is interrupted is finished by the next start.
5. **Never removed:** anything of an Instance whose `lease` is locked;
   anything outside `<profile>/instances/<id>/`. Removal does not follow
   symbolic links: a link found inside `work` is unlinked, not entered.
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

- Working files now count against the profile's file system. The document
  store keeps its reserve: an append is refused with `insufficient working
  disk space` when it would leave less than `disk_reserve_bytes` (512 MiB)
  free. The spool keeps `Insufficient temporary disk space`. The recovery
  store keeps `Insufficient recovery disk space`. No limit changes.
- When the temporary folder and the profile were on different file systems,
  a full temporary folder used to leave recovery checkpoints unaffected. Now
  both stop at the same free space. This is accepted; the README says where
  the files are and that `EDE_STATE_DIR` moves them.
- A file that cannot be opened for lack of space fails the way it does
  today: the Tab reports the error, other Tabs keep working, nothing is lost
  and Quit restores the terminal.

## Speed

`/tmp` is often memory-backed on Linux and the profile is on disk. Measure,
with a release build, on the same machine, before and after: opening a
200 MiB file to `Ready`, typing a character in it, Save, and a 64 MiB paste.
Record the numbers in the validation record. The interaction budgets that
the terminal tests enforce and the memory-capped CI benchmarks must pass
unchanged. If a number is more than 1.5 times worse on a profile on local
disk, find the cause (the 8 MiB `sync_data` step of `Source::append` is the
first suspect) and record the decision; do not change durability of files
that the user saves.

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
| C1 | A run that opens files, edits, pastes more than the in-memory paste limit (through the terminal and from the desktop clipboard), searches with a spooled result list, follows a file, reads Stdin, opens an HTTP(S) address from a local test server, refreshes a changed file, runs Replace All over several Tabs and saves, never creates an entry in `TMPDIR`. Checked while running and after Quit. Unnamed files leave no entry anywhere, so they are checked through the process's open files: on Linux every target of `/proc/PID/fd` that is a regular file other than the files the test opened lies inside `<profile>` (an unlinked file still shows the folder it was made in); the check is made while the paste spool and the result list exist. A paste that starts before the profile is open (a test hook holds the profile's opening back) ends up in `work` as well. |
| C2 | While that run is going, `work` exists with mode 0700, every folder in it is 0700 and every file 0600. |
| C3 | After Quit the Instance's folder is gone and `instances/` is empty. `catalog`, `objects` and `registry.lock` are as a 0.4.0 run leaves them. |
| C4 | ede is killed with SIGKILL at each of these points: right after start with no Tab loaded; with 20 Tabs loaded; in the middle of loading a 64 MiB file; in the middle of a Save; during a Replace All across Tabs; while following a file. After each kill, the next start shows the same Tabs as 0.4.0 would, and within 5 seconds the dead Instance's folder is gone. |
| C5 | A second Instance starts while the first is running with Tabs loaded. The first Instance's `work` is untouched, its Tabs still read, edit and save, and after the second quits the first one's folder is still complete. |
| C6 | A dead Instance's `work` contains a symbolic link to a folder outside the profile with a file in it. After the sweep the link is gone and the outside folder and file are intact. |
| C7 | The sweep's removal of a `work` holding 2 GiB in 2,000 files does not delay the start: first text appears within the same budget as with an empty profile, and another Instance's catalog change during the removal is not delayed by more than 100 ms. The same bound holds for another Instance's catalog change while an Instance quits whose `work` holds 2 GiB that belong to no document (planted by a test hook; removing them took 1.6 s in a trial). |
| C8 | With the profile on a file system of the test that is filled to below the reserve (a small loop or tmpfs mount where the platform allows it, otherwise a test hook that makes the reserve check of `Source::append` report too little free space; a failed write is a different path and does not count): opening a further file reports `insufficient working disk space` on that Tab; the other Tabs read, edit and quit normally; a scratch's last checkpoint is still there after relaunch. |
| C9 | `work` cannot be created (the Instance's folder is made read-only by a test hook between `lease` and `work`): startup stops with `Recovery profile at ROOT is unusable: …`, the terminal is restored, and the next start removes the half-made folder. |
| C10 | A unit test over the source tree finds no `tempfile::tempfile` (with or without call brackets: the result writer passes it as a function), `tempfile::tempdir`, `Builder::…tempdir()` without a parent, or `std::env::temp_dir` outside `#[cfg(test)]` code, except the one documented fallback in `Store::empty`. |
| C11 | An ede 0.4.0 `maintenance::sweep` (run from the fixture of its code path: remove `state`, `lease`, then `remove_dir`) over a dead 0.5.0 Instance leaves `work`; the next 0.5.0 start removes it. |
| C12 | The speed measurements above are recorded, and the budgets hold. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux and desktop clipboard tests as CI runs them, and the CI benchmarks. `quitting_while_following_leaves_no_working_directory` is updated to look in the profile. |

Mutation checks:

- With the liveness test in the sweep skipped for `work` (every other
  Instance treated as dead), C5 fails.
- With recursive removal replaced by today's `remove_dir`, C4 fails.
- With symbolic links followed during removal, C6 fails.
- With the storage service started on `working_directory: None`, C1 fails.
- With `Spool::new` creating its file in the system's temporary folder, C1
  fails on its open-files check.
- With the search result writer doing the same, C1 fails on its open-files
  check.
- With `work` removed under the registry lock at exit, C7's second half
  fails. For this the 2 GiB are planted by a test hook directly in `work`,
  outside any document's folder: the folders of documents are already
  gone when step 2 starts, because `Shutdown::wait` removes them.

## Validation record

Status: pending. Design draft; no check has been run.
