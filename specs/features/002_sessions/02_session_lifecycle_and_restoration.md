# 02 — Session lifecycle and restoration

Final stage version `0.2.0-stage2`. Depends on [01 — Workspace layout](01_workspace_layout.md).
Implementation branch `stage/sessions_lifecycle`.

## Outcome

The Sessions pane can create, name, browse and switch sessions. The selected
session owns the visible tabs. Launches and relaunches route input and restore
work into the correct sessions. A legacy state root upgrades to one `default`
session without losing scratches.

## Workspace and launch

- Place **Sessions** before **Tabs**, **Menu**, **Quit** and expose it through
  **Menu → Sessions → Sessions** and keyboard focus. In the pane, show
  `default` first, regular sessions in creation order, and the active session
  for this window. Click highlights
  a row. Enter, **Switch**, or a complete double-click switches. Escape or an
  outside click dismisses and restores focus. A list or geometry change
  invalidates stale row clicks. Controls remain reachable at 40×8.
- **New** accepts a custom name or an empty field, creates the session, and
  switches to it. Every regular session has an ordinal equal to the highest
  existing ordinal plus one, starting at 1. The generated name is `Session N`.
  Retain the ordinal on rename. Serialize allocation across launches. Use a
  stable internal ID that remains distinct if the ordinal is reused later.
  Protect `default` from rename and removal. The draft custom-name rules trim
  surrounding whitespace, reject control characters, require unique names
  case-insensitively, and reserve `default` and generated names. Clearing a
  regular session's name restores its generated label. Compare custom names
  with the project's existing `unicase` dependency and keep the original text
  for display. Reserve `Session` followed by a space and decimal digits under
  the same comparison. Reject a generated ordinal that would overflow, without
  publishing a new session.
- Plain interactive `ede` and `ede --safe-config` attach to `default`. A
  launch with file arguments, piped or redirected stdin, or `--follow FILE`
  creates one new session and routes its explicit input there. Preserve CLI
  validation, file order, literal native paths, stream admission, and terminal
  setup. Invalid usage and informational flags create no session. Stdin
  promotion retains the tab's session at EOF. Report individual file-open
  failures in the new session using the normal editor diagnostics.
- Switching preserves each loaded tab's local state and scopes tabs, Find,
  and Replace to the selected session. Open and Follow use the active named
  tab's parent or the launch directory, and Save As starts at the launch
  directory, as in the current picker. Use absolute paths when reopening a
  session from a different working directory. Revoke stale actions when switching.
  Keep dirty parked buffers within process-wide storage budgets. If another
  session cannot be loaded safely, keep the current session usable and report
  the admission failure. Normal Quit guards dirty named files and flushes
  this instance's scratch work in current and parked sessions. It detaches
  the window and preserves the shared registry. Explicit session removal
  arrives in [stage 05](05_close_sessions.md).

## Persistence and compatibility

- Scope the registry to the selected local `EDE_STATE_DIR` profile. Persist
  ordered membership with stable session and tab IDs, exact native named-file
  paths, and scratch checkpoint references. Restore open sessions lazily and
  keep the prior focus as an initial value for a new view. Reopen named tabs
  from disk, with retry or removal available for missing or invalid files.
  Carry forward scratch contents, format, ordering and view metadata. Keep
  retained overflow accessible in its owning session and retain the 64-tab
  baseline per session alongside existing process-wide budgets.
- During migration, validate and import recoverable legacy scratches into
  `default` once, including empty scratches and overflow. Coordinate with the
  current registry and legacy owner locks. Block upgrade while a legacy writer
  can still publish. After upgrade an older binary must fail safely on that
  profile or be prevented from mutating the source consumed by the upgrade.
  Confirm compatibility against the existing reader and writer entry points.
  Interrupted migration must leave an intact old or new catalog, with retry
  recovering exactly one copy of each valid scratch and diagnosable failures.
