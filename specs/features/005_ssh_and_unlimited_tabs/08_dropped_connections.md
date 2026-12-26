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
| Paused | An hour passed without success; ede stopped trying. | `(paused)` |
| Needs you | Logging in needs an answer or a decision of the user. | `(needs you)` |
| Disconnected | The user disconnected. | `(disconnected)` |

- The word follows the Session's name wherever the name is shown: `site @
  web1 (reconnecting)`.
- In the Sessions pane the row also shows, dim, what is going on, and a
  **[Reconnect]** button in every state but Connected:

```text
┌ Sessions ────────────────────────────────────────────────────────────────────┐
│  default                                                                     │
│> site @ web1 (reconnecting)        lost 3 min ago · next try in 12 s         │
│  logs @ db-staging (needs you)     the server asks for a password [Reconnect]│
│  Session 4 @ backup (paused)       no connection for 1 hour       [Reconnect]│
```

  The dim texts: `lost N s|min ago · trying now`, `lost N s|min ago · next
  try in N s|min`, `no connection for 1 hour`, the reason of Needs you
  (below), `disconnected by you`. `[Reconnect]` on a Reconnecting row
  tries at once.

## When a connection counts as dropped

- The `ssh` process of the Connection ends, or its pipes close, for any
  reason. `ssh` itself ends a silent connection after the time set in
  Settings > SSH ([stage 05](05_ssh_settings.md#connection)), and at once
  when the network reports the connection gone. Stage 06 tells this as
  the last event of the Connection, `Dropped`, with the reason. An end
  that ede or the user asked for is `Ended` with Cancelled and is no
  drop.
- The oldest request in flight has no answer, and no part of one, for 60
  seconds (stage 07).
- A save that was given up at its last step has no answer after 5 seconds
  (stage 07): ede ends the Connection.
- The Connection's socket is gone when ede is about to run a command
  ([stage 05](05_ssh_settings.md#edes-ssh-folder)): no command could
  reach that `ssh` again.
- After the computer wakes (below), a server that gives no sign of life
  within 10 seconds.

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
- Only the result Unreachable (and Other) leads to the next try. Every
  final result of stage 06 ends the schedule with the state Needs you:

  | Result | Reason shown |
  | --- | --- |
  | A question ede may not answer | `the server asks for a password`, `the key needs its passphrase`, `the server asks a question`, `ssh does not know the server yet` |
  | Refused | `the server refused the login` |
  | Changed key | `the server's key changed` |
  | Not trusted, Bad options, No file transfer, Garbled start | The first sentence of stage 06's text |
  | Refused on the way, Not trusted on the way | `ssh could not log in on the way`, `ssh did not trust a host on the way` |
  | The Session's ede target is gone (stage 07) | `buildbox is no longer a target in Settings > SSH` |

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
  - the user switches to a Session on that target;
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
  as dialogs, and a failure shows the text of stage 06. From Needs you and
  Disconnected it is the only way on.
- **Waking.** ede notices a wake when the clock of the day moved at least
  10 seconds further than its own running time between two looks one
  second apart. It then asks every Connected server for a sign of life
  (`REALPATH .`) and treats 10 seconds without an answer as a drop.
- A changed drop time (general or of a target) applies from the next
  login of each Connection, which includes the next try. The Connection
  page of Settings gains the dim line `Applies at the next login to each
  server.`

## What the user sees

Status line, once per change of state, whichever Session is on screen:

