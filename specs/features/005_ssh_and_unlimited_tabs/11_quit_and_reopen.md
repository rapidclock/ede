# 11 — Quit and reopen

Stage version `0.5.0-dev.11`. Base `feat/ssh-and-unlimited-tabs` with stage 10
merged. Implementation branch `stage/quit_and_reopen`.

## Outcome

When ede is reopened, a server's Sessions are listed with dimmed names and
are **not connected**. ede connects to none of them by itself. Each has a
**Reconnect** button, and each must be reconnected before it can be used.
When the user quits while a server is not connected, unsaved edits to that
server's files can be **kept**: they are stored on this computer and come
back when the Session is reconnected. When the file changed on the server
meanwhile, ede says so, and Save asks before it replaces anything: its
dialog has the choices of a save conflict and a fourth one, **Overwrite**.

Stages 07 and 08 had texts of their own for this until now.

## After reopening

- Every Session on a target starts **not connected**, in every Instance.
  This is a state of the Session in one Instance: a Session that is
  connected in one window is not connected in a window opened later, until
  it is reconnected there.
- ede starts no `ssh` at launch, unless a server address was given on the
  command line; that address connects only the Session it creates.
- The automatic schedule of stage 08 never runs for a Session that is not
  connected. It serves only Connections that were up in this run.

**How it looks.** The Session's name is dimmed wherever it is shown and is
followed by `(not connected)`. Its Tab names in the strip and the Tabs
pane are dimmed. In place of text the window shows:

```text
│nginx.conf ×│deploy.sh ×│                        │ [site @ web1 (not connected)] [Tabs] [Menu] [Quit]
──────────────────────────────────────────────────────────────────────────────────────────────────────


                              Not connected to web1.

                                   [Reconnect]

                 12 Tabs · 2 with kept edits · folder /home/rt/site


```

- The last line gives the number of Tabs, `N with kept edits` when there
  are any, and the folder of a folder Session.
- Enter, or a click on the button, reconnects. Switching between the
  Session's Tabs works and shows the same page. Typing does nothing.