- Keep metadata operations serialized and revocable. Membership and durable
  revision checks must protect publication from the first stage that admits
  concurrent processes. A stale scratch checkpoint preserves local data and
  uses the normal persistence-failure and Save As route until
  [stage 03](03_shared_sessions_and_save_conflicts.md) adds live reconciliation
  and the conflict choices. Record process-backed claims for dirty or pending
  work, including parked buffers. An ordinary tab close or Save As must detect
  those claims before removing or converting shared membership.
  Peer changes are visible on fresh attachment in this stage. Continuous
  cross-window reconciliation is part of stage 03.

### Catalog and objects

Extend the existing [recovery store](../../../src/recovery.rs) and its bounded
[worker](../../../src/recovery/service.rs). Each `ede` process has its own editor
coordinator and storage service. Processes exchange metadata and immutable
scratch objects through the state directory. The existing `registry.lock`
serializes profile metadata changes. Keep its inode for the life of the
profile. The existing `objects/` format stays readable. New private files use
the current ownership, permissions and no-follow rules.

Use one profile worker for registry transactions and lease updates per process.
Use the existing storage and recovery workers for opening, validation and
bulk snapshot preparation, then send prepared objects back for publication.
Keep progress and cancellation in the existing bounded request/reply paths.
An initial edit waiting for a claim uses the existing bounded input admission
and applies only to its originating tab after authorization. Report failure
if authorization is revoked or capacity is exhausted. The terminal thread
does not wait on file I/O, and a large snapshot does not hold up claim
admission while it is being prepared.

The authoritative metadata file remains `catalog`. Use the eight-byte magic
`EDECAT02`, followed by a little-endian `u64` generation and a little-endian
`u64` record count. Each record has a `u32` length covering a one-byte kind and
its payload. Use kinds `1` for Session, `2` for Tab, and `3` for Receipt. Encode
IDs as nonzero `u128` (zero can denote an absent ID) and revisions, generation,
order, ordinal, and document coordinates as `u64`. Encode booleans and optional
non-ID presence flags as one byte, and variable byte strings with `u32`
lengths. All integers are little-endian. Named paths use the exact absolute
Unix path bytes; names and diagnostics use UTF-8. Validate counts, sizes,
record kinds, field values, uniqueness, and references before publishing. Use
streamed scans, bounded pages, and the existing resource budgets for reads and
rewrites. Reject an unknown or malformed catalog with the existing data intact.

| Record | Required fields and invariants |
| --- | --- |
| Session | Stable ID, ordinal, creation generation, optional name, membership revision, initial focus ID. An ordinal of `0` identifies `default`; it always exists and is first. Regular-session numeric labels are reusable. Stable IDs are allocated by the existing random-ID mechanism with collision checks and stay distinct across close and reuse. |
| Tab | Stable tab ID, owning session ID, order, membership revision, kind, optional saved view. A named row stores an absolute path. A scratch row stores content revision, object creator and ID, byte length, format, ordinary or Recovery placement, and the bounded load diagnostic. A live-stream row stores its owner instance ID, source kind and label. The live worker and captured bytes stay in that instance. A peer sees a read-only row identifying the stream's owning window. A dead owner's stream row is retired. Valid stdin EOF replaces its row with a scratch under the same tab ID. |
| Receipt | Instance ID, latest committed metadata request ID and its result generation. Preserve a live instance's unconsumed receipt across peer writes. The instance serializes its catalog requests, so one receipt suffices. A later request from that instance replaces the acknowledged receipt. Dead instances' receipts are reclaimable. |

Use one increasing catalog generation per publication. Assign it to every
changed session membership revision, tab membership revision, or scratch
content revision. Content changes and saved-view updates leave membership
revisions intact. Saved views are initial values for a new attachment and
store caret, anchor, top, left and preferred column. Bind scratch views to
their content revision and named views to the file's observed identity and
version. Clamp view coordinates against the current text when reopening. A
fresh attachment uses the stored focus if the tab is available, then the first
eligible tab. Switching
back in an existing instance uses that instance's parked view. Publish initial
focus on deliberate detach or clean Quit and save the current view alongside
a normal scratch checkpoint. Peers never apply saved-view updates to their
already-loaded views.

