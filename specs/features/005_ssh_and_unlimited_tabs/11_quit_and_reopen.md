# 11 — Quit and reopen

Stage version `0.5.0-dev.11`. Base `feat/ssh-and-unlimited-tabs` with stage 10
merged. Implementation branch `stage/quit_and_reopen`.

## Outcome

When ede is reopened, a server's Sessions are listed with dimmed names and
are **not connected**. ede connects to none of them by itself. Each has a
**Reconnect** button, and each must be reconnected before it can be used.
When the user quits while a server is not connected, unsaved edits to that
server's files can be **kept**: they are stored on this computer and come
back when the Session is reconnected. ede never writes them over a file
that changed on the server meanwhile: Save then stops with the choices of
a save conflict.

This replaces the "Until stage 11" texts of stages 07 and 08.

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
│Quit — web1:/etc/nginx/nginx.conf                                     │
│web1 is not connected, so this file cannot be saved now. Keep Edits   │
│stores your text on this computer until you reconnect the Session.    │
│ >Keep Edits<  [Discard]  [Cancel]                                    │
└──────────────────────────────────────────────────────────────────────┘
```

- **Keep Edits** has the focus. **Discard** drops the edits (and a waiting
  save). **Cancel** stops quitting, as today.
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
   | Different from all of them, or gone | Status: `Restored your kept edits to NAME. The file changed on web1 meanwhile, so Save will not replace it.` Save then stops with the conflict dialog of stage 07 (**Keep Editing**, **Open Saved Version**, **Save As**). There is no choice that writes over the changed file, as there is none in 0.4.0. |

   In the first three cases ede notes the values the server's file has
   **now** (size, time, permissions, owner, group) for the next save's
   check; the content was just compared in full, and a time that moved
   without a change of content must not cause a conflict.

3. The check in step 2 waits like any other request when the connection
   drops again.

- Until then the Tab's name carries the unsaved mark in the strip and the
  Tabs pane, also while the Session is not connected.
- When the stored files do not pass their check (length and CRC-32), the
  Tab opens from the server and the status reads `The kept edits to NAME
  could not be read and were left in the profile`. Nothing is deleted.

**How kept edits end.** The row stops pointing to them, and the store
removes them, when:

- the Tab is saved to the server, or by Save As, **by an Instance that
  had restored them into the Tab**. A save by another Instance, which had
  the Tab loaded without them, writes that Instance's text and leaves the
  kept edits kept;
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
unsaved edits to any named file are.

**Several windows.** Kept edits belong to the Tab's row. Each Instance
that loads the Tab while the row has them restores them into its own
copy. The first save by such an Instance ends them, and another window's
later save meets the conflict check, as two windows on one file do today.
An Instance that had the Tab loaded before the edits were kept (a second
window that stayed open while the first quit) does not get them and does
not end them.

## Saved state

- A Tab with kept edits is written as a new kind of Tab row, `5`: the
  path, the two or three stored files (creator, object and length each, as
  a scratch names its content), their CRC-32 values, the format, and the
  noted values. It exists only in Sessions on a target, which ede 0.4.x
  already refuses.
- The audit accepts kind `5` only in a Session on a target and requires
  every stored file it names to exist. The sweep keeps files that a row points to.

## Quit and kill in every state

| State of the Connection | Quit | `kill -9` or a crash |
| --- | --- | --- |
| Connected, nothing unsaved | Quits. | The same result. |
| Connected, unsaved server Tabs | Save / Discard / Cancel per Tab. | Unsaved edits are lost. |
| Reconnecting, Paused, Needs you or Disconnected, unsaved server Tabs | Keep Edits / Discard / Cancel per Tab. | Unsaved edits are lost; edits kept earlier stay. |
| A save waits or was cut off | Counts as unsaved (row above). | The server's file is whole: the old text or the new (stage 07). |
| Not connected since launch | Quits; nothing is loaded, kept edits stay kept. | The same result. |

In every case: no `ssh` started by ede survives it (stage 06), working
files are removed at exit or at the next start (stage 01), what ede
remembered is gone, and the next launch shows the Sessions not connected.

## README

"Sessions": a part on servers after a restart (dimmed, Reconnect per
Session, nothing connects by itself). "Quit": keeping edits, where they
are stored, the outcomes when they come back, that Save never replaces a
file that changed meanwhile, how they end, Save Copy to This Computer as
the way to get kept text out without the server, and that a crash still
loses edits that were never kept.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | **Nothing connects at launch.** A profile with three Sessions on two targets starts no `ssh` process (counted) and sends nothing to the test proxy for 30 seconds, also when the Session shown at launch is a server's. |
| C2 | **Dimmed and waiting.** Interface tests of the page (counts, kept edits, folder), the dimmed strip, Tabs pane and Sessions pane rows, the header, the folder panel's line; typing changes nothing; untitled and HTTP(S) Tabs of the Session show the page too. |
| C3 | **Reconnect per Session.** Reconnect of one Session on web1 leaves a second Session on web1 not connected; the second one's Reconnect makes no new login (one `ssh` process). Reconnect from the pane does not switch. A failed login keeps the page with the text. After Reconnect the Tab on screen loads and the others load when shown. |
| C4 | **No schedule before Reconnect.** With the server refused, a not connected Session makes no attempt for an hour of controlled clock. |
| C5 | **Rename, close, move while not connected** work and send nothing. |
| C6 | **Keep and restore.** Cut the connection, edit two server Tabs, Quit, Keep Edits for both; the profile holds the four stored files, synced (fault hook order: files before row). Relaunch: both Tabs show the unsaved mark while not connected. Reconnect: each shows the kept text when shown, one Undo returns to the base, Save writes it, and the stored files are removed. |
| C7 | **The outcomes.** With the server's file unchanged, equal to the kept text, changed otherwise, and removed: each status text, the clean Tab in the second case, and the conflict dialog at Save in the third and fourth, after which the server's file is still the other party's. With the server's file unchanged in content but with a newer time (`touch`), the edits are restored and Save succeeds without a conflict. |
| C8 | **Cut-off save, then Quit.** A save cut after the swap was sent (both cases of stage 08's stand-in), then Quit with Keep Edits, relaunch, Reconnect: when the swap had happened the Tab is clean; when not, the edits are restored. **With further edits after the cut-off save**, then Quit and Keep: three files are stored; when the swap had happened, the Tab comes back with the saved text as its base and the further edits unsaved, and Save succeeds without a conflict; when not, the base is the old text and Save succeeds too. |
| C9 | **Discard and Cancel.** Discard at the question leaves no stored file. Cancel keeps ede running with the edits. Closing a Tab with kept edits asks and discards; Close Session lists them with its line. **Without the server:** in a not connected Session, with the server unreachable, Save Copy to This Computer writes a Tab's kept text and an untitled Tab's text to local files byte for byte, starts no `ssh`, and leaves the kept edits kept; the same from the discard question, which then is still open. |
| C10 | **Kept twice.** Keep, relaunch, Reconnect, edit further, cut, Quit, Keep: one pair of stored files, with the newer text. |
| C11 | **Crash after restore.** Keep, relaunch, Reconnect, show the Tab, `kill -9`: the next Reconnect restores the kept text again. |
| C12 | **Failures.** No room for the stored files: the question stays with the reason and nothing is half stored. A stored file shortened or with a flipped bit: the Tab opens from the server with its status text and the files stay. |
| C13 | **Every row of the table** "Quit and kill in every state", each ended by Quit and by `kill -9`, followed by a relaunch: Sessions not connected, no `ssh` left, working files gone after the next start, and the server's files whole. |
| C14 | **Saved state.** Round trip of Tab kind `5`; the audit refuses it in a local Session and with a missing stored file; the sweep keeps referenced files and removes them once the row is plain again. |
| C15 | **Two Instances.** A second Instance opened while the first is connected shows the Session not connected until its own Reconnect. Both restore the same kept edits; after one saves, the other's save meets the conflict dialog. **A window that never had them:** Instances A and B have the Tab loaded, the connection is cut, A edits, quits and keeps; B reconnects and saves its own text: the row still has the kept edits and the stored files; A's relaunch and Reconnect restores them and reports that the file changed meanwhile. |
| C16 | **Nothing secret stored.** After a run with a remembered password and kept edits, the profile holds the kept text and no trace of the password (the search of stage 06). |
| C17 | Terminal tests: quit while cut with Keep Edits, relaunch, Reconnect from the Sessions pane, see the text, save. |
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

## Validation record

Status: pending. Design draft; no check has been run.
