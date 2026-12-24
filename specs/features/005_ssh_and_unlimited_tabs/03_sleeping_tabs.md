# 03 — Sleeping Tabs

Stage version `0.5.0-dev.3`. Base `feat/ssh-and-unlimited-tabs` with stages 01
and 02 merged. Implementation branch `stage/sleeping_tabs`.

## Outcome

A Tab that is not in use costs almost nothing. Launch loads only the Tab on
screen; the other Tabs load when they are first shown. A Tab that has been
shown and is then left alone goes to sleep: ede closes its working files and
keeps them on disk, and frees its memory. When the Tab is shown or needed
again it wakes with everything as it was: text, unsaved edits, undo and redo,
carets, selections and scroll position.

Sleep is automatic. There is no setting, no command and no mark on the Tab.
`TAB_LIMIT` stays at 150 in this stage; [stage 04](04_no_tab_limit.md)
removes it.

Today every Tab of every Session an Instance has visited is loaded, holds
four open files and is charged 96 KiB of a 48 MiB allowance, and each is
watched for changes on disk. With 150 Tabs that is 610 open files and 3.3 s
until the last Tab is loaded.

## The three states of a Tab

| State | Working files | Memory | Entered |
| --- | --- | --- | --- |
| **Not loaded** | None | Its name, path, placement and saved view from the catalog | At launch and when a Session is attached, for every Tab except the one shown; when another Instance adds a Tab |
| **Awake** | A folder in `work` with open files, as today | As today | When a Tab is shown or needed |
| **Asleep** | The same folder, all files closed | As a Tab that is not loaded, plus whether it has unsaved edits | When an awake Tab is left alone (rules below) |

A Tab goes from not loaded to awake by loading, exactly as a restored Tab
loads today (`Request::Open`, `Request::Restore`), and from asleep to awake
by waking. It goes back to not loaded in one case only: a sleeping scratch
that another Instance changed (see the table of operations below).

## Which Tabs stay awake

At most `AWAKE_TABS` = 12 Tabs of an Instance stay awake while it is idle:
the Tab on screen and the ones used most recently, counted over all Sessions
the Instance has visited. "Used" means shown on screen, edited, saved, or
read by a command or a search. Every other Tab that **can** sleep is put to
sleep at once, oldest use first.

A Tab cannot sleep while any of this holds. It may then stay awake beyond
the 12:

- it is the Tab on screen;
- it is loading, or its open has failed and waits for Retry;
- a Save of it is queued, running or uncertain, or it waits for the
  profile's file-save lock;
- it receives live input: Stdin, a followed file, or an HTTP(S) Tab
  (`TabState::live` is set);
- a paste into it is being received, or an edit of it is pending
  (`pending_edit`), or a Replace All or other prepared edit is in flight;
- a refresh of it from disk is being prepared;
- it is a scratch whose latest text is not yet checkpointed, or its
  checkpoint is running;
