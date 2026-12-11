# 05 — Close sessions

Final stage version `0.2.0-stage5`. Depends on [04 — Move tabs between sessions](04_move_tabs_between_sessions.md).
Implementation branch `stage/sessions_close` when authorized.

## Outcome

Close removes a regular session only after resolving its files, streams,
scratches, and peer activity. A session with scratches offers **Discard All**,
**Save Individually**, and **Move All**. Cancel leaves the session open. Other
windows switch to `default` only after a successful close of their session.

## Close command and guards

- **Close Session** targets the highlighted regular session, including one
  that is currently inactive in the initiating window. `default` is permanent
  and its Close Session action is unavailable. Quit detaches one instance and
  keeps the registry; it follows its own file, scratch, and stream guards.
- Name the session and count all its scratches, including empty, overflow, and
  retained scratches with load errors. If peers are currently viewing the
  session, warn how many will switch to `default`. Require explicit consent,
  with Cancel initially focused. Include the notice in the first close dialog
  when possible.
- Use the usual Save, Discard, and Cancel guards for the initiating window's
  dirty named files and retention guards for live streams. If another window
  holds unsaved named-file edits, uncheckpointed scratches, active stream work,
  or an unresolved save, report the blocker so it can be resolved at the
  originating window. This includes parked work. Refuse an attempted close
  when authority or pending work cannot be determined safely.
- Revalidate the affected session, tab set, peer activity, booked saves, and
  guard decisions before the commit. Reconfirm if another viewer joined since
  the warning. Apply destructive choices only to the work that was examined
  and approved. A concurrent edit, stream promotion, or stale command must
  neither bypass the guards nor close a session with a reused display number.

## Scratch choices

| Choice | Behavior |
| --- | --- |
| **Discard All** | Explicitly confirm retirement of the full scratch set, with Cancel focused by default. After checks, publish scratch retirement with session removal. Existing named files stay on disk. Late checkpoint replies respect retirement. |
| **Save Individually** | Process scratches in session order with progress such as `2 of 4`. Use guarded Save As with the existing create-only picker. For eligible retained scratches, prepare them one at a time within the available resource budgets. Convert each scratch only after confirmed save. On cancellation or failure, the session stays open, earlier successful saves remain as named files, and remaining scratches stay recoverable. If a scratch cannot load, report it and allow the user to back out and choose another route. Uncertain saves use the existing reconciliation and explicit acknowledgement. |
| **Move All** | Choose an existing destination using the stage 04 chooser. Move all scratch entries, including retained ones, by stable ID and preserve order, contents, format, and recovery diagnostics. Publish the moves and removal in one commit. If the destination cannot take the whole set, keep the set in the source and allow another choice. |

Escape and **Cancel** dismiss before commit. Outside click dismisses ordinary
panes and the destination chooser. Destructive confirmations and guarded Save
As require an explicit dismissal action. The chooser returns to its parent
with focus restored. Once published, reconcile uncertain outcomes before any
retry. Successful individual saves are already durable and survive a canceled
session close. For example, saving scratch one of three to `notes.txt` and
canceling scratch two leaves that named file and both remaining scratches.

On commit, remove the session from the shared list. Switch windows currently
viewing it to `default` with a notice naming the closed session. Other windows
refresh their session lists in place. Ensure terminal modes and the remaining
editing session stay usable during completion and errors.

## Close plan and commit

Keep one close plan in the initiating coordinator. Bind it to the target's
stable session ID, membership revision, tab IDs, relevant scratch content and
local edit revisions, and the IDs of warned viewers. Record each named-file
and stream decision against the work observed by the user. Release the
registry lock before any prompt, Save As picker, or large content operation.
If a peer is in the middle of attaching to the target, report it as busy and
allow retry. If that peer completes attachment, include it in the warning.

- A protective Save immediately performs that normal save. A named-file
  Discard or stream Stop choice authorizes final teardown of that exact local
  state, which stays available until the session close commits. Permit a
  local stream to keep receiving until final admission; if it promotes or
  changes kind, refresh the plan and ask for the applicable guard. An active
  stream owned by a peer blocks close.