Normal tab admission allows 64 shared ordinary slots per session, including
named, scratch and live stream tabs. Legacy scratches above that capacity and
unloadable retained objects use the owning session's Recovery list. Closing a
tab frees a slot; Open/Retry in Recovery is explicit and rechecks capacity.
An unopenable named path remains a named row in Tabs with its diagnostic and
can be retried or removed there. New Scratch reserves the slot and creates an
empty durable scratch row before acknowledging creation. An edit queued behind
creation is admitted against that row. Allocate order at the end of the
current session under the lock, and compact order values within a transaction
if adding the next order would overflow.
Use bounded paging for Sessions and Recovery. Keep one `StorageService` per
process. Park loaded buffers by stable ID and release inactive view layouts;
retain buffers and history while admitted. If resource limits prevent an
attachment or open, keep the current view and report the limit.

Keep the existing `TabId`, `DocumentId`, and action sequences local. Map stable
catalog tab IDs to local tabs in the coordinator. Track active session and
parked session state there. The UI receives the current session and bounded
list summaries in its existing screen/event flow. `Select` resolves a stable
session ID on the worker, then changes local scope only after admission.
Creation, rename, tab membership and checkpoint commands all go through the
same catalog worker. Match replies to the originating request and current
input authority. Scope file monitors, queued jobs and save guards by stable
tab identity even while a session is parked. Keep process startup validation
ahead of creating the session or starting a stream.

### Mutation and recovery protocol

1. Capture the operation's stable IDs, originating window, membership and
   content revisions, and any local input or document epoch needed by its
   completion. Prepare large content writes into temporary files in `objects/`
   and synchronize them on the worker before taking `registry.lock`.
2. Under the exclusive registry lock, open the current catalog and recheck
   the operation's relevant rows and live work claims. A stale precondition
   returns a conflict or retry result without changing the catalog. A scratch
   checkpoint requires an existing scratch row with the same membership and
   base content revisions. Creation is a separate explicit operation. Late
   updates cannot create a row that was closed or converted.
3. Install any prepared immutable object under its final creator/object name,
   synchronize the objects directory, and stream the replacement catalog into
   a private temporary file in the profile root. Include the operation receipt
   and all affected membership changes. Synchronize the file, rename it over
   `catalog`, then synchronize the profile directory. The rename is the single
   visibility point. Acknowledge durable success after directory sync.
4. A failure before rename preserves all old membership and data. If rename
   occurred and synchronization or acknowledgement failed, return the request
   ID as uncertain. Before retrying, read the matching receipt under the lock
   and synchronize the current directory. A confirmed receipt completes the
   original request once. If the outcome remains unknown, keep the affected
   local work and guard active and report it. A new process after a crash uses
   whichever complete catalog is present. Reclaim unreachable objects only
   after the currently visible catalog is known durable.

A reader that sees an unverified newer generation takes the registry lock,
reads and validates the current catalog, and synchronizes the profile directory
before applying it. Writers perform the same check before using an unverified
generation as the base of a new mutation. A successful peer sync can resolve
an originating process's uncertain rename. If sync fails, retain the last
good view and defer changes that depend on the unverified generation. No
window switches away from a removed session or unloads a removed tab based
solely on an unconfirmed rename.

Open scratch objects under the registry lock and hand an owned read descriptor
to the document preparation worker. The descriptor pins the object while
validation and copying occur off-lock. Stage files owned by a live preparer
stay available. Cleanup ignores live staging files, validates the current
catalog before removing unreachable objects, and stays off the terminal
thread. Preserve a restore error on the affected row if its object is missing
or invalid, so other valid rows can restore normally.

### Legacy upgrade

