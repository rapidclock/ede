# 04 — Move tabs between sessions

Final stage version `0.2.0-stage4`. Depends on [03 — Shared sessions and save conflicts](03_shared_sessions_and_save_conflicts.md).
Implementation branch `stage/sessions_move_tabs` when authorized.

## Outcome

From Tabs, move a scratch, a regular file, or a mixed batch into another
session with mouse or keyboard. The moving window keeps unsaved edits and Undo.
The source and destination membership change together. Other windows see the
result through the shared registry.

## Tabs and destination chooser

- Keep the active marker and focused row distinct from the marked set. A mouse
  checkbox or Space marks a row. **Select All** and a clear action work by
  mouse and keyboard and include rows outside the viewport. Scrolling and
  changing focus preserve marks. Show the count. Enter or double-click on a
  row label opens the tab. Details and Close Selected Tab act on the focused
  row. **Move** uses marked rows, or the focused row when none are marked.
- Show eligible existing destination sessions by name, including `default`
  when it is a destination. Enter, double-click, or **Move Here** submits the
  destination. Escape, Back, or an outside click returns to Tabs with marks
  and focus restored. Consume the outside click. Stale clicks and rows that
  disappear during selection cannot trigger a move. Show actionable failures
  and retain the marks for retry. The flow is usable by mouse alone and by
  keyboard alone at 40×8.

## Transfer behavior

- Append moved tabs to the destination in source order. Stay in the source
  session. If the active tab moves, select the nearest surviving tab, or show
  the empty session. Selecting the destination later shows the moved tabs.
  Preserve the moved tab's stable ID, current buffer, format, local selection,
  scroll, and Undo history in the moving window. A scratch retains its durable
  identity and latest accepted content. A named file remains at its existing
  path and uses normal Save. Peers see membership and published contents through
  the shared registry and keep their own view state.
- Recheck identity, membership, content authority, peer work, capacity, and
  duplicate paths immediately before commit. Reject the whole batch if the
  destination disappeared, lacks room, contains the same named path under the
  normal duplicate policy, or any source tab is busy, conflicted or ineligible.
  An active stream and a private comparison tab are ineligible. A completed
  stdin scratch is eligible. Keep the authored local edits and all original
  membership on a rejected or canceled move.
- Commit both membership changes atomically with required scratch checkpoints.
  Hold affected authority only for bounded admission and publication. Resolve
  an ambiguous result against durable state before retrying. A late save,
  checkpoint, refresh, or peer action can follow the same stable tab only when
  still authorized. Peers with unsaved work on an affected tab block the move
  until resolved. Preserve local data and accepted published revisions even
  when a peer opens or edits the destination during selection.

## Move request and commit

Use stable IDs for selection marks, the highlighted row, and the destination.
Reconcile marks after list updates, removing only rows that no longer belong
to this session. Capture the selected IDs in source order, plus source,
destination, and relevant membership revisions when the user submits. Use one
request ID and one worker transaction. The chooser stays dismissible until the
commit starts. After commit starts, treat the worker reply as authoritative.

1. The coordinator stops admitting new local mutations to selected tabs for
   the duration of the request. It finishes or refuses incompatible queued
   work before taking snapshots. Capture each selected scratch's latest bytes
   and content base; use the existing durable object when unchanged. Named
   buffers remain in the moving instance's storage without a file write.
   Keep all original local states available until the commit is acknowledged.
