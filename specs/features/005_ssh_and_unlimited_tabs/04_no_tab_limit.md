# 04 — No Tab limit

Stage version `0.5.0-dev.4`. Base `feat/ssh-and-unlimited-tabs` with stages 01
to 03 merged. Implementation branch `stage/no_tab_limit`.

## Outcome

A Session holds as many Tabs as the user opens. `TAB_LIMIT` and every message
that names it are gone. The Tabs pane gets a box that filters its list by
name. Find and Replace All across a Session work over Tabs that are asleep
or not loaded, and Replace All is no longer refused for lack of free Tabs.

The test target is 2,000 Tabs in one Session: text on screen within 0.5 s of
launch, fewer than 100 open files, and an idle Instance that costs what one
with 10 Tabs costs. The user can try a build after this stage.

## The limit goes

`TAB_LIMIT` and `OPEN_TAB_LIMIT` in [`src/lib.rs`](../../../src/lib.rs) are
removed, with every use:

| Where | Today | After |
| --- | --- | --- |
| `run_launch_with_config`, `run_session` in `src/lib.rs` | `Maximum 150 startup tabs, including Stdin`, `Expected at most 150 startup paths` | No maximum. Every file argument becomes a Tab; stage 03 loads only the one shown. |
| `reserve_room` in `src/editor/session.rs` | `150 open tabs` | Only the Tab allowance decides (below). |
| `new_order` and `check_capacity` in `registry/tabs.rs` | `150 open tabs` when the Session's ordinary Tabs reach 150 | Checks removed. |
| The rules of the catalog in `catalog/records.rs` (`check_record`; they were in `catalog/audit.rs` before stage 02) | `Session has too many ordinary tabs` | Check removed. |
| `prepare_move` in `registry/movement.rs` | At most 150 Tabs per move; `Destination exceeds 150 open tabs` | Any number, no refusal for room. |
| Close Session's Move All in `registry/closing.rs` | `NAME has room for N more tabs; M scratches need to move` | No refusal for room. |
| `session_rows` in `registry/closing.rs` (`MAX_CLOSE_ROWS` 4,096) | `Session has too many rows to close at once` | Bound and message removed: a Session of any size can be closed, with Move All too. |
| `make_room_for_shared` in `src/editor/shared.rs` | Closes the oldest saved-version comparison Tabs to make room for shared Tabs | Removed; comparisons are closed only by the user. |
| New File in the folder panel (`shared/entries.rs`) | Refused in a full Session | Not refused. |
| Replace All over unopened files (`src/editor/search.rs`) | `Too many files: N need tabs, M free. Close tabs or narrow the search.` | Not refused ([below](#find-and-replace-across-a-session)). |
| `restore_startup` in `src/editor/recovery.rs`, the legacy migration in `catalog.rs` | Rows beyond 150 stay in, or go to, Recovery | No overflow. Rows already in Recovery stay there until the user restores them, as today. |
| `reap_streams` in `recovery/profile.rs` | Loops at most 150 times, and goes round again when a change answers `NotFound` | Loops until `dead_stream` finds none, or names the same Tab with the same authority twice in this call. A Tab that comes back with a new authority, because another Instance changed its row, is tried again. |
| The queue of open-error dialogs in `src/app.rs` | Capped at 150 | Capped at the new constant `OPEN_ERROR_LIMIT` = 150. |
| `Action::bytes` in `src/editor.rs` | Adds `TAB_LIMIT` pointers to an action's charge | Charges the pointers the action really carries. |
| `snapshot` in `registry/tabs.rs`, `Rows::read` in `registry/placement.rs` | `Vec::with_capacity(TAB_LIMIT)` | Sized from the Session. |
| The compile-time check in `src/ui/strip.rs` | `TAB_LIMIT <= 1000` | Removed with the three-digit slot ([Tab strip](#tab-strip)). |
| Tests that use `TAB_LIMIT` as a size (in `app.rs`, `ui.rs`, `editor.rs`, `app/tabs.rs`, `ui/strip.rs` and others) | Fill a Session to the limit | Use a constant of their own; those that asserted a refusal assert its absence. |
| `main` in `src/bin/ede.rs` | Reads at most 153 arguments; `ede: expected at most 150 file paths; use -- before dash-prefixed paths` | Reads every argument. A path that starts with `-` without `--` before it is refused with `ede: use -- before dash-prefixed paths`. |

`DESCRIPTOR_TARGET` stays 4,096.

What still bounds the number of Tabs:

- **The Tab allowance** (`StorageLimits::tab_bytes`, 96 MiB since this
  stage; it was 48 MiB). A Tab that is asleep or not loaded is charged
  5 KiB plus six times its path's length
  ([stage 03](03_sleeping_tabs.md#launch-attach-and-loading), which
  measured it), and a Tab in use 96 KiB. With paths of 80 bytes the default
  admits close to 18,000 resting Tabs over all Sessions an Instance has
  visited (17,764 beside 12 Tabs in use, worked out from the charges).
  Past that, opening a Tab or attaching a Session is refused with the
  existing `Storage resource limit: memory for open tabs`, and nothing
  else changes.

  One Session of 2,000 Tabs needs about 11 MiB. Five Sessions of 2,000
  visited by one Instance (C3) and the 10,000 Tabs of C15 need about
  53 MiB with paths of 80 bytes, which did not fit 48 MiB. The first text
  left the choice open and recommended 96 MiB; that is what is built. It
  is an allowance, not a use of memory: a resting Tab keeps what it keeps
  whatever the allowance is.
- **Tabs with unsaved changes: 4,096 per Instance** (`MAX_CLAIMS` in
  [`registry/work.rs`](../../../src/recovery/catalog/registry/work.rs)).
  This bound exists today and stays: every such Tab is listed in the
  Instance's `state` file, which other Instances read. A further Tab that
  would get unsaved changes is refused with the existing `Too many
  protected tabs in this window`. Replace All counts first: when the Tabs
  it would change, added to those that already have unsaved changes, come
  to more than 4,096, it changes nothing and reports `Too many files: N
  would be changed, M more can hold unsaved changes. Save tabs or narrow
  the search.` The README names the bound.
- **Disk**, with the existing reserve and messages.
- **The catalog's memory**, about 760 bytes per Tab of the profile
  (measured in stage 02; about 8 MB for 10,000 Tabs).

## Launch with many files

Since stage 03 a launch loads only the Tab it shows, but each file named
on the command line still enters the saved Tab list by itself: one catalog
change with its own sync for each (`publish_shared_tab`, called once per
file from the loop over the startup paths in `src/editor/session.rs`).
Stage 03 found a sync to take about 0.1 to 0.3 ms on its build machine,
more on a slow disk, and that these changes are most of the difference
between a launch with one file (38 ms to first text) and one with 150
files (59 ms). With 2,000 files they alone would take most of the 0.5 s of
C1.

From this stage:

- The files named at launch enter the list in one catalog change, not in
  one change per file.
- Their order in the Session is the order on the command line, as today.
- Each file is still accepted or refused by itself, with the reports of
  [stage 03](03_sleeping_tabs.md#launch-attach-and-loading). A file that
  is refused does not keep the others out.
- A path that is already a Tab of the Session is not added again, as
  today: the Tab that is there is used.
- After a crash each change is in the list whole or not at all, as
  [stage 02](02_saved_tab_list.md) has it for every change. So either all
  the files of the launch are in the list or none is.

## Idle work with 2,000 Tabs

Stage 03 brought the idle work of 150 Tabs within C4's bound
([Idle work](03_sleeping_tabs.md#idle-work)). Some work still visits every
Tab in every round of an idle Instance. With 150 Tabs it is little; C3 of
this stage has to look at it. The list is where to start, not a rule:

- `poll_opens`, through `next_open`;
- `poll_refreshes`;
- `release_clean_claims`;
- `poll_checkpoints`;
- `rest_unused` while Tabs are held by a search or a dialog: it asks
  `can_sleep` for each of them every 100 ms, and each call looks the Tab up
  in the list again;
- the search panel's poll (`poll_search`);
- `Sections::new` for the Tab strip, in the terminal loop;
- the copy of the label widths that `LabelWidths::of` hands out.

## Older versions

ede 0.4.x refuses a profile in which a Session has more than 150 ordinary
Tabs with `Session has too many ordinary tabs` and leaves the data in place
(its own audit; stage 02 keeps the catalog at rest in its format). The
README says so where it describes upgrading, and that closing or moving Tabs
in 0.5.0 until no Session has more than 150 makes the profile open in 0.4.x
again.

## Tab strip

- The arrow slots show how many Tabs are hidden on each side. They have room
  for three digits today (`‹149`, `149›`), guarded by a compile-time check
  against `TAB_LIMIT`.
- For Sessions of up to 1,000 Tabs nothing changes, cell for cell: at
  least one Tab is always shown, so at most 999 of 1,000 are hidden.
- From 1,001 Tabs each slot is one cell wider for each further digit
  (`‹1999`). As today, the width is decided once from the largest count the
  Session's Tabs can reach, not from the counts shown, so scrolling never
  adds or removes arrows. The narrowest strip that still draws arrows grows
  by the same cells (13 cells above 100 Tabs today; 15 from 1,001; 17 from
  10,001).
- The strip lays out only what it draws plus one forward pass over the
  Session's Tabs. Scrolling by wheel and arrows across 2,000 Tabs keeps the
  interaction budget of the terminal tests.

## Tabs pane: Filter

The top row gains a field after the Multi Select buttons.

```text
┌ Tabs — Enter or double-click switches ───────────────────────────────┐
│[Multi Select: Off] Filter [build_______________]      3 of 2,000 tabs│
│                                                                      │
│  Server  · 3 tabs · collapsed                                        │
│   └─ build.rs                                                        │
│                                                                      │
│ rebuild.sh                                                           │
│ build-plan.md                                                        │
│                                                                      │
│                                                                      │
│                                                                      │
│                                                                      │
│                                                                      │
│                                                                      │
│[Back]                      [Details] [Add to Group] [Ungroup] [Close]│
└ Selected: build.rs ──────────────────────────────────────────────────┘
```

This is the pane as the test `the_filter_looks_as_specified` draws it in a
window of 16 rows: 2,000 Tabs, of which three are in the collapsed group
"Server". The group's name does not match, so only `build.rs` is shown
under it. The highlight is on the first Tab row.

- **Field.** `Filter [` … `]`, at least 12 cells of text and at most 30. It
  takes the cells between the buttons and the count. The row keeps room
  for the longest count the Session can give (`2,000 of 2,000 tabs`), so
  the field does not change its width while a filter is typed; in the
  picture it has 20 cells. When the row cannot hold the buttons, a 12-cell
  field and that count, the count is dropped first (as today), then the
  field's label, then the full labels of the buttons. A field without its
  label shows a dim `Filter` while it is empty. With the three Multi
  Select buttons in a window of fewer than 46 columns, the field gets the
  cells that are left: 6 at 40 columns. The field uses the text field of
  [`src/picker/field.rs`](../../../src/picker/field.rs): caret movement,
  selection, paste, delete, at most 256 characters. A text that would be
  longer is refused and the filter stays as it was.
- **Matching.** A Tab matches when the filter's text occurs in the Tab's
  name as the pane shows it. The pane shows file names only, without a
  path hint, so the path is not matched. Case is ignored (Unicode simple
  case folding, as group names are compared). The text is taken literally;
  there are no wildcards. Leading and trailing blanks count.
- **What the list shows with a filter.** The Tabs that match, in their
  usual order and sections. The Pinned row is shown when a pinned Tab
  matches. A group's row is shown when one of its Tabs matches, and then
  only the matching Tabs under it; when the group's own name matches, all of
  its Tabs are shown. Tree lines are drawn for the rows shown. Section rows
  keep their real counts (`· 3 tabs`) and their `· collapsed` mark; a
  collapsed group shows its matching Tabs as it shows its Tabs today.
- **Count.** Without a filter `2,000 tabs` as today (with thousands
  separators from 1,000). With one, `3 of 2,000 tabs`.
- **No match.** The list shows the one dim line `No tab matches "TEXT"` and
  the pane has no action buttons, also when Tabs are checked.
- **Highlight.** When the filter changes and the highlighted row is no
  longer shown, the highlight moves to the first Tab row shown, or to the
  first row if there is none.
- **Focus and keys.** Focus order: Multi Select, Select All, Clear
  Selection, Filter, the list, Back, then the action buttons. The pane
  still opens with the list focused.
  - A printable character other than Space typed while the list has focus
    goes to the filter: focus moves to the field and the character is
    entered. Paste while the list has focus does the same.
  - In the field, Up, Down, Page Up and Page Down move the highlight in the
    list and keep focus in the field. Enter acts as it does in the list
    (switch to the highlighted Tab; with Multi Select on, check it).
  - Escape in the field clears a filter that has text; with an empty filter
    it closes the pane as today. Escape elsewhere in the pane clears a
    filter first and closes the pane when there is none. `[Back]` and a
    click outside the pane close it at once, with a filter too.
  - The Find command's key, pressed while the pane is open, focuses the
    field.
- **Multi Select.** Checks stay when the filter changes, so Tabs can be
  collected with several filters. Select All checks the Tabs shown, in
  addition to those already checked. Clear Selection clears every check.
  Checking a heading checks its whole section, the Tabs that the filter
  hides too.
  The bottom border counts all checked Tabs and says how many are hidden:
  `Selected: 7 tabs · 4 not shown`. The buttons act on every checked Tab,
  shown or not, and their labels count them (`[Close 7]`).
- **Section actions.** The buttons of a group row and of the Pinned row act
  on the whole section, as today, whatever the filter shows. Close Tabs to
  the Left and Close Tabs to the Right of a Tab's menu close the Tabs
  beside it in its section. While the filter has text, the menu of a Tab
  in the pane does not offer the two: the Tabs beside a Tab in a filtered
  list are not those of its section.
- **Height.** The pane keeps the height it had when it opened while a filter
  is typed. Nothing moves under the pointer.
- **Life.** The filter is empty each time the pane opens.
- Drawing the pane costs what its visible rows cost. Opening it with 2,000
  Tabs and each key typed into the filter stay within the pane's existing
  frame budget.

## Find and Replace across a Session

"Current session" searches every Tab of the Session; in a folder Session it
also searches the folder's files that are not open
([`src/editor/search.rs`](../../../src/editor/search.rs),
[`search/folder.rs`](../../../src/editor/search/folder.rs)). That stays.
What changes is how Tabs that are not awake are read:

| Tab | Find |
| --- | --- |
| Awake | From its document, as today. |
| Asleep | Read from its closed working files, which are found by their fixed names, without waking it. Its unsaved edits are in them. When the closed text is not given, the Tab is woken and searched from its document. |
| Asleep, without unsaved changes, and another program has changed its file on this computer | Read from the file as that of a Tab that is not loaded. The Tab goes on sleeping with the text that it has. When the file is gone or has no text that ede can open, the Tab's own text is searched. |
| Asleep, a scratch for which another window has stored a newer text | Woken, and searched once it has that text. |
| Not loaded, a named file | Read from the file on disk by the scanner that reads a folder's unopened files, without loading the Tab and without creating working files. |
| Not loaded, a scratch or a cached HTTP(S) copy | Read from its object in the recovery store the same way. |
| Not loaded, a file over 16 MiB | Loaded as a Tab, searched, and left to sleep. This is the only case in which a Find loads a Tab before the user goes to a match. |
| Not loaded, a file ede can not open (a NUL byte, or not valid UTF-8) | No text to search. Left out and left not loaded. |

The scanner is made for files nobody opened: it leaves out files over
16 MiB, files with a NUL byte and files that are not valid UTF-8, and its
walk leaves out hidden entries and `.git`. For Tabs:

- The scanner is given a not loaded Tab's file directly, so the rules about
  hidden names and `.git` never apply to a Tab. A Tab on `.env` is
  searched like any other.
- A Tab of any size is searched in full today. So when the scanner meets
  its size limit on a Tab's file, it reports that instead of a result, and
  the Tab is loaded like any Tab and searched from its document. It
  sleeps afterwards.
- A file with a NUL byte or with bytes that are not UTF-8 can not be
  opened by ede at all: in `0.4.0` its Tab is a failed Tab (`Cannot open
  binary file`) and a search passes it by. That stays. Such a Tab is not
  loaded for a search, and no error dialog appears because of one.

A search loads or wakes a Tab in five cases only: a file over 16 MiB, a
sleeping Tab whose closed text is not given, a sleeping scratch with a
newer text, Replace All in a Tab that has a match, and the match that the
user goes to. It has one such Tab at
a time. A Tab that it woke can have an older text than its file, because
nobody looked at the file while the Tab slept. So the search goes on in
the Tab, and changes it, only once the Tab has the text that its file has
by now. A file that is written to again and again never settles. After 2 s
the search takes what the Tab has. Loading or waking for a search does not count as a use of the
Tab, so the Tab is the first to sleep again. While a search has such
Tabs, up to 4 Tabs more than the 12 of stage 03 may be awake. When they
are, the search waits for the Tabs it is done with to fall asleep, for at
most 2 s, and then goes on with one Tab more. A scratch sleeps only once
its text is stored. So a search that begins to wait has the changed
scratches stored at once, and not when their checkpoint is due. It asks
once in each wait, so that a disk that fails is not asked without a
pause. After a store that failed it does not ask at all: the next store
waits for its time, the checkpoint interval.

**Where stage 03 leaves this.** A search across the Session and Replace
All load or wake every Tab they reach, once each, wait for its file, and
count the Tab as used. That is right for 150 Tabs. The table above
replaces it: with 2,000 Tabs it would load every file and create 2,000
working folders.

**What a search keeps open.** Today the result list keeps one open file
for every Tab with matches, and after a Replace All it also keeps, for
every changed Tab, the text from before the change as a live snapshot,
until the next Find. Stage 03 did not change that. Measured on `0.4.0`
with 40 Tabs: 165 open files,
205 after a Find, 445 after a Replace All, and 80 working folders. About
370 changed Tabs would use up all 4,096 descriptors, and a Tab whose
snapshot is held can not sleep (stage 03). From this stage:

- The matches of all Tabs of one search are in **one** working file. A
  Tab's part is a range of it.
- The rows of a Tab are drawn from its text when they scroll into view,
  and the list keeps no text between drawings. An awake Tab's rows come
  from its document, with at most 4 documents read for one page at a
  time. A sleeping Tab's rows come from its closed files; the Tab is not
  woken. A not loaded Tab's rows come from its file, which is read again
  after a check that it is the version the search read. When it is not,
  the Tab's results are dropped as stale, as an awake Tab's are. Drawing
  loads no Tab.
- The text from before a Replace All is still kept for every changed Tab,
  so that the list can show what was replaced, but **closed**: it is put
  to sleep as a document is (its files keep their fixed names in a folder
  of its own, as a sleeping document's do in stage 03) and opened only
  while its rows are drawn, one text at a time.
  It holds no lease on the Tab's document, so the Tab can sleep. Its
  files are removed when the list is replaced by the next Find or
  closed, as today.
- **The result list holds no snapshot of a Tab's document between
  drawings.** *(A decision made in this specification, after stage 03 was
  built; the user has not seen it.)* It is the smallest rule that lets
  2,000 Tabs sleep with what the code has. The list already takes a
  snapshot of a Tab only for the page it draws, and compares the Tab's
  revision with the one the matches were found in; when they differ, the
  existing "Results changed" handling applies. That stays. A snapshot
  taken for a page is dropped when the page is drawn, and none is held
  while the list is only open. So after a Find, and after a Replace All,
  every Tab that is not on screen can sleep, whatever the list shows.

- Results, counts and messages do not say whether a Tab was awake. A match
  in a not loaded Tab is listed under the Tab. Choosing it switches to the
  Tab and loads it first; the match is selected when the text is there, a
  few milliseconds later, as for a file that is not open in `0.4.0`. If
  the file changed between the scan and the load, the existing "Results
  changed" handling applies.
- A not loaded Tab's file that cannot be read is reported in the Summary as
  an unreadable unopened file is today, and the search goes on. A sleeping
  Tab whose closed files cannot be read is passed by with `Skipped:` and
  the reason, and the search goes on too. A sleeping Tab whose closed
  text the storage thread does not give does not end the search either:
  the Tab is woken instead, and when that fails it is skipped with the
  reason.
- **Replace All** first looks which Tabs have a match, as a Find does,
  without loading or changing anything. Then it loads or wakes those Tabs
  one at a time, replaces with one undo step per Tab as today, and lets
  the Tab sleep with its unsaved edits. Unopened files of a folder Session
  become Tabs without a count of free Tabs, all together in one change of
  the Tab list; the step `Opening N files for Replace All` is gone. A Tab
  that cannot be woken or loaded when its turn comes is skipped with the
  reason. The confirmation, the per-file outcomes and
  the Summary are otherwise unchanged.
- **What the search could not read stays as it is.** Nobody was told of the
  matches in such a Tab. When its text can be read by the time of the
  Replace All and has a match, the Tab is skipped with `Skipped: the search
  could not read it; press Find again`, whether it rests, has to be loaded
  for that or is awake by then. This holds for every Replace All until a
  Find, Previous or Next has read the Tab, or the results are gone from the
  screen because the user looks for something else, changes an option or
  closes the pane. A Find, Previous or Next that is canceled before it comes
  to the Tab does not end it.
  It also holds when the count before the confirmation could not read the Tab.
- **The user confirms a number** in a folder Session, so what was not
  counted is not replaced. A Tab that Replace All can change and that came
  after the count, because it was opened or was moved here from another
  window, refuses the Replace All with `Results changed; press Replace All
  again`. So does a Tab that could not be changed during the count and can
  be now. A file that was counted as not open and is in a Tab by then is
  replaced there. When that Tab cannot be changed, because its file did not
  open or it is a followed one, the Summary says `NAME was not changed:` and
  the reason. It says so as well of a file that another program has moved
  over the one of that Tab: the Tab is replaced once.
- Nothing shows that the file of a Tab at rest has changed since the Find
  looked at it. So Replace All compares. When a Find ends, the M matches that it found are kept for
  each Tab that is asleep or not loaded then and that it searched whole.
  When a Replace All of the same search (same query and scope) starts,
  the counts of the Tabs that went to sleep since the Find are added. A
  Tab's count is kept until the Tab is replaced or a new search starts
  (a Find, or another query or scope). Drawing the Tab's rows does not
  end it, and neither does a Replace All that is canceled or refused.
  The Tab is replaced like the others: unsaved, one undo step. When N
  matches were replaced and N is not M, the Summary says `NAME changed
  since the search: replaced N of M matches`. After a count that the user
  has confirmed, this holds for the Tabs that are awake as well. A file that
  is not open has this notice since `0.4.0`.
- In the refusal for too many unsaved Tabs ([above](#the-limit-goes)), N
  counts only the Tabs and files that would be changed and have no unsaved
  changes yet, also those of Tabs that came after the count. ede refuses
  before it opens a file. When more of them have a match by then than were
  counted, it finds that out only afterwards: then there are new Tabs, and
  no text is changed.
- Numbers of Tabs in buttons and messages have thousands separators.
- Cancel stops after the Tab in progress. What was replaced stays replaced
  and is reported, as today.
- The 100,000-file limit of a folder search stays.

## README

- "A session holds up to 150 tabs…" becomes: no fixed limit; Tabs that are
  not in use are kept on disk and reopened when shown; only a few Tabs use
  open files at a time.
- The Replace All paragraph loses "If the files would not fit in the
  session's 150 tabs, nothing is changed." It gains the bound of 4,096
  Tabs with unsaved changes per running ede, and that Replace All changes
  nothing when it would go past it.
- The Tabs pane section describes the filter and its keys.
- The upgrade paragraph gains the 0.4.x refusal above.
- The benchmark description is brought up to date.

## Acceptance and checks

Release build on Linux with `ulimit -Sn 256` unless a check says otherwise.
"2,000 Tabs" is one Session of 2,000 named `.rs` files of 1 to 20 KiB, eight
of them pinned and two hundred in ten groups. The tests and the benchmark
build Sessions of their own; the [Validation record](#validation-record)
says which.

| Check | Criterion |
| --- | --- |
| C1 | `ede` with 2,000 file arguments starts: text of the shown Tab within 0.5 s; under 100 open descriptors then and after 60 s idle; one working folder. The 2,000 files enter the saved Tab list in fewer than ten catalog changes ([Launch with many files](#launch-with-many-files)); their order is that of the command line; a missing file among them is reported and the others are Tabs; a path named twice, or already in the Session, is one Tab. A SIGKILL during the launch leaves a list that holds all files of each change or none. |
| C2 | Relaunch with the 2,000 Tabs restored: the same three numbers hold. Order, pins, groups, the active Tab and its caret are as before Quit. A Tab that was asleep at Quit and a Tab that was never loaded in that run come back with the caret, selection and scroll position they had when last shown. |
| C3 | Idle CPU over 60 s with 2,000 Tabs is within 1.5 times that with 10 Tabs. With five Sessions of 2,000 Tabs visited in turn, within 2 times. |
| C4 | Visiting 200 of the 2,000 Tabs in turn (Next Tab), typing a character in every tenth: each switch shows the Tab's text; never more than 100 open descriptors (sampled after every switch, on Linux); at the end Quit asks about each of the 20 edited Tabs, the test answers Save each time, and every file has its edit and no other file changed. The time of a switch is measured by the benchmark with 2,000 Tabs, not by this test. |
| C5 | Opening a 2,001st, then Tabs up to 2,200: no refusal. No source, test or README text names a Tab limit, and `git grep TAB_LIMIT -- src tests benches README.md` finds nothing. Close Session on a Session of 5,000 Tabs works, and so does its Move All with 5,000 scratches. `reap_streams` ends when a peer's change keeps answering `NotFound` for the same Tab (a test double). |
| C6 | With `tab_bytes` set to 2 MiB in the test's limits, opening Tabs until the allowance is used up reports `Storage resource limit: memory for open tabs` on the Tab that does not fit; the others work; closing Tabs frees room. |
| C7 | Move: 1,500 checked Tabs move to another Session in one action and back. Close Session with Move All moves 2,000 Tabs. Both keep order, pins and groups as the 0.4.0 rules say. |
| C8 | The catalog audit accepts a Session with 2,000 ordinary Tabs. After a clean quit the at-rest catalog is refused by a frozen copy of 0.4.0's audit with `Session has too many ordinary tabs`; with 150 it is accepted. Stage 02's frozen 0.4.0 code (`registry/ede_0_4.rs`, its C12) has the reader and the start but not the audit, so this stage adds 0.4.0's check of the count there. |
| C9 | Strip: with 2,000 Tabs the arrows show four-digit counts without clipping at 80 and at 15 columns of strip; with 999 Tabs the layout equals 0.4.0's cell for cell (the existing strip tests, extended). Wheel and arrow scrolling from end to end stay in budget. |
| C10 | Filter: each rule of the section is a unit test on the pane's state (`src/app/tabs.rs`) and the drawn rows (`src/ui/tabs.rs`): matching ignoring case, group-name match, section rows, counts, no match, highlight move, focus order, type-to-filter from the list, keys in the field, Escape, Multi Select with hidden checks, Select All on shown Tabs, section actions, fixed height, empty on reopen. |
| C11 | A terminal test with 2,000 Tabs: open the pane, type a name, Enter switches to that Tab. Opening the pane and each key stay within the pane's frame budget. |
| C12 | Find across the Session with 2,000 Tabs, 12 awake, 50 asleep with unsaved edits and the rest not loaded, where 30 Tabs have matches: every match is found, including those in unsaved edits of sleeping Tabs; with 300 Tabs of the same kinds the result equals that of the same search with every Tab awake (limits with `awake_tabs` 400), and with 2,000 Tabs the matches are compared with the known texts, since 2,000 awake Tabs do not fit the Tab allowance; `work` gains no folder for a not loaded Tab that the scanner can read; never more than 100 open descriptors. Among the not loaded Tabs are a file of 17 MiB, a file named `.env` and a file inside a `.git` folder, each with matches: each gives the same matches as in 0.4.0, where every Tab is loaded. A file with a NUL byte and a file that is not valid UTF-8 give no result, as their failed Tabs give none in 0.4.0; they are not loaded and no dialog opens. With the result list scrolled from its first to its last row, the rows of every Tab are right and the descriptor bound holds throughout. |
| C13 | Replace All across the same Session: the 30 Tabs are changed with one undo step each and are unsaved; no other Tab is loaded; cancelling after the first few leaves the rest untouched and reports what was done. In a folder Session, Replace All over 400 unopened files with 100 Tabs open creates 400 Tabs with no refusal. The three special Tabs of C12 that have matches are replaced like the others. After the Replace All over 400 files, with the result list still open: under 100 open descriptors; every changed Tab that is not on screen can sleep and does; scrolling the list shows the replaced text of the first and of the last changed Tab. With room for 8 more Tabs with unsaved changes (the test fills the rest of the 4,096), a Replace All that would change 10 more Tabs changes nothing, opens no file and gives the message above; one that would change 6 goes through. |
| C14 | The legacy migration fixture with more than 150 entries migrates all of them as ordinary Tabs. |
| C15 | The numbers of this stage are recorded: first text, last descriptor count, idle CPU, switch time, pane open time, filter key time, memory in use, for 150, 2,000 and 10,000 Tabs, beside 0.4.0's for 150. [Stage 02's C7](02_saved_tab_list.md#acceptance-and-checks) is repeated with five Sessions of 2,000 Tabs: stage 02 could only measure with Sessions of at most 150 Tabs. Its test `changes_cost_the_same_with_many_tabs` spreads the Tabs by `TAB_LIMIT` and is changed to build five Sessions of 2,000; over 1,000 changes no full load happens, the median time of one change in a release build stays under 20 ms on the Linux CI runner, and the number is recorded beside stage 02's (0.36 ms with 10,000 Tabs in 67 Sessions) and 0.4.0's 570 ms. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. The full-session benchmark runs at 150 Tabs with its cap unchanged, and a new one at 2,000 Tabs under the same 256 MiB cap; both have eight pinned Tabs and a hundred Tabs in ten groups of ten. Tests that asserted a limit are rewritten to assert its absence. |

Mutation checks:

- With the stage 03 rule that puts Tabs to sleep disabled, C4's descriptor
  bound fails.
- With not loaded Tabs loaded for Find instead of read from disk, C12's
  working folder count fails.
- With a not loaded Tab over 16 MiB skipped instead of loaded, C12's
  17 MiB Tab fails.
- With the text from before a Replace All kept as a live snapshot, C13's
  descriptor bound fails and its changed Tabs stay awake.
- With Replace All's count of unsaved Tabs removed, C13's last case fails
  part way instead of before any change.
- With hidden checked Tabs dropped from the pane's actions, C10's Multi
  Select case fails.

Live checks pending for [stage 12](12_final_checks.md): 2,000 Tabs in macOS
Terminal and in a Linux terminal emulator, the filter with an input method,
strip scrolling with four-digit counts.

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The user
has not seen them.**

One approved rule of the [overview](overview.md#approved-rules) reads
differently from what is built, and is left as it stands for the user to
decide: "Find and Replace across a Session wake Tabs a few at a time." A
Find reads the closed files of a sleeping Tab and wakes it only when its
closed text is not given. Replace All wakes or loads one Tab at a time.
What the rule is for holds: few files are open however many Tabs are
searched. No other approved rule is touched.

### The limit and the launch

- **The Tab allowance is 96 MiB.** The first text had 48 MiB, left the
  choice open and recommended 96 MiB. Five Sessions of 2,000 Tabs and the
  10,000 Tabs of C15 do not fit 48 MiB.
- **One catalog change for a launch.** The first text allowed "one, or a
  few of a fixed size". All files named at launch enter the list in one
  change.

### Tab strip

- **Four digits from 1,001 Tabs.** The first text widened the slots from
  1,000 Tabs. At least one Tab is always shown, so at most 999 of 1,000
  are hidden and three digits are enough. The narrowest strips with arrows
  are 15 cells from 1,001 and 17 from 10,001.

### Tabs pane

- **No path hint is matched.** The first text matched "the path hint that
  tells equal names apart". The pane shows file names only, so the filter
  matches the name shown. C10 no longer lists path hints.
- **The picture.** The first picture named the group "Build" and showed
  one of its three Tabs for the filter `build`. By the rule beside it the
  group's name matches, and all three would be shown. The picture is now
  the one a test draws, with a group named "Server".
- **The field's width.** The first text dropped the count, then the label.
  The row keeps room for the longest count, so that typing never moves the
  field. After the count and the label, the full button labels go. Below
  46 columns with three buttons the field has fewer than 12 cells. A field
  without its label shows a dim `Filter` while it is empty, so that it
  still says what it is.
- **More than 256 characters** are refused; the first text gave the bound
  and not what happens.
- **A heading's check** covers its whole section, hidden Tabs too. The
  first text said this only of a heading's buttons.
- **No match, no buttons**, also with Tabs checked. The first text did not
  say what checked Tabs do there.
- **Close Tabs to the Left and to the Right** close the Tabs beside a Tab
  in its section, and are not offered while the filter has text. The
  first text did not name them. The build that was reviewed offered them
  with a filter too, and they closed the Tabs that the filter hid. The
  review found it.
- **`[Back]` and a click outside** close the pane at once. Only Escape
  clears the filter first. The first text spoke of Escape only.

### Find and Replace

- **A sleeping Tab is not woken for a Find.** The first table said "Woken,
  read, and left to sleep again". Its closed files have fixed names since
  stage 03 and hold the unsaved edits, so they are read where they lie.
  This costs no wake and no working memory, and a Find over 2,000 Tabs
  that are not loaded takes 0.04 s.
- **One Tab at a time.** The first text let a search have 4 Tabs in
  progress. Only a file over 16 MiB, a sleeping Tab whose text is not
  given, Replace All and the match to go to load or wake a Tab, one at a
  time and not counted as a use. Up to 4 Tabs more than the 12 may be awake
  meanwhile. The search waits at most 2 s for them to sleep and then goes
  on, because a scratch sleeps only once its text is stored, and that can
  fail again and again.
- **Rows of a not loaded Tab are read again.** The first text kept the
  text of their lines in the list. The list keeps no text. The file is
  read again when its rows are drawn, after a check that it is the same
  version; when it is not, the results are dropped as stale.
- **Rows of a sleeping Tab** are drawn from its closed files. The first
  text woke the Tab for them.
- **A replaced text is opened one at a time** while its rows are drawn,
  not "at most 4 at a time". A replaced text whose files have no names
  stays open, as a document without names stays awake in stage 03.
- **Replace All looks first.** The first text loaded or woke each Tab with
  a match "a few at a time (at most 4 in progress)". It now finds the Tabs
  with a match without loading or changing anything, counts them against
  the bound of 4,096, and then changes them one at a time.
- **Unopened files become Tabs in one change** of the Tab list. The step
  `Opening N files for Replace All` is gone with the count of free Tabs.
- **The refusal's N** counts only Tabs and files that have no unsaved
  changes yet. The first text said "the Tabs it would change". And it counts
  only those whose text the replacement changes: a match that has the text of
  the replacement already stays, is counted as processed, and its Tab takes no
  place among those with unsaved changes. In the first build such files that
  were not open counted, and such a Tab took a place
  ([stage 12](12_final_checks.md#from-the-review-of-the-pull-request-into-main)).
- **Skipped Tabs.** A sleeping Tab whose text cannot be read is skipped
  with the reason. In a Replace All, a Tab that cannot be woken or loaded
  at its turn is skipped with the reason, and a Tab that the search had left
  out and that has a match now is skipped with `Skipped: the search could not
  read it; press Find again`. The first text named only the unreadable file
  of a not loaded Tab. Until stage 12 only a resting Tab was skipped like
  this, and only by the first Replace All after the Find
  ([stage 12](12_final_checks.md#from-the-review-of-the-pull-request-into-main)).
  The words were `changed since the search` then. Such a Tab need not have
  changed, and the words did not say what to do.
- **A Tab that comes after the count** was replaced without a word until stage
  12, also when another window had moved it here. The user had confirmed a
  number that did not hold its matches. A file that was counted and then
  came in a Tab, and a Tab on screen whose file changed after the count, had
  no notice of another number of matches.
- **Changed scratches are stored at once** when a search begins to wait
  for room, once in each wait. In the build that was reviewed they were
  stored when their checkpoint was due. The review found that a Replace
  All over sleeping scratches was slow for that reason and went past the
  12 and 4 awake Tabs. The 2 s stay: a disk that fails would else stop
  the search. The descriptor headroom of stage 03 is the last bound.
  A store that failed is not asked for again by a search; it waits for
  its time, the checkpoint interval. In the corrected build a waiting
  search could have it tried again at once, once for each Tab. The
  second look found it.
- **A Tab whose file changed since the search is named.** The first text
  had no notice for a Tab. The build that was reviewed replaced in a not
  loaded Tab whose file had changed since the Find and did not say so.
  The review found it. Such a Tab is still replaced, and the Summary says
  `NAME changed since the search: replaced N of M matches`, as for a file
  that is not open. The corrected build took the counts of the Tabs at
  rest when the Replace All started. Then the notice was missing when
  the rows of the changed file had been drawn before, and after a
  Replace All that was canceled or refused. The second look found it.
  The counts are now taken when the Find ends, with more added when a
  Replace All starts, and kept until the Tab is replaced or a new search
  starts.
- **A sleeping Tab whose closed text is not given** is woken instead, and
  skipped with the reason when that fails. In the build that was reviewed
  it ended the search. The review found it.
- **Going to a match** in a not loaded Tab switches and loads first. The
  match is selected a few milliseconds later.
- **Timers.** While a result list is open, its results are compared with
  the resting Tabs every 250 ms; this is the idle work of an open list.
  While a search runs, the editor looks for its answer every 1 ms, not
  every 5. While a file is opening, the storage thread looks every 1 ms,
  not every 10.
- **Failures to open** that are shown one at a time: at most 150 wait, as
  before (`OPEN_ERROR_LIMIT`).
- **Thousands separators** in the numbers of Tabs in buttons and messages.

### Checks

- **C4** samples the descriptors after every switch, not every 10 ms, and
  answers Quit's question with Save for each of the 20 edited Tabs. It
  does not time the switches; the benchmark does.
- **C12** compares with every Tab awake in a Session of 300 Tabs. 2,000
  awake Tabs need about 188 MiB of the Tab allowance of 96 MiB. The test
  with 2,000 Tabs compares with the known texts.
- **C13**'s last case fills the 4,096 places up to 8 and tries 10 and 6
  Tabs, in place of 4,090 Tabs with unsaved changes.
- **The benchmark with 2,000 Tabs** has eight pinned Tabs and ten groups
  of ten, as the one with 150 has, not two hundred Tabs in ten groups.
- **The memory caps** (peak RSS), the storage benchmark and the refresh
  benchmark run in CI only.

### From the full review

[Stage 12](12_final_checks.md#from-the-full-review): `ede *` in a folder that begins with
pictures. When a named file can not be opened, the next one comes on screen, and ede waits
a moment for its text. It did so while it was still busy with the first, and so on, one
inside the other. From the 15th on every later file was marked `!`, those with text, too,
and at about 600 the stack was full. Now only the first of them is waited for like that,
and the next ones arrive like any other file.

Also there: Find and Replace All used the old text of a sleeping Tab when another program
had changed its file, a `git pull` for example. With 20 files that were all looked at once,
8 of them sleep, and a word that the files had by now was found in 12. Replace All changed
the old texts, which then were conflicts at Save All. Nothing was written over the new
ones. In `0.4.0` every Tab was awake and took over its file. Now a Find compares a sleeping
Tab that has no unsaved changes with its file and reads the file itself when it is another
version, as for a Tab that is not loaded. Replace All wakes the Tab and waits until it has
its new text, so that Undo leads back through both. That costs 4 ms for each such Tab more
than before (200 Tabs in a debug build: 3.4 s, 2.6 s without changed files). A look at the
file from before the Tab went to sleep does not count for that, also when its result comes
after the Tab has woken. Where a Replace All counts first, because the matches have to be
found anew, it counts in the newer text, too: a Tab whose new text is on the way is waited
for.

It is so for files on this computer only. To look at the files of a server takes a question
to the server for each of them, and the README says for those Tabs that ede looks at their
files when they are shown. So they are searched in the text that they had last.

## Validation record

Status: implemented on `stage/no_tab_limit` at `0.5.0-dev.4`, based on
`e51d822` of `feat/ssh-and-unlimited-tabs`. This text was compared with
the code at `b3b4a07`, what the review changed with the code at
`caa62fb`, and what the second look changed with the code at `71e7732`.

A separate review read the stage at `b3b4a07`. It found no way to lose
unsaved text, and:

- Replace All changed a not loaded Tab whose file had changed since the
  Find and did not say so;
- two guards against rows of a text that is gone had no test;
- Replace All over sleeping scratches was slow and went past 12 and 4
  awake Tabs;
- Close Tabs to the Left and to the Right in the Tabs pane closed the
  Tabs that a filter hid too;
- a sleeping Tab whose closed text the storage thread did not give ended
  the search;
- the idle work of an open result list was to be measured.

The first five are corrected (`caa62fb`), with the tests named below,
and [Implementation notes and
amendments](#implementation-notes-and-amendments) says what changed. The
fifth was corrected by reading only: nothing from outside brings the
case about, so it has no test. For the sixth, idle CPU with a result
list open was measured: 1.0% with 200 Tabs, and about 2% with 2,000 Tabs
against 1.5% without the list. That was an earlier build with the same
check every 250 ms. Nothing was changed for it.

The four new tests stand for five fixes and guards. Each of the five was
taken out in turn, and each time its test failed.

A second look, by a reviewer new to the stage, read the corrections at
`caa62fb`. It found no way to lose unsaved text or to put it into a
wrong Tab. It tried that with probes: another Instance stores a newer
text of a scratch during a Replace All (in four orders), types in the
scratch without storing, or moves or closes Tabs of the Session during
it (72 runs at different times). Each time either the other Instance
wins and its Tabs stay as they are, or it is refused with `Another
window has work in this tab`. It did not look at a store whose outcome
is unknown, or at macOS. Its remarks:

- the notice `NAME changed since the search` was missing when the rows
  of the changed file had been drawn, because its outcome was stale by
  then, and after a Replace All that was canceled or refused;
- after a failed store of a scratch, a waiting search could have it
  tried again at once, once for each Tab;
- when another Instance closes or moves a Tab of the Session during a
  Replace All, the run ends with the message `Enter search text or
  press Find` and without a Summary of what was replaced.

The first two are corrected (`71e7732`). The counts of the Tabs at rest
are kept from the end of the Find until the Tab is replaced or a new
search starts, and a store that failed waits for its time. The tests
are `a_changed_file_is_named_after_a_look_or_a_cancel` and the end of
`a_failing_checkpoint_lets_the_others_go_on`. The third is not changed:
it was so in `0.4.0` and in stage 03, and it is left for a later stage.
The README now says that Close Tabs to the Left and to the Right are
not in a Tab's menu while a filter is set.

The checks ran on Linux with 4 cores, files on `/dev/shm` and `ulimit -Sn
256`, with a release build of `0.5.0-dev.4`. `0.4.0` was measured the same
way beside it.

### Measured

| | 0.4.0, 10 Tabs | 0.4.0, 150 | 10 | 150 | 2,000 | 10,000 |
| --- | --- | --- | --- | --- | --- | --- |
| First text, ms | 36 | 71 | 25 | 23 | 63 | 204 |
| Open descriptors after the start | 47 | 609 | 12 | 14 | 16 | 18 |
| Idle CPU over 20 s, % | 1.10 | 3.24 | 1.00 | 1.05 | 1.25 | 2.00 |
| Memory in use (RSS), MB | 9 | 11 | 9 | 10 | 23 | 82 |
| Quit, ms | 44 | 401 | 21 | 22 | 27 | 54 |
| Key to screen, ms | - | 18 | - | 18 | 18 | 18 |
| Pane open and close, ms | - | - | - | 16 | 21 | 22 |
| Key in the filter, ms | - | - | - | 1.2 | 1.7 | 4.4 |
| Strip wheel, ms | - | - | - | 0.7 | 0.9 | 1.8 |

- **C2.** 2,000 Tabs restored after Quit: text 47 ms after the Session is
  chosen; 13 open descriptors then and after 60 s idle (1.31% CPU); the
  caret is kept.
- **C3.** Idle CPU with 2,000 Tabs is 1.25 times that with 10. With five
  Sessions of 2,000 Tabs: 1.59% against 1.17% with one, 1.36 times, with
  32 open descriptors and 67 MB.
- **C15, a catalog change** (`changes_cost_the_same_with_many_tabs`):
  0.11 ms with 150 Tabs, 0.17 ms with 2,000, 0.65 ms with five Sessions of
  2,000, and no full load. Stage 02 had 0.36 ms with 10,000 Tabs in 67
  Sessions, and `0.4.0` 570 ms.
- **The full-session benchmark with 2,000 Tabs** has the medians of the
  one with 150: switch 15.7 ms, type 15.8 ms, strip 17.7 ms, open the pane
  77 ms, pin 18 ms, Multi Select 18 ms, attach a second window 41 and
  56 ms.
- **Replace All in the real program.** 13 ms a file: 200 files in 2.6 s,
  1,000 in 13.6 s, 2,000 in 30.7 s, with at most 83 open descriptors.
  `0.4.0` took 29 ms a file for files that are not open and 15 ms for open
  Tabs. A Find over 2,000 files that are not loaded takes 0.04 s.
- **The 1 GiB search benchmarks** (ordinary, dense, long) pass locally.

### Tests for each check

"search" is
[`src/editor/search/many_tests.rs`](../../../src/editor/search/many_tests.rs),
"pane" is [`src/app/tabs/list.rs`](../../../src/app/tabs/list.rs), "drawn"
is [`src/ui/tabs.rs`](../../../src/ui/tabs.rs), "shared" is
[`src/editor/shared/many_tests.rs`](../../../src/editor/shared/many_tests.rs),
"rest" is `src/editor/session/rest/tests.rs`, "terminal" is
`tests/terminal.rs`.

| Check | Tests and measurements |
| --- | --- |
| C1 | `the_files_of_a_launch_are_added_together` (rest): one catalog change, the order of the command line, a missing file reported and the others Tabs, a path named twice or already in the Session one Tab. `several_files_are_added_in_one_change` (`src/recovery/catalog/registry/tabs.rs`). `thousands_of_file_arguments_are_accepted` and `dash_prefixed_paths_need_a_separator` (`tests/cli.rs`). First text and descriptors with 2,000 files are measured, above: 63 ms and 16. No test kills the Instance during a launch; a live check did, under Other checks. That a change is in the list whole or not at all is stage 02's. No count of descriptors after 60 s idle is recorded for a launch with file arguments; C2 has it for the restored Session. |
| C2 | Measured, above. `a_large_session_survives_quit_and_relaunch` (terminal) checks order, caret and scratches with 150 Tabs. Positions of Tabs that slept or were never loaded are stage 03's `positions_of_sleeping_tabs_are_kept`. No test with 2,000 Tabs was found for pins and groups after a relaunch. |
| C3 | Measured, above. There is no test. The table's idle CPU is over 20 s, C2's over 60 s. |
| C4 | `edits_stay_on_a_visit_to_hundreds_of_tabs` (terminal). The time of a switch is the benchmark's. |
| C5 | `any_number_of_tabs_and_exact_native_spelling` (`src/editor/session.rs`, 400 Tabs). `two_windows_add_tabs_to_a_session_that_has_many` (terminal, past 160). `create_opens_a_file_beside_many_tabs` (`src/editor/shared/entries.rs`). `replace_all_opens_files_beside_many_tabs` (`src/editor/search.rs`). `a_session_with_thousands_of_tabs_is_closed` (shared): Close Session with 5,000 Tabs, and Move All with 5,000 scratches. `retiring_streams_ends_when_one_is_never_found` (`src/recovery/profile.rs`). `git grep TAB_LIMIT -- src tests benches README.md` finds nothing. No test opens a 2,001st Tab and goes on to 2,200; a live check did, under Other checks. |
| C6 | `tabs_are_refused_when_their_memory_is_used_up` (rest). |
| C7 | `many_tabs_are_moved_and_moved_back` (shared, 1,500 Tabs). `a_session_with_thousands_of_tabs_is_closed` (shared, Move All with 5,000 scratches). |
| C8 | `audit_accepts_a_session_with_thousands_of_tabs` (`src/recovery/catalog/tests.rs`), `a_large_session_with_pins_and_groups_is_accepted` (`src/recovery/catalog/audit.rs`), `ede_0_4_refuses_a_session_with_too_many_tabs` (`src/recovery/catalog/registry/store_tests.rs`). The real `0.4.0` binary, under Other checks. |
| C9 | `arrows_have_room_for_thousands` (`src/ui/strip.rs`): 150 and 999 Tabs draw alike; slots and narrowest strips for 999, 2,000 and 10,002 Tabs. Scrolling by wheel is measured, above; the benchmark measures the strip. |
| C10 | Pane: `the_filter_finds_names_and_groups`, `the_highlight_stays_on_a_row_that_is_shown`, `typing_in_the_list_starts_the_filter` (also empty on reopen), `keys_in_the_filter`, `the_filter_has_a_longest_text`, `escape_empties_the_filter_first`, `tabs_are_checked_with_several_filters`, `a_heading_acts_on_its_whole_section`, `no_match_has_no_actions`, `the_list_is_kept_until_something_changes`. `a_filtered_list_has_no_tabs_beside_one` (`src/app/tab_menu.rs`): a Tab's menu in a filtered list offers neither Close Tabs to the Left nor to the Right. Drawn: `the_filter_looks_as_specified` (the picture, section rows, counts, no match), `a_filter_hides_rows_and_keeps_the_size`, `the_filter_takes_the_room_beside_the_buttons`, `buttons_have_role_colors_and_a_focus_order`. |
| C11 | `a_typed_name_finds_one_of_thousands_of_tabs` (terminal). The times are measured, above. |
| C12 | `a_search_goes_through_thousands_of_tabs` (search): 2,000 Tabs, 12 awake, 50 asleep with unsaved edits, 30 with matches, the 17 MiB file, `.env`, `.git/config`, a file with a NUL byte and one that is not UTF-8; one working folder more, for the large file; every page of the list read; under 100 open files. `a_search_reads_tabs_that_rest_as_they_are` (search): 300 Tabs against the same 300 awake, and the working folders counted. `rows_of_a_file_that_changed_are_dropped` (search): the rows of a not loaded Tab whose file has another text go, when they are drawn from the file and when the Tab is loaded. Files that another program changed while their Tabs slept: `a_search_takes_the_text_that_a_file_has_by_now`, `a_match_in_a_newer_text_is_gone_to`, `results_in_a_newer_text_follow_the_tab`, `a_file_without_a_text_leaves_a_sleeping_tab_its_own`, `a_large_newer_text_is_searched_in_its_tab`, `a_scratch_of_another_window_is_searched_as_it_is_by_now`, `a_plan_counts_in_the_text_that_a_file_has_by_now`, `a_look_from_before_the_sleep_ends_no_waiting` (refresh). |
| C13 | All search. `replace_all_changes_only_tabs_with_a_match`: 30 Tabs, one undo step each, no other Tab loaded, at most 12 awake with the list open, under 100 open files. `a_canceled_replace_all_leaves_the_other_tabs` (600 Tabs). `replace_all_opens_hundreds_of_files`: 400 unopened files beside 100 Tabs. `replace_all_counts_the_tabs_that_it_changes`. `replace_all_names_the_tabs_whose_files_changed` (300 Tabs): the notice for not loaded Tabs whose files got more matches after the Find, none where the number is the same, and `Skipped: the search could not read it; press Find again` for a file that could not be opened at the Find. `a_changed_file_is_named_after_a_look_or_a_cancel` (300 Tabs): the notice also when the rows of the changed file were drawn before the Replace All, and after a Replace All that was canceled before or after its first changes. `replace_all_goes_through_many_scratches`: 60 sleeping scratches with a checkpoint interval of an hour, all changed, at most 16 Tabs awake. What was not counted ([`src/editor/search/many_tests.rs`](../../../src/editor/search/many_tests.rs)): `replace_all_leaves_what_was_not_counted`, `replace_all_leaves_out_what_was_not_read_until_the_next_find` (after a Replace All with nothing to replace, without room, or canceled), `replace_all_leaves_a_tab_that_opens_after_the_search`, `replace_all_looks_at_a_tab_that_was_not_read`. What came after the count: `a_tab_that_comes_after_the_count_is_not_replaced` (opened here, and moved here by another window), `a_counted_file_that_comes_in_a_tab_is_replaced_there`, `a_counted_file_that_was_moved_over_another_is_replaced_once`, `an_open_tab_that_changed_after_the_count_is_named`. The end of `a_failing_checkpoint_lets_the_others_go_on` (`src/editor/shared/checkpoint.rs`): after a store that failed, a waiting search does not bring the next one forward. The replaced text: `a_replaced_text_is_kept_closed`, `a_replaced_text_closes_when_nobody_reads_it`, `a_replaced_text_without_names_stays_open`, `a_closed_text_that_has_moved_is_reported` (`src/document/closed.rs`). `a_replace_all_changes_the_text_that_a_file_has_by_now`, `a_replace_all_does_not_wait_for_a_file_that_never_settles`. |
| C14 | `migration_keeps_every_tab_and_missing_objects_in_the_owning_session` (`src/recovery/catalog/tests.rs`, 160 entries). |
| C15 | The table and `changes_cost_the_same_with_many_tabs` (`src/recovery/catalog/registry/store_tests.rs`; ignored in ordinary runs, a measurement for a release build), above. The time of a switch is the benchmark's. |

### Other checks

`0.4.0` beside this build, tried with the real `0.4.0` binary:

- `0.4.0` refuses the profile while the new ede runs: `Unsupported
  recovery catalog; existing data retained`.
- The new ede refuses while `0.4.0` runs: `Quit the older ede that is
  using this profile, then start ede again`.
- After a clean quit `0.4.0` opens the profile again with up to 150 Tabs
  in a Session. With 200 it says `Session has too many ordinary tabs` and
  leaves the catalog as it is, byte for byte.

Live checks with a release build, made after the review. Their scripts
are not kept in the repository:

- **C1.** ede was killed with SIGKILL 2 to 80 ms after a launch with
  2,000 files, 40 times. The Session had all 2,000 Tabs 25 times and no
  Tab 15 times; in 3 of the 15 there was no Session yet. It never had a
  part of them.
- **C5.** From 2,000 Tabs, and from 10,000, 200 more were opened with New
  Scratch, one every 10 to 30 ms, and 400 more with text typed into
  each. None was refused and 54 files were open throughout. After the
  200 beside 2,000 the pane said `2,200 tabs`.

The six mutation checks listed under [Acceptance and
checks](#acceptance-and-checks) were made, each in turn. All six were
caught:

1. Sleeping disabled: `edits_stay_on_a_visit_to_hundreds_of_tabs` fails
   with 100 open descriptors at Tab 22.
2. Not loaded Tabs loaded for Find:
   `a_search_reads_tabs_that_rest_as_they_are` fails with 299 working
   folders instead of 64.
3. A Tab over 16 MiB skipped: four tests of search fail.
4. The replaced text kept as a live snapshot:
   `replace_all_changes_only_tabs_with_a_match` fails with 239 open files.
5. The count of unsaved Tabs removed:
   `replace_all_counts_the_tabs_that_it_changes` fails.
6. Hidden checked Tabs dropped: `tabs_are_checked_with_several_filters`
   fails.

### Regression

On Linux, with `ulimit -Sn 256`: 1,483 unit tests pass (6 more are
ignored) and 215 terminal tests (18 more are ignored; of those the 7 tmux
tests were run too). So do the 6 X11 tests of `desktop_clipboard` and all
other test programs. Clippy passes, also for `aarch64-apple-darwin`, where
it only checks types. These counts are of `b3b4a07`. The corrections
after the review add four unit tests and those after the second look
one more; no count of a run with them is recorded here.

### Not run

- macOS itself; CI runs it on the pull request.
- The memory caps (peak RSS), the storage benchmark and the refresh
  benchmark; they run in CI only.
- The live checks in terminals that are pending for
  [stage 12](12_final_checks.md).
