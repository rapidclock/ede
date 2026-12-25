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

- **The Tab allowance** (`StorageLimits::tab_bytes`, 48 MiB). A Tab that is
  asleep or not loaded is charged 5 KiB plus six times its path's length
  ([stage 03](03_sleeping_tabs.md#launch-attach-and-loading), which
  measured it), and a Tab in use 96 KiB. With paths of 80 bytes the default
  admits close to 9,000 resting Tabs over all Sessions an Instance has
  visited (8,777 beside 12 Tabs in use). Past that, opening a Tab or
  attaching a Session is refused with the existing `Storage resource
  limit: memory for open tabs`, and nothing else changes.

  **Open for this stage.** One Session of 2,000 Tabs needs about 11 MiB
  and fits. Five Sessions of 2,000 visited by one Instance (C3) and the
  10,000 Tabs of C15 need about 53 MiB with paths of 80 bytes, and more
  than 48 MiB even with no path at all, so they do not fit the default.
  Before C3 and C15 can pass, this stage has to raise `tab_bytes`, make a
  resting Tab smaller, or drop the Tabs of a Session that the Instance has
  left. The choice is not made here. Recommended: raise
  `StorageLimits::tab_bytes` to 96 MiB in this stage. It is an allowance,
  not a use of memory: a resting Tab keeps what it keeps whatever the
  allowance is, and 10,000 resting Tabs with paths of 80 bytes reserve
  about 53 MiB of it.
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

- The files named at launch enter the list in one catalog change, or in a
  few of a fixed size, not in one change per file.
- Their order in the Session is the order on the command line, as today.
- Each file is still accepted or refused by itself, with the reports of
  [stage 03](03_sleeping_tabs.md#launch-attach-and-loading). A file that
  is refused does not keep the others out.
- A path that is already a Tab of the Session is not added again, as
  today: the Tab that is there is used.
- After a crash each change is in the list whole or not at all, as
  [stage 02](02_saved_tab_list.md) has it for every change. With one
  change, either all the files of the launch are in the list or none is.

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
- For Sessions of up to 999 Tabs nothing changes, cell for cell.
- From 1,000 Tabs each slot is one cell wider for each further digit
  (`‹1999`). As today, the width is decided once from the largest count the
  Session's Tabs can reach, not from the counts shown, so scrolling never
  adds or removes arrows. The narrowest strip that still draws arrows grows
  by the same cells (13 cells above 100 Tabs today; 15 from 1,000; 17 from
  10,000).
- The strip lays out only what it draws plus one forward pass over the
  Session's Tabs. Scrolling by wheel and arrows across 2,000 Tabs keeps the
  interaction budget of the terminal tests.

## Tabs pane: Filter

The top row gains a field after the Multi Select buttons.

```text
┌ Tabs — Enter or double-click switches ───────────────────────────────┐
│[Multi Select: Off] Filter [build_________________]    3 of 2,000 tabs│
│                                                                      │
│  Build  · 3 tabs                                                     │
│   └─ build.rs                                                        │
│                                                                      │
│ rebuild.sh                                                           │
│ build-plan.md                                                        │
│                                                                      │
│[Back]        [Details] [Pin] [Add to Group] [Move to Session] [Close]│
└ Selected: rebuild.sh ────────────────────────────────────────────────┘
```

- **Field.** `Filter [` … `]`, at least 12 cells of text and at most 30. It
  takes the cells between the buttons and the count. When the row cannot
  hold the buttons, a 12-cell field and the count, the count is dropped
  first (as today), then the field's label. The field uses the text field of
  [`src/picker/field.rs`](../../../src/picker/field.rs): caret movement,
  selection, paste, delete, at most 256 characters.
- **Matching.** A Tab matches when the filter's text occurs in the Tab's
  name as the pane shows it, including the path hint that tells equal names
  apart. Case is ignored (Unicode simple case folding, as group names are
  compared). The text is taken literally; there are no wildcards. Leading
  and trailing blanks count.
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
  the pane has no action buttons.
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
    filter first and closes the pane when there is none.
  - The Find command's key, pressed while the pane is open, focuses the
    field.
- **Multi Select.** Checks stay when the filter changes, so Tabs can be
  collected with several filters. Select All checks the Tabs shown, in
  addition to those already checked. Clear Selection clears every check.
  The bottom border counts all checked Tabs and says how many are hidden:
  `Selected: 7 tabs · 4 not shown`. The buttons act on every checked Tab,
  shown or not, and their labels count them (`[Close 7]`).
- **Section actions.** The buttons of a group row and of the Pinned row act
  on the whole section, as today, whatever the filter shows.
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
| Asleep | Woken, read, and left to sleep again. At most 4 Tabs are awake for a search at a time, beyond the 12 of stage 03. A Tab woken only for a search does not count as used. |
| Not loaded, a named file | Read from the file on disk by the scanner that reads a folder's unopened files, without loading the Tab and without creating working files. |
| Not loaded, a scratch or a cached HTTP(S) copy | Read from its object in the recovery store the same way. |
| Not loaded, a file over 16 MiB | Loaded as a Tab, searched, and left to sleep. |
| Not loaded, a file ede can not open (a NUL byte, or not valid UTF-8) | No text to search. Left out and left not loaded. |

The scanner is made for files nobody opened: it leaves out files over
16 MiB, files with a NUL byte and files that are not valid UTF-8, and its
walk leaves out hidden entries and `.git`. For Tabs:

- The scanner is given a not loaded Tab's file directly, so the rules about
  hidden names and `.git` never apply to a Tab. A Tab on `.env` is
  searched like any other.
- A Tab of any size is searched in full today. So when the scanner meets
  its size limit on a Tab's file, it reports that instead of a result, and
  the Tab is loaded like any Tab and searched from its document. It counts
  among the 4 Tabs a search may have in progress and sleeps afterwards.
- A file with a NUL byte or with bytes that are not UTF-8 can not be
  opened by ede at all: in `0.4.0` its Tab is a failed Tab (`Cannot open
  binary file`) and a search passes it by. That stays. Such a Tab is not
  loaded for a search, and no error dialog appears because of one.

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
- The rows of a Tab are drawn from its text when they scroll into view. A
  sleeping Tab is woken for that and sleeps again; it counts among the 4
  of the search and not as used. The results of a not loaded Tab are kept
  as an unopened file's are today, with the text of their lines, so
  drawing them loads nothing.
- The text from before a Replace All is still kept for every changed Tab,
  so that the list can show what was replaced, but **closed**: it is put
  to sleep as a document is (its files keep their fixed names in a folder
  of its own, as a sleeping document's do in stage 03) and opened only
  while its rows are drawn, at most 4 at a time.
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
  in a not loaded Tab is listed under the Tab, and choosing it loads the Tab
  and goes to the match. If the file changed between the scan and the load,
  the existing "Results changed" handling applies.
- A not loaded Tab's file that cannot be read is reported in the Summary as
  an unreadable unopened file is today, and the search goes on.
- **Replace All** loads or wakes each Tab that has a match, a few at a time
  (at most 4 in progress), replaces with one undo step per Tab as today, and
  lets the Tab sleep with its unsaved edits. Unopened files of a folder
  Session become Tabs as today, without a count of free Tabs. The
  confirmation, the per-file outcomes and the Summary are unchanged.
- Cancel stops after the Tabs in progress. What was replaced stays replaced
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
of them pinned and two hundred in ten groups.

| Check | Criterion |
| --- | --- |
| C1 | `ede` with 2,000 file arguments starts: text of the shown Tab within 0.5 s; under 100 open descriptors then and after 60 s idle; one working folder. The 2,000 files enter the saved Tab list in fewer than ten catalog changes ([Launch with many files](#launch-with-many-files)); their order is that of the command line; a missing file among them is reported and the others are Tabs; a path named twice, or already in the Session, is one Tab. A SIGKILL during the launch leaves a list that holds all files of each change or none. |
| C2 | Relaunch with the 2,000 Tabs restored: the same three numbers hold. Order, pins, groups, the active Tab and its caret are as before Quit. A Tab that was asleep at Quit and a Tab that was never loaded in that run come back with the caret, selection and scroll position they had when last shown. |
| C3 | Idle CPU over 60 s with 2,000 Tabs is within 1.5 times that with 10 Tabs. With five Sessions of 2,000 Tabs visited in turn, within 2 times. |
| C4 | Visiting 200 of the 2,000 Tabs in turn (Next Tab), typing a character in every tenth: each switch shows text within the existing switch budget for a restored Tab; never more than 100 open descriptors (sampled every 10 ms); at the end every edited Tab still has its edit and Quit asks about each. |
| C5 | Opening a 2,001st, then Tabs up to 2,200: no refusal. No source, test or README text names a Tab limit, and `git grep TAB_LIMIT -- src tests benches README.md` finds nothing. Close Session on a Session of 5,000 Tabs works, and so does its Move All with 5,000 scratches. `reap_streams` ends when a peer's change keeps answering `NotFound` for the same Tab (a test double). |
| C6 | With `tab_bytes` set to 2 MiB in the test's limits, opening Tabs until the allowance is used up reports `Storage resource limit: memory for open tabs` on the Tab that does not fit; the others work; closing Tabs frees room. |
| C7 | Move: 1,500 checked Tabs move to another Session in one action and back. Close Session with Move All moves 2,000 Tabs. Both keep order, pins and groups as the 0.4.0 rules say. |
| C8 | The catalog audit accepts a Session with 2,000 ordinary Tabs. After a clean quit the at-rest catalog is refused by a frozen copy of 0.4.0's audit with `Session has too many ordinary tabs`; with 150 it is accepted. Stage 02's frozen 0.4.0 code (`registry/ede_0_4.rs`, its C12) has the reader and the start but not the audit, so this stage adds 0.4.0's check of the count there. |
| C9 | Strip: with 2,000 Tabs the arrows show four-digit counts without clipping at 80 and at 15 columns of strip; with 999 Tabs the layout equals 0.4.0's cell for cell (the existing strip tests, extended). Wheel and arrow scrolling from end to end stay in budget. |
| C10 | Filter: each rule of the section is a unit test on the pane's state (`src/app/tabs.rs`) and the drawn rows (`src/ui/tabs.rs`): matching ignoring case, path hints, group-name match, section rows, counts, no match, highlight move, focus order, type-to-filter from the list, keys in the field, Escape, Multi Select with hidden checks, Select All on shown Tabs, section actions, fixed height, empty on reopen. |
| C11 | A terminal test with 2,000 Tabs: open the pane, type a name, Enter switches to that Tab. Opening the pane and each key stay within the pane's frame budget. |
| C12 | Find across the Session with 2,000 Tabs, 12 awake, 50 asleep with unsaved edits and the rest not loaded, where 30 Tabs have matches: every match is found, including those in unsaved edits of sleeping Tabs; the result equals that of the same search with every Tab awake (limits with `awake_tabs` 2,200); `work` gains no folder for a not loaded Tab that the scanner can read; never more than 100 open descriptors. Among the not loaded Tabs are a file of 17 MiB, a file named `.env` and a file inside a `.git` folder, each with matches: each gives the same matches as in 0.4.0, where every Tab is loaded. A file with a NUL byte and a file that is not valid UTF-8 give no result, as their failed Tabs give none in 0.4.0; they are not loaded and no dialog opens. With the result list scrolled from its first to its last row, the rows of every Tab are right and the descriptor bound holds throughout. |
| C13 | Replace All across the same Session: the 30 Tabs are changed with one undo step each and are unsaved; no other Tab is loaded; cancelling after the first few leaves the rest untouched and reports what was done. In a folder Session, Replace All over 400 unopened files with 100 Tabs open creates 400 Tabs with no refusal. The three special Tabs of C12 that have matches are replaced like the others. After the Replace All over 400 files, with the result list still open: under 100 open descriptors; every changed Tab that is not on screen can sleep and does; scrolling the list shows the replaced text of the first and of the last changed Tab. With 4,090 Tabs holding unsaved changes (limits lowered for the test where that is cheaper), a Replace All that would change 10 more Tabs changes nothing and gives the message above; one that would change 6 goes through. |
| C14 | The legacy migration fixture with more than 150 entries migrates all of them as ordinary Tabs. |
| C15 | The numbers of this stage are recorded: first text, last descriptor count, idle CPU, switch time, pane open time, filter key time, memory in use, for 150, 2,000 and 10,000 Tabs, beside 0.4.0's for 150. [Stage 02's C7](02_saved_tab_list.md#acceptance-and-checks) is repeated with five Sessions of 2,000 Tabs: stage 02 could only measure with Sessions of at most 150 Tabs. Its test `changes_cost_the_same_with_many_tabs` spreads the Tabs by `TAB_LIMIT` and is changed to build five Sessions of 2,000; over 1,000 changes no full load happens, the median time of one change in a release build stays under 20 ms on the Linux CI runner, and the number is recorded beside stage 02's (0.36 ms with 10,000 Tabs in 67 Sessions) and 0.4.0's 570 ms. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. The full-session benchmark runs at 150 Tabs with its cap unchanged, and a new one at 2,000 Tabs under the same 256 MiB cap. Tests that asserted a limit are rewritten to assert its absence. |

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

## Validation record

Status: pending. Design draft; no check has been run.
