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

Before this stage every Tab of every Session an Instance has visited is
loaded, holds four open files and is charged 96 KiB of a 48 MiB allowance,
and each is watched for changes on disk. With 150 Tabs that is 610 open
files and 3.3 s until the last Tab is loaded. "Today" in the tables below
means that state.

## The three states of a Tab

| State | Working files | Memory | Entered |
| --- | --- | --- | --- |
| **Not loaded** | None | Its name, path, placement and saved view from the catalog | At launch and when a Session is attached, for every Tab except the one shown; when another Instance adds a Tab; when the user cancels the loading of a Tab that the Session had before |
| **Awake** | A folder in `work` with open files, as today | As today | When a Tab is shown or needed |
| **Asleep** | The same folder, all files closed | As a Tab that is not loaded, plus its marks, its caret and scroll position, and what its document said of itself last (length, revision, unsaved or not) | When an awake Tab is left alone (rules below) |

The state is `Rest::{Awake, NotLoaded, Asleep}` in
[`src/editor/session/rest.rs`](../../../src/editor/session/rest.rs). A Tab
that is loading, and a Tab whose open has failed, count as awake.

One function, `Coordinator::need`, brings a Tab back from either resting
state. Everything that shows a Tab or reads or changes its text goes through
it. A Tab that is not loaded loads exactly as a restored Tab loads today
(`Request::Open`, `Request::Restore`); a sleeping Tab wakes. A sleeping Tab
never goes back to not loaded.

## Which Tabs stay awake

At most 12 Tabs of an Instance stay awake while it is idle
(`StorageLimits::awake_tabs`): the Tab on screen and the ones used most
recently, counted over all Sessions the Instance has visited. "Used" means
shown on screen, edited, saved, or read by a command or a search. Every
other Tab that **can** sleep is put to sleep, oldest use first: at most 8
in one turn of the editor (`AT_ONCE`), the next ones 100 ms later.

The Tab on screen counts as used last whenever Tabs are put to sleep,
whatever was read or stored in the background since it was shown. (A
checkpoint reads the text of a scratch and so "uses" it.)

A Tab cannot sleep while any of this holds. It may then stay awake beyond
the 12:

- it is the Tab on screen;
- it is loading or waits to be loaded, or its open has failed and waits for
  Retry (it has no document that could sleep);
- a file or a scratch is being read for it (the open job that runs is its
  own). That is a first load, and also the newer text of a scratch that
  another Instance changed;
- a document prepared anew is about to take the place of the one it shows
  (a saved-version comparison, or a conflict that was resolved);
- a Save of it is queued, running or uncertain, or it waits for the
  profile's file-save lock;
