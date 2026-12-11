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

Pending. Record M1–M3 results, controlled orderings, mutation evidence, native
mouse and keyboard outcomes on macOS and Ubuntu, and limitations here.
