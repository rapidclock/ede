# 08 — Dropped connections

Stage version `0.5.0-dev.8`. Base `feat/ssh-and-unlimited-tabs` with stage 07
merged. Implementation branch `stage/dropped_connections`.

## Outcome

When the connection to a server drops, the user keeps working: typing,
undo, Find and everything else that needs only the working copy carry on.
ede reconnects by itself on the agreed schedule. Save, opening a file and
listing a folder wait and then finish. A save that was cut off is checked
against the server's file before ede reports anything. The user can
disconnect and reconnect by command.

This replaces the "Until stage 08" behaviour of stage 07.

## States of a Connection

One Connection serves all Sessions of an Instance on a target, so they
share its state.

| State | Meaning | Shown after the Session's name |
| --- | --- | --- |
| Connected | Logged in. | nothing |
| Reconnecting | The connection dropped; ede is trying, or waiting for the next try. | `(reconnecting)` |
| Paused | An hour passed without a connection; ede stopped trying. | `(paused)` |
| Needs you | Logging in needs an answer or a decision of the user. | `(needs you)` |
| Disconnected | The user disconnected. | `(disconnected)` |

- These states begin with the first drop. A server that ede has never
  reached in this Instance has no state and no word: a first login that
  fails is not tried again (stage 07).
- The word follows the Session's name on the button of the first row and
  in the Sessions pane: `site @ web1 (reconnecting)`. Messages and
  questions name the Session without it. A long name gives way to the word.
  Where fewer than 4 cells would be left for the name on the button (a
  window of about 50 columns or less), the button has no word; the pane
  has it.
- In the Sessions pane the row also shows, dim, what is going on, and a
  **[Reconnect]** button in every state but Connected:

```text
┌ Sessions ────────────────────────────────────────────────────────────────────┐
│  default                                                                     │
│> site @ web1 (reconnecting)     lost 3 min ago · next try in 12 s[Reconnect]│
│  logs @ db-staging (needs you)     the server asks for a password [Reconnect]│
│  Session 4 @ backup (paused)       no connection for 1 hour       [Reconnect]│
```

  The dim texts: `lost N s|min ago · trying now`, `lost N s|min ago · next
  try in N s|min`, `no connection for 1 hour`, the reason of Needs you
  (below), `disconnected by you`. `[Reconnect]` on a Reconnecting row
  tries at once. In a row that is too short for all of it, `lost … ago`
  goes first, then the dim text ends in `…`; the word and the button
  stay the longest.

## When a connection counts as dropped