- A folder Session's panel shows its heading and the dim line `Not
  connected`.
- Everything in the Session waits for Reconnect, also its untitled Tabs
  and its HTTP(S) Tabs.
- **One way out without the server.** Text that is stored on this
  computer must not depend on a server that may never come back. While
  the Session is not connected, **Save Copy to This Computer…** is
  enabled for a Tab with kept edits and for an untitled Tab. It writes
  the kept text, or the untitled Tab's text, to a new file on this
  computer, without connecting and without loading the Tab, and changes
  nothing else: the kept edits stay kept. On the page, a Tab with kept
  edits adds the dim line `This Tab has kept edits. Save Copy to This
  Computer (File menu) writes them to a file here.`
- The Session can be renamed and closed, and its Tabs can be closed,
  pinned, grouped and moved by the rules of stage 07, without connecting.

**The Sessions pane.**

```text
┌ Sessions ────────────────────────────────────────────────────────────────────┐
│  default                                                                     │
│> site @ web1  /home/rt/site        not connected · 2 kept edits   [Reconnect]│
│  Session 3 @ web1                  not connected                  [Reconnect]│
│  logs @ db-staging  /var/log       not connected                  [Reconnect]│
│                                                                              │
│[Back]                                 [New] [Rename] [Switch] [Close Session]│
└──────────────────────────────────────────────────────────────────────────────┘
```

- Not connected rows are dimmed. **[Reconnect]** on a row reconnects that
  Session without switching to it; ssh's questions appear over the pane.
- **Switch**, or Enter on the row, shows the Session with its page.

**Reconnect.**

- A login attempt asked by the user (stage 06) for the Session's target.
  When the Instance already has a Connection to that target, no login is
  needed and the Session connects at once. It still has to be asked for:
  each Session is reconnected on its own.
- On success the Session is Connected, the name is no longer dimmed, the
  Tab on screen loads, and a folder Session lists its folder. Other Tabs
  load when shown (stage 03). Status: `Reconnected site @ web1`.
- On failure the page shows the text of stage 06 under the button, in the
  error color, and the Session stays not connected.
- From then on the states of stage 08 apply. **Disconnect from Server**
  returns the Sessions of that target to Disconnected, not to "not
  connected": their Tabs stay loaded.
- **Reconnect to Server** in the menu does the same for the Session on
  screen.
- A file that is gone from the server, or a folder that is missing, is
  reported after the reconnect as it is for a local Session after a
  restart.

## Keeping edits at Quit

**When.** At Quit, a server Tab has unsaved edits and its Connection is
not Connected (any state of stage 08), so it can not be saved. A save that
waits, and a save that was cut off and not yet checked, count as unsaved.

When the Connection is Connected, Quit asks as in 0.4.0 (**Save**,
**Discard**, **Cancel**), and Save saves to the server before ede goes
on. If the connection drops during that save, the question below follows.

**The question**, once per such Tab, in the place of today's:

```text
┌ Unsaved changes ─────────────────────────────────────────────────────┐
│Quit — /etc/nginx/nginx.conf on web1                                  │
│web1 is not connected, so this file cannot be saved now. Keep Edits   │
│stores your text on this computer until you reconnect the Session.    │
│ >Keep Edits<  [Discard]  [Cancel]                                    │
└──────────────────────────────────────────────────────────────────────┘
```

- **Keep Edits** has the focus (since [stage 11a](11a_save_all.md#quit) only in a
  Quit in which no file can be saved), and takes the place of a save that waits.
  **Discard** drops the edits (and a waiting save). **Cancel** stops
  quitting, as today.
- Closing a single Tab or a Session in that situation asks as stage 08
  says; keeping is offered only at Quit.

**What is stored.** Two files in the profile's recovery store, as an
untitled Tab's text is stored there: the file as ede last read or saved it
(the *base*), and the Tab's text as it is now. When a save of the Tab was
cut off and has not been checked yet ([stage
08](08_dropped_connections.md#a-save-that-was-cut-off)), the text that
save was writing is stored as a third file, because the server may hold
it. All are complete, private to the user, and synced to disk before the
Tab's row in the catalog points to them. The row also holds the Tab's path and what ede noted about the
server's file (size, time, permissions, owner, group) and its line endings
and byte-order mark. The undo history is not kept.

- When they can not be stored (no room, an error), the question stays
  open with the reason in its first line: `Could not keep the edits:
  REASON`.
- Room: the reserve of the recovery store applies (`Insufficient recovery
  disk space`).
- Nothing about them is sent anywhere. They are deleted when they end
  (below), and with the Session when it is closed.

**Coming back.** After Reconnect, when a Tab with kept edits is first
shown:

1. ede builds the Tab from the base, as if it had just read that file
   from the server, and applies the kept text as one edit. The Tab has its
   unsaved mark. One Undo returns to the base.
2. ede reads the server's file and compares:

   | The server's file is | Then |
   | --- | --- |
   | The same as the base | Status: `Restored your kept edits to NAME`. Save works as usual. |
   | The same as the text of the cut-off save | That save had happened. Its text becomes the base, the kept text stays on top of it as unsaved edits, and the status is the same. Save works as usual. |
   | The same as the kept text | The edits are already there (someone made the same change, or the cut-off save wrote exactly this text). The Tab is clean: `NAME on web1 already has your kept edits`. |
   | A regular file that differs from all of them | Status: `Restored your kept edits to NAME. The file changed on web1 meanwhile, Save asks before it replaces it.` The Tab gets the mark *changed meanwhile*, and what ede just read becomes the *warned version*. Save then asks: see [Save after the file changed](#save-after-the-file-changed). |
   | Gone | Status: `Restored your kept edits to NAME. The file is gone from web1, Save As writes it again.` The Tab gets the mark, without a warned version. |
   | Not to be compared: no longer a regular file, reached through a link that now leads elsewhere, or the read is refused or fails | Status: `Restored your kept edits to NAME. The file on web1 could not be compared (REASON), so Save will not replace it.` REASON is `not a regular file`, `its link leads elsewhere`, or the text stage 07 gives for a failed read. The Tab gets the mark, without a warned version. |

   In the first three cases ede notes the values the server's file has
   **now** (size, time, permissions, owner, group) for the next save's
   check; the content was just compared in full, and a time that moved
   without a change of content must not cause a conflict.

3. The check in step 2 waits like any other request when the connection
   drops again.

- Until then the Tab's name carries the unsaved mark in the strip and the
  Tabs pane, also while the Session is not connected.
- When the stored files do not pass their check (length and CRC-32) or one
  is missing, the Tab opens from the server and the status reads `The kept
  edits to NAME could not be read and were left in the profile`. Nothing is
  deleted, until the user discards them or keeps newer edits to the file.

**How kept edits end.** The row stops pointing to them, and the store
removes them, when:

- the Tab is saved to the server (by Save or by Overwrite), or by Save
  As, **by an Instance that had restored them into the Tab**. A save by
  another Instance, which had
  the Tab loaded without them, writes that Instance's text and leaves
  the kept edits kept. So does a save of an older text than the kept one,
  such as a save that was cut off and turns out to have arrived;
- step 2 finds the server's file equal to the kept text;
- the user discards: closing the Tab asks `This Tab has kept edits that
  are not on web1. Discard them?` with `[Save Copy to This Computer…]
  [Discard] >Cancel<`; closing the Session lists them in the Close
  Session dialog as it lists unsaved Tabs, with the line `N Tabs have
  kept edits that are not on web1. Closing discards them.` Save Copy
  writes the copy and returns to the question;
- the user quits again in the same situation and keeps again: the newer
  text replaces the older.

Until one of these, the stored files stay. If ede crashes after the
edits came back, the next Reconnect brings back the text as it was last
kept. Edits made after that and never kept are lost with the crash, as
unsaved edits to any named file are. *(No longer: [stage
11b](11b_unsaved_edits_after_a_crash.md) backs them up.)*

**Several windows.** Kept edits belong to the Tab's row. Each Instance
that loads the Tab while the row has them restores them into its own
copy. The first save by such an Instance ends them, and another window's
later save meets the conflict check, as two windows on one file do today.
An Instance that had the Tab loaded before the edits were kept (a second
window that stayed open while the first quit) does not get them and does
not end them. The mark *changed meanwhile* and the warned version are each
Instance's own. When two Instances have the mark and one overwrites, the
other's Save finds that the file changed again and asks anew.

## Save after the file changed

The user decided that kept edits can be put over a file that changed on
the server meanwhile, in one deliberate step ([decision
25](overview.md#by-the-user)). Only a Tab with the mark *changed
meanwhile* gets this choice. Every other conflict of a server Tab (stages
07 and 08) and every conflict on this computer keeps the three choices of
0.4.0.

**The mark** is set by step 2 of "Coming back" in its last three rows,
for the Tab in this Instance. It is not saved: the kept edits stay kept,
so the next Reconnect after a quit or a crash compares and warns again.
It ends when this Instance saves the Tab (by Overwrite or by Save As) or
closes it. From then on the Tab is like any other server Tab. After
Discard at Quit and Cancel at a later question the Tab still has the text
and the mark, and Save asks.

**The warned version** is the server's file as the user was last told
about it: its bytes, its path as `REALPATH` answered, and its size, time,
permissions, owner and group. The bytes are in a file of their own in the
Instance's `work` folder (stage 01), outside the folder of the Tab's
document. ede opens that file only to write it and to compare with it,
and closes it again. The rest is kept in memory with the mark. Step 2
sets the warned version, and each opening of the dialog below sets it
again. It is removed with the mark. Both stay with a Tab that sleeps: the
folder of a sleeping Tab's document still holds exactly the five files of
[stage 03](03_sleeping_tabs.md#every-working-file-keeps-a-name), and no
descriptor is open for the Tab.

While the mark is set:

- **Save writes nothing.** It reads what the server has at the Tab's path
  now and opens the dialog. While the Connection is not Connected, the
  Save waits as stage 08 says and asks when the Connection is back.
- At Quit, **Save** for such a Tab opens the dialog too and the quit
  stops, as a conflict stops it in 0.4.0.
- The check for changes by others never refreshes the Tab, also when Undo
  has returned its text to the base.

### The dialog

When the server has a regular file at the Tab's path, the link (if any)
still leads where it led, and ede has read the file in full:

```text
┌ Save conflict — work retained ───────────────────────────────────────┐
│app.conf changed on web1 while your edits were kept.                  │
│On web1 now: 1,204 bytes, changed 2026-12-24 11:02.                   │
│Your edits are still in this Tab. Overwrite puts your text over the   │
│file. The change made meanwhile is lost.                              │
│ >Keep Editing<  [Open Saved Version]  [Save As]  [Overwrite]         │
└──────────────────────────────────────────────────────────────────────┘
```

- First line: `NAME changed on web1 while your edits were kept.` When
  there was a warned version and what ede read now differs from it in
  bytes or in a noted value: `NAME changed again on web1.`
- Second line: the size and the time of what ede just read, the time in
  this computer's local time to the minute. This is the version the
  dialog is about; it becomes the warned version.
- The other lines are as shown.
- The buttons stand in this order. **Keep Editing has the focus every
  time the dialog opens**, also when it opens again after a further
  change. Enter and Escape therefore keep editing.
- **Overwrite** has no key of its own. It acts only on a click, or on
  Enter or Space while it has the focus, and the focus reaches it only
  when the user moves it there. So no single key press in the editor or
  in the dialog replaces a file. Its label is red, like Discard All and
  Delete.
- There is no second question after Overwrite: this dialog is the
  question.
- The row of four as drawn above needs 61 cells inside the border. A
  dialog narrower than 63 columns, its border included, uses the two rows
  of 0.4.0's narrow form: Keep Editing above, the other three below in
  this order.
- In a terminal of fewer than 12 rows the dialog uses every row. Where the
  text has no room it is shorter: `NAME changed on web1. Overwrite loses
  that change.` and `Now: 1,204 bytes, changed 2026-12-24 11:02.` Long names
  are cut there.
- **Keep Editing** closes the dialog and changes nothing. **Open Saved
  Version** and **Save As** are those of
  [stage 07](07_server_files.md#conflicts).

When the server has nothing that Overwrite could replace, the dialog has
the three buttons of 0.4.0 and no Overwrite. Its first line gives the
reason, the second reads `Your edits are still in this Tab. Save As
writes them to a file on web1.`

| The server has | First line |
| --- | --- |
| No file at the path | `NAME is gone from web1.` |
| Something that is not a regular file | `NAME on web1 is not a regular file any more.` |
| A link that now leads elsewhere | `The link NAME on web1 leads elsewhere now.` |
| A file ede can not read in full | `NAME on web1 could not be read: REASON.` |

The mark stays, and the warned version is dropped. A later Save looks
again, so a file that is back gets the dialog with Overwrite. A file that
is gone is not made again by Overwrite: Save As under the same name does
that, as the name is free.

### Overwrite

Overwrite is a save of [stage 07](07_server_files.md#saving) with every
step of it, and with one difference: where steps 1 and 7 compare the
server's file with what ede noted for the Tab, they compare it with the
**warned version**. So ede replaces the version the dialog named and no
other. A second Save can have found, and warned about, another version while
the dialog for the first one was on its way to the screen. Each warning
therefore has a number, and Overwrite is for the version with that of its
dialog.

- Step 1: `REALPATH` must answer the warned version's path, `LSTAT` must
  show a regular file with its size, time, permissions, owner and group,
  and the bytes ede reads must equal its bytes.
- Step 2 judges the file as it is now: a second hard link, special
  permission bits, an ACL or an unusable answer refuse with their texts,
  and so does a server without `posix-rename@openssh.com`.
- Step 5 gives the new file the permissions, owner and group of the file
  it replaces, which are the warned version's and not the base's.
- Steps 3, 4, 6, 8 and 9 are unchanged: room, a new `.ede-save-` file
  beside the old one, the sync and the close, one swap, the confirmation.
  Step 7 takes its lock as in stage 07 and keeps it through step 9.
- The text written is the Tab's text as it stands when Overwrite is
  pressed: the kept text with every edit made since.

**When it succeeds.** Status: `Saved NAME to web1 over the changed
file`.

- The Tab's saved version is the text written, and ede notes the values
  of step 9 for the next save. The unsaved mark is gone.
- The undo history stays whole. Undo still steps back through the edits
  to the base's text, and a Tab undone that way has its unsaved mark, as
  after any save.
- The kept edits end: the row stops pointing to the stored files and the
  store removes them.
- The mark and the warned version end. A later conflict of this Tab has
  three buttons.

**When the file is no longer the warned version** (step 1 or step 7
finds a difference): nothing is replaced, and ede removes its new file.
ede reads what the server has now and the dialog opens again, with
`changed again` and Overwrite when there is a regular file it could
read, else with three buttons and the reason. A second Overwrite then
replaces that newer version, after the user was told about it.

**When a step fails otherwise** (no room, permissions that can not be
carried, a file ede does not replace): as for any save of stage 07.
Nothing is replaced, and the Tab keeps its edits, the mark and the kept
edits.

**When the connection drops.** An Overwrite is never made later by
itself: the press was given for one version at one moment.

- Not Connected when Overwrite is pressed, or cut before the swap was
  sent: nothing is replaced and nothing waits. Status: `Overwrite of NAME
  did not happen: web1 is not connected. Save again when it is back.` The
  Tab keeps its edits, the mark and the kept edits. The unfinished
  `.ede-save-` file is removed at the next login (stage 07).
- Cut after the swap was sent, before its answer or the confirmation
  arrived: the uncertain save of [stage
  08](08_dropped_connections.md#a-save-that-was-cut-off), with its
  status. After the reconnect ede reads the server's file and compares:

  | The server's file is | Then |
  | --- | --- |
  | The text ede was writing | The Overwrite happened: everything under "When it succeeds". |
  | Still the warned version | It did not happen and is not tried again. Status: `Overwrite of NAME did not happen. Save again to be asked again.` |
  | Anything else, or gone, or another file to which the path leads by now | The dialog opens again, as when the file is no longer the warned version. |

- At Quit, an Overwrite that was cut off and not yet checked counts as
  any cut-off save: Keep Edits stores the text it was writing as the
  third file, and "Coming back" tells whether it had happened.

## Saved state

- A Tab with kept edits is written as a new kind of Tab row, `5`: the
  path, the two or three stored files (creator, object and length each, as
  a scratch names its content), their CRC-32 values, the format, and the
  noted values. It exists only in Sessions on a target, which ede 0.4.x
  already refuses.
- The audit accepts kind `5` only in a Session on a target. A stored file
  that is missing does not refuse the profile: it is told when the Tab is
  shown, like one that is damaged. The sweep keeps files that a row points
  to.

## Quit and kill in every state

*Since [stage 11b](11b_unsaved_edits_after_a_crash.md) no unsaved edits are lost
in the last column: they become kept edits.*

| State of the Connection | Quit | `kill -9` or a crash |
| --- | --- | --- |
| Connected, nothing unsaved | Quits. | The same result. |
| Connected, unsaved server Tabs | Save / Discard / Cancel per Tab. | Unsaved edits are lost. |
| Reconnecting, Paused, Needs you or Disconnected, unsaved server Tabs | Keep Edits / Discard / Cancel per Tab. | Unsaved edits are lost; edits kept earlier stay. |
| A save waits or was cut off | Counts as unsaved (row above). | The server's file is whole: the old text or the new (stage 07). |
| Not connected since launch | Quits; nothing is loaded, kept edits stay kept. | The same result. |

In every case: no `ssh` started by ede survives it (stage 06; on macOS
an `ssh` that had not logged in yet when ede was killed stays until the
server ends the login, 2 minutes with the usual settings), working
files are removed at exit or at the next start (stage 01), what ede
remembered is gone, and the next launch shows the Sessions not connected.

## README

"Sessions": a part on servers after a restart (dimmed, Reconnect per
Session, nothing connects by itself). "Quit": keeping edits, where they
are stored, the outcomes when they come back, that Save asks before it
replaces a file that changed meanwhile, what Overwrite does and that
only kept edits have it, how they end, Save Copy to This Computer as the
way to get kept text out without the server, and that a crash still loses
edits that were never kept.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | **Nothing connects at launch.** A profile with three Sessions on two targets starts no `ssh` process (counted) and sends nothing to the test proxy for 30 seconds, also when the Session shown at launch is a server's. |
| C2 | **Dimmed and waiting.** Interface tests of the page (counts, kept edits, folder), the dimmed strip, Tabs pane and Sessions pane rows, the header, the folder panel's line; typing changes nothing; untitled and HTTP(S) Tabs of the Session show the page too. |
| C3 | **Reconnect per Session.** Reconnect of one Session on web1 leaves a second Session on web1 not connected; the second one's Reconnect makes no new login (one `ssh` process). Reconnect from the pane does not switch. A failed login keeps the page with the text. After Reconnect the Tab on screen loads and the others load when shown. |
| C4 | **No schedule before Reconnect.** With the server refused, a not connected Session makes no attempt for an hour of controlled clock. |
| C5 | **Rename, close, move while not connected** work and send nothing. |
| C6 | **Keep and restore.** Cut the connection, edit two server Tabs, Quit, Keep Edits for both; the profile holds the four stored files, synced (fault hook order: files before row). Relaunch: both Tabs show the unsaved mark while not connected. Reconnect: each shows the kept text when shown, one Undo returns to the base, Save writes it, and the stored files are removed. |
| C7 | **The outcomes.** With the server's file unchanged, equal to the kept text, changed otherwise, and removed: each status text, the clean Tab in the second case, at Save the dialog with Overwrite in the third and the dialog with three buttons in the fourth; after Keep Editing the server's file is still as the other party left it. Replaced by a folder, reached through a redirected link, and made unreadable (`chmod 000`): the third status text with its reason and three buttons at Save. With the server's file unchanged in content but with a newer time (`touch`), the edits are restored and Save succeeds without a conflict. |
| C8 | **Cut-off save, then Quit.** A save cut after the swap was sent (both cases of stage 08's stand-in), then Quit with Keep Edits, relaunch, Reconnect: when the swap had happened the Tab is clean; when not, the edits are restored. **With further edits after the cut-off save**, then Quit and Keep: three files are stored; when the swap had happened, the Tab comes back with the saved text as its base and the further edits unsaved, and Save succeeds without a conflict; when not, the base is the old text and Save succeeds too. |
| C9 | **Discard and Cancel.** Discard at the question leaves no stored file. Cancel keeps ede running with the edits. Closing a Tab with kept edits asks and discards; Close Session lists them with its line. **Without the server:** in a not connected Session, with the server unreachable, Save Copy to This Computer writes a Tab's kept text and an untitled Tab's text to local files byte for byte, starts no `ssh`, and leaves the kept edits kept; the same from the discard question, which then is still open. |
| C10 | **Kept twice.** Keep, relaunch, Reconnect, edit further, cut, Quit, Keep: one pair of stored files, with the newer text. |
| C11 | **Crash after restore.** Keep, relaunch, Reconnect, show the Tab, `kill -9`: the next Reconnect restores the kept text again. |
| C12 | **Failures.** No room for the stored files: the question stays with the reason and nothing is half stored. A stored file shortened or with a flipped bit: the Tab opens from the server with its status text and the files stay. |
| C13 | **Every row of the table** "Quit and kill in every state", each ended by Quit and by `kill -9`, followed by a relaunch: Sessions not connected, no `ssh` left, working files gone after the next start, and the server's files whole. |
| C14 | **Saved state.** Round trip of Tab kind `5`; the audit refuses it in a local Session; a missing stored file is told as in C12; the sweep keeps referenced files and removes them once the row is plain again. |
| C15 | **Two Instances.** A second Instance opened while the first is connected shows the Session not connected until its own Reconnect. Both restore the same kept edits; after one saves, the other's save meets the conflict dialog. **A window that never had them:** Instances A and B have the Tab loaded, the connection is cut, A edits, quits and keeps; B reconnects and saves its own text: the row still has the kept edits and the stored files; A's relaunch and Reconnect restores them and reports that the file changed meanwhile; A's Save offers Overwrite. |
| C16 | **Nothing secret stored.** After a run with a remembered password and kept edits, the profile holds the kept text and no trace of the password (the search of stage 06). |
| C17 | Terminal tests: quit while cut with Keep Edits, relaunch, Reconnect from the Sessions pane, see the text, save. The same with the file changed on the server meanwhile: the status line, Save, the dialog, Enter (nothing replaced), Save again, the focus moved to Overwrite, Enter, and the server's file has the text. |
| C18 | **The dialog.** Interface tests with the file changed meanwhile: the three lines of text with the size and time of the server's file, the four buttons in their order, Overwrite in red, in one row in a terminal of 100 columns and in two rows (Keep Editing above the other three) in one of 60 columns. Keep Editing has the focus when the dialog opens and when it opens again. Enter, Escape and every other single key pressed on the fresh dialog (a table of all keys ede reads) leave the server's file untouched: the test proxy sees no request that writes. A Save key held down from the editor, repeating 50 times, replaces nothing. Overwrite acts on a click and on Enter or Space with the focus on it. At Quit, Save for the Tab opens the dialog and ede keeps running. The three-button form with each of its four first lines. |
| C19 | **Overwrite replaces.** The other party changed the content and the permissions (0640 where the base had 0644). Restore, type one more line, Save, Overwrite: the server's file is the Tab's text byte for byte (kept text and the new line), with mode 0640 and the other party's owner and group, no `.ede-save-` file is left, the status text is shown, the Tab is clean, Undo steps back to the base's text and sets the unsaved mark, the stored files are gone and the row is plain, and a relaunch with Reconnect restores nothing. Then the other party changes the file again and the Tab is edited: Save gives three buttons. |
| C20 | **Only the warned version.** With fault hooks, the other party changes the file between the dialog's opening and the press: new content with a new time; new content with the same size and the same whole-second time; permissions only; and between steps 4 and 7. Each time nothing is replaced, the server's file is the other party's newest, no `.ede-save-` file is left, and the dialog opens again with `changed again`, the new size and time, and the focus on Keep Editing; Overwrite there replaces that version. A change between the restore and the first Save gives `changed again` in the first dialog. File removed, replaced by a folder, link redirected, `chmod 000` between the opening and the press: three buttons with the reason, nothing replaced and nothing created; with the file put back, the next Save offers Overwrite. |
| C21 | **The steps of a save, and drops.** The connection is cut at each step of an Overwrite (fault hook of stage 07): the server's file is byte for byte the warned version or the Tab's text, never anything else. For every cut before the swap was sent: the status text, and after restore no request that writes is sent for 2 minutes of controlled clock, the file is still the other party's, the Tab has its edits and the mark, the stored files are there, the leftover file is gone after the login, and Save asks again. Overwrite pressed while the proxy refuses: the same. For a cut after the swap was sent, each row of the table (the stand-in server decides whether the swap happened; in the third the other party writes during the cut). Then Quit with Keep Edits in the uncertain state, relaunch, Reconnect: clean when the swap had happened, restored with the warning when not. With a second hard link, a set-group-ID bit or an ACL on the changed file, and against a server without `posix-rename@openssh.com`, Overwrite refuses with the text of stage 07 and the file is untouched. |
| C22 | **Nothing else gets the button.** Three buttons, and no way to Overwrite, in: a conflict of a server Tab that never had kept edits (stage 07's C5); a waiting save after a drop (stage 08's C8); the third row of a cut-off save in the same run (stage 08's C9); a Tab whose kept edits were restored onto an unchanged file and whose file the other party changed afterwards; the second Instance of C15's first case; a file on this computer. |
| C23 | **Marks.** Two Instances restore the same kept edits onto a changed file; one overwrites; the other's Save shows `changed again` with the first one's text as the version, and its Overwrite replaces that. `kill -9` with the mark set: the next Reconnect warns again. With the mark set, one Undo (the text equals the base) and 12 seconds on screen: the Tab is not refreshed, and Redo brings the kept text back. A marked Tab that slept and woke still asks at Save. Save As from the dialog ends the mark and the kept edits. |
| Regression | The commands of stage 05; the 0.4.0 tests of Quit, Close Session and the Sessions pane. |

Mutation checks:

- With a login made at launch for a restored Session, C1 fails.
- With Reconnect of one Session also connecting its sibling, C3 fails.
- With the row written before the stored files are synced, C6's order
  check fails.
- With the comparison against the kept text removed, C7's second case
  and C8's first case fail.
- With stored files removed at restore instead of at the ending, C11
  fails.
- With any Instance's save ending kept edits, C15's last case fails (the
  kept text is gone).
- With the third stored file left out, C8's further-edits case meets a
  conflict.
- With the old noted values kept after a restore, C7's `touch` case
  meets a conflict.
- With Save Copy disabled while not connected, C9's last case fails.
- With the dialog opened with the focus on Overwrite, C18 fails (Enter
  replaces the file).
- With a key bound to Overwrite, C18's table of keys fails.
- With step 1 of Overwrite skipped, C20 fails: the other party's newest
  text is lost.
- With step 1 of Overwrite comparing size and time without the bytes,
  C20's same-second case fails.
- With step 7 of Overwrite comparing with the Tab's base, or skipped,
  C20's case between steps 4 and 7 fails.
- With Overwrite making a file where none is, C20's removed case fails.
- With the new file given the base's permissions, C19 fails.
- With the stored files or the mark left after an Overwrite, C19 fails.
- With a cut Overwrite queued like a waiting save, C21 fails: the file
  is replaced after the restore.
- With the swap of Overwrite done as remove-then-rename, C21 fails.
- With the button shown for every conflict of a server Tab, C22 fails.
- With the mark set whenever kept edits are restored, C22's fourth case
  fails.
- With the refresh check left on for a marked Tab, C23 fails.

## Implementation notes and amendments

Each item says what the first text of this stage said or left open, what is
built, and why. All of them are choices or findings of the implementation.
**The user has not seen them.** The body above is corrected where it said
something else. No approved rule and no decision of the user is changed.

### Sessions that wait

- **What waits.** A Session is connected in an Instance when the user has
  reconnected it there, made it there, or opened a file of its server in it.
  Every other Session on a server is not connected, whatever the Connection
  of the Instance does.
- **An HTTP(S) address** can not be opened from such a Session, for the
  reason that New can not: nobody would see the Tab.
- **Open Remote in such a Session** begins with the files of its server, as in
  any Session on a server, and logs in to list them. That does not connect the
  Session.
- **Another Session on the same server** can be trying to reconnect at the
  time. A Reconnect that fails is told on the page all the same, and the
  tries that go on do not connect the Session.
- **Keys in such a Session.** Letters, Paste and Undo do nothing and say
  nothing. Save, Find, Replace and New say `Not connected to web1. Use
  Reconnect.`

### Keeping

- **The third stored file** is there only when the text of the cut-off save
  is another one than the kept text. Otherwise the kept text tells the same.
  A Save As that was cut off is no save of the Tab's file and has none.
- **Discard keeps its place** in the question at Quit while Save and Keep
  Edits take turns with the connection. Otherwise a click on Keep Edits could
  meet Discard when the connection comes back at that moment.
- **Edits of another window.** When the row has kept edits that this Instance
  did not bring back, Keep Edits is refused with `Another window has kept
  edits to this file already`: the row has room for one text, and nobody
  would have been asked about the other one.
- **An error at the last step.** When the disk does not confirm the row, the
  question stays, as for any other failure. The row can have the edits
  nevertheless. The next Keep Edits replaces them, and so does Save.
- **Damaged edits** are replaced by newer ones, too. Without that, nobody
  could keep edits to that file.

### Coming back

- **The order.** ede reads the server's file first, so that the Tab appears
  once, with its text and its outcome together. It compares where the link
  leads, then the kept text, the base, and the text of the cut-off save.
- **One question, not two.** A Tab that has its edits back and
  is closed asks the usual question about unsaved changes, and its Discard
  ends the kept edits, too. The question about kept edits comes when the
  Tab has no unsaved change (its edits were undone, or the Session is not
  connected), or when another window kept them.
- **Discard at Quit** ends the kept edits only when this Instance has them in
  its text.
- **Close Session** counts a Tab with its unsaved files when the kept edits
  are in that text, and otherwise in both lines. When edits were kept after
  the dialog opened, the close is refused with `Session changed. Review Close
  again.`
- **When the profile can not be written** after a save, the kept edits stay
  on the row for now. The status line says so, and ede tries again each
  second and when it is quit.
- **After a rename in ede** in the path of the file, ede can not always know
  where the path should lead when there is a link in it. Then only a file with
  the same text counts as the same one. Any other `leads elsewhere`, and Save
  As writes the edits.
- **Save As in an Instance without the edits** takes them along with the row.
  They were made to another file then, and are compared with the new one.

### Overwrite

- **Space** presses the button like Enter. In the older dialogs of this kind
  it does nothing, and it still does nothing there, also not on the other
  three buttons.
- **Save As from the dialog** does what it does in every save conflict: it
  writes a copy, opens it, and loads the file again. When the file was gone
  and the user takes the same name, that is the same Tab, and it is saved.
- **Small terminals.** With 40 columns the label of the second button is
  `[Open Saved]`, so that all four fit in two rows.
- **A Tab whose edits are the base again** (after Undo) still has the mark,
  and Save asks as with edits.

### Not handled

- When another window keeps edits to a file, this one learns of it within a
  quarter of a second. A Tab that is closed here in between is closed without
  the question, and the kept edits go with it.
- A scratch can be recovered into a Session that is not connected. The page is
  shown instead of its text until the Reconnect. Save Copy to This Computer
  writes it to a file here.
- When a **Save As** was cut off and turns out to have arrived after newer
  edits were kept, the Tab has the new file, and the kept edits are compared
  with that. They come back, but Save asks, or refuses to replace the file.
- **40 columns.** The row of the Sessions pane has room for the dimmed name and
  `[Reconnect]`, and not for the words `not connected`.

### The copy of a large unnamed Tab

An older point was placed in this stage: the copy of a large unnamed Tab for
the next start was written in one go and waited for the disk only at its
end. On Linux what is not on the disk yet counts as ede's memory. It was
measured before anything was changed: a text of 1 GiB was copied five times
in a row by a test, twice on each of ten machines of GitHub, with 256 MiB
of memory. The kernel ended the test on one of the ten. `ObjectWriter` now
waits every 8 MiB, as every other writer does. After that the test passed
three times on each of ten machines. One of ten is weak evidence for the change by itself;
the test `little_of_a_copy_waits_for_the_disk` shows it without chance.

### After the reviews

Two separate reviews found these faults. Each one is fixed, with a test that
was seen to fail without the fix. The body above says how it is now.

- **A save of an older text ended newer kept edits.** The user typed, saved
  while the server was away, typed on, quit and chose Keep Edits. When the
  server came back while the question about another file was open, the older
  save was made, the kept edits were removed, and the newer text was
  nowhere.
- **Close Session discarded kept edits that nobody was told of:** those of
  another window when this one had unsaved changes to the same file, and
  those that were kept after the dialog had opened.
- **Overwrite could replace a version that its dialog did not name**, when
  Save was pressed twice and the file changed between the two.
- **After a rename in ede, a link that leads elsewhere now was not noticed**,
  and Overwrite was offered for the other file.
- **Reconnect gave no answer** while ede was trying to reconnect another
  Session on that server, and could connect the Session later by itself.
- Smaller ones: a failure to end kept edits was not told; a stored file with
  a read error kept its Tab from opening; in a terminal of 40 by 8 the dialogs
  hid what they are about; an HTTP(S) address opened a Tab that nobody could
  see; a Session closed while it connected was told as reconnected. Two
  lines of code that keep the mark had no test.

A second look at these fixes found more:

- **Keep Edits kept nothing and did not say so** when the edits had been undone
  in a Tab with the mark. Its text is unmodified then, and the server still has
  another one. Now it is stored, and Save asks after the next start.
- **Close Session did not count the edits that another window had kept within the
  last quarter of a second**, when the file had unsaved changes here too.
- When newer edits could not be kept, older kept ones outlasted a later save, and
  came back over it as unsaved. Each stored text now has its own end.
- A Reconnect that the user ended with Disconnect could give the reason of an
  earlier failure. In a terminal of 40 by 8, long names of the file and of the
  server left no room for the question.

### From the final checks

[Stage 12](12_final_checks.md) corrected these:

- **Close Session** of a Session that is not connected offers no **Save
  Individually**, which could not go on there. The dialog says `Reconnect to web1 to
  save them there.`
- **Closing an untitled Tab** in such a Session shows the dialog for kept edits,
  whose Save Copy to This Computer works without the server.
- **Enter** reconnects also on the page of a Session without Tabs.
- **`ede ssh://web1/folder`** with a Session that has that folder: an open Sessions
  pane listed the Session that ede had made for the launch and then given up.