- a search, the highlighter or any other reader still holds a snapshot of
  its document (the document's lease count is not zero);
- a staged transaction on its document is open (the owner counts them from
  this stage on: `begin_transaction` adds one, committing or dropping the
  `StagedTransaction` takes it away);
- a file of its document has no path of its own yet (see [Every working
  file keeps a name](#every-working-file-keeps-a-name));
- a dialog about it is open (Close, Quit, conflict, failed open, Details).
  A dialog opened about a Tab that is already asleep leaves it asleep
  until a choice needs its text;
- it is a private saved-version comparison Tab.

When the reason ends, the rule above applies again. The awake Tabs of a
Session that the Instance leaves are treated like any others.

## Going to sleep

1. The editor has the Tab's state as it keeps it for any Tab that is not on
   screen (`TabState`, with `parked_cursor`).
2. It encodes what must come back (next section) and sends
   `Request::Sleep { document, state }` to the storage owner.
3. The owner refuses with `Error::Busy` when the document has a lease, a
   running save, refresh check or compaction, an open staged transaction
   (by its count), or a file without a path of its own. Nothing changes
   then and the editor tries again later.
4. Otherwise the owner writes `state` to the file `view` in the document's
   folder, drops the document's pages from the shared caches, closes `text`,
   `lines`, `tree` and `history`, releases the document's two 32 KiB buffer
   reservations and keeps a small record in their place (below). It answers
   `Response::Asleep`.
5. The editor replaces the Tab's `TabState` by the small state of a Tab that
   is not loaded, keeps `modified` and the Tab's `BoundView` (its caret and
   scroll position with the version of the file they belong to), and
   exchanges the Tab's 96 KiB charge for the small one. The `BoundView` is
   what `publish_session_view` writes to the catalog for this Tab at Quit,
   on a Session switch and at checkpoints, exactly as it does for an awake
   Tab, so the position of a Tab that was asleep survives a restart as it
   does in `0.4.0`.

Nothing is synced to disk. Working files do not outlive the Instance, so
they need to survive only while the operating system runs.

## Every working file keeps a name

A file can be closed and opened again only through a path. Today several
of a document's files have none, or live in a folder that is already
removed. From this stage on **every file a document holds open has a path
inside the document's own folder, for as long as the document lives**, and
the sleeping record lists each file by that path (not by a fixed name).
The places that change:

| Where | Today | From this stage |
| --- | --- | --- |
| Compaction without text holes ([`compact.rs`](../../../src/document/compact.rs)) | The new generation keeps the old generation's `text` and `lines` through duplicated handles, and the old folder is removed: the live text has no name, and the new folder holds an empty `text`. Compaction runs by itself once tree and history exceed 64 MiB, about 4,100 single edits. | Before the old folder is removed, the files the new generation keeps are renamed into the new folder, over its unused ones. |
| A fork that is swapped in (`Store::fork` in [`source.rs`](../../../src/document/source.rs): Replace All, any prepared edit, a refresh from disk) | The tree is in `fork-tree` beside an empty `tree`. | The record lists the tree by its real path. Any file the fork shares with the store it came from is renamed into the fork's folder before that store's folder is removed. |
| A capture (`CaptureFactory::open` in [`live.rs`](../../../src/document/live.rs)) | Unlinks `text`, `lines`, `tree` and `history` at once, so that a blocked write can not leave files behind. | The files keep their names. Stage 01 removes them with the Instance's `work` folder, also after a crash. |
| The history of a restored scratch (`Document::restore_scratch`) | An unnamed file. | `history` in the document's folder. |
| The history made when a capture ends (`Capture::finish` in `live.rs`) | An unnamed file. | A named file in the document's folder. The name `history` belongs to the capture's own file there, so this one gets a name of its own, and the capture's is removed once it is no longer used. |

A document one of whose files has no path of its own (for the moment
between a compaction or a swap and its renames) refuses to sleep with
`Error::Busy`. A test hook lists, for any document, the files it holds
open with their paths; the checks use it.

## What sleeping keeps, and where

| Kept | Where |
| --- | --- |
| Text, with unsaved edits | `text`, `lines`, `tree` |
| Undo and redo steps | `history` |
| The carets and selections before and after each undo step (`UndoViews`) | `view` |
| Carets and selections, including extra ones and whole-word mode; scroll position (`top`, `left`); preferred column | `view` |
| The saved file's identity and version (the baseline), so that Save still finds a conflict | The owner's record |
| Lengths, line count, tree size, history positions, revision, document ID, whether unsaved, the retained-edits counter | The owner's record, in memory |
| A scratch's retention and checkpoint identity | The editor's small state |
| The marks of a Tab that needs the user: a conflict, a failed save, an uncertain save | The editor's small state |
| Language chosen for highlighting, when the user chose one | `view` |

Not kept, and built again on waking: the layout, highlighting, the
line-ending status, occurrence hints, cached pages, the file monitor's
observation.

`view` is private to the Instance and never read by another version, so its
encoding needs no version number. It holds what the awake Tab holds in
memory for the same things, and has no cap of its own: an undo step made
with a thousand carets keeps all of them. Every length in it is checked
against the file's size on reading. When `view` can not be written (the
disk reserve, an error), the Tab stays awake.

## Waking

Any operation that shows a Tab or reads or changes its text wakes it first
and then runs as it does today for a Tab that is not on screen.

1. The editor sends `Request::Wake(document)`.
2. The owner checks descriptor headroom (`platform::check_descriptors`),
   reacquires the buffer reservations, opens the four files by name and
   checks that each is at least as long as its record says. It reads `view`,
   deletes it and answers `Response::Awake { state }`.
3. The editor rebuilds the `TabState`, takes the 96 KiB charge again, and
   asks the file monitor to look at the Tab's file now.
4. If that leaves more than 12 Tabs awake, the rule above puts the oldest
   one that can sleep to sleep. When a reservation in step 2 fails for lack
   of room, the editor first puts Tabs to sleep and tries once more.

Failures:

| What fails | What the user sees |
| --- | --- |
| Too few free descriptors, or no buffer room even after others slept | The existing texts (`Too many open files`, `Storage resource limit: …`) on that Tab. The Tab stays asleep and intact; the next use tries again. |
| A working file is missing or shorter than recorded | The Tab becomes a failed Tab, shown as a failed open is today, with `NAME: ede's working copy is missing or damaged. Edits that were not saved are lost.` Retry loads the file again from disk, or a scratch from its last checkpoint; Close Tab closes it. |
| `view` is missing or does not decode | The Tab wakes with its text and undo steps, the caret at the start, and the notice `Restored NAME without its caret and scroll position`. |

A request other than `Wake`, `Sleep`, `Info`, `Retarget` and close for a
sleeping document is a programming error. The owner answers
`Error::Asleep`; no path of the editor may produce it, and a test asserts
that a full editing run never does.

## Launch, attach and loading

- At launch and when a Session is attached, only the Tab that will be shown
  is loaded. The loop in `session.rs` that today loads one pending Tab after
  another (`pending_shared_load`) loads a Tab only when it is shown or
  needed. `AttachedTab::pending_load` stays the mark of a Tab that is not
  loaded.
- A Tab that is not loaded is charged `IDLE_TAB_CHARGE` = 1 KiB plus four
  times the length of its path against the Tab allowance
  (`StorageLimits::tab_bytes`), instead of 96 KiB plus `reserve_path`'s
  4 KiB and eight times the path length from the buffer pool. A sleeping Tab
  is charged the same. The charges change when the Tab's state changes.
- **Files named on the command line.** Each becomes a Tab as today, and the
  one shown is loaded. The others get one cheap check before the first
  frame: a file that does not exist, is not a regular file or cannot be
  opened for reading is reported at launch as today (`Open NAME: …`). A file
  whose contents ede cannot show, such as one that is not valid UTF-8, is
  reported when its Tab is first shown.
- **Restored Tabs** are not checked at launch. A file that has gone is
  reported when its Tab is first shown, with today's texts.
- A Tab whose first load fails when it is shown, whether it came from the
  command line or was restored, stays as a failed Tab with Retry and
  Close, as a restored Tab does today. It is not removed by itself.
- A Tab that is not loaded shows its name in the strip and the Tabs pane as
  today and has no unsaved mark. Its path, placement, pin and group work
  without loading it.

## Changes made outside ede

- The file monitor ([`src/editor/refresh.rs`](../../../src/editor/refresh.rs))
  looks only at awake Tabs. This is what keeps an idle Instance with many
  Tabs as cheap as one with few.
- When a Tab wakes, the monitor looks at its file at once. A clean Tab whose
  file changed is refreshed as today, with the same messages and the same
  one undo step. A Tab with unsaved edits is left alone, and Save finds the
  conflict as today, because the baseline was kept.
- A Tab that is not loaded simply loads the file as it is when shown.

## What works on a sleeping or not loaded Tab without waking it

| Operation | How |
| --- | --- |
| Show it in the strip, the Tabs pane and the Sessions pane, with its unsaved mark | From the small state |
| Pin, unpin, add to a group, ungroup | Catalog changes only |
| Move to another Session | A Tab that is not loaded moves by its row alone; it has no document and no claim, and the guard of today's move (`Tab busy. Retry Move when ready.`) applies to it only while it is loading. A sleeping Tab moves asleep: it has no unsaved text outside its working files, and everything a move asks about a Tab is in the small state: its kind, its path, its unsaved mark, its claim, and the three marks for which `0.4.0` refuses a move with `Resolve tab errors before moving` (a conflict, a failed save that waits for the user, an uncertain save). Its sleeping record and its saved view go with it. A move is one change of the catalog, however many Tabs it holds, so none of them is woken for it. |
| Save the Session's view (Quit, Session switch, checkpoints) | From the `BoundView` in the small state |
| Close a Tab without unsaved edits | The owner closes the sleeping document and removes its folder |
| Rename or move its file in the folder panel | `Request::Retarget` updates the owner's record |
| Quit | A Tab without unsaved edits needs nothing. One with unsaved edits is asked about as today; Save wakes it. |
| Another Instance changes a shared scratch | A sleeping scratch has no uncheckpointed edits, by the rule above. It stays asleep and is marked as changed elsewhere. When it is next woken, it is refreshed with the newer content before it is shown, the way a loaded scratch without unsaved edits is refreshed today ([`refresh.rs`](../../../src/document/refresh.rs)): the undo steps are kept, and the caret and scroll position are limited to the new text. Nothing is woken only because another window typed. |

Everything else wakes or loads the Tab: showing it, Save, Find and Replace
in it, Details, a comparison with its saved version.

## Storage owner

In [`src/document/service.rs`](../../../src/document/service.rs) the owner's
map holds, per document, either the `OwnedDocument` of today or a sleeping
record:

- the folder (`TempDir`), so that it is still removed when the document is
  closed or the Instance exits;
- the path and the expected length of every file the document held open;
- `Source`'s length, line total, generation, limits and its `uncached`
  flag; `Tree`'s page count, its own generation (it differs from
  `Source`'s after a compaction) and its `uncached` and `stream_reader`
  flags; `History`'s `begin`, `cursor` and `end`;
- `current`, `baseline`, `attention`, `id`, `revision`, `pruned`,
  `original_longest` and `cloned`. (A capture's `captured` payload is
  taken out when the capture is adopted, so a document never has one.
  What an adopted capture counts against the live-source caps is kept
  outside the document and is not touched by sleeping.)

`Source`, `LineIndex`, `Tree` and `History` gain a way to give up their file
and take a reopened one. The cache keys of a document (`Key(generation, …)`)
do not change over a sleep, so a stale page cannot be served: the pages are
dropped in step 4 of "Going to sleep".

`Request::Info` answers for a sleeping document from the record. Closing a
sleeping document, and shutdown, remove its folder as for an awake one.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | **Editing with a sleep after every step.** A table-driven run over the editing commands (typing, deletion, paste, cut, multi-caret edits, occurrence selection, undo, redo, Replace All in the Tab, line-ending conversion, indent commands, Save, Save As, refresh from disk) is executed twice on the same input: once normally, and once with the Tab put to sleep and woken after every step (limits with `awake_tabs` 1 and a switch to another Tab and back). The run is repeated with limits that force a compaction between sleeps (the 64 MiB threshold lowered to a few pages), on a scratch restored from Recovery, and on a Stdin Tab after its input ended. In the second run the test asserts after every step that the Tab really slept (its document held no open file). After every step both runs have the same text, carets, selections, scroll position, unsaved mark, revision count and undo and redo depth; at the end, undoing everything and redoing everything gives the same sequence of texts and carets. |
| C2 | A sleeping Tab's document has no open descriptor, and every path in its sleeping record exists inside its folder, with `view` beside them. After waking, each reopened file is the same file (device and inode) with the same length as the one held before the sleep, and `view` is gone. Run after a plain open, after a forced compaction, after Replace All, after a refresh from disk, for a restored scratch and for an adopted capture. Counted on Linux through `/proc/self/fd`. |
| C3 | With 150 named files in a Session: after launch only the shown Tab has a folder in `work`; the process has under 40 open descriptors; first text appears within 1.5 times the time of a launch with one file; the Tab allowance in use is under 2 MiB. After cycling once through all 150 Tabs and waiting, at most 12 are awake, under 80 descriptors are open, and every Tab shows its text when visited again. |
| C4 | Idle CPU over 30 s with 150 Tabs (all visited once) is within 1.5 times that with 10 Tabs. The file monitor's worker receives no target for a sleeping or not loaded Tab (a test counter). |
| C5 | A table-driven test with one row for **every** reason in "Which Tabs stay awake": the reason keeps its Tab awake while it holds, and the Tab sleeps once it ends. The rows: on screen; loading; a failed open waiting for Retry; a running Save (held at `IoPoint::Sync`); a queued Save; an uncertain Save; a wait for the file-save lock (held by the test); a followed file; Stdin; an HTTP(S) Tab; a paste in progress; a pending edit; a Replace All in flight; another prepared edit; a refresh being prepared; a scratch before its checkpoint; a running checkpoint; a search holding a snapshot; an open staged transaction; a file without a path (held between a compaction and its renames by a fault hook); each of the dialogs Close, Quit, conflict, failed open and Details opened on an awake Tab; a comparison Tab. A Close or Quit question opened on a Tab that is already asleep leaves it asleep. With 20 followed files open, all 20 stay awake. |
| C6 | Unsaved edits in a sleeping named Tab: Quit asks about it; Save writes the edited text; Discard leaves the file untouched. Close of it asks as today. |
| C7 | A sleeping clean Tab whose file is changed on disk shows the new text when woken, with `Changed on disk; refreshing` and one more undo step. A sleeping Tab with unsaved edits whose file is changed keeps its edits, and Save stops with `NAME changed on disk. Your edits are still in this tab.` |
| C8 | A not loaded Tab whose file is removed after launch reports the failure when first shown, with today's text and dialog. A missing or unreadable file named on the command line is reported at launch; one that is not valid UTF-8 is reported when shown. |
| C9 | The operations of the "without waking" table leave the Tab asleep (or not loaded) and work: pin, group, move to another Session and back, close, rename of its file in the folder panel followed by a wake and Save to the new path. |
| C10 | Wake failures: with descriptors exhausted (hard limit lowered in the test) the Tab reports `Too many open files`, stays intact and wakes after descriptors are freed. With `text` shortened, or `tree` removed, the Tab becomes a failed Tab with the message above and Retry loads the file from disk. With `view` removed the Tab wakes with its text and undo steps and the notice. |
| C11 | A sleep that the owner refuses (`Error::Busy` because of a lease) changes nothing, and the Tab sleeps after the lease is released. Controlled with a snapshot held by the test. |
| C12 | Two Instances on one profile: a scratch that has undo steps and is asleep in one is edited and checkpointed in the other. It stays asleep in the first (its sleeping folder is still there, and no document was loaded for it). When shown there it has the new text, the saved caret is limited to the new text, and Undo steps back through the text it had before it slept. A sleeping Tab whose save failed, and one whose save met a conflict, move to no other Session: `Resolve tab errors before moving`. A named Tab asleep in one and saved from the other is refreshed on waking. |
| C13 | A sleep and a wake of a 200 MiB Tab each complete in under 20 ms (release build), and the charge of the buffer pool returns to its value before the Tab was opened while it sleeps. |
| C14 | `Error::Asleep` is never produced in the runs of C1, C5, C9 and the terminal tests (a counter that the tests read). |
| C15 | SIGKILL with sleeping Tabs, then a start: the dead Instance's folder is removed (stage 01), restored Tabs load from their files, scratches from their last checkpoints. A scratch that is edited and then left (with `awake_tabs` 1) is checkpointed within the usual five seconds and only then sleeps; after a SIGKILL following that interval its text is restored. |
| C16 | **Positions of sleeping Tabs are saved.** With 30 Tabs, each left at a different caret and scroll position, of which at most 12 are awake: Quit and relaunch, and every Tab shows its position when visited. The same after a Session switch and back, and for a Tab moved to another Session while asleep, which is still asleep after the move. With an undo step made with 1,000 carets, repeated 40 times, a sleep and a wake keep every caret of every step. |
| C17 | A file named on the command line that is not valid UTF-8, and a restored Tab whose file has gone, each stay as a failed Tab with Retry and Close when first shown. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. Tests that wait for every Tab to be loaded after launch are changed to visit the Tabs they need. |

Mutation checks:

- With `UndoViews` left out of `view`, C1 fails on the carets after undo.
- With the baseline dropped from the sleeping record, C7's conflict case
  fails.
- With the "scratch not yet checkpointed" reason removed, the scratch part of
  C15 fails: the scratch sleeps before its checkpoint and its text is lost.
- With the length check on waking removed, C10's shortened `text` case
  fails.
- With the lease check before sleeping removed, C11 fails.
- With the rename after a compaction removed, C2 fails (a file without a
  path), and C1's compaction run fails where it asserts that the Tab did
  sleep after every step: the document refuses with `Error::Busy` and
  stays awake. With that refusal removed as well, the woken Tab has lost
  its text.
- With the `BoundView` dropped from the small state, C16 fails.
- With any one reason removed from the list, its row of C5 fails.

- With a sleeping scratch closed, in place of marked, when another
  Instance changes it, C12 fails (its undo steps are gone).
- With the three error marks left out of the small state, C12's move
  case fails (the Tab moves).

## Validation record

Status: pending. Design draft; no check has been run.