- The `ssh` process of the Connection ends, or its pipes close, for any
  reason. `ssh` itself ends a silent connection after the time set in
  Settings > SSH ([stage 05](05_ssh_settings.md#connection)), and at once
  when the network reports the connection gone. Stage 06 tells this as
  the last event of the Connection, `Dropped`, with the reason. An end
  that ede or the user asked for is `Ended` with Cancelled and is no
  drop.
- The oldest request in flight has no answer, and no part of one, for 60
  seconds, or for as long as `ssh` itself waits when that is longer (stage
  07).
- A save that was given up at its last step has no answer after 5 seconds
  (stage 07): ede ends the Connection.
- The Connection's socket is gone when ede is about to run a command
  ([stage 05](05_ssh_settings.md#edes-ssh-folder)): no command could
  reach that `ssh` again.
- After the computer wakes (below), a server that gives no sign of life
  within 10 seconds. Whatever arrives from it is one.

An answer ede does not understand (stage 07) also ends the Connection, but
it is **not** a drop: a new login would meet the same server. The state
becomes Needs you with the reason `the server sent an answer ede does not
understand`.

Until `ssh` gives up on a silent connection, requests in flight simply
take longer. The interface never waits for them.

## The schedule

Times are measured from the drop.

1. Tries after waits of 1, 2, 4, 8 and 16 seconds. A wait starts when the
   try before it has failed.
2. Then a try every 30 seconds, until 10 minutes after the drop.
3. Then a try at 20, 30, 40, 50 and 60 minutes after the drop.
4. Then the state is Paused.

- A try is a login attempt of stage 06 that is **not** asked by the user:
  no dialog opens. A password question is answered from what ede
  remembers, under the rules of stage 06. Any other question ends the
  try: ede ends `ssh` and refuses nothing, because `ssh` goes on with an
  empty password after a refusal
  ([stage 06](06_logging_in.md#sshs-questions)). Stage 06's result
  "needs you" does not say which kind of question it was; this stage
  adds the kind, for the reasons in the table below.
- Only the results Unreachable and Unavailable (and Other) lead to the next
  try. Every final result of stage 06 ends the schedule with the state Needs
  you.
  The same table holds after a Reconnect of the user, where Other is
  final too:

  | Result | Reason shown |
  | --- | --- |
  | A question ede may not answer | `the server asks for a password`, `the key needs its passphrase`, `the server asks a question`, `ssh does not know the server yet`, `the key has to be touched` |
  | Refused | `the server refused the login` |
  | Changed key | `the server's key changed` |
  | Not trusted, Bad options, No file transfer, Garbled start | The first sentence of stage 06's text |
  | Refused on the way, Not trusted on the way | `ssh could not log in on the way`, `ssh did not trust a host on the way` |
  | The Session's ede target is gone (stage 07) | `buildbox is no longer a target in Settings > SSH` |
  | The user cancelled the login of a Reconnect | `the login was cancelled` |

- A server can write lines among `ssh`'s own, and `ssh` can end
  without a word after the login. Stage 06 has the rules for that
  ([How a login attempt ends](06_logging_in.md#how-a-login-attempt-ends)).
  For a try they mean: an `ssh` that ends after the login and before
  file transfer gives Unreachable with `The connection ended before
  file transfer began`, and the schedule goes on. When its last line
  speaks of a refusal or of a key that is not trusted, the result is
  Refused or Not trusted, without a line of `ssh`, and final.
- The same holds through a jump host: a jump host that refuses the login
  or whose key changed ends the schedule and is not tried for an hour
  ([stage 06](06_logging_in.md#results-on-the-way)). With two or more
  jump hosts in a row this holds for the last one only.
- A changed key that the user's options accept is not a failure: the try
  succeeds with the warning of stage 06.
- **The schedule starts again from step 1**, with a try at once, when:
  - the computer wakes from sleep;
  - the user switches to a Session on that target, or opens a dialog on
    its files;
  - the user saves in such a Session;
  - the user types in a Tab of such a Session;
  - the user chooses Reconnect.

  These restarts are at least 5 seconds apart, and typing causes one at
  most once in 30 seconds; Reconnect is never held back.
- **After a restart** the times of the schedule (10 minutes, 20 to 60
  minutes, the pause after an hour) count from the restart. The dim text
  `lost N min ago` keeps counting from the drop.
- **A restart while a try is running** starts no second try. The running
  one goes on, and the wait after it is the first of step 1. Only
  Reconnect ends a running try, because its own attempt may show dialogs.
- **A connection that does not hold.** A login that succeeds ends the
  schedule only once the Connection has stayed up for 60 seconds. When it
  drops again sooner, the schedule goes on from where it stood, with its
  times still counted from the first drop, so that a server which accepts
  and drops at once is not asked every second for ever. The state shows
  Connected in between, and waiting saves run.
- **Reconnect** makes a login attempt asked by the user: questions appear
  as dialogs, and a failure shows the text of stage 06. When the server
  can not be reached, the schedule goes on. From Needs you and
  Disconnected it is the only way on. Picking the server in Open Remote
  is the same, as long as the dialog waits for it: whoever closes the
  dialog before the login is through wants none, and all is as it was
  before (from Paused the schedule goes on).
- **Waking.** ede notices a wake when the clock of the day moved at least
  10 seconds further than its own running time between two looks one
  second apart. It then asks every Connected server for a sign of life
  (`REALPATH .`) and treats 10 seconds without an answer as a drop, which
  is a new one also when the connection has come back only a moment before
  the sleep. A schedule that waits starts again, and one that is Paused
  too; Needs you and Disconnected stay.
- A changed drop time (general or of a target) applies from the next
  login of each Connection, which includes the next try. The Connection
  page of Settings gains the dim line `Applies at the next login to each
  server.`

## What the user sees

Status line, once per change of state, whichever Session is on screen:

| Moment | Text |
| --- | --- |
| Drop | `Connection to web1 lost: REASON. Reconnecting…` with [stage 06's reason of a drop](06_logging_in.md#results-on-the-way), which has only ede's words (for example `the server stopped answering`) |
| Success | `Reconnected to web1 after 42 s`; after the user's own Disconnect `Reconnected to web1` |
| Paused | `No connection to web1 for 1 hour. ede stopped trying; use Reconnect.` |
| Needs you | `web1 needs you: REASON. Use Reconnect.` |
| Disconnect | `Disconnected from web1` |
| Reconnect before the first login, and no Tab on screen that would show how it ends | `Connecting to web1…`, then `Connected to web1` or the first line of stage 06's failure |

While a Session on a target is on screen and its Connection is not
Connected, nothing else changes on screen: no dialog opens by itself and
no key is taken from the user.

## What waits

| Action while not Connected | Behaviour |
| --- | --- |
| Typing, undo, redo, Find, Replace, Go To, copy, paste, moving between Tabs, pins, groups, sleeping and waking | As always. They use the working copy. |
| **Save** | The save waits with the text of this moment, whatever the user types later. Status: `Save of NAME waits for web1`. The Tab keeps its unsaved mark. Save again replaces the waiting save with the newer text, and so does Save As; one that was cut off (below) stays, and the new one comes behind it. When the Connection is back, waiting saves run in the order they were asked, each with every check of stage 07. Result texts as usual. |
| **Save As** on the server, **Open Remote** step 2 on that server | The dialog opens; its list shows `Waiting for web1…` and fills when the Connection is back. Typing a path and pressing the button makes the dialog wait with it: it closes when the server has answered, and until then Cancel gives it up. |
| **Opening a file** | The Tab appears, loading, with `Waiting for web1…`. Closing it cancels. |
| The 5-second check for changes by others | Stops. After a reconnect the Tab on screen is checked at once, the others when shown. |
| **Find across the Session** | Looks through the Tabs that have loaded. The others are named as skipped, with `Not connected to web1`. |
| **Save Copy to This Computer**, HTTP(S) Tabs, untitled Tabs | As always. A page that is saved to the server waits like any save; until it is through, another Save Copy or page answers that ede is busy. Escape gives it up. When nobody knows by then whether the file is there, the Tab stays the page ([07](07_server_files.md#from-the-final-checks)). |
| Closing a Tab or a Session with a waiting save | The question for unsaved edits of 0.4.0, whose second line reads `web1 is not connected, so Save waits until it is.` Save closes the question; the Tab stays open and its save waits. The same happens when the connection drops while the answer Save is being carried out. Discard drops the waiting save (`Save of NAME was given up`, where the Tab stays open after all). A save that was cut off after the swap asks once more, as an uncertain save does in 0.4.0; where the Tab stays open, its next Save looks first whether that one has arrived ([07](07_server_files.md#from-the-final-checks)). |
| **Quit** with waiting saves or unsaved server Tabs | The quit question of 0.4.0. For a server Tab whose Connection is not Connected it offers **Keep Edits** in place of Save ([stage 11](11_quit_and_reopen.md#keeping-edits-at-quit)). Save is not offered, because it could only wait. When the connection drops while the question is open, the focus goes to Cancel; when it drops while the answer Save is being carried out, ede asks again. An untitled Tab is asked about only when a save of it waits, with `web1 is not connected. Discard gives up the save and keeps the text.` |

- A Tab with a waiting save does not sleep (stage 03: a queued save).
- In the states Paused, Needs you and Disconnected the same waiting
  applies; the texts are `Save of NAME waits for web1. Use Reconnect.`
  and `Waiting for web1. Use Reconnect.` Saving does not start a try in
  Needs you and Disconnected.
- The status line says that a save waits on each Tab that has one, after
  the text of the drop.

## A save that was cut off

A save has one step that changes the user's file: the swap (step 8 of
[stage 07](07_server_files.md#saving)).

- **Cut before the swap was sent.** Nothing changed on the server. The
  save waits like any other and runs again from its first step after the
  reconnect. ede removes its unfinished `.ede-save-` file first.
- **Cut after the swap was sent, before its answer or the confirmation
  arrived.** ede does not know. The Tab shows today's uncertain save, with
  the status `Save of NAME was cut off. ede checks it when web1 is back.`
  and without the dialog of 0.4.0.
  After the reconnect ede reads the server's file and compares:

  | The server's file is | Then |
  | --- | --- |
  | The text ede was saving | The save happened: `Saved NAME to web1`. |
  | The text ede noted before the save | The swap did not happen: the save runs again. |
  | Anything else, or gone | Someone else changed it: the conflict dialog of stage 07. |
  | Another one, because the path is a link, or goes through one, that leads there by now | The same dialog, also when that file has the text that ede was saving. What the file has that the save was for is not known. |

  When the server has stopped answering twice during this save, it does not run again:
  ede only looks, and gives the save up when its text is not there
  ([stage 07](07_server_files.md#from-the-final-checks)).

- In no case does ede report a save as done, or as failed, on a guess.

## Disconnect and Reconnect

The Sessions group of the menu gains two commands, enabled in a server's
Session:

- **Disconnect from Server.** Enabled in every state but Disconnected,
  and not before the first login.
  Ends the Connection of this Session's
  target for the whole Instance, wipes what ede remembers for that server
  (stage 06), and sets the state Disconnected. Nothing is lost: Tabs keep
  their working copies and unsaved edits; saves in flight are treated as
  cut off. ede does not reconnect by itself.
- **Reconnect to Server.** Enabled when the state is not Connected, also
  before the first login. The same as the `[Reconnect]` button.

Both can be given shortcuts in Settings > Keyboard Shortcuts; neither has
one at first.

## Code

- [`src/ssh/schedule.rs`](../../../src/ssh/schedule.rs): the schedule. It
  has no clock of its own: whoever uses it says what time it is, so that
  tests run an hour in no time.
- [`src/ssh/sleep.rs`](../../../src/ssh/sleep.rs): notices a wake from two
  clocks.
- [`src/ssh/connections.rs`](../../../src/ssh/connections.rs): the states
  (`Away`), in the Instance's table of Connections. `Connections::poll`
  drives the schedule, looks for a wake once a second and starts the
  tries; no new thread. Tests set its clock.
- [`src/ssh/connect.rs`](../../../src/ssh/connect.rs): the sign of life
  after a wake, on the `ede-ssh` thread. A login that nobody watches ends
  at the first question, whose kind goes into the result
  ([`src/ssh/outcome.rs`](../../../src/ssh/outcome.rs)).
- What waits is held by whoever asked for it, not by the Connection:
  saves in the queue of saves
  ([`src/editor/session.rs`](../../../src/editor/session.rs)), Tabs that
  load and files of a launch in
  [`src/editor/servers.rs`](../../../src/editor/servers.rs), the lists in
  the dialogs ([`src/picker.rs`](../../../src/picker.rs)). They go on when
  the state changes.
- The text of a waiting save stays in the document (`Document::kept`,
  [`src/document/model.rs`](../../../src/document/model.rs)) while the user
  goes on typing.
- The check of a cut-off save is the first step of the next one
  (`ServerSave::arrived`,
  [`src/document/server.rs`](../../../src/document/server.rs)).

## README

In the "SSH" section: what keeps working during a drop, what waits, the
schedule with its times, what restarts it, the five states and their
words, Disconnect and Reconnect, the cut-off save, and how the drop time
relates to all of it.

## Acceptance and checks

The fixture server can **freeze** (stop answering, keep the connections),
**cut** (close them), **refuse** (accept nothing), and **restore**
([`tests/support/sshd.rs`](../../../tests/support/sshd.rs)). Where a check
is about the times or the words of `ssh`, a script stands in for `ssh`.
The time in these tests is one that the test moves on, except in C3, C4
and C16.

| Check | Criterion |
| --- | --- |
| C1 | **Schedule.** With a controlled clock, the tries fall at 1, 3, 7, 15 and 31 seconds after the drop for tries that fail at once, then every 30 seconds until 10 minutes, then at 20, 30, 40, 50 and 60 minutes, then none. Tries that each take 15 seconds shift the first phases accordingly and never start a try later than 60 minutes after the drop. After a restart at minute 25 the same times count from minute 25, and the dim text still says `lost 25 min ago`. |
| C2 | **Cut and restore.** With a Tab open and unsaved edits: cut. The state becomes Reconnecting within 2 seconds, typing, undo and Find keep working, the word shows after the Session's name. Restore: Connected within the next try, with the status text. The Tab's text, undo history and unsaved mark are as before. |
| C3 | **Freeze.** Freeze: no change for the drop time, then Reconnecting, measured between 5 and 9 seconds. The interface answers keys within 100 ms throughout. |
| C4 | **The drop time is a setting.** General 12 s: a freeze is noticed after 11 to 16 s. A target's own 6 s wins over a general 30 s. An ssh config that sets `ServerAliveInterval 2` and `ServerAliveCountMax 2` wins over the general value (4 to 7 s). A value changed in Settings while connected applies after the next login and not before. |
| C5 | **Refuse for an hour**, with the controlled clock: the state is Paused after the last try, with its text; no try is made afterwards. Each restart cause (wake, switching to the Session, Save, typing, Reconnect) starts a try at once and the schedule over; two causes within 5 seconds make one try; steady typing for two minutes restarts it at most five times; a cause while a try is running starts none, and Reconnect ends the running try and starts its own. **A connection that does not hold:** a server that accepts the login and cuts after 2 seconds, every time, is tried on the schedule's times (at 1, 5, 11, 21 and 39 seconds, not one per second), reaches Paused after the hour, and a waiting save that fits into a 2-second window is written. **Unreadable answer:** a stand-in that sends a wrong answer after the login gives Needs you with its reason and no further try. |
| C6 | **Needs you.** A server that asks for a password ede does not remember, one whose key changed, one that refuses the key, an unknown server, a key that needs its passphrase, a jump host that refuses the key, a jump host whose key changed, and a Session whose ede target was deleted each end the schedule at the first try with their reason; no dialog opens and no key press is lost (a test types through the whole episode and finds every character in the Tab). Reconnect then shows the dialog or the text of stage 06. |
| C7 | **Remembered password.** With a remembered password (stand-in `ssh`), the automatic try logs in without a dialog. After the server starts refusing it, the try ends as Needs you and the password is wiped. |
| C8 | **Waiting saves.** Save while cut: the save waits with its text; after restore the server's file has the text and the Tab is clean. Two saves of two Tabs run in the order asked. Save, edit, Save again while cut: only the newer text is written. A file changed by someone else during the drop gives the conflict dialog after the reconnect. |
| C9 | **Cut-off save.** For each step of a save, the proxy cuts at that step (through the fault hook of stage 07). After restore: for every step before the swap the save runs again and the file has the new text; for a cut after the swap was sent, each of the three rows of the table is produced (the stand-in server lets the test decide whether the swap happened) with its outcome. No leftover `.ede-save-` file remains. At no moment does the status line say Saved or failed before the check. |
| C10 | **Waiting opens and dialogs.** An open while cut shows the loading Tab and loads after restore; closing it cancels and no request is sent later. Open Remote step 2 and Save As show `Waiting for web1…` and fill after restore. |
| C11 | **Disconnect.** Disconnect ends the `ssh` process, wipes the remembered password (checked as in stage 06), makes no try for 2 minutes of controlled clock, and leaves text and unsaved edits. Reconnect logs in and asks for the password again. |
| C12 | **Wake.** A simulated jump of the clock of the day by one hour makes a sign-of-life request on a Connected server; against a frozen proxy the state is Reconnecting within 11 seconds rather than after the drop time (set to 60 s). |
| C13 | **Two Sessions, two Instances.** Two Sessions on one target change state together. A second Instance's Connection is unaffected by Disconnect in the first. |
| C14 | **Changes by others resume.** After a reconnect the Tab on screen is checked at once and refreshed when it is clean and the file changed. |
| C15 | **Pane and texts.** Interface tests of the Sessions pane rows for every state, the dim texts with seconds and minutes, the `[Reconnect]` button, the menu commands and when they are enabled, and the quit question for a server Tab while not Connected (no Save button). |
| C16 | A terminal test with real time: cut for 10 seconds and restore; the status line shows the two texts and a Save made in between arrives. |
| Regression | The commands of stage 05; stage 07's C6 again with the automatic reconnect in place of the manual login. |

Mutation checks:

- With the comparison after a cut-off save replaced by "assume saved",
  C9's second and third rows fail; replaced by "assume not saved", its
  first row fails (the file would be written twice and the test's change
  counter shows it).
- With final results retried like Unreachable, C6 fails.
- With a question dialog allowed during an automatic try, C6's typing
  test fails.
- With the 60 minute bound removed, C5 fails.
- With every success ending the schedule at once, C5's "does not hold"
  case fails (one try per second).
- With an unreadable answer treated as a drop, C5's last case fails.
- With Disconnect not wiping, C11 fails.

## For later stages

- Stage 09's folder panel and stage 10's search and Follow use the same
  waiting.
- Stage 11 adds the state after reopening ede (not connected, dimmed) and
  the quit dialog that can keep edits.

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The
user has not seen them.** The body above is corrected and says what is
built. No approved rule and no decision of the user is changed.

### States

- **`[Reconnect]` is on every row that is not Connected.** The first
  picture had none on the Reconnecting row, while the text below it said
  what the button does there. A row without room for all of it loses the
  time since the drop first.
- **Where the word stands.** The first text said "wherever the name is
  shown". Built: on the button of the first row and in the Sessions pane.
  Why: a question such as "Close Session 1 @ web1?" is about the Session,
  and a word that changes while the question is open would only disturb.
- **Before the first login** a server has no state. The first text did not
  say. A first login that fails says why, as in stage 07, and is not
  repeated: a mistyped address would be tried for an hour.
- **A changed key** has no button of its own in the pane. Reconnect opens
  the dialog of stage 06.

### The schedule

- **The wake is noticed in `Connections::poll`**, not on the thread of
  each Connection. The first text had a look on each `ede-ssh` thread. Why:
  a schedule that waits has no such thread, and it has to start again too.
- **Anything that arrives after a wake counts as a sign of life**, not
  only the answer to `REALPATH .`. Why: a long read that goes on shows the
  same.
- **The time asleep counts in `lost N min ago`.** The first text did not
  say. ede's own clock stands still meanwhile.
- **A second drop within 60 seconds** starts `lost N ago` anew, although
  the schedule goes on. Why: the user reads how long this connection has
  been gone.
- **The times of a connection that does not hold.** The first text said
  "5 tries in the first 31 seconds". Each try also lasts the 2 seconds
  that the connection stayed, so they come at 1, 5, 11, 21 and 39
  seconds.
- **A Reconnect that does not reach the server** leaves the schedule
  going, from its start. The first text did not say. A failure that `ssh`
  does not explain (Other) is final after a Reconnect, because the user
  has just read it.
- **Two more causes for a try:** a dialog on the files of the server is
  opened, and the server is picked in Open Remote. The second is a
  Reconnect, with its questions.
- **Two more reasons of Needs you:** `the key has to be touched` (a
  security key) and `the login was cancelled`.

### What the user sees

- **`no answer for 45 s`** is no text of its own: `ssh` ends the
  connection then, and stage 06 has the words `the server stopped
  answering`.
- **`Reconnected to web1`** has no time after the user's own Disconnect.
- **The text of the drop comes first**, then that a save waits. Both
  appear at nearly the same moment, and the second would else be covered.

### What waits

- **The text of a waiting save is that of the moment of Save.** The first
  text did not say so in the table; C8 speaks of "the newer text" after a
  second Save. The document keeps that text while the user goes on, also
  through a refresh and while its memory is tidied up.
- **Each Tab says that its save waits.** The first text had one status
  text, and only one Tab said it.
- **The dialog waits, not the open behind it.** In Open Remote and Save As
  the button starts a look at the server, and the dialog closes after it,
  as in stage 07. Built the same way without a Connection: the dialog says
  `Waiting for web1…` and can be cancelled. The first text spoke of a
  waiting open.
- **A Tab that was loading when the Connection dropped** has the notice of
  the drop in the status line until the user's next key, as every notice
  stays there. `Waiting for web1…` stands behind it.
- **Find across the Session** skips Tabs whose text is still on the
  server. The first text did not have the case.
- **Closing a Session** whose saves wait asks instead of refusing. Stage
  07 refused with `Finish saving NAME in this window first.`, which would
  hold for as long as the server is away.
- **A page that is saved to a server** waits like a save. Known and left:
  while it waits, other exports of a page answer that ede is busy.
- **A Tab with a waiting save** can be closed at any time; Save in that
  question leaves the save waiting and the Tab open.

### A save that was cut off

- **No dialog.** The uncertain save of 0.4.0 tells the user in a dialog
  to look at the file. Here ede looks itself, so only the status line and
  the mark of the Tab say it.
- **The look is the first step of the save that runs again.** The text
  that ede was saving is compared byte for byte; the file that was there
  before is recognised as in step 1 of
  [stage 07](07_server_files.md#saving).
- **A second Save does not replace a save that was cut off.** It comes
  behind it, because the check needs the text that may have arrived.

### Checks

- **No proxy.** The fixture server of stage 06 can stop, cut and refuse by
  itself, so that nothing stands between it and `ssh`.
- **C9** cuts at each step through the hook of stage 07. Whether the swap
  happened is decided by the step at which the cut is made and by what the
  test then does with the file; no stand-in server is needed.
- **Mutations.** 18 were added, and 30 for what the reviews found.

### After the reviews

Two reviews of `9e784e4` by readers who had not written the code, and a
third of what was changed after them. What they found, and what changed:

- **Quit could discard by a drop.** Save disappears from the question when
  the connection drops. The focus went from Save to Discard, so that Enter
  gave the text up. It goes to Cancel now.
- **A question that waited for the server.** Close Tab, Close Session and
  Quit, answered with Save, kept their dialog open until the server was
  back, with no button that did anything but Cancel. Now a close ends, the
  Tab stays and the save waits; Quit asks again.
- **A login that nobody waited for.** After Open Remote was closed its login
  went on. A question could come up over the text, and a server that the
  user had disconnected was connected again.
- **A path that was looked at during the drop** said `the connection ended`
  in the dialog, instead of waiting (C10).
- **Reconnect before the first login** said nothing when a Tab without need
  for the server was on screen.
- **Two saves of the same text** shared the text that the document keeps for
  them. When the first was done, the second said that it had failed.
- **A save that waited for its turn** behind the save of another Instance
  did not notice the drop. Its unfinished file could stay on the server.
  It also held the document so that typing could be refused.
- **A drop during a sleep**, when the connection had come back less than a
  minute before, went on with the old schedule: the next try could be 10
  minutes away.
- **A new Tab whose first save was cut off** was asked for its name again at
  the next Save, and a Save As could take the place of the save whose end
  nobody knew.
- **A new Tab with a waiting save** was not stored in the profile while it
  waited.
- **Words.** `Save of NAME was given up`; a Quit question of its own for a
  Tab without a file; in the Sessions pane a long name hid the state.
- **Shortcuts.** Disconnect and Reconnect could not be given one.
- **The text of this file and the README** said that Paused ends with
  Reconnect only, which was never so.

What the third found in those changes:

- **Save in a Close question could be lost** when a Save As of the same Tab
  waited before it. It was still bound to the close, and to what the Tab was
  then. Once the Tab stays open it is a save like any other.
- **A Save and a Save As that both wait** shared one text after another Save.
  The second of them said that it had failed.
- **A login that could not reach the server** was forgotten by the dialog
  that waited for it. After the dialog was closed ede went on trying, also
  for a server that the user had disconnected.
- **Enter once more in Open Remote** began the login anew.
- **Save As to the name of its own cut-off Save As** was refused as busy.
  And a Save As that was refused took the waiting save with it.
- **`Scratch checkpoint retained`** took the place of the text that a save
  waits.

A fourth looked at those changes only. Both of its findings are about the
name of a cut-off Save As, which had just been changed:

- **Save As to that name while a Save As to a third one waited** wrote the
  text to the third file. Now the waiting one goes, as with any new name.
- **A copy saved after a conflict** was taken for such a name, although it
  gives the Tab none.

One more came from a test on GitHub's Mac:

- **A connection outlived the last Session on its server** when this window
  itself had closed that Session, against the rule of
  [stage 07](07_server_files.md#connections). ede only looked for the
  servers in use when another window had changed the catalog. It went on
  trying a server that nothing needed.

### From the full review

[Stage 12](12_final_checks.md#from-the-full-review): in the queue of saves, the **copy of
a conflict** and a **Save As** are for another file than that of the Tab.

- **A Save while a copy waited was dropped without a word.** It was taken for the copy, which
  has only the text from before. Save All and the Save of a close even counted the file as
  saved then. Now such a Save has its turn behind the copy. What comes of the copy is told
  by itself, and a copy that can not be written leaves the Save where it is.
- **When the copy has everything that the Tab has**, nothing is left to save: the Tab gets
  the text of the others as soon as the copy is there. A Save meanwhile asks nothing, and Save
  All waits for that before it looks what is left.
- **A Save As that waited went with the save before it**, when that one ended in a conflict
  or failed. Now only saves of the Tab's own file go with it.

Two more are about the tries. They ended for good, until the user chose Reconnect, when
`ssh` could not even be asked for its options before a try, and when a firewall of this
computer forbade the connection. Both pass by themselves like a network that is away
([stage 06](06_logging_in.md#from-the-final-checks)). What ends the tries is a login that
was refused, and a key that changed.

## Validation record

Status: implemented on `stage/dropped_connections` at `0.5.0-dev.8`,
based on `5d5aa11` of `feat/ssh-and-unlimited-tabs`.

The checks ran on Linux with OpenSSH_9.6p1. The results and the planted
faults are the implementer's.

### Tests for each check

"schedule", "sleep", "outcome" and "connect" are `mod tests` of the files
of that name in `src/ssh/`. "connections" is
[`src/ssh/connections/tests.rs`](../../../src/ssh/connections/tests.rs),
"document" is `mod tests` of the files in `src/document/`, "editor" is
[`src/editor/servers/tests.rs`](../../../src/editor/servers/tests.rs),
"window" is
[`src/runtime/server_files/dropped.rs`](../../../src/runtime/server_files/dropped.rs),
which runs the whole program with a screen, and "terminal" is
[`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs). Tests that need
the real `ssh` or `sshd` are skipped where there is none.

| Check | Tests, and what has none |
| --- | --- |
| C1 | schedule: `tries_come_at_the_agreed_times` (tries that fail at once and tries of 15 seconds), `a_restart_starts_over`. connections: `a_server_that_is_gone_is_tried_for_an_hour`, `a_sleep_is_part_of_the_time_without_a_connection` (what the dim text says). |
| C2 | connections: `a_connection_comes_back_by_itself`, `a_failed_question_for_the_options_ends_no_tries`. editor: `a_dropped_connection_changes_nothing_about_a_tab` (text, undo, Find, the unsaved mark). window: `the_window_says_how_a_connection_stands`, `a_first_login_by_command_is_told`. |
| C3 | connections: `a_silent_server_is_noticed_after_the_time_of_the_settings`. window: `a_silent_server_holds_up_no_key` (each key within 100 ms). |
| C4 | connections: `a_silent_server_is_noticed_after_the_time_of_the_settings` (the general value, a target's own, an ssh config's, and one that changes while connected). |
| C5 | connections: `a_server_that_is_gone_is_tried_for_an_hour`, `each_cause_begins_a_try_and_starts_over`, `causes_that_come_together_make_one_try`, `a_try_that_goes_on_is_the_one`, `a_connection_that_does_not_hold_follows_the_schedule`, `a_connection_that_holds_ends_the_schedule`, `an_answer_that_ede_does_not_understand_ends_the_tries`, `a_first_login_that_fails_is_not_repeated`, `the_end_of_a_first_login_is_told`, `a_login_of_a_dialog_ends_with_it`, `a_first_login_of_a_dialog_ends_with_it`, `a_dialog_that_asks_twice_has_one_login`. schedule: `restarts_are_held_back` (typing), `a_restart_during_a_try_begins_no_other`, `a_connection_that_does_not_hold_changes_nothing`. editor: `the_user_makes_ede_try_at_once` (typing, Save and switching to the Session), `a_save_fits_into_a_connection_that_does_not_hold`. |
| C6 | connections: `a_login_that_needs_the_user_waits_for_the_user` (each reason, with a script for `ssh`), `a_real_server_that_changed_needs_the_user`. outcome: `every_result_has_a_short_reason`. window: `typing_goes_on_while_a_login_needs_the_user` (an unknown server and a changed key; then Reconnect). |
| C7 | connections: `a_remembered_password_brings_the_connection_back`. |
| C8 | editor: `saves_wait_for_the_server` (two Tabs in order), `a_second_save_takes_the_place_of_one_that_waits`, `a_save_that_waited_can_be_a_conflict`, `save_as_waits_for_the_server`, `a_save_that_waits_does_not_keep_a_tab`, `a_save_of_the_same_text_is_no_failure`, `a_new_tab_that_waits_is_stored`, `a_save_that_waits_twice_holds_up_no_typing`, `a_save_that_is_given_up_waits_no_more`, `a_save_of_a_close_goes_on_without_it`, `a_save_and_a_save_as_wait_side_by_side`, `a_save_as_does_not_get_in_its_own_way`, `a_copy_that_was_cut_off_is_not_the_file_of_the_tab`, `a_save_behind_a_copy_has_its_turn`, `a_save_of_what_the_copy_has_is_nothing_more`, `a_copy_that_fails_leaves_the_save_behind_it`, `a_save_as_has_its_turn_after_a_save_that_fails`. document: `a_text_that_a_save_waits_with_stays`, `a_refresh_leaves_the_text_that_a_save_waits_with`. window: `a_page_is_saved_when_the_server_is_back`, `a_session_with_a_waiting_save_can_be_closed`, `a_session_with_a_new_tab_that_waits_can_be_closed`, `save_in_a_question_does_not_wait_for_the_server`, `a_new_tab_that_waits_holds_up_nothing`. |
| C9 | document: `a_save_can_be_cut_at_every_step`, `a_save_that_was_cut_off_finds_out_what_became_of_it` (the three rows), `a_file_that_changes_during_the_look_is_a_conflict`. editor: `a_save_that_is_cut_off_goes_on` (each step, no file left over, no word of a result before the check), `a_save_that_is_cut_off_can_be_a_conflict`, `a_new_tab_is_saved_again_after_a_cut`, `a_save_that_waits_for_its_turn_leaves_no_file`. window: `a_session_with_a_cut_off_save_can_be_closed`. |
| C10 | editor: `opening_waits_for_the_server` (also closing the Tab), `a_launch_goes_on_when_the_server_is_back`. window: `the_dialogs_wait_for_the_server`, `a_path_waits_for_the_server`, `a_login_ends_with_open_remote`. |
| C11 | connections: `a_remembered_password_brings_the_connection_back` (Disconnect wipes it), `disconnect_ends_the_tries`. editor: `disconnect_leaves_the_text`. |
| C12 | connections: `a_connection_is_checked_when_the_computer_wakes`, `a_sleep_soon_after_a_reconnect_starts_over`. connect: `a_connection_shows_that_it_survived_a_sleep`. sleep: `a_sleep_is_noticed_once`, `a_fast_clock_is_no_sleep`. |
| C13 | connections: `a_drop_is_the_same_for_everybody`, `nobody_is_reached_for_nobody`. |
| C14 | editor: `a_change_during_a_drop_reaches_the_tab`. |
| C15 | connections: `a_state_is_told_in_a_few_words`. window: `the_window_says_how_a_connection_stands`, `the_state_has_room_in_a_small_window`, `disconnect_and_reconnect_are_in_the_menu`, `quit_offers_no_save_without_the_server`, `a_drop_during_the_quit_question_discards_nothing`. `src/ui.rs`: `a_long_session_name_leaves_room_for_its_state`. |
| C16 | terminal: `ssh_connection_comes_back`. |
| Find across the Session | editor: `a_search_does_not_wait_for_a_server`. |
| Regression | The tests of stages 05 to 07. Those that expected a lost connection to stay lost now expect the new states. |

**Without a test:** a real wake of a computer (the clocks are moved by the
test), and a real key that has to be touched.

### Planted faults

Run on 2026-12-26. Each fault was noticed by the tests named.

| Fault | Tests that failed |
| --- | --- |
| A cut-off save is assumed saved | `a_save_can_be_cut_at_every_step`, `a_save_that_was_cut_off_finds_out_what_became_of_it`, `a_save_that_is_cut_off_goes_on`, `a_save_that_is_cut_off_can_be_a_conflict` |
| A cut-off save is assumed not saved | The same four |
| Final results tried again like Unreachable | `a_login_that_needs_the_user_waits_for_the_user`, `a_real_server_that_changed_needs_the_user`, `a_remembered_password_brings_the_connection_back` |
| A dialog may open during an automatic try | `typing_goes_on_while_a_login_needs_the_user`, `a_login_that_needs_the_user_waits_for_the_user` |
| No end after 60 minutes | `a_server_that_is_gone_is_tried_for_an_hour` |
| Every success ends the schedule at once | `a_connection_that_does_not_hold_follows_the_schedule`, `a_connection_that_holds_ends_the_schedule` |
| An unreadable answer is a drop | `an_answer_that_ede_does_not_understand_ends_the_tries` |
| Disconnect keeps the password | `a_remembered_password_brings_the_connection_back` |

Added to those that the stage asks for:

| Fault | Tests that failed |
| --- | --- |
| Restarts are not held apart | `restarts_are_held_back`, `causes_that_come_together_make_one_try` |
| Reconnect waits for the try that goes on | `a_try_that_goes_on_is_the_one` |
| No look at the server after a wake | `a_connection_is_checked_when_the_computer_wakes` |
| The time asleep is not counted | `a_sleep_is_part_of_the_time_without_a_connection` |
| A try goes on after Disconnect | `a_remembered_password_brings_the_connection_back` |
| A waiting save writes the text of now | `saves_wait_for_the_server` |
| The waiting text is lost when the document is tidied up | `a_text_that_a_save_waits_with_stays` |
| The waiting text is lost in a refresh | `a_refresh_leaves_the_text_that_a_save_waits_with` |
| Two saves of a Tab wait, not one | `a_second_save_takes_the_place_of_one_that_waits` |
| Only the first Tab says that its save waits | `saves_wait_for_the_server` |
| That a save was cut off is forgotten | `a_save_that_is_cut_off_goes_on`, `a_save_that_is_cut_off_can_be_a_conflict` |
| An open that was cut fails | `opening_waits_for_the_server` |
| A file of a launch that was cut fails | `a_launch_goes_on_when_the_server_is_back` |
| The Tab on screen is not looked at after a reconnect | `a_change_during_a_drop_reaches_the_tab` |
| Quit offers Save without the server | `quit_offers_no_save_without_the_server` |
| A closing Session keeps the save that waits | `a_session_with_a_new_tab_that_waits_can_be_closed` |
| A closing Session keeps the mark of a cut-off save | `a_session_with_a_new_tab_that_waits_can_be_closed` |
| A save says that it waits before the drop is told | `a_session_with_a_cut_off_save_can_be_closed`, in 2 of 40 runs: the two moments are close |

For what the reviews found:

| Fault | Tests that failed |
| --- | --- |
| The focus goes from Save to Discard when the connection drops | `a_drop_during_the_quit_question_discards_nothing` |
| A question waits for the server | `save_in_a_question_does_not_wait_for_the_server`, `a_new_tab_that_waits_holds_up_nothing` |
| The plan to close a Session stays after its question | `a_save_that_stops_the_close_gives_up_its_plan` (`src/app/closing.rs`) |
| A path that is typed does not wait | `a_path_waits_for_the_server` |
| The login of a closed dialog goes on | `a_login_of_a_dialog_ends_with_it`, `a_first_login_of_a_dialog_ends_with_it`, `a_login_ends_with_open_remote` |
| It ends also when somebody else needs it | `a_login_of_a_dialog_ends_with_it` |
| The schedule does not go on after it | The same |
| The end of a first login is not told | `the_end_of_a_first_login_is_told`, `a_first_login_by_command_is_told` |
| A drop in the sleep goes on with the old schedule | `a_sleep_soon_after_a_reconnect_starts_over` |
| A new Tab with a waiting save is not stored | `a_new_tab_that_waits_is_stored` |
| A long name hides the state | `a_long_session_name_leaves_room_for_its_state` |
| A Tab without a file has the words of one with a file | `a_new_tab_that_waits_holds_up_nothing` |
| Saves of the same text share it | `a_save_of_the_same_text_is_no_failure`, `a_text_that_a_save_waits_with_stays` |
| A save that waits for its turn does not notice the drop | `a_save_that_waits_for_its_turn_leaves_no_file` |
| It holds the document | `a_save_that_waits_twice_holds_up_no_typing` |
| The file is not looked at again after the comparison | `a_file_that_changes_during_the_look_is_a_conflict` |
| A Save As takes the place of a cut-off save | `a_save_of_the_same_text_is_no_failure` |
| A new Tab is asked for its name again | `a_new_tab_is_saved_again_after_a_cut` |
| That a save was given up is not told | `a_save_that_is_given_up_waits_no_more` |
| A save stays bound to the close that did not happen | `a_save_of_a_close_goes_on_without_it` |
| A Save and a Save As get one text for both | `a_save_and_a_save_as_wait_side_by_side` |
| A login that failed is no longer the dialog's | `a_login_of_a_dialog_ends_with_it`, `a_dialog_that_asks_twice_has_one_login`, `a_login_ends_with_open_remote` |
| A second Enter ends the login of the first | `a_dialog_that_asks_twice_has_one_login` |
| What was before the first Enter is forgotten at the second | The same |
| The checkpoint hides that a save waits | `a_new_tab_that_waits_is_stored` |
| The name of the Tab's own cut-off save is busy | `a_save_as_does_not_get_in_its_own_way` |
| A refused Save As removes the save that waits | The same |
| Save As to that name leaves another Save As waiting | The same |
| A copy after a conflict gives the Tab its name | `a_copy_that_was_cut_off_is_not_the_file_of_the_tab` |
| The servers in use are not read after this window closed a Session | `a_session_with_a_waiting_save_can_be_closed` |

### Regression

All tests, after the last change of the code: 2,230 passed, none failed, 33
are ignored in ordinary runs. 1,908 of them are unit tests, 224 use a
terminal.

Clippy is clean for Linux and for the macOS target.

The new unit tests ran six times side by side, those of the window again
after a change of two of them, without a failure in the end. The unit tests
of `src/ssh/`, of the window, the editor and the documents that this stage
touches also ran as an ordinary user with 256 open files allowed (`ulimit
-Sn 256`): 359 passed, none failed. `ssh_connection_comes_back` ran 20 times
beside four busy loops without a failure.

One test failed once on GitHub's Mac: the test server was asked to stop
answering and was not given the time. `Server::freeze()` now waits until the
server has stopped. All tests that use this server ran again after that.

### Not run

- The runs side by side and the planted faults on a Mac.
- A computer that really sleeps, and a network that really goes away:
  the live checks of [stage 12](12_final_checks.md) have them.