Use the existing bootstrap lock, catalog pathname and legacy owner lease
protocol together. In [the legacy startup path](../../../src/recovery.rs), an
owner is registered and locked under `registry.lock` before the process first
reads the catalog. Hold that same registry lock from upgrade admission through
publication. Scan the complete legacy `owners/` directory and try each valid
owner lock, including owners with no catalog rows yet. If any lease is held,
report that the older instances must quit and keep the legacy catalog intact.
An owner that exits during the scan can be detected on retry. Unsafe or
indeterminate lease metadata blocks the upgrade.

For a missing catalog, initialize V2 with `default`. For `EDECAT01`, fully
validate the legacy catalog and map only its live scratch records (entries
whose retired flag is clear) into `default`. Use the same newest-group-first
ordering as legacy restore (`group`, `owner` descending, then `view.order`, ID
ascending within a group). Preserve scratch IDs, existing object references,
format and view metadata. Preserve the newest eligible active selection and
put overflow in Recovery. No scratch content is rewritten. A bad individual
object remains recoverable as an error row. An invalid catalog aborts before
publication. Write and sync V2 to a temporary file and atomically replace
`catalog` under the lock. There is one on-disk version switch and no separate
marker. A retry reads V1 and migrates once or reads V2 and attaches normally.

A legacy launcher that was waiting for the registry lock can register after
the V2 commit, then its `Catalog::open` rejects the new magic. Its `Drop`
releases the legacy owner lock before any catalog or object maintenance runs.
V2 instances register separately from legacy owners, and an existing V2
profile skips migration even if a rejected legacy launch left a lease file.
Verify this ordering using the actual 0.1.8 executable, including the gap
between its owner registration and catalog read.

### Instance lease and work claims

Register each running process under `instances/<id>/` while holding the
registry lock. Hold an exclusive `flock` on `lease` for the process lifetime.
Store the active session, any destination being attached, and a sparse map of
protected work by stable tab ID in a private `state` file. Use the same
framing conventions as the catalog, including the instance ID. A claim records
the expected session and tab revisions and flags for local dirty state,
in-flight save or checkpoint, stream work, unresolved conflict or publication,
and operations reserving a membership transition. Use a distinct random
request ID for a transition reservation. Presence is transient. Update it
under `registry.lock` by atomic replacement; a host restart drops these
records using the unheld lease test. An unreadable state file with a held lease
blocks destructive changes. A suspended process retains its lease.

Before admitting the first mutation of a clean buffer, publish a dirty claim
and verify the tab's identity and membership under the registry lock. Cover
typing, paste, cut, Replace, and Undo or Redo that makes the buffer dirty.
Reuse the claim across subsequent edits while dirty. Keep a claim for parked
work, stream capture and unresolved jobs. Clear it once the local buffer has
no unsaved work, pending job or uncertainty. This includes a confirmed Save,
checkpoint or discard, Undo to the acknowledged clean revision and canceled
admission before the first edit or job takes effect. Clear only the matching
claim and verify there is no newer local work. Reject admission if the claim
cannot be published or the tab has an incompatible transition reservation.
A failed release is safe and retried.

| Operation | Work-claim compatibility |
| --- | --- |
| Local edit, scratch checkpoint, in-place named Save | Multiple dirty instances may coexist. Scratch publication compares the same tab membership revision and expected content revision under the registry lock. Named Save compares the file baseline under the file-save lock. Neither operation can enter through a foreign transition reservation. |
| Save As that rebinds membership, single-tab close, Move, Close Session | Reject any foreign dirty, running, uncertain or transition claim on an affected stable tab ID. Recheck under the lock, including claims with an older session field after a move. For operations split across a file save and catalog update, set a transition reservation before file publication. |
| Conflict Save As or Keep as Separate Scratch | Read the originating instance's private version and reserve a fresh destination identity. The original shared revision and other windows' claims remain valid. |
| View refresh or search | Immutable reads require identity and revision checks before installing or acting on a result. View-only updates keep content and membership revisions unchanged and may be dropped when stale. |