- **Save Individually** processes a stable ordered list one scratch at a time.
  For a retained row, pin its object and use one temporary preparation
  slot while the normal Save As picker and save worker run. This slot is
  charged to the existing process storage limits and does not consume a
  shared tab placement. After the user chooses a path and before writing a
  file, take the transition reservation and recheck the exact scratch content
  revision and any local edits against the prepared snapshot. If a peer
  checkpoint won while the picker was open, refresh the plan and let the user
  review the newer scratch. Keep the reservation until catalog conversion
  or retirement is confirmed. A confirmed save converts the same row to named
  membership if it fits. If a retained row has no ordinary slot, keep its
  saved file on disk and retire its scratch row after confirming the exact
  file save. Apply each successful step to the plan; other changes require
  revalidation. A failed or uncertain step leaves its scratch available.
- **Move All** uses the [move transaction](04_move_tabs_between_sessions.md#move-request-and-commit)
  with all source scratches and the guarded close of the remaining rows.
  Include all moving scratches in the destination capacity check, even those
  still shown in Recovery. Preserve Recovery placement and diagnostics for
  retained entries. Capture dirty local scratch text before preparing objects
  and require the same content revision at commit. Discard All validates the
  same set and retires it without publishing new snapshot objects.

When the choices are complete, temporarily stop local mutations and stream
promotion for the affected session only. Under the exclusive registry lock,
check the target ID and membership, scratch revisions, local guard tokens,
live peer claims, and any changed viewer set. New viewers require confirmation;
new work or changes to targeted scratches require refreshed choices. Release
the local reservation if revalidation requires another prompt. A still-valid
plan publishes one catalog change with a receipt, removing the session and
its rows or moving and removing them together. Tab IDs that were removed have
no valid target for later updates. Reclaim content only under the catalog
cleanup rules. Tear down local discarded buffers and stream capture after
confirmed publication. Reconcile an uncertain outcome before releasing the
affected work or retrying.

Use normal catalog reconciliation to distribute the result. A window whose
active session disappeared revokes its old input, drops its clean local
views of the closed rows, attaches `default`, and displays a notice using the
last known name. An incoming session with a reused ordinal is a different ID
and cannot receive the old window's work or focus. A window viewing another
session updates only its list. Normal Quit releases the lease instead of
submitting a close plan.

## Acceptance and checks

- **Q1.** Close a clean or empty session. Check the permanent default, ordinal
  reuse with a new ID, closing an inactive session, and normal Quit behavior
  in two windows. Confirm or cancel a peer warning and check the other window's
  session, focus and notice. Try with parked dirty or saving peer work.
- **Q2.** Exercise each scratch choice with mixed empty, normal and retained
  entries. Verify exact saved bytes, Move All ordering, capacity rejection,
  and no resurrection after Discard All and relaunch. Cancel Save Individually
  after one save, inject a failed or uncertain save, and exercise a scratch
  that cannot load. Verify ordinary dialog and guarded dismissal with mouse
  and keyboard, including directory descent in the Save As picker. Gate a peer
  checkpoint while a retained scratch's picker is open and verify the older
  snapshot cannot retire the newer revision.
- **Q3.** Gate close against peer attach, new edits, save completion, stream
  promotion, and late checkpoint. Try a stale action after ordinal reuse and
  an uncertain metadata commit. Gate a peer poll after catalog rename and
  before directory sync, force a sync failure, and then allow a successful
  sync. Verify the peer keeps its current view until confirmation and switches
  once afterward. Confirm the resolution prevents partial close,
  unauthorized discard, and misplaced peer focus. Break the relevant close
  protection in isolation and verify the intended assertion fails.

Q1–Q3 feed S5, the final numbering check in S1, and the guarded dismissal
checks in S6 of [integrated acceptance](06_integrated_live_acceptance.md#live-scenarios).

## Validation record

Pending. Record Q1–Q3 results, saved bytes, peer and stream orderings, mutation
evidence, live macOS and Ubuntu outcomes, and any limits here.
