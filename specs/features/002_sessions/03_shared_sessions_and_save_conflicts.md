# 03 — Shared sessions and save conflicts

Final stage version `0.2.0-stage3`. Depends on [02 — Session lifecycle and restoration](02_session_lifecycle_and_restoration.md).
Implementation branch `stage/sessions_shared_views` when authorized.

## Outcome

Two `ede` windows using the same local profile can browse the same sessions
and tabs and edit independently. Shared file saves and scratch checkpoints are
visible to clean views. Conflicts preserve both versions. Quitting one window
lets the other continue in place.

## Shared state and independent windows

Use the [V2 catalog and instance leases](02_session_lifecycle_and_restoration.md#catalog-and-objects)
from stage 02. A background task checks the catalog generation every 250 ms
while attached. Read a fresh catalog on attachment, when the Sessions pane
opens, and after each local publication. Reconcile only after a complete
newer snapshot. Coalesce redundant observations, retain at most one read and
reconciliation in flight per instance, and retry with backoff after I/O
failure. Keep the last good view and show the failure. Before a shared write
or the first local mutation that needs a dirty claim, read current authority
under the registry lock even if the UI has not received a poll result.
Subsequent local edits reuse their admitted claim. A peer's content change is
visible after publication and successful preparation, independent of that
peer's caret and selection.

- Reconcile published session and tab membership while a window is open.
  Keep active session, active tab, caret, selection, scroll, Undo, clipboard,
  and search state local to the window. A peer's selected tab or viewport
  never establishes local focus. If a peer removes a clean tab, select a
  nearby surviving tab in that window when needed. Keep each window's action
  authority tied to the session, tab identity, and current revision.
- Make registration and reconciliation asynchronous with bounded resource use.
  Build on the work claims from stage 02 to track both clean attachments and
  outstanding work, including parked buffers. Recover stale attachments on
  process exit or crash. Treat a suspended or stalled live instance as an
  active owner of its outstanding work. On initial attach and periodically
  while live stream rows are visible, check their owner leases even if the
  catalog generation has not changed. Reap dead owners' stream rows as a
  normal catalog transaction. Capacity and guard checks also recheck lease
  liveness under the registry lock.
- **Quit** uses the current instance's save and scratch flush guards. Once
  complete, detach that window and release its resources and authority. Other
  windows retain their focus and can keep editing. They may observe changes
  published while Quit was in progress. The session registry survives the last
  attached window. Live stdin and Follow capture remain with the initiating
  process and retain their existing stop and promotion behavior.

### Applying peer changes

Use one reconciliation plan keyed by stable IDs. Row addition updates the list
and leaves local focus intact. Removal unloads a clean view and revokes its
input epoch. If the active tab was removed, choose the row now at its former
position, else the preceding row, else the empty editor. Shared rename or
move retains parked local identity where valid. Conversion by a confirmed
peer Save As invalidates the old kind and reloads the named row. A clean peer
reloads only the changed content and maps local caret, selection and viewport
using the existing grapheme-coordinate refresh logic. A matching application
revision, stable row, and still-clean buffer are required at install time.
Discard an obsolete prepared refresh without discarding local edits. Reuse
the existing clean-refresh history rule and capacity limits.

Keep shared metadata polls and document refresh separate. Catalog generation
changes do not imply that text changed. Ignore view-only updates in live
windows. Use scratch content revisions to request object reloads and the
existing file observation and version checks for named paths. A successful
local save or checkpoint advances the originating view's baseline to the
acknowledged revision. Keep any later edit dirty with that baseline. Revoke
stale search and paste actions when their target changes or leaves the active
session.

During switch, register the destination as attaching alongside the old active
session. Commit active presence under the registry lock only if the target
session still exists and the admitted state is still valid. A gap between poll
and commit is handled by reloading or refusing the stale action. Release the
attaching state on cancellation, and preserve the old active view. On Quit,
retain leases and claims while work is unresolved. Flush every dirty scratch
owned by this instance, including parked ones, and handle guarded named files
and streams before dropping the lease. Terminal loss releases authority when
the process actually exits and leaves durable checkpoints available.

## Named files

- Reuse clean-file refresh after a peer or external editor publishes to disk.
  Preserve local edits when the file changes under a dirty buffer. Refuse a
  stale Save with `report.txt changed on disk. Your edits are still in this
  tab.` or an equivalent file-specific diagnostic. For cooperating `ede`
  processes using this profile, serialize final publication with
  `file-save.lock` and recheck the acknowledged file baseline while holding
  it. Keep existing metadata and identity checks for external writers and
  other profiles. Preserve the existing uncertainty workflow when the
  publication outcome is uncertain.
- Offer **Keep Editing** (also Escape), **Open Saved Version**, and **Save As**
  on the known file-change conflict. Keep Editing focuses the original tab and
  preserves edits and Undo. When the dialog has come up by itself, the user stays
  where they are instead (see [Save All](../005_ssh_and_unlimited_tabs/11a_save_all.md#from-the-final-checks)).
  Save As uses the existing create-only file picker.
  Open Saved Version opens a clearly labeled read-only snapshot of the current
  disk text, local to the affected window and session. It can be searched and
  copied, and a repeat request refreshes the same comparison tab. It uses local
  tab capacity and has no shared membership. Allow one comparison per source
  tab. If a shared tab added by a peer needs that slot, release the oldest
  local comparison and show a notice. On unreadable or invalid input, capacity
  limits, or canceled preparation, report the result and keep the original tab
  and work available. Save, mutation, and move commands are unavailable in a
  comparison tab. A conflict Save As writes a copy and keeps the original
  shared tab at its existing path. On confirmation, attach the copy under a
  new ID if there is room and show the saved path if there is no slot for a
  copy tab. Reload the original from disk; if it cannot be read, keep the
  existing view available and report the saved copy's path.

## Scratches

- A shared scratch has a durable content revision separate from view metadata.
  Clean windows refresh after a published content checkpoint. Refresh preserves
  each window's own position as far as the updated text allows. A dirty buffer
  keeps its starting revision until it publishes or resolves a conflict. A
  stale or failed checkpoint leaves the published version and private edits
  intact. View-only changes preserve the content revision. Carry the latest
  accepted local document revision into checkpoint preparation and release the
  dirty claim only when that exact revision is acknowledged or safely resolved.
- When two buffers edited the same base, the first durable content checkpoint
  becomes the shared version. Offer to keep the other text as a separate scratch
  with a new ID or save it as a new file. Preserve the original scratch at the
  winning revision. **Keep as Separate Scratch** stages and publishes the
  local conflict as a new scratch in the same session. On success, move the
  local working buffer and history to that ID, and let the original row show
  the published version. **Save As** creates a separate regular file, with
  separate tab membership if there is room. When no slot is available, report
  the saved path and restore the original tab to the published revision after
  the file is confirmed. **Keep Editing** or Escape leaves the private conflict
  attached to the current window and the original shared revision intact.
  Retain the conflict and claim until one resolution is durable or the user
  explicitly discards it. A canceled save or failed Quit preserves the claim
  and buffer. A capacity failure creating a separate scratch leaves Save As
  available. Until the user publishes the separate scratch or file, the
  losing edits are private unsaved work in the running instance. On abnormal
  process termination, recovery restores the last durable shared checkpoint
  and any confirmed copy. Normal Quit must resolve the private conflict
  before letting the process exit successfully.
- Pending replies and persistence cleanup remain bound to the work's stable
  identity, revision and authority. A late checkpoint cannot recreate a
  retired scratch or write into a named file created by Save As.
- A scratch Close confirmation also keeps the durable content revision from
  when the dialog opened. If a peer advances that revision while the dialog
  is open, the original decision cannot remove the newer checkpoint.

## Acceptance and checks

- **C1.** Attach two windows to one session. Open and close clean tabs and
  observe membership in both. Switch tabs, scroll, and select text
  independently. Quit a window with normal guards and continue typing and
  saving in the other. Reopen after the last window exits. Repeat with parked
  work, a crashed or suspended peer, and an unrelated profile.
- **C2.** Save named text while the peer is clean, then while both have local
  edits. Confirm clean refresh and that the losing Save leaves the exact disk
  and local bytes intact. Exercise all conflict actions, read-only commands,
  repeated snapshot requests, missing files, and full capacity. Gate competing
  saves immediately around the publication check and exercise external writes.
- **C3.** Check clean scratch refresh and independent caret. Gate concurrent
  checkpoints from the same base, including a view-only checkpoint and an
  unresolved result during Quit. Verify both text versions through each
  recovery action, cancellation, capacity or I/O failure, and a late reply.
  Kill the losing instance before resolving the conflict and verify recovery
  still shows the last durable shared checkpoint. Repeat after keeping a copy
  and verify the copy restores separately.
  Deliberately break the relevant save and checkpoint guards in isolation and
  confirm the intended assertions fail.

C1–C3 feed [integrated acceptance S3](06_integrated_live_acceptance.md#live-scenarios).
Cross-window tests use two real processes and isolate the state directory.

## Validation record

Branch `stage/sessions_shared_views` starts at `ea00a10`, the merged Stage 2
catalog and legacy upgrade on `feat/sessions`. The user approved completing
the Stage 2 runtime prerequisites on this branch. The candidate binary
reported `ede 0.2.0-stage3.dev.1` on both platforms. [PR #31](https://github.com/rapidclock/ede/pull/31)

On `42e0c78`, [draft CI](https://github.com/rapidclock/ede/actions/runs/48940832384)
and [ready-for-review CI](https://github.com/rapidclock/ede/actions/runs/48941143827)
passed, including the Ubuntu constrained-memory checks. The user approved
finalizing Stage 3 as `0.2.0-stage3` for merge into `feat/sessions`.

| Check | Evidence |
| --- | --- |
| C1 | Two-process tests verified shared membership, the 64-tab limit and slot reuse, independent Quit, and relaunch. A two-window terminal test covers creating and renaming from the compact Sessions pane, live peer list updates, and returning to parked edits. |
| C2 | Two-process tests verified clean refresh, exact winning bytes, the losing editor's Undo history, a read-only comparison, and a create-only Save As copy. The existing refresh regression covers missing, invalid, and retargeted named files. In the gated save test the contender completes preflight before the winner publishes. A separate lock probe confirms exclusive ownership through directory sync. |
| C3 | Two-process tests verified independent scratch edits, a durable winning checkpoint, a separate private copy, and relaunch with both versions. Gated tests verified clean refresh with Undo and Redo, refusal to grant dirty authority over unseen peer bytes, rejection of stale Close after a peer checkpoint, and settling a failed Save As reservation release through either retry or clean Close. |

Independent reviewers ran the guard mutations in isolated copies. Removing
the final named baseline check let the stale save report success. Removing
loaded scratch authority overwrote the exact peer bytes. Bypassing either
the Close prompt's captured revision or the registry's comparison let the
stale discard succeed. The corresponding checks pass with the guards in place.

Formatting, Clippy with warnings denied, and the locked workspace suite
passed on macOS 27.2.1 arm64 and Ubuntu 26.10 arm64 in UTM with Rust 1.100.0
on `4319d45`. The updated guard and list checks are exercised by the draft's
normal workspace suite. [First draft macOS CI](https://github.com/rapidclock/ede/actions/runs/48923809543)
The independent legacy executable check also passed against an unmodified
Ede 0.1.8 binary on both platforms.

The first ready-for-review run exposed a terminal capacity test that clicked
while tabs were still restoring. The test now waits for the peer to load the
last tab, verifies automatic fallback when that tab closes, and then reuses
the slot. An Ubuntu clipboard case exposed a missed initial OSC 52 write
under scheduler load. Its backpressure timer now starts when the first
nonblocking write needs to retry. [Initial ready-for-review CI](https://github.com/rapidclock/ede/actions/runs/48925736224)

On `c25eb6b`, formatting, Clippy, and the locked suite passed on both local
platforms and [draft CI passed](https://github.com/rapidclock/ede/actions/runs/48939578502).
The [macOS rerun](https://github.com/rapidclock/ede/actions/runs/48939880729/job/150521982143)
showed a settings test clicking the old compact coordinates after resizing.
It now waits for the full Clipboard sidebar label before locating the field.
The [64-tab fixture](https://github.com/rapidclock/ede/actions/runs/48940402536)
showed “Waiting to load” after five seconds on macOS. Restoring the last
queued tab now has a separate 60-second deadline before checking its status.

On `4319d45`, two native macOS Terminal windows and two native Ubuntu Ptyxis
windows confirmed a shared tab, a clean peer's named-file refresh, exact
winning disk bytes, Keep Editing, and continued editing after the peer quit.
The native macOS pointer opened Sessions. The UTM display showed the expected
editor state, while host pointer delivery returned `noWindowsAvailable`.
Automated terminal cases exercised mouse interactions and the scratch conflict
on both platforms.