Use a separate profile-wide `file-save.lock` for named-file publication.
Acquire it on the save worker after preparing the staged bytes and before
the final on-disk baseline comparison. Hold it through publish and destination
verification. Registry transactions never wait on it. Before queueing any
save, admit a job claim through the registry. For conversion or rebinding by
Save As, reserve the affected tab and destination name and check for any
peer work first. Keep that reservation through filesystem and catalog
acknowledgement. Publish the new named row only after the file is confirmed;
retain the old row and scratch object if catalog conversion fails. If the
process dies between phases, the named copy and last durable scratch remain
available. This conservative recovery works without replaying an ambiguous
external file write.

## Acceptance and checks

- **L1.** Create unnamed and named sessions by mouse and keyboard, validate
  names including `default`, rename and clear a name, and switch by keyboard
  and double-click. Check outside dismissal, stale click rejection, at least
  one visible active tab at 40×8, and session-local All open tabs search.
- **L2.** Launch plain, safe-config, CLI files, stdin, and Follow; verify correct
  membership and stream behavior. Race two blank-number allocations and verify
  distinct ordinals. Exercise invalid startup and terminal loss with isolated
  profiles and verify where launch work ends up.
- **L3.** Migrate a legacy fixture with empty and Unicode scratches, distinct
  order and view metadata, and overflow. Retry a controlled interrupted commit
  and start a legacy writer before migration. Assert both exact bytes and
  exactly-once membership after reopening. Check old binary access after
  upgrade. Deliberately break the migration protection in isolation and confirm
  the intended assertion fails.
- **L4.** Create multiple sessions with file and scratch fixtures, switch back
  and check unsaved edits and view state. Quit while another session has local
  dirty work and exercise guard cancellation. Relaunch and check content, order,
  focus, a missing named path, and recovery overflow. Confirm registry data
  from another profile is independent.
- **L5.** Gate registration before the legacy reader opens `catalog`, catalog
  rename before directory sync, and scratch read admission before object
  cleanup. Verify the lease, exact receipt, and open descriptor protect each
  ordering. Hold a peer dirty claim during tab retirement or Save As, and
  verify the checks survive an unrelated commit and a suspended peer. Cancel
  an admitted edit or job before it executes, and Undo a dirty buffer to
  clean. Verify neither leaves a permanent blocker.