2. The worker prepares required scratch objects off-lock. In the
   [catalog transaction](02_session_lifecycle_and_restoration.md#mutation-and-recovery-protocol),
   revalidate membership, source order, snapshot revisions, active competing
   claims, destination capacity and duplicate paths. Use the existing native
   path spelling comparison within the destination and within the batch.
   Count the live shared ordinary slots in the destination. A private
   comparison stays local and uses no shared slot. A concurrent conflicting
   change yields a retry indication with the current destination state.
3. Update both session memberships, replace or retain scratch object references,
   and append the batch in one catalog generation with a receipt. Retain each
   tab ID and assign a new membership revision. For the saved initial focus,
   keep any surviving source choice and the destination's previous choice if
   it still exists. Otherwise use the first eligible tab in that session.
4. Rebind the still-loaded local buffers and their history to the destination
   only after the matching acknowledgement. Release each scratch claim if
   the captured local revision is now durable. Rebind dirty named claims under
   the registry lock. Until rebind succeeds, peer operations still treat an
   older claim on a moved stable ID as protecting that tab in its new session.
   A partial claim update can delay an operation and cannot expose dirty data
   to discard. Failure before commit releases the local reservation and
   restores the editable source view and marks. Uncertain commit keeps affected
   work guarded until the receipt is resolved.

Move and **Move All** use the same worker transaction. The latter also accepts
retained scratch rows and can remove the source session as specified in
[stage 05](05_close_sessions.md#close-plan-and-commit).

## Acceptance and checks

- **M1.** Use the checkbox, Space, Select All and clear actions, with marked
  rows both on and off screen. Exercise target selection by mouse and keyboard,
  double-click, Escape, Back, and outside dismissal. Verify focus and the marked
  count survive cancellation at 40×8 and after resizing.
- **M2.** Move a single scratch, a named tab with unsaved edits, and a mixed
  batch. Check exact contents, format, order, active-tab fallback, and Undo in
  the destination. Save a moved named tab through the normal path. Relaunch with
  the same profile and verify each moved ID belongs to exactly one session and
  that scratch bytes are intact. Observe source and destination from another
  window during the moves.
- **M3.** Try a full destination, duplicate path, active stream, private
  comparison tab, unresolved peer edits, and a destination removed or changed
  during selection. Inject a failure before and after publication and retry.
  Gate move versus Save As, checkpoint, and peer edits. Verify no partial move,
  lost buffer, or late resurrection. Break the atomic eligibility or revision
  guard in isolation and verify the relevant assertion detects it. The regular
  session-removal ordering is repeated with the real close in stage 05.

M1–M3 feed S4 and the chooser portion of S6 in [integrated acceptance](06_integrated_live_acceptance.md#live-scenarios).

## Validation record

Branch `stage/sessions_move_tabs` started at `d0bd8ed` on `feat/sessions`.
The implementation candidate `6f2da59` reported `ede 0.2.0-stage4.dev.1`
on both platforms. Finalizing `0.2.0-stage4` requires separate user approval.

| Check | Evidence |
| --- | --- |
| M1 | The first compact terminal test failed on the missing Select All control. The executable tests now cover checkboxes, Space, keyboard and mouse Select All and Clear, marks outside the viewport, resize, Escape, Back, outside dismissal, Enter, Move Here and double-click. A mismatched release breaks the click sequence. An additional chooser test replaces the selected destination with a new ID under the same name and requires fresh selection. |
| M2 | Two-process tests moved a mixed selection while a peer had a parked view. They checked the peer's caret, private edits, source fallback, Undo, Save, exact BOM and CRLF bytes, and relaunch. A single scratch kept its history. A sole moved dirty file prompted by path on Quit from an empty source, survived Cancel and saved on retry. The registry test checked one membership per stable ID and preserved scratch content revision. |
| M3 | Tests rejected a duplicate path, a live stream, a private comparison, a changed or full destination and stale source commands. Completed stdin moved as an editable scratch. A 63-row parked destination accepted a move after a peer replaced a row. A barrier held peer work across admission. The same batch was refused with a Save As reservation and after a newer checkpoint. Injected failures before rename left the original catalog intact. A lost acknowledgement after rename resolved exactly once. Real session removal remains in Stage 5. |

Independent review reproduced and rechecked the parked-file Quit guard,
stale input and click rejection, peer reconciliation, capacity and retry
handling. Compaction could reuse a history index after Undo followed by a
different edit. The checkpoint and move checks now compare the document's
stable content identity. In isolated builds, removing the guards failed the
intended assertions for a stale checkpoint, an old-source edit or Close,
a missing Quit prompt and a prematurely released dirty claim. Restoring the
history-index move comparison published `AB` where the test required `AC`.

On `6f2da59`, formatting, all-target Clippy with warnings denied and the
locked workspace suite passed on macOS 27.2.1 arm64 (471 passed, 17 ignored)
and Ubuntu 26.10 arm64 in UTM (474 passed, 18 ignored), using Rust 1.100.0.
The guest's shared `/tmp` quota blocked compilation and two configuration
fixtures. The successful run used a workspace temporary directory and a
private bind mount for tests that explicitly use `/tmp`. The added
destination-replacement test passed separately on macOS.

Two macOS Terminal windows on `6f2da59` used an isolated profile. Directed
terminal input opened Tabs, selected both rows, moved them to default and
showed the source empty. The mover retained the unsaved file. The peer saw
the original until Save, then refreshed to the saved CRLF text. In two
Ubuntu Ptyxis windows, a dedicated tmux server delivered keyboard and SGR
mouse sequences. At 40×8 a checkbox and Space marked two rows, outside
dismissal restored both marks, Clear and Select All changed the count, and
Enter moved the batch. Double-clicking default restored the dirty file and
the scratch. Undo changed the scratch and Save published exactly
`mine base\r\n` to the file and refreshed the peer. The desktops
were locked during this first run.

On `b96aeff`, both locked suites passed again with the destination-replacement
test (472 passed on macOS, 475 on Ubuntu). [Draft CI passed](https://github.com/rapidclock/ede/actions/runs/49004589087).

With the desktops unlocked, native macOS Terminal and Ubuntu Ptyxis through
UTM and tmux both received graphical clicks and keystrokes at 40×8. In each
window a checkbox marked the scratch, Up and Space marked the dirty file,
and an outside click returned from Move with the file highlighted and both
marks retained. Clear, Select All, Move and Move Here left the source empty.
Sessions, Up and Enter opened default with `local Native baseline`. Undo
removed the space, Save wrote exactly `localNative baseline\r\n`, and F8
followed by Undo removed the last scratch edit. The Ubuntu peer listed
both transferred rows. UTM repeated a key during fixture setup, so the scratch
was reset to a single `x` before these checks.

[PR #32](https://github.com/rapidclock/ede/pull/32) targets `feat/sessions`.

The [draft check](https://github.com/rapidclock/ede/actions/runs/49005753250)
passed on `fa2457a`. The [ready macOS job](https://github.com/rapidclock/ede/actions/runs/49006063658/job/150733820604)
then timed out on line 2 of the compact Find resize test. In an isolated
copy, holding the expanded results until after mouse-down and releasing
them before mouse-up reproduced the failure. The old page already showed
matches 2 and 3. Loading match 1 invalidated the held click. The test now
waits for match 1 before clicking match 3. It passed with the delayed page
and in 20 consecutive focused runs. The editor's stale-click protection
and test timeouts are unchanged. Terminal wait helpers now report the
calling test line so repeated assertions can be distinguished.

A local UTM rerun then exposed a separate ordering problem in the recovery
fixture. It started the restore worker before corrupting the test object.
The worker could read the valid bytes and produce no error. The test now
writes the invalid bytes before starting restore. Its diagnostic path,
recovery listing and successful retry assertions are unchanged.

On `283b2f6`, [CI](https://github.com/rapidclock/ede/actions/runs/49007737049)
passed on macOS and Ubuntu. The user approved finalizing Stage 4 as
`0.2.0-stage4` for merge into `feat/sessions`.