| Moment | Text |
| --- | --- |
| Drop | `Connection to web1 lost: REASON. Reconnecting…` with [stage 06's reason of a drop](06_logging_in.md#results-on-the-way), which has only ede's words (for example `the server stopped answering`), or `no answer for 45 s` |
| Success | `Reconnected to web1 after 42 s` |
| Paused | `No connection to web1 for 1 hour. ede stopped trying; use Reconnect.` |
| Needs you | `web1 needs you: REASON. Use Reconnect.` |
| Disconnect | `Disconnected from web1` |

While a Session on a target is on screen and its Connection is not
Connected, nothing else changes on screen: no dialog opens by itself and
no key is taken from the user.

## What waits

| Action while not Connected | Behaviour |
| --- | --- |
| Typing, undo, redo, Find, Replace, Go To, copy, paste, moving between Tabs, pins, groups, sleeping and waking | As always. They use the working copy. |
| **Save** | The save waits. Status: `Save of NAME waits for web1`. The Tab keeps its unsaved mark. Save again replaces the waiting save with the newer text. When the Connection is back, waiting saves run in the order they were asked, each with every check of stage 07. Result texts as usual. |
| **Save As** on the server, **Open Remote** step 2 on that server | The dialog opens; its list shows `Waiting for web1…` and fills when the Connection is back. Typing a path and pressing the button makes the save or the open wait. |
| **Opening a file** | The Tab appears, loading, with `Waiting for web1…`. Closing it cancels. |
| The 5-second check for changes by others | Stops. After a reconnect the Tab on screen is checked at once, the others when shown. |
| **Save Copy to This Computer**, HTTP(S) Tabs, untitled Tabs | As always. |
| Closing a Tab or a Session with a waiting save | The question for unsaved edits of 0.4.0. Discard drops the waiting save. |
| **Quit** with waiting saves or unsaved server Tabs | **Until stage 11:** the quit question of 0.4.0, where for a server Tab whose Connection is not Connected the second line reads `web1 is not connected, so this file cannot be saved now.` and the buttons are `[Discard] >Cancel<`. Save is not offered, because it could only wait. |

- A Tab with a waiting save does not sleep (stage 03: a queued save).
- In the state Disconnected and Needs you, the same waiting applies; the
  status text is `Save of NAME waits for web1. Use Reconnect.`

## A save that was cut off

A save has one step that changes the user's file: the swap (step 8 of
[stage 07](07_server_files.md#saving)).

- **Cut before the swap was sent.** Nothing changed on the server. The
  save waits like any other and runs again from its first step after the
  reconnect. ede removes its unfinished `.ede-save-` file first.
- **Cut after the swap was sent, before its answer or the confirmation
  arrived.** ede does not know. The Tab shows today's uncertain save, with
  the status `Save of NAME was cut off. ede checks it when web1 is back.`
  After the reconnect ede reads the server's file and compares:

  | The server's file is | Then |
  | --- | --- |
  | The text ede was saving | The save happened: `Saved NAME to web1`. |
  | The text ede noted before the save | The swap did not happen: the save runs again. |
  | Anything else, or gone | Someone else changed it: the conflict dialog of stage 07. |

- In no case does ede report a save as done, or as failed, on a guess.

## Disconnect and Reconnect

The Sessions group of the menu gains two commands, enabled in a server's
Session:

- **Disconnect from Server.** Ends the Connection of this Session's
  target for the whole Instance, wipes what ede remembers for that server
  (stage 06), and sets the state Disconnected. Nothing is lost: Tabs keep
  their working copies and unsaved edits; saves in flight are treated as
  cut off. ede does not reconnect by itself.
- **Reconnect to Server.** Enabled when the state is not Connected. The
  same as the `[Reconnect]` button.

Both can be given shortcuts in Settings > Keyboard Shortcuts; neither has
one at first.

## Code

- `src/ssh/schedule.rs`: the schedule as a function of the time since the
  drop and the tries made, with no clock of its own, so that tests run it
  with a clock they control.
- `src/ssh/connect.rs`: the states; waiting requests are held per
  Connection in the order asked and are cancelled through the
  `Cancellation` they carry.
- Waking: a look once a second on the `ede-ssh` thread of each Connection;
  no new thread.

## README

In the "SSH" section: what keeps working during a drop, what waits, the
schedule with its times, what restarts it, the five states and their
words, Disconnect and Reconnect, the cut-off save, and how the drop time
relates to all of it.

## Acceptance and checks

A test proxy stands between ede's `ssh` and the fixture server. A test can
make it **freeze** (hold both directions, keep the connections), **cut**
(close them), **refuse** (accept nothing), and **restore**. Drop times in
these tests are 6 seconds unless a check says otherwise.

| Check | Criterion |
| --- | --- |
| C1 | **Schedule.** With a controlled clock, the tries fall at 1, 3, 7, 15 and 31 seconds after the drop for tries that fail at once, then every 30 seconds until 10 minutes, then at 20, 30, 40, 50 and 60 minutes, then none. Tries that each take 15 seconds shift the first phases accordingly and never start a try later than 60 minutes after the drop. After a restart at minute 25 the same times count from minute 25, and the dim text still says `lost 25 min ago`. |
| C2 | **Cut and restore.** With a Tab open and unsaved edits: cut. The state becomes Reconnecting within 2 seconds, typing, undo and Find keep working, the word shows after the Session's name. Restore: Connected within the next try, with the status text. The Tab's text, undo history and unsaved mark are as before. |
| C3 | **Freeze.** Freeze: no change for the drop time, then Reconnecting, measured between 5 and 9 seconds. The interface answers keys within 100 ms throughout. |
| C4 | **The drop time is a setting.** General 12 s: a freeze is noticed after 11 to 16 s. A target's own 6 s wins over a general 30 s. An ssh config that sets `ServerAliveInterval 2` and `ServerAliveCountMax 2` wins over the general value (4 to 7 s). A value changed in Settings while connected applies after the next login and not before. |
| C5 | **Refuse for an hour**, with the controlled clock: the state is Paused after the last try, with its text; no try is made afterwards. Each restart cause (wake, switching to the Session, Save, typing, Reconnect) starts a try at once and the schedule over; two causes within 5 seconds make one try; steady typing for two minutes restarts it at most five times; a cause while a try is running starts none, and Reconnect ends the running try and starts its own. **A connection that does not hold:** a server that accepts the login and cuts after 2 seconds, every time, is tried on the schedule's times (5 tries in the first 31 seconds, not one per second), reaches Paused after the hour, and a waiting save that fits into a 2-second window is written. **Unreadable answer:** a stand-in that sends a wrong answer after the login gives Needs you with its reason and no further try. |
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

## Validation record

Status: pending. Design draft; no check has been run.