- **An Overwrite that was cut off at the swap** was taken for done when the path led to
  another file with the same text by then. Now it has to lead to the file of the warning.
  After a rename in the path in ede, that is the place where the Overwrite had found it.
- **Overwrite follows a rename** in its path in ede also when the path goes through a
  link. Before, it took the file for another one, and the user was asked again. A Save
  between the rename and the Overwrite still says that the link leads elsewhere (see
  "After a rename in ede" above).

## Validation record

Status: implemented on `stage/quit_and_reopen` at `0.5.0-dev.11`, based on
`4e86cd5` of `feat/ssh-and-unlimited-tabs`.

The checks ran on Linux with OpenSSH_9.6p1. The results and the planted
faults are the implementer's.

### Tests for each check

"document" is `mod tests` of
[`src/document/kept.rs`](../../../src/document/kept.rs), "profile" that of
[`src/recovery/catalog/registry/kept.rs`](../../../src/recovery/catalog/registry/kept.rs),
"editor" is
[`src/editor/servers/tests/kept.rs`](../../../src/editor/servers/tests/kept.rs),
"reopened" and "window" are
[`reopened.rs`](../../../src/runtime/server_files/reopened.rs) and
[`kept.rs`](../../../src/runtime/server_files/kept.rs) in
`src/runtime/server_files`, which run the whole program with a screen, and
"terminal" is [`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs).

| Check | Tests |
| --- | --- |
| C1, C2, C3 | reopened: `each_session_waits_for_its_own_reconnect`, `a_session_with_a_folder_waits`, `a_reconnect_that_fails_keeps_the_page`. window: `edits_are_kept_at_quit`. editor: `a_tab_in_a_waiting_session_takes_no_letters`. |
| C4 | reopened: `a_reconnect_that_fails_keeps_the_page`. |
| C5 | reopened: `a_waiting_session_can_be_renamed_and_closed`. |
| C6 | window: `edits_are_kept_at_quit`, `the_question_at_quit_follows_the_connection`. editor: `edits_are_kept_and_come_back`, `keeping_waits_for_a_save_that_runs`. profile: `kept_edits_are_stored_until_they_end`. |
| C7 | document: `the_file_on_the_server_decides_what_kept_edits_become`. editor: `the_file_can_have_changed_meanwhile` (`chmod 000` not as root), `edits_that_are_there_already_end`. |
| C8 | document: `edits_of_a_save_that_was_cut_off_find_out_what_became_of_it`. editor: `a_save_that_was_cut_off_is_known_after_a_quit`. window: `a_save_at_quit_that_is_cut_off_can_be_kept`. |
| C9 | editor: `kept_edits_can_be_discarded`, `a_tab_with_its_edits_back_asks_once`, `a_session_goes_with_its_kept_edits`, `kept_text_can_be_copied_without_the_server`. window: `closing_a_tab_with_kept_edits_asks`, `the_file_menu_copies_what_is_stored`, `a_session_is_closed_with_its_kept_edits`. |
| C10, C11 | editor: `edits_stay_kept_until_they_are_saved`. document: `edits_can_be_kept_again`. |
| C12 | editor: `edits_that_can_not_be_stored_are_not_kept`, `damaged_edits_stay_in_the_profile`. document: `damaged_edits_are_not_shown`. profile: `a_missing_text_is_noticed`, `a_failed_keep_leaves_nothing`. window: `the_question_says_why_edits_are_not_kept`. |
| C13 | terminal: `ssh_ede_ends_in_every_state`. |
| C14 | profile: `kept_edits_round_trip`, `a_tab_of_this_computer_has_no_kept_edits`, `kept_edits_follow_their_tab`, `kept_edits_are_stored_until_they_end`. |
| C15 | editor: `two_windows_bring_the_same_edits_back`, `a_window_without_the_edits_does_not_end_them`, `a_window_hears_that_kept_edits_ended`, `an_older_look_at_the_list_does_not_end_kept_edits`. profile: `kept_edits_of_another_window_are_not_replaced`. |
| C16 | terminal: `ssh_kept_edits_come_without_a_password`. |
| C17 | terminal: `ssh_kept_edits_come_back`. |
| C18 | window: `the_warning_before_a_changed_file_is_replaced`, `overwrite_is_a_button_to_press`, `no_key_alone_replaces_a_changed_file`, `quit_stops_at_the_warning`, `a_warning_without_overwrite`. `a_double_click_answers_one_question` in `src/app/clicks.rs`. |
| C19 | document: `an_overwrite_replaces_the_version_of_the_warning`. editor: `an_overwrite_replaces_the_changed_file`. window: `overwrite_is_a_button_to_press`. |
| C20 | document: `only_the_version_of_the_warning_is_overwritten`, `an_overwrite_makes_no_new_file`. editor: `an_overwrite_asks_again_about_another_file`. |
| C21 | document: `an_overwrite_can_be_cut_at_every_step`, `an_overwrite_refuses_what_a_save_refuses`, `edits_of_a_save_that_was_cut_off_find_out_what_became_of_it`. editor: `an_overwrite_does_not_wait`, `an_overwrite_that_was_cut_off_is_checked`. window: `overwrite_does_not_wait_for_the_server`. |
| C22 | editor: `the_mark_is_each_windows_own`, `an_overwrite_replaces_the_changed_file`. window: `overwrite_is_a_button_to_press`. |
| C23 | editor: `the_mark_is_each_windows_own`, `a_marked_tab_is_not_refreshed`. document: `a_mark_stays_until_the_document_is_saved`. |

The copy of a large text: `little_of_a_copy_waits_for_the_disk` in
`src/recovery/catalog/registry/tabs.rs`.

### Planted faults

Run on 2026-12-29. Each fault was noticed by the tests named, or by these and
others.

| Fault | Tests that failed |
| --- | --- |
| A Session is connected when it is shown after the start | all of "reopened" |
| Reconnect connects the other Sessions on that server | `each_session_waits_for_its_own_reconnect` |
| The row is written before the stored files are synced | `kept_edits_are_stored_until_they_end` |
| No comparison with the kept text | `edits_that_are_there_already_end`, `edits_of_a_save_that_was_cut_off_find_out_what_became_of_it` |
| The stored files go when the edits come back | `edits_stay_kept_until_they_are_saved` and 7 more |
| A save by any Instance ends kept edits | `a_window_without_the_edits_does_not_end_them` |
| No third stored file | `a_save_that_was_cut_off_is_known_after_a_quit` |
| The next save compares with the values from before the quit | `the_file_can_have_changed_meanwhile` |
| Save Copy is disabled while not connected | `the_file_menu_copies_what_is_stored` |
| The dialog opens with the focus on Overwrite | `no_key_alone_replaces_a_changed_file` and 5 more |
| A key presses Overwrite | `no_key_alone_replaces_a_changed_file` |
| Overwrite skips step 1, with or without step 7 | `only_the_version_of_the_warning_is_overwritten`, `an_overwrite_makes_no_new_file` |
| Overwrite does not compare the bytes | `only_the_version_of_the_warning_is_overwritten` |
| Overwrite skips step 7 | the same, `an_overwrite_can_be_cut_at_every_step` |
| Overwrite makes a file where none is | `an_overwrite_makes_no_new_file` |
| The new file has the base's permissions | `an_overwrite_replaces_the_version_of_the_warning` |
| The stored files, or the mark, stay after an Overwrite | `an_overwrite_replaces_the_changed_file` |
| An Overwrite waits for its server | `an_overwrite_does_not_wait`, `overwrite_does_not_wait_for_the_server` |
| The old file is removed before the new one gets its name | `an_overwrite_can_be_cut_at_every_step` |
| Every conflict has the button | `overwrite_is_a_button_to_press` |
| The mark is set whenever edits come back | `edits_are_kept_and_come_back` and 8 more |
| A marked Tab is refreshed | `a_marked_tab_is_not_refreshed` |

After the reviews, 17 more were planted in the fixes:

| Fault | Test that failed |
| --- | --- |
| Any save ends the kept edits | `an_older_save_does_not_end_kept_edits` |
| Saves that wait go on after Keep Edits | the same, `a_save_waits_on_when_nothing_is_kept` |
| They are lost when nothing could be kept | `a_save_waits_on_when_nothing_is_kept` |
| A failure to end kept edits is not told, or not tried again at Quit | `kept_edits_that_do_not_go_are_told` |
| A close does not compare the kept edits: in the window, in the profile | `a_session_says_which_edits_go_with_it`, `kept_edits_follow_their_tab` |
| The edits of another window are not counted | `a_session_says_which_edits_go_with_it` |
| Overwrite takes the last version, whatever its dialog named | `an_overwrite_is_for_the_warning_that_was_seen` |
| After a rename every file is the same one | `a_link_after_a_rename_leads_elsewhere` |
| A read error ends the opening | `damaged_edits_are_not_shown` |
| A Reconnect waits for the tries of another Session | `a_reconnect_beside_a_lost_session_ends` |
| A closed Session is still connected | `a_session_can_be_closed_while_it_connects` |
| Replace All drops the mark | `replace_all_keeps_the_mark` |
| A marked document can be refreshed | `a_mark_stays_until_the_document_is_saved` |
| The dialog is cut in a small terminal | `the_warning_before_a_changed_file_is_replaced` |
| An HTTP(S) address opens in a waiting Session | `each_session_waits_for_its_own_reconnect` |

And in the fixes of the second look:

| Fault | Test that failed |
| --- | --- |
| Undone edits are not kept beside a changed file | `undone_edits_are_kept_beside_a_changed_file` |
| Kept edits stay when a save has written them meanwhile | `edits_that_arrive_while_they_are_kept_end` |
| Older kept edits outlast a save after a Keep that failed | `a_failed_keep_leaves_older_kept_edits_as_they_were` |
| Nothing is tried again when ede really quits | `kept_edits_that_do_not_go_are_told` |
| Close Session counts from what this window knows | `a_session_says_which_edits_were_just_kept` |
| An earlier failure stays after a new login | `a_reconnect_tells_how_it_ended_itself` |
| Long names are not shortened: in one dialog, in the other | `long_names_leave_room_for_the_question` |

Two more changed nothing that a test could see: when texts that have ended stay
in the window's own list, and when a text of which the user was told that it is
not kept ends with the others.

Of the first list, two were not noticed at first. The order of the row and the
stored files was only checked for the files themselves, not for their names in
the folder, and nothing pressed Save Copy in the menu. Both tests are there now.
