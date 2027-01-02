# 11a — Save All

Stage version `0.5.0-dev.11.1`. Base `feat/ssh-and-unlimited-tabs` with stage
11 merged. Built between stages 11 and 12; the numbers of the other stages
stay as they are. Implementation branch `claude/project-thread-b8kcl4`.

## Outcome

**Save All** saves every Tab of the current Session that has unsaved changes,
whether they were typed or made by Replace. Unchanged files are not written,
and other Sessions are not touched. Tabs that need a choice stay unsaved and
are listed. Quit and Close Session offer it too, so that nobody answers one
question per file. It works for files on this computer and on a server.

The user asked for it on 2026-12-25 (decision 26 in the
[overview](overview.md#by-the-user)): "No lets do the per-Session specific save
all like you suggested." The proposal this answered: Save All saves every Tab
with unsaved changes in the current Session, whether typing or Replace made the
change; unchanged files are not written and other Sessions are not touched; Quit
and closing a Session offer it too; Tabs that need a choice, because they have
no file name yet or their file changed outside ede, stay unsaved and are
listed; server files are included. What follows from it for Quit with several
Sessions, for a server that is away, and for the texts and keys was left to this
specification.

## The command

`save_all`, **Save All**, in the File menu after Save As. Its defaults are
Shift+F4, beside F4 for Save As, and Alt+Cmd+S (Option+Command+S on a Mac
keyboard). Both can be changed in Settings like every other shortcut. A
configuration that already uses one of them for something else goes on working,
and Save All has only the other one then.

In a Session that is not connected (stage 11) it is held up like Save: `Not
connected to web1. Use Reconnect.` The text of such a Session is not loaded.

### Which Tabs

A Tab is **unsaved** for Save All when it is in the current Session, has a file or
is about to get one from a Save As that waits or runs, can be edited, and

- its text differs from what ede last read or saved (its unsaved mark `*`), or
- a save of it was uncertain, or waits for its server, or
- it has kept edits that have not been loaded yet (the same mark).

Tabs of streams and of HTTP(S) addresses, saved versions opened for comparison,
and Tabs without the mark are left alone: no byte of their files is read or
written for Save All.

A Tab **without a file name** that has a text can not be saved without a question.
It stays as it is and is named in the result. ede stores such a text by itself every
five seconds, and the Tab has no mark from then on. It is named all the same: it is
in no file.

### How it goes

- One Tab after the other: first the one on screen, then in the order of the
  strip. **There are never more Tabs awake than without Save All.** A save that
  waits in the queue keeps its Tab awake ([stage 03](03_sleeping_tabs.md)), so
  Save All puts a Tab in the queue only when the one before it is done. A Tab
  it had to wake or load is the first to sleep again.
- Each file gets the text that its Tab has when its turn comes. The user goes on
  typing meanwhile. What is typed into a Tab after its turn is unsaved, as after
  Save.
- A Tab that gets unsaved changes before Save All has ended is saved too, unless
  it had its turn. Choosing Save All again while it runs gives every Tab another
  turn.
- While a Replace All runs, Save All waits for it, so that Replace All followed
  at once by Save All saves everything that was replaced. Quit, and closing a Tab or
  a Session, end a Replace All that runs by itself. One that a Save All waits for they
  let finish: half of the files would be replaced and saved otherwise, and nothing
  would say so. Escape ends it.
- Every save is an ordinary save with all its checks. Nothing is ever replaced
  that Save would not replace.
- When it takes longer than a moment, the status row says `Save All: 12 of 300
  saved`. A message that the Tab on screen had before gives way to that. A new
  one is shown until the user goes on.
- **Escape** stops it while the text has the focus and no dialog is open. The
  save that is running ends, and the status row says `Save All stopped: 12
  saved, 288 not saved`. What is saved stays saved.
- Quit during Save All waits for it (see [Quit](#quit)). Closing a Tab whose turn
  has not come asks as always.

### A server that is away

Save All waits as Save does ([stage
08](08_dropped_connections.md#what-waits)): the
first Tab's save waits in the queue, the status row says `Save All waits for
web1: 12 files to go`, and all goes on when the connection is back. The text
that is saved then is that of each Tab's turn, except for the first Tab, which
gets the text of the moment of Save All. Escape does not end the waiting, as it
does not end that of a single save: it is pressed for other reasons, and nobody
would expect it to give up saves.

### The result

| Result | What the user sees |
| --- | --- |
| All saved | Status row: `Saved 12 files`, on a server `Saved 12 files to web1` |
| Nothing had unsaved changes | Status row: `No unsaved changes in this Session` |
| Only Tabs without a file name are left | Status row: `Saved 3 files. No file name yet: Untitled 1, Untitled 2, Untitled 5 and 4 more`; with nothing saved `Nothing saved. No file name yet: Untitled 1` |
| Something could not be saved | The dialog below |
| The same while another dialog is open, or a question is on its way | Status row: `Save All: 10 saved, 3 not saved: a.txt, b.txt and Untitled 1` |

When another Session is on screen by then, the text names the Session: `Saved 12
files in docs`, `Save All in docs: 10 saved, 3 not saved: …`.

```text
┌ Not saved ───────────────────────────────────────────────────────────┐
│Saved 10 files. 3 Tabs were not saved:                                │
│ config.toml — changed on disk                                        │
│ notes.txt — Permission denied (os error 13)                          │
│ Untitled 2 — no file name yet                                        │
│ [Show Tab]  >Close<                                                  │
└──────────────────────────────────────────────────────────────────────┘
```

- With nothing saved the first line is `3 Tabs were not saved:`.
- **The dialog can come up while the user types.** So it takes no keys for half a
  second, and for half a second after each key that it did not take. Escape and
  the mouse work at once. A question of `ssh` above it gets every key, and the
  half second begins once that is answered. Close has the focus. Once the dialog
  is closed, the status row goes on saying what was not saved, for somebody who
  did not read it.
- When two files have the same name, the row names the folder: `mod.rs in
  search`. When the folders have one name too, it names what they do not have in
  common: `mod.rs in api/…` and `mod.rs in web/…` for `shop/api/src` and
  `shop/web/src`. In a narrow window the end of the name goes before the reason
  does, and the folder keeps half of the room.
- Up, Down, Page Up, Page Down, Home and End choose a row, and so does a click.
  **Show Tab**, Enter on the list, or a double click shows that Tab. Save there asks
  what Save asks: the choices of a conflict, or the name of the file.
- Each Tab that could not be saved has the mark `!` and its own message, as after
  a Save.
- The reasons are those of Save, without its advice: `changed on disk`, `gone from
  disk`, `changed on web1`, `gone from web1`, `Permission denied (os error 13)`.
- Kept edits that can not be read are listed with `its kept edits could not be
  read` by the Save All that finds it out. The next one finds nothing to save in
  that Tab.

## Quit

Quit asks about one file after the other, over all Sessions of the window. When
one of these Sessions has **more than one** file that Quit would ask about, the
questions have a button more:

```text
┌ Unsaved changes ─────────────────────────────────────────────────────┐
│Quit — /home/rt/site/index.html                                       │
│Save your changes before continuing? Save All saves the 12 unsaved    │
│files in site.                                                        │
│ [Save]  [Discard]  [Save All]  >Cancel<                              │
└──────────────────────────────────────────────────────────────────────┘
```

- **Save All saves the files of that Session** and then goes on quitting. Files
  of another Session are asked about in their turn, with their own Save All: a
  window with three Sessions asks at most three questions when Save All is
  chosen each time.
- **What the user has already decided stays decided.** A file whose edits were
  discarded or kept earlier in the same Quit is neither counted nor saved.
- **Every button has one place for the whole Quit.** A user who answers several
  questions presses the same place, or the same keys, each time, and must not
  meet Discard there. So either all questions of a Quit have Save All or none,
  also that of the last file, where it does what Save does. Discard is always the
  second button, as it is without Save All: Tab, Tab, Enter. When one of the files
  is on a server, Save has as much room as Keep Edits in every question.
- **The same keys do the same for each file.** The question of stage 11 begins
  with the focus on Keep Edits, all others with the focus on Cancel. Tab and Enter
  is Save in these and would be Discard in that one. So the focus is on Keep Edits
  only in a Quit in which no file can be saved. In every other one all questions
  begin with the focus on Cancel, also the one that comes back when the connection
  ended during a save.
- Untitled Tabs are not listed: ede keeps their text over a quit.
- While it saves, the dialog stays and shows `Saving 3 of 12…`; only Cancel
  works. Cancel stops Save All and the quit. What is saved stays saved.
- **When something is left** (a conflict, an error), ede stays open with the
  dialog [Not saved](#the-result), whose first line begins with `ede stays
  open.` That is what a single Save at Quit does at a conflict.
- Quit while Save All runs waits until it has ended, and then goes on or stops
  in the same way. Cancel then stops the quit and not Save All: `Save All: 12 of
  300 saved | Escape cancels Quit`. That is so also when all that is left to save are
  edits that [came back after a crash](11b_unsaved_edits_after_a_crash.md) and whose
  Tabs nobody has loaded yet.
- When the user discards a file whose save waits for its server and then cancels
  the quit, the text is still in its Tab, and Save All does not save it any more:
  `Save of notes.txt was given up`.
- The Save All of a question does not touch edits that were kept in an earlier
  Quit and that nobody has loaded since. Quit keeps them anyway.

### A server that is not connected

At Quit nobody can wait for a server, so [stage
11](11_quit_and_reopen.md#keeping-edits-at-quit) offers Keep Edits in the place
of Save. In the same way **Keep All** takes the place of Save All: it keeps the
edits of this file and of all further ones of that Session, each as Keep Edits
does. When one can not be kept, its question comes with the reason, and so do
those of the files after it.

```text
┌ Unsaved changes ─────────────────────────────────────────────────────┐
│Quit — /etc/nginx/nginx.conf on web1                                  │
│web1 is not connected, so this file cannot be saved now. Keep Edits   │
│stores your text on this computer until you reconnect the Session.    │
│Keep All does so for the 12 unsaved files in site @ web1.             │
│ >Keep Edits<  [Discard]  [Keep All]  [Cancel]                        │
└──────────────────────────────────────────────────────────────────────┘
```

- When the connection comes or goes while the question is open, Save and Save All
  change places with Keep Edits and Keep All. As in stage 11, a click on one of
  them never meets Discard.
- When the server comes back after Keep All was chosen, the next file is asked
  about again, now with Save and Save All.
- When the connection drops during Save All, the question comes back with Keep
  Edits and Keep All, as it does for Save.

In a terminal of 40 columns the four buttons take two rows, `[Save] [Discard]`
and below them `[Save All] [Cancel]`, and the text is shortened to `Save All
saves 12 unsaved files.` or `Keep All keeps 12 unsaved files.` The last question
says `Keep Edits stores your text here.` where its whole text has no room. When
edits could not be kept, the reason is cut before the name of the file is.

## Close Session

The first dialog stays as it is. The questions about files that follow have
**Save All** under the same condition, with the same text, and it saves the
unsaved files of the Session that is closing. When something is left, the
Session stays open: `docs stays open.` is the beginning of the first line of
Not saved.

- When the server is not connected, Save All waits as Save does there: the
  question closes, the Session stays open, and Save All goes on when the server
  is back.
- While Save All runs in a Session, that Session can not be closed: `docs cannot
  close yet. Save All is still running in it.` While it waits for a server, it
  can.

## Not included

- Save All for closing several Tabs at once (Close All in Group, Close Tabs to
  the Right). These ask per file, as before.
- Discard All.
- Unsaved changes of other windows that show the same Session. Each window saves
  its own.
- Saving in more than one Session with one command.

## README

The File menu and the table of commands; a section "Save All" beside Save with
what it saves, what stays unsaved, stopping it and a server that is away; Quit,
Close Session, "When a connection drops" and "Edits kept when you quit" mention
Save All and Keep All.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | **Every unsaved Tab, nothing else.** In a Session with typed changes, changes of a Replace All, unchanged Tabs, an untitled Tab and a stream, Save All writes exactly the changed files. The unchanged files keep their inode and time. A second Session of the window with unsaved changes keeps them, and its files are untouched. |
| C2 | **Sleeping Tabs.** With 60 changed Tabs and 12 awake at most, all 60 are saved with the right text, never more than the limit and one are awake during it, and Undo in a Tab still steps back afterwards. With 2,000 changed Tabs it ends; the time is recorded. |
| C3 | **A choice is needed.** A file changed on disk by another program, a file that can not be written, one that is gone: these stay unsaved with their text, their files are as the other program left them, the others are saved, and the dialog lists each with its reason, together with the untitled Tab. Show Tab shows it, and Save there opens the conflict dialog. |
| C4 | **Only untitled Tabs are left**: no dialog, the text of the table. Nothing to save: the text of the table, and nothing is written. |
| C5 | **Typing goes on.** Text typed during Save All into a Tab whose turn is over stays unsaved and is not lost; typed before its turn, it is saved. Letters, Tab and Enter that arrive when Not saved opens change no document and lead to no Tab. |
| C6 | **Stop.** Escape stops it after the running save; the counts are right; the Tabs that are left keep their mark. Escape while it waits for a server stops nothing. |
| C7 | **Closed, moved, discarded.** A Tab closed with Discard while Save All runs, before its turn or while its save waits, is not written. So is a Tab that moved to another Session before its turn. |
| C8 | **After Replace All.** Save All chosen while a Replace All runs saves what it replaced. |
| C9 | **Quit.** Two Sessions with three unsaved files each: two questions with Save All, then ede ends and all six are saved. With Discard for the first file and Save All for the second, the first file is untouched. With one unsaved file in each Session there is no Save All. In a Quit over Sessions with one and with two files, on this computer and on a server, every button is at the same place in each question, at 100 and at 40 columns. |
| C10 | **Quit stops when something is left**, with the list, and nothing is lost. Cancel during Save All at Quit stops both. Quit during Save All waits for it. |
| C11 | **Close Session** with Save All: one question, all saved, the Session is closed. With a conflict it stays open with the list. A Tab discarded earlier in the same close is not saved. While Save All runs it can not be closed. |
| C12 | **On a server.** Save All of 20 changed files writes all of them. Cut during it: no file is damaged, the status row says that it waits, and after the reconnect all are saved. Closing the Session while the server is away leaves it open and the saves waiting. |
| C13 | **Keep All.** Five unsaved files on a server that is away: Quit, Keep All, one question; the profile holds the kept edits of all five, and they come back after Reconnect. When one can not be stored, its question shows the reason. When the server comes back in between, the next question offers Save. |
| C14 | **Kept edits that are not loaded** are loaded and saved by the command; one whose file changed meanwhile is listed and not replaced. |
| C15 | **The dialogs.** Interface tests of the question with four buttons at 100 and at 40 columns, by mouse and by keys, on a server while the connection comes and goes: the place of Save, Save All, Keep Edits and Keep All is never that of Discard. Of Not saved: rows, scrolling with more rows than fit, clicks, 40 by 8. |
| C16 | **Random orders.** A random test with a model: edits, Save All, Save, Escape, Quit with each answer, Close Session, closing Tabs, other programs changing files, and on a server cuts and reconnects. At each end every file holds a text that its Tab had after the last save the user asked for or the text of the other program, no file whose edits were discarded has them, and every text that is not in its file is still in its Tab. |
| C17 | Terminal tests: Save All from the menu and with its shortcut, Quit with Save All over two Sessions, the list and Show Tab. |
| Regression | The tests of Quit, Close Session, Save and kept edits. |

Mutation checks:

- With all Tabs put in the queue at once, C2 fails (too many awake).
- With decided files not left out at Quit, C9 fails: discarded edits are written.
- With the same for Close Session, C11 fails.
- With a discarded Tab left in the run, C7 fails.
- With the Session of the run not compared, C1 fails.
- With Quit going on although something is left, C10 fails.
- With Save All not waiting for Replace All, C8 fails.
- With a list that takes keys at once, C5 fails.
- With Keep All continuing after a failure, C13 fails.
- With a guard that stays when the server drops, C12 or C13 hangs.

## Implementation notes and amendments

### Corrections of this specification

- A Tab without a file name is called `Untitled 1` on screen, not `Scratch 1`.
- In 40 columns Keep All says only `Keep All keeps 12 unsaved files.` With `Not
  connected.` before it the text took two rows, and the buttons say the rest.
- When Not saved closes, the status row goes on naming what is left, for a user
  who closed it without reading.
- The texts for another Session name it also where something is left.
- After the first review: the order of the buttons (it was Save, Save All, Discard,
  Cancel, and the last question had no Save All, so that Discard stood where Save
  All had been), the shortcut (it was Ctrl+Alt+S), the half second in which the
  list takes no keys, folders in the list, and `were not saved` for `still have
  unsaved changes`, which was wrong for kept edits that can not be read.
- After the second and the third look: the keys above the list while `ssh` asks,
  folders of one name, where the focus is in a Quit in which some files can be saved
  and others not, the short text of the last question, and `Save of … was given up`.

- After the first run on GitHub: a Tab without a file name was named only while it
  had its mark, so for five seconds after the last key. A test that took longer on a
  Mac showed it.

### How it is built

- `src/editor/save_all.rs` has one run for each Session. A run has at most one Tab
  whose turn it is, and that Tab at most one save in the queue. So every rule about
  waiting saves, sleeping Tabs and conflicts is that of a single save.
- A question that waits for a run is kept with the run and not with the question
  of a single save. It is let go when the server goes away, when the question is
  canceled and when another one begins.
- What the user decided on during a Quit is remembered per Tab (`quit_decided`).
  Close Session had such a list already.
- Keep Edits takes the place of a save that waits
  ([stage 11](11_quit_and_reopen.md#keeping-edits-at-quit)). In the same way a Tab
  whose edits are kept is left out of a Save All that waits, but only once they are
  stored. Until then the run holds still. The same is true for Discard, which can
  ask once more: when a save was cut off, or about kept edits that go with the Tab.
- A run waits for a server also between two turns, when the server of the next Tab
  is away, and before that Tab's save is in the queue. Otherwise Close Session took
  the run for one that is at work, and stopped in the moment it began to wait. For
  the same reason a run that has no further Tab holds up no question: a file that it
  left is asked about like every other one.
- `Buttons` is what the questions of one Quit, or of one Close Session, have in
  common. The coordinator decides on it, since it knows all Sessions.
- While the turn of a Tab goes on, `Save of notes.txt waits for web1` is an ordinary
  message of the Tab, and the status row tells about Save All instead.
- Before a Tab is woken, those that had their turn go to sleep. When none can for
  two seconds, because each has something under way, one more is awake.

### Faults found in other parts

They were there before, and the tests and the review of this stage found them.

- **A save could give up instead of waiting.** Before ede replaces a file on a server
  it asks a command whether the file has hard links or an access list. When the
  connection ended while that command ran, the command ended first, and ede took
  that for an answer: `Save As required: unable to check hard links and ACLs on
  web1`. The text stayed in the Tab, but the save did not wait for the server. Now
  ede asks for the file once more, which tells whether the server is still there.
- **A closed Tab's question could stay open for ever.** When the user closed a Tab
  whose save was waiting, chose Save, and that save was refused before it began,
  nobody told the question.

### Not handled

- With 2,000 Tabs a Save All takes about a minute in a test build, most of it
  because each file is written safely by itself. Files are not saved side by side.
- Ctrl+Alt+S is no default. In tmux before 3.5 an Escape that is followed within
  half a second by Ctrl+S arrives as the same bytes, and a user who leaves a search
  and saves would save every file. A terminal that sends neither default leaves the
  File menu, and other shortcuts in Settings.
- **A save that waits for another window, and Replace All.** When a plain Save waits
  because another window holds the lock for saving, and Replace All changes that Tab
  meanwhile, the save can end with `Document closed`. The text stays in the Tab with
  its mark, and the next Save writes it. Save All lists the Tab with that reason.
  This is older than this stage and concerns only files on this computer.
- **A server that comes back between two questions of a Quit.** When no file could be
  saved at first, the focus was on Keep Edits, and the later questions begin on
  Cancel. The keys that were Discard are Save then.

### From the final checks

[Stage 12](12_final_checks.md): a file on this computer that is gone is told as
`gone from disk` and no longer as changed, and Save there offers no **Open Saved
Version**, as there is none. After a click on **Multi Select** in the Tabs pane,
typing goes to the filter.

The turn of a Tab goes on as long as a save of it waits: one that was cut off before Save
All came to it, or one that the user asks for meanwhile. When the server went away between
two saves of one Tab, the status row did not say that Save All waits, and Close Session
was refused.

What holds for the list of what was not saved, that it takes no keys for half a second,
holds for every dialog that comes up by itself: a conflict, a save that failed, an
untitled Tab that another window has changed too, and a profile that could not be
written. Somebody who typed in one Tab while a save of another one failed could press a
button that they had not read, and **Overwrite** was one of them. These dialogs name the
Tab when it is not the one on the screen, and **Keep Editing**, **Close** and Escape leave
the user where they are. When the user has closed a Tab or quits, they wait for the
answer: then the dialog takes keys at once, and Keep Editing shows that Tab.

From the full review:

- Replace All, Save All and Quit in a row ended ede with half of the files replaced.
  Quit canceled the replacement, Save All saved what had been replaced so far, and
  then nothing was unsaved that Quit could have asked about. Now a replacement that a
  Save All waits for goes on until it has ended.
- After a crash, Save All and Quit in a row ended ede before the edits that had come
  back were in their files. Such a Tab is loaded only when it has its turn, and until
  then Quit took it for one without unsaved changes. The edits were kept, and the next
  start showed them again. Now Quit waits for the run.
- What was typed after a Save As into an untitled Tab was not in the new file when Save
  All followed while that save still waited or ran: the Tab had no file yet, and Save
  All passed over it. Now it gets its turn, and the file gets the newest text. When the
  Save As fails, the Tab is listed.

## Validation record

Status: built, and checked on Linux on 2026-12-29 (Pacific). Two separate reviewers,
one for the data and one for the editor and the screen, looked at it three times:
20 findings (8 of weight), then 10 (2 of weight), then 6 small ones. All are fixed,
each with a test. No text was lost in the second and the third look. The checks on
GitHub follow.

### Tests for each check

| Check | Tests |
| --- | --- |
| C1 | `every_unsaved_tab_of_the_session_is_saved`, `save_all_takes_a_text_that_is_about_to_get_its_file`, `save_all_gives_a_save_as_that_waits_the_newest_text` |
| C2 | `sleeping_tabs_are_saved_one_after_the_other`. 2,000 Tabs: `how_long_many_tabs_take`, 64 s in a debug build on 4 cores (60 Tabs: 1.1 s) |
| C3 | `what_cannot_be_saved_is_listed`, `a_save_that_fails_is_listed_with_its_error`, `what_is_not_saved_can_be_shown`, `files_of_one_name_are_listed_with_their_folder`, `a_file_counts_as_in_its_last_turn` |
| C4 | `save_all_tells_what_it_saved`, `the_status_row_tells_the_result`, `a_stored_text_without_a_name_is_listed` |
| C5 | `typing_goes_on_during_save_all`, `what_is_not_saved_can_be_shown`, `what_is_being_typed_presses_no_button`, `a_pause_of_half_a_second_is_needed`, `going_on_leaves_the_tab_and_the_focus`, `the_dialog_says_which_tab_it_is_about`, `a_dialog_that_is_awaited_takes_keys_at_once`, `only_the_dialog_that_came_up_waits`, `a_password_goes_on_over_the_list_of_save_all` |
| C6 | `save_all_can_be_stopped`, `save_all_goes_on_after_a_drop`, `save_all_says_what_it_waits_for` |
| C7 | `save_all_leaves_out_what_is_closed_or_moved`, `a_discard_that_ends_at_kept_edits_leaves_the_file_to_save_all`, `a_discarded_file_says_that_it_is_not_saved` |
| C8 | `save_all_waits_for_replace_all`, `quit_waits_until_everything_is_replaced_and_saved` |
| C9 | `quit_saves_all_but_what_was_discarded`, `quit_offers_save_all_for_each_session`, `no_button_takes_the_place_of_another`, `the_same_keys_do_not_discard_the_next_file`, `the_same_keys_do_not_save_what_is_to_be_discarded` |
| C10 | `quit_stops_when_something_is_left`, `canceling_the_quit_stops_its_save_all`, `quit_waits_for_save_all`, `quit_offers_save_all_for_each_session`, `quit_waits_for_the_save_all_of_restored_edits` |
| C11 | `a_close_saves_all_but_what_was_discarded`, `a_session_is_not_closed_during_save_all`, `a_close_offers_save_all` |
| C12 | `save_all_goes_on_after_a_drop`, `a_close_does_not_wait_for_save_all_without_a_server`, `quit_asks_again_when_the_server_goes_away`, `save_all_waits_for_a_server_that_goes_away_after_a_look`, `save_all_waits_for_each_save_of_a_tab`, `save_all_says_what_it_waits_for`, `a_close_goes_on_between_two_turns`, `a_file_that_was_left_is_asked_about`, `save_all_does_not_take_a_copy_for_the_file`, `save_all_waits_for_a_copy_that_has_everything`, `a_close_with_save_does_not_take_a_copy_for_the_file` |
| C13 | `keep_all_keeps_the_edits_of_a_session`, `keep_all_ends_with_a_failure_or_a_connection`, `keep_all_is_for_one_session`, `keep_all_takes_the_place_of_save_all` |
| C14 | `keep_all_keeps_the_edits_of_a_session`, `damaged_kept_edits_are_listed_until_something_is_saved`, `a_kept_file_is_left_out_of_save_all` |
| C15 | `keep_all_takes_the_place_of_save_all`, `what_is_not_saved_can_be_shown`, `a_list_keeps_the_chosen_row_on_screen`, `a_last_question_is_whole_in_the_smallest_window` |
| C16 | `save_all_in_random_orders`: 240 runs with different seeds, no fault. `save_all_in_random_orders_with_drops`, with a real `sshd` that goes and comes back: 48 runs at the final code, after 240 on the way there |
| C17 | `save_all_from_the_menu_and_with_its_shortcut`, `quit_saves_all_of_two_sessions`; 20 times beside six busy loops on 4 cores |

The whole unit test suite and all terminal tests passed, the tests of this stage also
as an ordinary user.

### Planted faults

| Fault | Test that failed |
| --- | --- |
| All Tabs are put in the queue at once | `sleeping_tabs_are_saved_one_after_the_other` and 5 more |
| Files that were decided on are saved too, at Quit | `quit_saves_all_but_what_was_discarded` and 3 more |
| The same at Close Session | `a_close_saves_all_but_what_was_discarded` |
| A discarded Tab stays in the run | `save_all_leaves_out_what_is_closed_or_moved` |
| The Session is not compared: when a Tab is chosen, and in its turn | `every_unsaved_tab_of_the_session_is_saved` and 2 more |
| Quit goes on although something is left | `quit_stops_when_something_is_left` and 2 more |
| Save All does not wait for Replace All | `save_all_waits_for_replace_all` |
| The list opens with the focus on Show Tab | `what_is_not_saved_can_be_shown` |
| The list comes up over another dialog | `save_all_says_what_it_waits_for` |
| Nothing tells what is left once the list is closed | `what_is_not_saved_can_be_shown` |
| Keep All goes on after a failure | `keep_all_ends_with_a_failure_or_a_connection` |
| Keep All goes on when the server is back | the same |
| Keep All counts for every Session | `keep_all_is_for_one_session` |
| A question stays when the server goes away | `quit_asks_again_when_the_server_goes_away`, `a_close_does_not_wait_for_save_all_without_a_server` |
| Canceling the question does not stop its Save All | `canceling_the_quit_stops_its_save_all`, `quit_waits_for_save_all` |
| Quit does not wait for a Save All that runs | `quit_waits_for_save_all` |
| A Session is closed during its Save All | `a_session_is_not_closed_during_save_all` |
| Escape stops one that waits for a server | `save_all_goes_on_after_a_drop` |
| Chosen again, it does not go round again | `save_all_chosen_again_saves_what_was_typed_since` |
| Unchanged files are written | `every_unsaved_tab_of_the_session_is_saved` and 6 more |
| Tabs without a name are not told | the same and 3 more |
| They are told only as long as they have the mark | `a_stored_text_without_a_name_is_listed` |
| Tabs are woken before others sleep | `sleeping_tabs_are_saved_one_after_the_other` |
| Kept edits are not loaded | `keep_all_keeps_the_edits_of_a_session` |
| The end of a connection counts as an answer | `a_connection_that_ends_says_nothing_about_a_file` |
| Edits that are being kept leave the run at once | `a_keep_that_does_not_happen_leaves_the_file_to_save_all` |
| Kept edits do not leave it at all; the run goes on while they are stored; it does not count as waiting then | `a_kept_file_is_left_out_of_save_all` |
| The Save All of a question loads kept edits | `a_question_leaves_kept_edits_alone` |
| The result of a save that was given up is told | `a_cut_save_is_told_of_after_its_question` |
| Damaged kept edits are not listed | `damaged_kept_edits_are_listed` |
| Save All chosen again forgets them, or lists them although the Tab was saved | `damaged_kept_edits_are_listed_until_something_is_saved` |
| A Tab counts as saved and as left | `a_file_counts_as_in_its_last_turn` |
| Quit does not wait when its Tab had its turn | `quit_waits_after_a_conflict` |
| A question waits for a run that has no further Tab | `a_file_that_was_left_is_asked_about` |
| A run between two turns counts as one at work (three places) | `a_close_goes_on_between_two_turns` |
| A Tab leaves the run when Discard is pressed, not when it is final | `a_discard_that_ends_at_kept_edits_leaves_the_file_to_save_all` |
| Nothing tells of a save that was given up | `a_discarded_file_says_that_it_is_not_saved` |
| A close does not hear of a save of the run | `a_close_hears_of_the_save_of_a_save_all` |
| A canceled close takes the report with it | `a_canceled_close_leaves_the_report` |
| `Save of … waits` counts as news of the Tab | `save_all_goes_on_after_a_drop` |
| News is hidden behind the progress; old news hides it | `news_come_before_save_all`, `save_all_says_what_it_waits_for` |
| Buttons of an earlier quit; places that follow each question | `quit_offers_save_all_for_each_session`, `no_button_takes_the_place_of_another`, `a_question_without_save_all_keeps_the_places` |
| The focus is on Keep Edits after a question that began on Cancel, or before one | `questions_begin_as_the_one_about_a_cut_save`, `the_same_keys_do_not_save_what_is_to_be_discarded` |
| A key does not extend the half second; a password is taken for one; the half second runs on under it | `a_pause_of_half_a_second_is_needed`, `a_password_goes_on_over_the_list_of_save_all` |
| The first click after Show Tab counts as the second of a double click | `what_is_not_saved_can_be_shown` |
| The shortcuts replace those of older settings | `the_keys_of_save_all_yield_to_older_shortcuts` |
| The reason takes the room of the file's name; no short text for the last question | `keep_all_takes_the_place_of_save_all`, `a_last_question_is_whole_in_the_smallest_window` |
| Closing a Tab is called Quit | `what_waits_is_named` |
| Folders are not named, or not told apart, or cut off in a narrow window | `files_of_one_name_are_listed_with_their_folder`, `a_name_gives_way_to_its_reason` |

Four planted faults changed nothing that a test could see, because something else
has the same effect: a run that goes on when ede ends, a save that ends without a
result, the count of an earlier question, and the choice of the next Tab while edits
are being stored. The status row was one frame behind:
no planted fault showed it, but the test that was written for one of them did.