- a Save of it to a server was cut off and then given up, and nobody has looked
  yet whether its text arrived ([07](07_server_files.md#from-the-final-checks));
- it receives live input: Stdin, a followed file, or an HTTP(S) Tab
  (`TabState::live` is set). A Tab whose input has ended is a Tab like any
  other;
- a paste into it is being received, or an edit of it is pending
  (`pending_edit`);
- a refresh of it from disk is being prepared;
- it is a scratch that awaits its checkpoint (`awaits_checkpoint`): its
  latest text is not stored yet, or a checkpoint of it is running or not
  yet acknowledged;
- it is a private saved-version comparison Tab.

These are the editor's reasons (`Coordinator::must_stay_awake`). The storage
owner refuses besides, with `Error::Busy`, while:

- a search, the highlighter, a checkpoint, a running save, a refresh or a
  prepared edit such as Replace All still holds a snapshot of the document
  (its lease count is not zero);
- a staged transaction on the document is open (the owner counts them:
  `begin_transaction` adds one, committing or dropping the
  `StagedTransaction` takes it away);
- a file of the document is not at its name (see [Every working file keeps
  a name](#every-working-file-keeps-a-name)).

When the owner refuses a Tab, the editor leaves that Tab alone for 5 s
(`ASK_AGAIN`) and looks at the others again after 100 ms. Each question
costs the editor a millisecond or more, and the result list of a Replace
All can hold every Tab it changed for as long as it is open. When a reason
ends, the rule above applies again. The awake Tabs of a Session that the
Instance leaves are treated like any others.

Three things are **not** reasons:

- **An open dialog** (Close, Quit, conflict, failed open, Details). What a
  dialog offers works on a Tab that has fallen asleep meanwhile: a choice
  that needs the text wakes the Tab.
- **Input that waits in the queue.** An action wakes its Tab when its turn
  comes. In a busy Instance something always waits, and actions such as Next
  Tab, New and Open count for every Tab.
- **Work that needs no text.** A sleeping scratch that another Instance
  changes (`AttachedTab::pending_load`) is not woken for it; it takes the
  newer text when it wakes. (An awake one takes the text first and can
  sleep then: until it has, it counts as not stored.) A Tab whose Save As
  is written but whose place in the Session is still to be confirmed or
  released (`pending_shared_save`) can sleep.

## Going to sleep

1. The editor has the Tab's state as it keeps it for any Tab that is not on
   screen (`TabState`, with `parked_cursor`).
2. It encodes what must come back from a file (next section) and sends
   `Request::Sleep { document, view }` to the storage owner.
3. The owner checks, in this order, and changes nothing when a check fails:
   the lease count and the count of staged transactions (`Error::Busy`);
   that each of the four names in the document's folder is the file it
   holds open (`Error::Busy`); that the disk has room for `view` above the
   reserve. Then it writes `view` as a private file in the document's
   folder. When `view` cannot be written, what was written is removed and
   the error is the answer. Last, the document must be the only holder of
   its files; if it is not, the `view` just written is removed and the
   answer is `Error::Busy`. In each of these cases the Tab stays awake,
   and its folder holds no `view`.
4. Otherwise the owner drops the document's pages from the shared caches,
   closes `text`, `lines`, `tree` and `history`, releases 32 KiB (the open
   generation) and 4 KiB (the document) of the buffer pool, and keeps a
   small record in their place (below). It answers `Response::Asleep`. A
   second `Request::Sleep` for a sleeping document answers the same and
   changes nothing, the kept `view` included.
5. The editor marks the Tab `Rest::Asleep` and gives up what `view` now
   holds and what is built again on waking. It keeps the Tab's path, its
   marks, its unsaved mark, its caret and scroll position, its language,
   the document's ID and the document's last `DocumentInfo`. It exchanges
   the Tab's charge for the small one (see [Launch, attach and
   loading](#launch-attach-and-loading)). The caret and scroll position
   are what `publish_session_view` writes to the catalog for this Tab at
   Quit, on a Session switch and at checkpoints, exactly as it does for
   an awake Tab, so the position of a Tab that was asleep survives a
   restart as it does in `0.4.0`.

Nothing is synced to disk. Working files do not outlive the Instance, so
they need to survive only while the operating system runs.

## Every working file keeps a name

A file can be closed and opened again only through a path. Before this
stage several of a document's files have none, or live in a folder that is
already removed. From this stage on **every file a document holds open has
a fixed name in the document's own folder, for as long as the document
lives**: `text`, `lines`, `tree` and `history`, with `view` beside them
while the document sleeps. A generation that replaces another has a folder
of its own with the same names. So the sleeping record lists no paths.

The places that changed:

| Where | Today | From this stage |
| --- | --- | --- |
| Compaction without text holes ([`compact.rs`](../../../src/document/compact.rs)) | The new generation keeps the old generation's `text` and `lines` through duplicated handles, and the old folder is removed: the live text has no name, and the new folder holds an empty `text`. Compaction runs by itself once tree and history exceed 64 MiB, about 4,100 single edits. | As its last step the compaction renames `text` and `lines` from the old folder into the new one, over the empty files there (`keep_names`). |
| A fork that is swapped in (`Store::fork` in [`source.rs`](../../../src/document/source.rs): Replace All, any prepared edit, a refresh from disk) | The tree is in `fork-tree` beside an empty `tree`. | The fork's tree takes the name `tree` in the fork's folder. Its text is copied or cloned into the fork's own `text`. |
| A capture (`CaptureFactory::open` in [`live.rs`](../../../src/document/live.rs)) | Unlinks `text`, `lines`, `tree` and `history` at once, so that a blocked write can not leave files behind. | The files keep their names. Stage 01 removes them with the Instance's `work` folder, also after a crash. |
| The history of a restored scratch (`Document::restore_scratch`) | An unnamed file. | A new file that takes the name `history` in the document's folder. |
| The history made when a capture ends (`Capture::finish` in `live.rs`) | An unnamed file. | A new file that takes the name `history`. The capture's own history loses the name and goes when its handle is dropped. |

Whether a file is at its name is not kept as a flag. It is looked up when
the document is asked to sleep: the name's device and inode are compared
with those of the open file (`platform::is_named`). A document one of whose
files is not at its name refuses to sleep with `Error::Busy` and stays
awake, with all its text. That happens in two cases:

- The rename at the end of a compaction fails. The document goes on with
  files that have no name. The next compaction copies the text into new
  files, which have names again.
- Somebody else removes or replaces files in the document's folder.

In tests, `Document::files_of` gives the files a document holds open with
their names; the checks use it.

## What sleeping keeps, and where

| Kept | Where |
| --- | --- |
| Text, with unsaved edits | `text`, `lines`, `tree` |
| Undo and redo steps | `history` |
| The carets and selections before and after each undo step (`UndoViews`) | `view` |
| The extra carets and selections, whole-word mode, the preferred columns | `view` |
| The primary caret and selection, the scroll position (`top`, `left`), the language chosen for highlighting | The editor's small state. They are saved with the Session anyway. |
| The saved file's identity and version (the baseline), so that Save still finds a conflict | The owner's record |
| Lengths, line count, tree size, history positions, revision, document ID, whether unsaved, the retained-edits counter | The owner's record, in memory |
| A scratch's retention and checkpoint identity | The editor's small state |
| The marks of a Tab that needs the user: a conflict, a failed save, an uncertain save, an earlier "changed on disk" warning | The editor's small state |

Not kept, and built again on waking: the layout, highlighting, the
line-ending status, occurrence hints, search highlights, cached pages, the
file monitor's observation.

`view` holds only what can be large
([`view_file.rs`](../../../src/editor/session/view_file.rs)). It is private
to the Instance and never read by another version, so its encoding needs no
version number: a sequence of 64-bit numbers. It has no cap of its own: an
undo step made with a thousand carets keeps all of them. On reading, every
count is checked against the bytes that are left, every extra caret and
selection against the length of the text, and nothing may follow the end.
The carets of the undo steps are not checked against a length: each
belongs to the text as it was at its step. When `view` can not be written
(the disk reserve, an error), the Tab stays awake.

## Waking

Any operation that shows a Tab or reads or changes its text wakes it first
(`Coordinator::need`) and then runs as it does today for a Tab that is not
on screen.

1. The editor takes the charge of a Tab in use again and sends
   `Request::Wake(document)`.
2. The owner reserves the document's 4 KiB, checks descriptor headroom
   (`platform::check_descriptors`), reserves the generation's 32 KiB, opens
   the four files by name and checks that each is at least as long as its
   record says. It reads `view`, deletes it and answers
   `Response::Awake { info, view }`. `view` is empty when the file could
   not be read. When a step fails, the document stays asleep as it was.
3. The editor marks the Tab awake, puts back what `view` held, counts the
   Tab as used, and has the file monitor look at once.
4. If that leaves more than 12 Tabs awake, the rule above puts the oldest
   one that can sleep to sleep.

**The Tab on screen.** A Tab can be on screen and still asleep: it was
shown and could not be woken for lack of room or descriptors (first row of
the table below). An action that works with its text then wakes it first
(`Coordinator::need_shown`, called from `dispatch` in
[`src/editor.rs`](../../../src/editor.rs)): typing, a paste, a copy or
cut, every command that is handed to the editor for the Tab
(`Action::Command`: the editing and movement commands, Undo and Redo
among them), Go To, scrolling, clearing the selection, a click in the
text. Once the Tab is awake the action runs with all its carets. When the
Tab cannot be woken now either, the action fails with the reason, which
the status line shows, and changes nothing: the wake comes before
everything else that such an action does, forgetting the current match of
a search among it.

**Making room.** When room in the Tab allowance or the buffer pool, or
descriptors, run out in an open, a load or a wake (`Error::ResourceLimit`,
or `Error::Io` with `EMFILE`), the editor puts every Tab that can sleep to
sleep and makes the attempt once more. Neither the 8 in one turn nor the
5 s after a refusal apply here.

**Descriptors kept free.** Opening and waking a document leave 32
descriptors free (`platform::check_descriptors`), so that saving, search,
the catalog and Quit still work, and `view` can still be written, in a
process that can open no more Tabs.

Failures:

| What fails | What the user sees |
| --- | --- |
| Too few free descriptors, or no room even after others slept | The existing texts (`Too many open files`, `Storage resource limit: …`) on that Tab. The Tab stays asleep and intact. The next use tries again. While it is the Tab on screen, its status line keeps the text, ede tries again every second and at every action that works with its text, and shows the Tab once that works. |
| A working file is missing or shorter than recorded (`Error::WorkingCopyLost`) | The Tab becomes a failed Tab, shown as a failed open is today, with `NAME: ede's working copy is missing or damaged. Edits that were not saved are lost.` It is reported once. Retry loads the file again from disk, or a scratch from its last checkpoint; Close Tab closes it. |
| `view` is missing or does not decode | The Tab wakes with its text, its undo steps, its caret and its scroll position. The extra carets, whole-word mode, the preferred columns and the carets of the undo steps are gone, with the notice `Restored NAME. Undo no longer knows where the carets were.` Undo then leaves one caret where it was, or at the end of a text that has become shorter. |

A request other than `Wake`, `Sleep`, `Info`, `Retarget` and close for a
sleeping document is a programming error. The owner answers
`Error::Asleep`; no path of the editor may produce it. `Request::Wake` for
a document that is awake answers `Error::Busy`.

## Launch, attach and loading

- At launch and when a Session is attached, only the Tab that will be shown
  is loaded. The loop in `session.rs` that today loads one pending Tab after
  another (`pending_shared_load`) loads a Tab only once it was needed, the
  Tab on screen first. `AttachedTab::pending_load` still says that a row is
  to be loaded; the loop acts on it only for a Tab that somebody has
  needed (`Rest::Awake`).
- **Charges.** A Tab that is not loaded or asleep is charged
  `IDLE_TAB_CHARGE` = 5 KiB plus six times the length of its path against
  the Tab allowance (`StorageLimits::tab_bytes`, 48 MiB). The six are its
  label, its hint, its row, and the copies that the Tab, its document and
  the list of Tabs have. A Tab in use is charged 96 KiB of the Tab allowance
  in all, as today, and `reserve_path`'s 4 KiB plus eight times the path
  length from the buffer pool. The charges change when the Tab's state
  changes. When the file of a resting Tab is renamed, in this Instance or
  in another, its charge follows the new path, up or down
  (`charge_at_rest`); if the allowance has no room for a longer path, the
  charge stays as it was. With paths of 80
  bytes the allowance holds close to 9,000 resting Tabs (8,987 by
  division; 8,777 beside 12 Tabs in use).
- **Showing a Tab that is not loaded** waits up to 100 ms for its file
  (`LOAD_WAIT`). Nearly every file has loaded by then, so no empty Tab
  flashes up and nothing typed right after the switch is lost. After that
  the Tab shows "loading" as today.
- **Canceling a load.** Canceling the load of a Tab that the Session had
  before returns it to not loaded, with the status `Loading canceled`. A
  Tab that this very action opened is closed, as today. While a Save of the
  Tab waits for its text, the load goes on, as today for a Tab just
  opened: without the text the Save, and every later one, would wait for
  ever.
- **Files named on the command line.** Each becomes a Tab as today. Before
  the first is shown, each gets one cheap check: a file that does not
  exist, is not a regular file or cannot be opened for reading is reported
  at launch as today (`Open NAME: …`), one report for each. The first file
  that passes is shown and loaded. A file whose contents ede cannot show,
  such as one that is not valid UTF-8, is reported when its Tab is first
  shown. A folder named together with files never gets this far: the
  command line refuses it (`a folder cannot be opened together with
  files`).
- **Restored Tabs** are not checked at launch. A file that has gone is
  reported when its Tab is first shown, with today's texts.
- A Tab of a Session whose file cannot be loaded when it is first shown,
  whether it came from the command line or was restored, becomes a failed
  Tab with Retry and Close, as a restored Tab does today. It is not removed
  by itself. This includes a Tab that found no descriptors even after the
  others were put to sleep.
- A Tab that is not loaded shows its name in the strip and the Tabs pane as
  today and has no unsaved mark. Its path, placement, pin and group work
  without loading it.

## Changes made outside ede

- The file monitor ([`src/editor/refresh.rs`](../../../src/editor/refresh.rs))
  looks only at awake Tabs: its worker gets no target for a Tab that
  rests.
- When a Tab wakes, the monitor looks at its file at once. A clean Tab whose
  file changed is refreshed as today, with the same messages and the same
  one undo step. A Tab with unsaved edits is left alone, and Save finds the
  conflict as today, because the baseline was kept. An awake Tab takes a
  changed file over only once the file has been the same for 250 ms,
  because another program may still be writing to it. For a Tab that wakes,
  the time of the file's last change says that at the first look.
- The mark of an earlier "changed on disk" warning is kept through a sleep.
- A Tab that is not loaded simply loads the file as it is when shown.

## Idle work

An idle Instance goes through its background work many times a second. With
many Tabs that work must not grow faster than the number of Tabs, and
little of it may touch a Tab that rests:

- A loop over all Tabs takes each Tab's state from the entry it is at
  (`Coordinator::state_of`). It does not look the Tab up by its ID, which
  would be another pass over all Tabs for each Tab.
- `poll_streams` and `poll_remote` pass a Tab that has no live source
  before they look anything up for it.
- `poll_shared` collects what the look at the catalog needs (whether the
  Session has streams, the rows of parked Sessions) only when that look is
  due, every 250 ms (`POLL`), not in every round.
- The widths of the Tab labels are worked out once for each list of Tabs
  that the editor sends (`LabelWidths` in
  [`src/ui/strip.rs`](../../../src/ui/strip.rs)), not in every turn of the
  terminal loop.

## What works on a sleeping or not loaded Tab without waking it

| Operation | How |
| --- | --- |
| Show it in the strip, the Tabs pane and the Sessions pane, with its unsaved mark | From the small state |
| Pin, unpin, add to a group, ungroup | Catalog changes only |
| Move to another Session | A Tab keeps its state through a move: asleep stays asleep, not loaded stays not loaded. A Tab that is not loaded moves by its row alone; it has no document and no claim, and the guard of today's move (`Tab busy. Retry Move when ready.`) applies to it only while it is loading. A sleeping Tab has no unsaved text outside its working files, and everything a move asks about a Tab is in the small state: its kind, its path, its unsaved mark, its claim, and the three marks for which `0.4.0` refuses a move with `Resolve tab errors before moving` (a conflict, a failed save that waits for the user, an uncertain save). Its sleeping record and its saved view go with it. A move is one change of the catalog, however many Tabs it holds, so none of them is woken for it. A move stores no text of a resting scratch: what the scratch has is in the catalog already, because it sleeps only once its text is stored. So a sleeping scratch that another Instance changed moves like any other Tab, keeps the newer text in the catalog, and shows it when it is woken in the other Session. |
| Save the Session's view (Quit, Session switch, checkpoints) | From the caret and scroll position in the small state |
| Close a Tab | Without unsaved edits, the owner closes the sleeping document and removes its folder. With unsaved edits the question is asked without waking it; Discard closes it asleep, Save wakes it. |
| Rename or move its file in the folder panel | `Request::Retarget` updates the baseline in the owner's record |
| Quit | A Tab without unsaved edits needs nothing. One with unsaved edits is asked about as today; Save wakes it. |
| Another Instance changes a shared scratch | A sleeping scratch has no uncheckpointed edits, by the rule above. It stays asleep and is marked as changed elsewhere. When it is next woken, it is refreshed with the newer content, the way a loaded scratch without unsaved edits is refreshed today ([`refresh.rs`](../../../src/document/refresh.rs)): the undo steps are kept, and the caret and scroll position are limited to the new text. Nothing is woken only because another Instance typed. Close asks about such a scratch without waking it; Save then wakes it, and what is written is the newer text. (Close of an awake scratch that has not yet taken the newer text is refused with `Error::Busy` until it has.) |

Everything else wakes or loads the Tab: showing it, Save (a Save asked for
a Tab whose text is not at hand waits for it), Find and Replace in it,
Details, a comparison with its saved version.

A search across the Session and Replace All load or wake each Tab they
reach, once each, and wait for its file. A Tab that cannot be had is
skipped with the reason. What the result list holds afterwards is as in
`0.4.0`: one open file for each Tab with matches, and after a Replace All a
snapshot of the earlier text of each changed Tab, which keeps that Tab
awake until the next Find or until the list is closed. The owner refuses
to put such a Tab to sleep, so the editor asks for it only every 5 s.
With at most 150 Tabs that is as before. [Stage 04](04_no_tab_limit.md#find-and-replace-across-a-session)
changes it for 2,000 Tabs.

## Storage owner

In [`src/document/service.rs`](../../../src/document/service.rs) the owner's
map holds, per document, either the `OwnedDocument` of today or a sleeping
record (`Sleeping` in [`sleep.rs`](../../../src/document/sleep.rs)):

- the folder (`TempDir`), so that it is still removed when the document is
  closed or the Instance exits;
- what `Source`, `Tree` and `History` need to take their files again:
  `Source`'s length, line total, generation and `uncached` flag; `Tree`'s
  page count, its own generation (it differs from `Source`'s after a
  compaction) and its flags; `History`'s `begin`, `cursor` and `end`;
- `current`, `baseline`, `attention`, `id`, `revision`, `pruned`,
  `original_longest` and `cloned`, and whether a compaction was due. (A
  capture's `captured` payload is taken out when the capture is adopted,
  so a document never has one. What an adopted capture counts against the
  live-source caps is kept outside the document and is not touched by
  sleeping.)

The record holds no paths, because the names are fixed, and no limits: the
page sizes come from the service's options when the document wakes, and the
expected length of each file is worked out from the record with them.

`Source`, `LineIndex`, `Tree` and `History` have a way to give up their file
and take a reopened one. The cache keys of a document (`Key(generation, …)`)
do not change over a sleep, so a stale page cannot be served: the pages are
dropped in step 4 of "Going to sleep".

`Request::Info` answers for a sleeping document from the record. Closing a
sleeping document, and shutdown, remove its folder as for an awake one.

## Acceptance and checks

The tests that cover each check are named in the
[Validation record](#validation-record).

| Check | Criterion |
| --- | --- |
| C1 | **Editing with a sleep after every step.** A table-driven run over the editing commands (typing, a new line, the Tab key, movement, selection, cut, paste, deletion, scrolling, occurrence selection, multi-caret edits, undo, redo, Replace All in the Tab and its undo; for a Tab with a file also Save, a refresh from disk and Save As) is executed twice on the same input: once normally, and once with the Tab put to sleep and woken after every step (limits with `awake_tabs` 1 and a switch to another Tab and back). The run is repeated with a compaction forced after every step (`Request::Compact`), on a scratch restored from an earlier run, and on a Stdin Tab after its input ended. In the second run the test asserts after every step that the Tab really slept, and in the first that it did not. After every step both runs have the same text, carets, selections, whole-word mode, scroll position, unsaved mark, revision and undo carets; at the end, undoing everything and redoing everything gives the same sequence of texts and carets. |
| C2 | A sleeping Tab's document has no open descriptor, and its folder holds exactly `text`, `lines`, `tree`, `history` and `view`. After waking, each reopened file is the same file (device and inode) with the same length as the one held before the sleep, and `view` is gone. Run after a plain open, after a forced compaction with and without text holes, after Replace All, after a refresh from disk, for a restored scratch and for an adopted capture. Counted on Linux through `/proc/self/fd`. |
| C3 | With 150 named files in a Session: after launch only the shown Tab has a folder in `work`; the process has under 40 open descriptors; first text appears within 2 times the time of a launch with one file; the Tab allowance in use is under 2 MiB. After cycling once through all 150 Tabs and waiting, at most 12 are awake, under 80 descriptors are open, and every Tab shows its text when visited again. |
| C4 | Idle CPU over 30 s with 150 Tabs (all visited once) is within 1.5 times that with 10 Tabs. The file monitor's worker receives no target for a sleeping or not loaded Tab. The widths of the Tab labels are worked out once for each list of Tabs. |
| C5 | A table-driven test with one row for **every** reason in "Which Tabs stay awake": the reason keeps its Tab awake while it holds, and the Tab sleeps once it ends. The rows: on screen; waiting to be loaded; loading; a failed open waiting for Retry; a scratch whose newer text from another Instance is being read; a document about to be replaced by one prepared anew; a running Save (held at `IoPoint::Sync`); a queued Save; an uncertain Save; a wait for the file-save lock (held by the test); a followed file; Stdin; an HTTP(S) Tab; a paste in progress; a pending edit; a prepared edit, which is what a Replace All in flight holds; a refresh being prepared; a scratch before its checkpoint; a running checkpoint; a search holding a snapshot; an open staged transaction; a file without a name (made by a rename that fails at the end of a compaction, fault point `IoPoint::KeepName`); a comparison Tab. Input that waits in the queue does not keep a Tab awake. A Close question, a Quit question and a conflict leave a sleeping Tab asleep until a choice needs its text. With as many live Tabs as an Instance can have, all of them stay awake while `awake_tabs` is 1: ede allows four live input sources in one Instance (`four live input sources`), so these are Stdin, two followed files and one HTTP(S) Tab. |
| C6 | Unsaved edits in a sleeping named Tab: Quit asks about it; Save writes the edited text; Discard leaves the file untouched. Close of it asks as today. |
| C7 | A sleeping clean Tab whose file is changed on disk shows the new text when woken, with `Changed on disk; refreshing` and one more undo step. A sleeping Tab with unsaved edits whose file is changed keeps its edits, and Save stops with `NAME changed on disk. Your edits are still in this Tab.` |
| C8 | A not loaded Tab whose file is removed after launch reports the failure when first shown, with today's text and dialog. A file named on the command line that is missing, unreadable or not a regular file (a pipe) is reported at launch; one that is not valid UTF-8 is reported when shown. |
| C9 | The operations of the "without waking" table leave the Tab asleep (or not loaded) and work: pin, group, move to another Session and back, close, rename of its file in the folder panel followed by a wake and Save to the new path. A resting Tab whose file is renamed, in this Instance or in another, is charged for its new path, longer or shorter. A sleeping scratch that another Instance changed moves to another Session asleep, alone and by Move All of Close Session, and has the newer text when shown there. |
| C10 | Wake failures: with descriptors exhausted (limit lowered in the test) the Tab reports `Too many open files`, stays intact and wakes after descriptors are freed. With `text` shortened, or `tree` removed, the Tab becomes a failed Tab with the message above and Retry loads the file from disk. With `view` removed or damaged the Tab wakes with its text, its undo steps and its caret, and the notice, and Undo and Redo work. A Tab on screen that could not be woken has a retry planned and wakes by it. Typing, Undo and a movement on such a Tab each wake it and work with all its carets; while it still cannot be woken, each fails with the same reason, the status line shows it, and the Tab stays asleep and unchanged. When room or descriptors run out in a load or a wake, the Tabs that can sleep are put to sleep and the attempt succeeds. |
| C11 | A sleep that the owner refuses (`Error::Busy` because of a lease) changes nothing, and the Tab sleeps after the lease is released. Controlled with a snapshot held by the test. Tabs that the owner refuses are not asked for again in the following turns, and once nothing holds them they sleep at most 8 in a turn. |
| C12 | Two Instances on one profile: a scratch that has undo steps and is asleep in one is edited and checkpointed in the other. It stays asleep in the first (its sleeping folder is still there, and no document was loaded for it). When shown there it has the new text, the saved caret is limited to the new text, and Undo steps back through the text it had before it slept. Close of such a sleeping scratch asks without waking it, and Save then writes the newer text. Moved to another Session while asleep, such a scratch has the newer text there, not the text it slept with. A sleeping Tab whose save failed, and one whose save met a conflict, move to no other Session: `Resolve tab errors before moving`. A named Tab asleep in one and saved from the other is refreshed on waking. |
| C13 | A sleep and a wake of a 200 MiB Tab each complete in under 20 ms (release build), and the charge of the buffer pool returns to its value before the Tab was opened while it sleeps. |
| C14 | `Error::Asleep` is never produced by the editor. A counter in test builds (`StorageService::asleep_requests`) counts every request that needed the files of a sleeping document. Every test that polls an editor checks after each round that it is zero (`Coordinator::check_awake`, which also checks that each awake Tab is counted and charged, and no other). The terminal tests run the real program and cannot read the counter. |
| C15 | SIGKILL with sleeping Tabs, then a start: the dead Instance's folder is removed (stage 01), restored Tabs load from their files, scratches from their last checkpoints. A scratch that is edited and then left (with `awake_tabs` 1) is checkpointed within the usual five seconds and only then sleeps; after a SIGKILL following that interval its text is restored. |
| C16 | **Positions of sleeping Tabs are saved.** With 30 Tabs, each left at a different caret and scroll position, of which at most 12 are awake: Quit and relaunch, and every Tab shows its position when visited. The same after a Session switch and back, and for a Tab moved to another Session while asleep, which is still asleep after the move. With an undo step made with 1,000 carets, repeated 40 times, a sleep and a wake keep every caret of every step. (The test makes one such edit and repeats its record 39 times: 40 real edits with 1,000 carets take minutes in a debug build.) |
| C17 | A file named on the command line that is not valid UTF-8, and a restored Tab whose file has gone, each stay as a failed Tab with Retry and Close when first shown. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. Tests that wait for every Tab to be loaded after launch are changed to visit the Tabs they need. |

Mutation checks:

- With `UndoViews` left out of `view`, C1 fails on the carets after undo.
- With the baseline dropped from the sleeping record, C7's conflict case
  fails.
- With the "scratch awaits its checkpoint" reason removed, the scratch part
  of C15 fails: the scratch sleeps before its checkpoint and its text is
  lost.
- With the length check on waking removed, C10's shortened `text` case
  fails.
- The lease check before sleeping has a second guard behind it: the
  document must be the only holder of its files. Removing the lease check
  alone fails no test. The Validation record lists the guards of this
  kind.
- With the rename at the end of a compaction removed, C2 fails (a file
  without a name), and C1's compaction run fails where it asserts that the
  Tab did sleep after every step: the document refuses with `Error::Busy`
  and stays awake. With the look at the names removed instead, a document
  with a nameless file sleeps, and the tests of that case fail.
- With the caret or the scroll position dropped from the small state, C16
  fails.
- With any one reason removed from the list, its row of C5 fails, unless
  another reason or the owner refuses the same sleep (the Validation
  record names those).
- With a move taking the text of a resting scratch, C12's move case fails:
  the text the scratch slept with replaces the newer one.
- With the wake before an action on the Tab on screen removed, C10's
  action case fails.
- With a sleeping scratch closed or loaded, in place of marked, when
  another Instance changes it, C12 fails.
- With the three error marks left out of the small state, C12's move
  case fails (the Tab moves).

## For later stages

- Code that needs a Tab's text calls `Coordinator::need` (or
  `need_document`) first. `Coordinator::snapshot` and
  `background_snapshot` do so themselves. A new action that works with the
  text or the carets of the Tab on screen is added to the list in
  `dispatch` that calls `Coordinator::need_shown`.
- `Coordinator::check_awake` runs after every poll round in test builds. A
  stage that adds a way for a Tab to hold files, or a new resting state,
  keeps it true.
- A test sets how many Tabs stay awake with `StorageLimits::awake_tabs` or
  `Coordinator::awake_limit`, and switches the 100 ms wait off with
  `Coordinator::load_wait`.
- `IoPoint::KeepName` (test builds) fails the rename at the end of a
  compaction.
- The terminal tests tell a sleeping document by the file `view` in its
  folder.
- [Stage 04](04_no_tab_limit.md) has to deal with the idle charge (close to
  9,000 resting Tabs fit the allowance, fewer than its five Sessions of
  2,000) and with what the result list holds open. Both are noted there.
- Files named on the command line enter the saved Tab list one at a time,
  each as one catalog change with its own sync (`publish_shared_tab`).
  With 150 files that is most of what a launch with 150 files takes longer
  than one with one file. [Stage 04](04_no_tab_limit.md#launch-with-many-files)
  has the rule for 2,000.
- Work that still visits every Tab in every round of an idle Instance is
  listed in [stage 04](04_no_tab_limit.md#idle-work-with-2000-tabs).
- A loop over all Tabs uses `Coordinator::state_of(entry)`, not
  `Coordinator::state(id)`.

## Implementation notes and amendments

No approved rule of the [overview](overview.md#approved-rules) changed.
Each item says what the first text of this stage said, what is built, and
why.

- **Fixed names.** The first text let the sleeping record list each file
  by its path, "not by a fixed name". Every working file now has a fixed
  name in its document's folder, so the record lists none. A replaced file
  hands its name to the new one.
- **A file without a name is found, not flagged.** The first text spoke of
  the moment "between a compaction or a swap and its renames". There is no
  such moment in the owner's thread. A file is without a name only when a
  rename fails or somebody else empties the folder. The names are compared
  with the open files (device and inode) when the document is asked to
  sleep. After a failed rename the document stays awake and the next
  compaction names the files again.
- **What a sleep releases.** The first text said "two 32 KiB buffer
  reservations". It is 32 KiB for the open generation and 4 KiB for the
  document.
- **The record holds no limits.** The first text listed `Source`'s limits
  in it. The page sizes come from the service's options.
- **The order of a sleep** is fixed: leases, transactions, names, `view`,
  then the closing. A failure before the closing leaves the document as it
  was. `view` is written with the disk reserve respected.
- **The request's field** is `view`, not `state`, and `Response::Awake`
  carries `info` and `view`.
- **Wake failures have their own errors.** Too many open files and no
  buffer room leave the document asleep (`Error::Io` with `EMFILE`,
  `Error::ResourceLimit`). A missing or short file gives the new
  `Error::WorkingCopyLost`. Opening and waking leave 32 descriptors free,
  which the first text did not say.
- **Three states in one type**, `Rest`, and one function,
  `Coordinator::need`. The first text kept `AttachedTab::pending_load` as
  the mark of a Tab that is not loaded. It now marks a row that is still
  to be loaded, and `Rest::NotLoaded` is the state.
- **What `view` holds.** The first text put the carets, the scroll
  position, the preferred column and the chosen language into `view`. The
  primary caret, the scroll position and the language stay in memory: they
  are small and are saved with the Session anyway. `view` holds only what
  can be large. So a lost `view` costs less than the first text said: the
  caret and scroll position stay, and the notice reads `Restored NAME.
  Undo no longer knows where the carets were.` instead of `Restored NAME
  without its caret and scroll position`. Undo without recorded carets had
  to be written: before, the caret could stay behind the end of the text,
  and the Undo failed.
- **`BoundView`.** The first text named it as what the small state keeps.
  The small state keeps the caret and scroll position themselves; the
  catalog gets them as before.
- **Dialogs keep no Tab awake.** The first text listed an open dialog
  (Close, Quit, conflict, failed open, Details) as a reason. What they
  offer works on a Tab that has fallen asleep meanwhile, so the reason and
  its rows of C5 are gone. C5 now asserts the opposite for Close, Quit and
  a conflict.
- **Queued input keeps no Tab awake.** The first text did not have this
  reason; the first build did. In a busy Instance something is always
  queued, and actions such as Next Tab, New and Open count for every Tab.
  With the reason no Tab slept while the user moved quickly, and the
  Instance ran out of descriptors under a limit of 256. It also made
  "making room" useless: the action that needs the room is itself queued
  for every Tab.
- **Work that needs no text keeps no Tab awake.** The first build also
  kept a Tab awake while its row was still to be loaded
  (`pending_load`) and while a Save As waited for its place in the
  Session to be confirmed or released (`pending_shared_save`). Neither
  reads the text, and both are kept in the small state, so they are no
  reasons. What does keep an awake scratch awake until it has taken
  another Instance's text is that its own text no longer counts as stored
  (`awaits_checkpoint`), then the open job for it and the snapshot that
  the refresh holds.
- **The Tab on screen is used last.** New. A checkpoint reads the text of
  a scratch in the background and made it "used last". The Tab on screen
  was then the oldest and nothing slept.
- **A scratch awaits its checkpoint** also while the checkpoint is not yet
  acknowledged. The first text named only "not yet checkpointed, or its
  checkpoint is running".
- **The owner's reasons are apart from the editor's.** The first text had
  leases, transactions and nameless files in one list with the editor's
  reasons. The editor does not look at them: the owner refuses, and the
  editor looks again after 100 ms. "A Replace All or other prepared edit
  in flight" is one of the owner's reasons, because a prepared edit holds
  a snapshot.
- **A document about to be replaced** by one prepared anew (a comparison,
  a resolved conflict) is a reason the first text did not name.
- **The file monitor.** As written. Added: the mark of an earlier "changed
  on disk" warning is kept through a sleep.
- **A sleeping scratch never goes back to not loaded.** The first text
  said that it does "in one case", which contradicted its own table and
  C12. The table is what is built: the scratch stays asleep, is marked,
  and is refreshed when woken. Close asks about it without waking it; only
  an awake scratch that has not taken the newer text refuses a Close
  until it has (`capture_shared_close`).
- **A refused sleep leaves no `view`.** The owner writes `view` before
  its last check. When that check refuses, the file is removed again.
- **A 100 ms wait when a Tab that is not loaded is shown.** New. Without
  it an empty Tab flashed up, and what was typed right after the switch
  was lost.
- **Canceling a load** returns a Tab that the Session had before to not
  loaded. New: before this stage every Tab was loaded, so the case did not
  exist. The first build also canceled a load that a queued Save waited
  for, and that Save then held up all others.
- **The Tab on screen is tried again every second** when it could not be
  woken for lack of room or descriptors. The first text said only "the
  next use tries again".
- **Making room** applies to an open and a load too, and to descriptors.
  The first text had it for a failed buffer reservation of a wake only.
- **Files named on the command line** are checked before the first is
  shown, and the first that passes is shown. The first text loaded "the
  one shown" and checked "the others".
- **A failed first load** also covers a Tab that found no descriptors
  after the others were put to sleep.
- **Searches and Replace All.** The first text said only that Find and
  Replace "in it" wake a Tab. A search across the Session and Replace All
  load or wake each Tab they reach, once, and wait for its file. What the
  result list holds open is unchanged from `0.4.0` and is stage 04's to
  change.
- **The idle charge** is 5 KiB plus six times the path's length, not
  1 KiB plus four times. The structures of a resting Tab alone take
  3.5 KiB and the owner's record 0.6 KiB. With paths of 80 bytes
  close to 9,000 resting Tabs fit the 48 MiB allowance.
  [Stage 04](04_no_tab_limit.md#the-limit-goes) said "about 35,000" and is
  corrected.
- **A renamed resting Tab** is charged for its new path. The first build
  only ever lowered the charge of a Tab at rest, so a Tab renamed to a
  longer path reserved too little. The build that was reviewed did this
  only for a rename made in the same Instance; the separate review found
  that a rename by another Instance left the old charge. The charge now
  follows both (`configure_shared_row`).
- **An action wakes the Tab on screen.** The first text did not have the
  case of a Tab that is on screen and asleep. In the build that was
  reviewed, an action on its text reached the sleeping document and was
  dropped with `Document asleep`, which this stage calls a programming
  error. The separate review found it. The action now wakes the Tab
  first, or fails with the reason of the wake.
- **A refused Tab is left alone for 5 s, and at most 8 Tabs go to sleep
  in one turn.** The first text had the editor look again after 100 ms
  and put Tabs to sleep "at once". The separate review found that the
  result list of a Replace All that had changed 100 Tabs then kept the
  editor's thread busy half of the time, asking for each of them ten
  times a second. Making room is not bound by either limit.
- **A move takes no text from a resting scratch.** The first text said
  that a sleeping Tab "has no unsaved text outside its working files" and
  did not say what a move stores. The build that was reviewed took the
  text of a sleeping scratch whose acknowledged checkpoint was not its
  own, and stored it with the move: a sleeping scratch that another
  Instance had changed put its old text over the newer one, without a
  conflict. A test written for the review's findings found it. A resting
  scratch's text is in the catalog already, so a move takes none.
- **What `view` checks on reading.** The first text of this section said
  "every caret" is checked against the length of the text. Only the
  extra carets and selections are; the carets of an undo step belong to
  the text of that step.
- **Idle work.** The first text named only the file monitor as what makes
  an idle Instance with many Tabs cheap. That was not enough: with it
  alone, 150 Tabs cost 2.4 times the idle CPU of 10 Tabs, against C4's
  bound of 1.5. Loops over all Tabs looked each Tab up by its ID, the
  stream and HTTP(S) polls looked at every Tab, `poll_shared` prepared its
  look at the catalog in every round, and the terminal loop worked out
  every label's width in every turn. The section [Idle work](#idle-work)
  says what is built.
- **`AWAKE_TABS`** is not a constant. The number is the limit
  `StorageLimits::awake_tabs`, 12 by default.
- **A move keeps the state** of a Tab: asleep stays asleep, not loaded
  stays not loaded. The first text said so for the sleeping Tab only.
- **C1.** ede has no command that converts line endings, so it is not in
  the run. The compaction run forces `Request::Compact` after every step
  in place of a lowered threshold. "Restored from Recovery" is a scratch
  restored from an earlier run of the profile.
- **C2** names the files of the folder in place of "every path in its
  sleeping record".
- **C4, C14.** The counters exist in test builds only. C14's counter is
  checked after every poll round of every editor test, not only in the
  runs of C1, C5 and C9, and not in the terminal tests, which run the real
  program.
- **C5** makes "a file without a path" with a failed rename. The first
  text asked for 20 followed files that all stay awake. An Instance
  allows four live input sources, so the row has Stdin, two followed
  files and one HTTP(S) Tab. Rows were added for a document about to be
  replaced and for a scratch whose newer text is being read.
- **C8** names a file that is not a regular file. A folder beside files
  is refused by the command line and never becomes a Tab.
- **Mutation checks.** A guard of the editor that the owner backs with a
  refusal of its own can be removed without any test failing. The
  Validation record lists those that were found.
- **C10** also damages `view` in place of removing it.
- **C16** repeats the record of one edit with 1,000 carets.

## Validation record

Status: implemented on `stage/sleeping_tabs` at `0.5.0-dev.3`, based on
`bf4f328` of `feat/ssh-and-unlimited-tabs`. The separate review is done
and its findings are corrected; a second look at the corrections found
nothing that blocks the merge.

The checks ran on Linux 6.18 with 4 cores, ext4 and Rust 1.100.0, on
2026-12-24. The times are those of a release build that nothing else on the
machine competed with. `0.4.0` was measured the same way beside it.

### Tests for each check

Tests are in
[`src/editor/session/rest/tests.rs`](../../../src/editor/session/rest/tests.rs)
unless a file is named. "shared" is
[`src/editor/shared/resting_tests.rs`](../../../src/editor/shared/resting_tests.rs),
"document" is [`src/document/sleep.rs`](../../../src/document/sleep.rs),
"terminal" is `tests/terminal.rs`.

| Check | Tests |
| --- | --- |
| C1 | `a_sleep_after_every_step_changes_nothing`, for a file, a file compacted after every step, an ended Stdin and a restored scratch. The encoding of `view`: `a_view_survives_its_file` and `a_damaged_view_is_refused` (`src/editor/session/view_file.rs`). The preferred columns are among what the run compares, and the step "down with every caret" has more than 50 of them. |
| C2 | `a_document_sleeps_and_wakes_with_the_same_files` (document): nine ways a document comes to be (opened, compacted, compacted with text holes, Replace All, compacted beside the owner, refreshed, refreshed and compacted, restored scratch, adopted capture), three sleeps and wakes each, compared with the same document that never slept. `sleeping_documents_go_with_their_folders` (document). |
| C3 | `a_full_session_survives_quit_and_relaunch` (terminal): one folder and under 40 descriptors after a launch with 150 files; after a visit to every Tab 150 folders, under 80 descriptors and at most 12 without `view`. Also `a_window_visits_three_full_sessions` (terminal, under 80 descriptors after three Sessions of 150), `a_low_descriptor_limit_does_not_limit_the_tabs` (terminal, 100 Tabs under a hard limit of 256) and `a_window_visits_three_full_sessions_and_refuses_a_fourth` (`src/editor/shared.rs`). The time and the allowance are measured, below. |
| C4 | `files_of_resting_tabs_are_not_looked_at`: of twelve Tabs with two awake, the monitor's targets are those two. `label_widths_follow_the_list` (`src/ui/strip.rs`): the widths are kept for one list of Tabs and never describe another. Idle CPU is measured, below. |
| C5 | On screen, waiting to be loaded, loading: `a_shown_or_loading_tab_stays_awake`. A failed open: `a_tab_that_cannot_be_loaded_says_so_when_it_is_shown`. A running, a queued and an uncertain Save: `a_tab_being_saved_stays_awake`. One that was given up: `a_tab_whose_save_was_given_up_stays_awake` (servers). The file-save lock: `a_tab_whose_save_waits_for_a_lock_stays_awake` (shared). A followed file, Stdin, an HTTP(S) Tab: `a_tab_that_follows_its_source_stays_awake`. A paste, a pending edit, a document about to be replaced, a search's snapshot, a prepared edit, a staged transaction, and queued input as no reason: `a_tab_that_is_read_or_edited_stays_awake`. A refresh: `a_tab_being_refreshed_stays_awake`. A scratch whose newer text is being read: `a_scratch_being_refreshed_stays_awake`. A scratch before and during its checkpoint: `a_scratch_stays_awake_until_the_profile_has_its_text` (shared). A file without a name: `a_tab_with_a_nameless_file_stays_awake`, and `a_document_with_a_nameless_file_stays_open` (document). A comparison: `a_comparison_stays_awake`. Dialogs as no reason: `a_sleeping_tab_is_asked_about_and_saved_or_discarded` (Close, Quit) and `a_save_from_a_sleeping_tab_finds_that_its_file_changed` (conflict). The live Tabs in `a_tab_that_follows_its_source_stays_awake` are Stdin, two followed files and one HTTP(S) Tab with `awake_tabs` 1: four live input sources are all that an Instance allows. |
| C6 | `a_sleeping_tab_is_asked_about_and_saved_or_discarded`: Quit and Close, each with Save and with Discard. |
| C7 | `a_file_that_changed_while_its_tab_slept_is_read_again`, which also checks that the monitor looks at the file at once when the Tab wakes; `a_replace_all_changes_the_text_that_a_file_has_by_now` (search), in which three such Tabs wake one after another; `a_save_from_a_sleeping_tab_finds_that_its_file_changed`. |
| C8 | When shown: `a_tab_that_cannot_be_loaded_says_so_when_it_is_shown` (a removed file and a file that is not UTF-8, both restored Tabs). At launch: `startup_reports_each_failure_and_falls_back` (terminal): missing files and a pipe are reported at launch, and a file that is not UTF-8 only when its Tab is shown. A folder beside files cannot be tested as a Tab: the command line refuses it. No test was found for a regular file that cannot be opened for reading. |
| C9 | `a_sleeping_tab_is_pinned_grouped_moved_and_closed`, `a_tab_that_is_not_loaded_is_pinned_grouped_moved_and_closed`, `a_sleeping_tab_follows_a_renamed_folder`, `a_renamed_resting_tab_reserves_what_its_path_needs`, `a_tab_renamed_in_another_window_reserves_what_its_path_needs` (a Tab that is not loaded and one that sleeps), `a_moved_scratch_takes_over_what_another_window_wrote` (all shared). Move All at Close Session: `move_all_takes_a_sleeping_scratch_that_changed` (`src/editor/shared/closing.rs`). The owner's part: `a_sleeping_document_answers_what_needs_no_file` (document). |
| C10 | `a_failed_wake_leaves_the_document_asleep` (document: `EMFILE`, each of the four files shortened and removed, `view` removed). `a_tab_with_damaged_working_files_fails_and_loads_again` (shortened `text`, no `tree`, no folder). `a_tab_without_its_view_file_keeps_its_text_and_undo_steps` (removed and damaged, with Undo and Redo afterwards). `a_tab_that_cannot_be_woken_now_wakes_later`: the Tab on screen keeps everything, a retry is planned (`show_due`), and the retry wakes it. `an_action_wakes_the_tab_on_screen`: typing, Undo and a movement, each with two carets, first while the wake fails and then when it works. `an_action_that_cannot_wake_its_tab_keeps_the_current_match`: a failed action changes nothing. `tabs_go_to_sleep_when_room_runs_out`: a wake and a load that find no room or no descriptors succeed after the other Tabs slept. `running_out_of_descriptors_fails_only_the_tab_being_shown` (terminal, Linux only). `a_document_stays_open_when_its_view_cannot_be_written` (document): no `view` is left after a write that failed. |
| C11 | `whatever_uses_a_document_keeps_it_open` (document), `a_tab_that_is_read_or_edited_stays_awake`. The 5 s and the 8 in a turn: `tabs_that_are_held_are_not_asked_for_in_every_turn`. |
| C12 | All shared. `a_sleeping_scratch_takes_over_what_another_window_wrote`. `closing_a_sleeping_scratch_saves_what_another_window_wrote`: Close asks without waking the scratch, and Save writes the newer text. `a_sleeping_tab_with_an_error_is_not_moved`: once after a conflict and once after a save that failed. `a_sleeping_tab_takes_over_what_another_window_saved`: a second Instance saves the named file. `a_moved_scratch_takes_over_what_another_window_wrote`: the move keeps the newer text. |
| C13 | `a_large_document_sleeps_and_wakes_quickly` (document; ignored in ordinary runs, a time probe for a release build): ten sleeps and wakes of a 200 MiB document, each under 20 ms, and nothing reserved while it sleeps. Its times are recorded below. The charge: `a_document_sleeps_and_wakes_with_the_same_files` (32 KiB come back) and `a_sleeping_document_answers_what_needs_no_file` (32 KiB and 4 KiB, and all of it taken again on waking), both document. |
| C14 | `Coordinator::check_awake` in every editor test; `a_sleep_after_every_step_changes_nothing` asserts it once more at its end. `an_action_wakes_the_tab_on_screen`: actions on a Tab that is on screen and asleep. That the counter counts: `a_sleeping_document_answers_what_needs_no_file` (document), eleven refused requests. |
| C15 | `a_killed_instance_is_cleared_by_the_next_start` (terminal), the case with twenty Tabs, of which eight or more sleep when the Instance is killed. `a_scratch_stays_awake_until_the_profile_has_its_text` (shared): the editor of the Instance is dropped without a quit; the process is not killed. |
| C16 | `positions_of_sleeping_tabs_are_kept` (shared, 30 Tabs, `awake_tabs` 3), `a_sleeping_tab_is_pinned_grouped_moved_and_closed` (shared), `a_thousand_carets_in_forty_undo_steps_survive_a_sleep`. |
| C17 | `a_tab_that_cannot_be_loaded_says_so_when_it_is_shown`: two restored Tabs, with Retry. `startup_reports_each_failure_and_falls_back` (terminal): a file named on the command line that is not UTF-8 stays as a failed Tab with Close Tab. |
| Idle charge | `an_idle_tab_costs_what_it_reserves`: what a resting Tab keeps in memory is within what it reserves, with a short path and with one of 3,500 bytes. |
| Searches | `a_count_waits_for_a_tab_that_has_not_loaded` (`src/editor/search.rs`). `replace_all_skips_a_tab_that_cannot_be_woken`: the Tab is skipped with the reason and stays as it is. |
| Canceling a load | `a_canceled_load_leaves_the_tab_not_loaded`: canceled before and after the file was read, with a report of its progress still to be taken. `a_load_that_a_save_waits_for_is_not_canceled`; and when the load fails instead, `a_save_of_a_tab_that_cannot_be_loaded_ends`. |

### Measured

- **C3, time to first text.** 38 ms with one file and 59 ms with 150
  files, the medians of 30 launches each: 1.5 times (1.53). The middle half
  of the launches with 150 files took 54 to 65 ms. `0.4.0` took 32 ms and
  172 ms, 5.4 times. The rest of the difference is one catalog change with
  a sync for each file; [stage 04](04_no_tab_limit.md#launch-with-many-files)
  removes it. The first text of this file allowed 1.5 times; it did not
  count that change.
- **C3, open descriptors.** 10 after a launch with 150 files (`0.4.0`: 153).
- **C3, Tab allowance.** 0.9 MiB after a launch with 150 files with paths of
  80 bytes: 96 KiB for the Tab on screen and 5.5 KiB for each other. This is
  worked out, not read from a running ede; that each Tab is charged so is
  asserted in every round of every editor test (`check_awake`).
- **C4.** 0.37 s of processor time in 30 s with 150 Tabs and 0.32 s with 10,
  all visited once: 1.2 times. The two had 55 and 46 open descriptors and
  used 10 and 9 MiB of memory. In `0.4.0` the ratio was 2.7 (over 12 s),
  with 606 open descriptors for the 150 Tabs.
- **C13.** A 200 MiB document fell asleep in 1.2 ms and woke in 1.2 ms, the
  slowest of ten each. The test asks for the answer once a millisecond, so
  shorter times cannot be told apart.
- **Memory of a resting Tab.** 4,315 of the 5,246 bytes it reserves, with a
  path of 21 bytes: 3,552 for its structures in the editor and in the list
  of Tabs, 624 for the owner's record, the rest for texts. With a path of
  3,638 bytes, 22,399 of 26,948.

### Other checks

About 95 single changes to the guards of this stage were tried in a
separate copy of the code, one at a time, 41 of them by the separate
review. Each made a test fail, except the following. Each of the first
four has a second guard that refuses the same sleep, because the storage
owner puts no document to sleep while anything holds it; so the change
alone changes no behaviour:

- `must_stay_awake` without its check for a Tab that has no document, that
  is loading, that has a live source, whose Save is running, or whose
  refresh is being prepared;
- the lease count that a sleep checks first;
- the part of "a scratch awaits its checkpoint" that covers a running
  checkpoint;
- the removal of `view` after a sleep that was refused at its last check.
  A `view` left behind is overwritten by the next sleep, and no test looks
  for it.

The others, each with a second guard or without an effect that can be
seen:

- the open job as a reason of its own in `must_stay_awake`. A first load
  is also "loading", and a scratch that takes another Instance's text is
  also one that awaits its checkpoint, because its acknowledgement was
  dropped;
- the open acknowledgement of a checkpoint (`checkpoint_ack`) as a part
  of "awaits its checkpoint": until it is there the text does not count
  as stored either;
- for a moved Tab that is still to be loaded, skipping what a move sets
  as loaded and acknowledged: its `pending_load` stays and loads it
  anyway;
- forgetting the file monitor's observation when a Tab falls asleep
  (`forget_observation`);
- giving back the cached blocks before a sleep (`discard_cached`), which
  changes memory only;
- raising the input epoch when working files are lost: nothing can be at
  work on a document that sleeps.

### Separate review

A separate review read the stage at `aef1474`. It found no way to lose
text, and:

- medium: an action on a Tab that was on screen and asleep was dropped
  with `Document asleep`;
- medium: Tabs that the owner refused were asked for ten times a second,
  which kept the editor's thread busy half of the time under the result
  list of a Replace All with 100 changed Tabs;
- low: the charge of a resting Tab did not follow a rename made by
  another Instance;
- gaps in the tests;
- remarks on this text.

All are corrected, with the tests named above. One of the tests written
for the gaps found a fault that the review had not: a move stored the old
text of a sleeping scratch over the newer text of another Instance. It is
corrected too. [Implementation notes and
amendments](#implementation-notes-and-amendments) says what changed.

A second look, at the corrections alone (`aef1474..117aaa8`), found no
fault to correct before the merge. It followed every path that can store
the text of a scratch (a checkpoint, a move, closing, quitting, Save As)
and broke each of the four corrections once in a copy: the tests noticed
each. Of its remarks, one changed the code (an action whose Tab cannot be
woken now keeps the current match of a search too) and two this text (a
scratch that another Instance changed; the 5 s under Limits). Two are left
as they are: after a Find Next wakes a Tab that could not be woken before,
the status line can show the old reason for up to a second; and while Tabs
are held, the editor looks through all Tabs once for each of them every
100 ms, which stage 04 must not leave so for 2,000 Tabs.

An automated review of the pull request then found the canceled load that a
queued Save waits for. While that was corrected, a test that fails only
sometimes showed that a canceled load could still put its progress over
`Loading canceled`. Both are corrected, with the tests named above.

### Limits

- A Tab whose `view` is lost keeps its text, undo steps, caret and scroll
  position, and loses the extra carets and the carets of its undo steps.
- A document whose folder somebody else empties while it is awake stays
  awake. When that happens while it sleeps, its unsaved edits are lost and
  the Tab says so.
- A system that does not list a process's open descriptors (`/dev/fd`)
  is not checked for the 32 spare ones. An open or a wake then fails when
  none is left.
- The result list of a Replace All keeps every changed Tab awake until the
  next Find or until the list is closed, as in `0.4.0`. While it does, the
  editor asks for each of these Tabs only every 5 s, so a Tab that the
  list has let go can stay awake up to 5 s longer. The same holds for any
  Tab that the owner refused once, for example while its colors were
  prepared. Stage 04 changes what the list holds.

### Regression

With `ulimit -Sn 256`, on Linux: `cargo fmt --all -- --check` and `cargo
clippy --workspace --all-targets --locked -- -D warnings` are clean. The
tests pass: 1,445 unit tests, 213 terminal tests and 97 in the other test
files. So do the 7 tmux and 6 X11 clipboard tests, which ordinary runs
ignore. Each terminal test that this stage added or changed passed 20 of
20 runs beside four busy loops.

macOS and the memory-capped benchmarks run in CI on the pull request.