Map L1–L5 to S1, S2, S6, and the completed header in S7 of
[integrated acceptance](06_integrated_live_acceptance.md#live-scenarios).

## Validation record

The draft branch starts from `feat/sessions` at `ba4d911`, after Stage 1
merged. Development version `0.2.0-stage2.dev.1`. The V2 implementation is
currently compiled only into the test build. Runtime activation depends on
coordinator and worker integration for all tab kinds and work claims.

| Check | Evidence and remaining work |
| --- | --- |
| L1 | Registry tests cover naming and clearing names, Unicode case-insensitive uniqueness, reserved names, stale rename, and default protection. The Sessions pane and its input paths are pending. |
| L2 | Two independently opened registry handles allocate distinct IDs and consecutive ordinals from a synchronized start. A saturated ordinal leaves the catalog byte-for-byte intact. CLI routing and stream admission are pending. |
| L3 | Legacy fixtures preserve empty and Unicode scratch bytes, view coordinates, order, focus, and object references. Tests cover overflow, missing objects, discarded entries, and retry on either side of catalog rename. An unmodified Ede 0.1.8 built from `f94760d` blocks upgrade while live and rejects an upgraded fixture on macOS and Ubuntu. The registration boundary was exercised in the focused test suite and in the unmodified executable on Ubuntu. Full text validation during attachment is pending. |
| L4 | The codec round-trips a non-UTF-8 named path and its version-bound view. Session attachment, switching and parking, guarded Quit, and relaunch through the editor are pending. |
| L5 | Repeated directory sync failures preserve the original request ID. A peer commit retains the live instance's receipt and the original request resolves once. The independent reviewer confirmed in isolated copies that bypassing the legacy lease check and deleting a live peer's receipt each fails its intended assertion. Tab membership and claim transactions, scratch descriptor pinning, and save reservations are pending. |

On macOS 27.2.1 arm64 with Rust 1.100.0, formatting and Clippy passed.
The locked offline test suite passed across the sandboxed run and the host
terminal rerun, with 451 passing and 17 ignored by default. Nine pipe tests
initially hit the sandbox's controlling TTY restriction. All 109 terminal
tests passed with host TTY access. The separate 0.1.8 compatibility test
passed when run explicitly. The candidate executable reported
`ede 0.2.0-stage2.dev.1`. Independent review rechecked the focus, ordering,
and uncertain publication fixes.

On Ubuntu 26.10 arm64 in UTM with Rust 1.100.0, the exact draft source
revision `9fd537c` passed `cargo fmt --check`, locked offline Clippy for all
targets with warnings denied, and the locked offline test suite. The suite
reported 454 passing and 18 ignored by default, including 110 passing terminal
tests. The explicit legacy compatibility test passed against an unmodified
Ede 0.1.8 rebuilt from `f94760d`. The candidate executable reported
`ede 0.2.0-stage2.dev.1`.

With GDB 17.2 on Ubuntu, an isolated test paused unmodified Ede 0.1.8 at
`src/recovery.rs:179` in `Store::open`, after releasing the bootstrap lock and
before reacquiring it to read the catalog. The test verified it could acquire
the registry lock and that no catalog existed. V2 upgrade returned
`WouldBlock` and left the catalog absent. After the legacy process exited,
retry published V2. The test used a disposable profile and test harness.

The draft macOS retry exposed a partial terminal draw in
`find_match_rows_settings_stepper_controls_both_windows`. The test now waits
for the search form and lower border before asserting the result geometry.

The next step is to connect a profile worker and the coordinator with stable
tab IDs and revisions, then add restart and terminal checks through the normal
entry points. Native macOS and Ubuntu acceptance is pending. Finalize
`0.2.0-stage2` only after full stage review and explicit approval.

### Closing note — final feature review

This record describes the Stage 2 draft. [PR #30](https://github.com/rapidclock/ede/pull/30)
merged it into `feat/sessions` at `ea00a10` with version
`0.2.0-stage2.dev.1`, not the `0.2.0-stage2` in the
[stage table](overview.md#stages). With the user's approval, the remaining
runtime work moved to Stage 3, and no separate Stage 2 finalization was made.
The pending items above were completed and verified later:

| Check | Pending item | Where it was verified |
| --- | --- | --- |
| L1 | Sessions pane and its input paths | [Stage 3 C1](03_shared_sessions_and_save_conflicts.md#validation-record) terminal test for creating and renaming from the compact pane; live [S1](06_integrated_live_acceptance.md#final-live-acceptance--2026-12-13) on macOS and Ubuntu. |
| L2 | CLI routing and stream admission | Live [S2](06_integrated_live_acceptance.md#final-live-acceptance--2026-12-13): plain launch, file arguments, redirected input, a live pipe to EOF, and Follow. |
| L3 | Full text validation during attachment | Live S2 migrated the pristine 0.1.8 profile on both platforms and matched all 75 scratch payloads byte for byte, including the overflow in Recovery. |
| L4 | Attachment, switching and parking, guarded Quit, relaunch | Stage 3 C1 two-process tests (parked edits, independent Quit, relaunch); live S1–S3. |
| L5 | Membership and claim transactions, scratch pinning, save reservations | Stage 3 C2 and C3 gated tests and guard mutations; the Stage 4 and Stage 5 move and close tests that pin scratches (`move_all_is_atomic_and_preserves_order_and_recovery`, `move_tabs_checkpoints_new_branch_after_compaction`). |

Native macOS and Ubuntu acceptance for the whole feature is recorded in
[Stage 6](06_integrated_live_acceptance.md#validation-record).
