# Sessions

Overview approved for `0.2.0`. Stage specifications include the implementation
design and acceptance criteria. Branch
`feat/sessions`, based on `main` at `f94760d` (`0.1.8`). All six stages are
merged into `feat/sessions`. After the final feature review, the user approved
finalizing the feature as `0.2.0` for merge into `main`
([PR #35](https://github.com/rapidclock/ede/pull/35)).

## Requirements

- One `ede` window can browse and switch between sessions using a **Sessions**
  button like **Tabs**. Each session has its own tabs. More than one `ede`
  instance can view the same session. Each window controls its own active
  session and tab, caret, selection, and scroll position.
- Windows edit independently. Clean windows pick up published file saves and
  scratch checkpoints. A conflicting save or checkpoint preserves the local
  edits and the already published version.
- There is exactly one special session named `default`. It receives scratch
  files retained before Sessions was introduced. New scratches belong to the
  session in which they were created. The sessions open at the end of one run
  are available again on the next launch.
- A plain interactive `ede` launch opens `default`. A launch with file
  arguments, stdin input, or `--follow` creates a new session. Naming is
  optional. The generated session number is one greater than the greatest
  number among existing sessions, starting at 1.
- The Tabs pane can move a single scratch or file tab, or a selection of
  several tabs of either kind, to another session. Space, a mouse control on
  each row, and a visible **Select All** action support multi-selection.
- Closing a session that contains scratches offers **Discard All**, **Save
  Individually**, and **Move All**. Users can cancel the close.
- **Quit** exits the current instance. Other windows continue operating in
  their chosen sessions, and the sessions remain available on the next launch.
- The workspace header places the tab headings and **Sessions**, **Tabs**,
  **Menu**, **Quit** above a thin divider. **Settings** is available through
  **Menu**. Both workspace dividers have a small vertical gap on each side.
- Follow existing pane conventions for outside-click dismissal, keyboard
  navigation, and double-click activation. Existing file picker navigation
  remains available. Session identity must support attaching a folder in a
  future feature.
- Live-test every accepted user-visible behavior on this macOS machine and in
  the local Ubuntu 26.10 UTM guest before implementation handoff.

## Interaction design

### Workspace layout

Keep the tab headings and their close targets on the left of the header row.
On the right, order the buttons **Sessions**, **Tabs**, **Menu**, **Quit**.
Keep **Settings** in the existing **Menu → Settings → Settings** path and
remove the standalone button and its focus target. Make Sessions discoverable
through Menu and keyboard focus as well.

Draw matching thin rules across the full width, one below the header and one
above the status row. Center each rule in its own terminal row so there is a
small amount of space above and below the stroke within that row. Keep the
existing full-width status text. The centered footer rule supersedes the
lower-edge placement in [Document information A6](../../improvements/document-information.md#status-bar-divider).
Neither rule creates a document or control hit target.

Keep the header compact at 40×8 by reducing button gaps to one cell if needed
and clipping the active tab heading while leaving its close target visible.
This fits one header row, one header divider row, four document rows, one
footer divider row, and one status row. Show the active session name in the
workspace where space permits and identify the full name in the Sessions pane.

Use the same geometry for rendering, caret placement, pointer hit testing,
drag autoscroll, and search placement. Both divider rows remain visible when
editing and scrolling. Find and Find & Replace keep their controls and usable
results at 40×8. Overlays retain the existing ability to cover divider rows
when needed for their borders and controls.

### Sessions

The pane lists `default` first and other sessions in creation order. Mark the
session active in this window. Single click highlights a row. Enter, **Switch**,
or double-click activates the highlighted session in this window. **New**
offers an optional name and switches to the new session. A blank name uses
`Session N`. **Rename** can assign or clear a custom name. **Close Session**
targets the highlighted session.

Keep the number when assigning a custom name, and include it when computing
the current maximum. Closing the highest-numbered session can make that number
available again. Two concurrent launches must receive distinct numbers.
Name rules use case-insensitive uniqueness, trim surrounding
whitespace, reject control characters, and reserve `default` and the generated
`Session N` pattern for system names. Keep a separate stable ID even when a
generated number becomes available again.

Switching away leaves the session open. **Quit** or Ctrl+Q handles this
instance's own unsaved files and final scratch checkpoints, then detaches the
window. Other windows keep their current session, tabs and position. They may
observe the normal file saves and checkpoints published during Quit. The shared
session remains available even after its last window exits. A terminal loss or
crash releases the instance's attachment and leaves its last durable scratch
checkpoint available for recovery.
The private clipboard stays with the window across switches. Find and Replace
are scoped to the current session. **Close Session** removes a regular session
from the shared list after its close checks. `default` stays in the list and can
be emptied by closing or moving its tabs.

`ede a.txt b.txt` creates one new session with the listed files. Piped or
redirected stdin and `--follow FILE` open in a new session and retain the
existing stream behavior. A stdin tab that becomes a scratch belongs to that
new session. `--safe-config` alone still opens `default`. Preserve validation
before a session is created for a CLI launch. The existing CLI opens startup
input in a fresh editor process and can also restore retired scratches. With
Sessions, those legacy scratches belong to `default`.

### Save conflicts

If the file on disk differs from the tab's last acknowledged version, refuse
the save and keep the local edits and Undo history in the original tab. Explain
the result in the window where Save was requested, for example `report.txt
changed on disk. Your edits are still in this tab.` This applies whether
another `ede` instance or another program saved the file.

Conflict actions are **Keep Editing**, **Open Saved Version**, and
**Save As**. **Keep Editing** or Escape leaves the original tab active.
**Open Saved Version** opens the current on-disk text in a clearly labeled
read-only tab for this window. The user can switch between the two versions,
search, or copy text from the saved version. A repeated request refreshes and
reuses the comparison tab for that path. If the file cannot be read or the
window is at capacity, report the reason and keep the edited tab available.
**Save As** saves the local edits to a new path under the existing create-only
guard. A subsequent Save to the original path still checks its acknowledged
baseline. Keep the existing uncertain-save workflow if publication may already
have occurred.

### Tabs and moving

Keep the active-tab marker and single-row highlight. Give multi-selection its
own marks. A click on a row checkbox toggles its mark. Space toggles the
highlighted row. **Select All** is visible and works with mouse and keyboard,
including rows below the visible list. Provide an equivalent way to clear the
marks. Arrow keys and scrolling preserve marks. Show the marked count even
when some marked rows are out of view. Plain Enter and a double-click on the
row label switch to the tab. Details and Close Selected Tab still act on the
highlighted row. **Move** uses the marked set, or the highlighted row if there
are no marks. The full move flow is operable by mouse alone, including at 40×8.

**Move** opens a destination list of existing sessions. Enter, double-click, or
**Move Here** confirms the destination. Escape, **Back**, or a complete outside
click returns to Tabs with the marks intact. The source remains active after a
successful move. Append the transferred tabs in source tab order and select the
nearest surviving tab if the active one moved.

Transfer the actual tab, including unsaved edits, text format, and in-memory
undo history. Keep the scratch's durable identity and contents. Reject the whole
batch if the destination lacks capacity, already contains the same named path,
was removed while the chooser was open, or any selected tab is busy or ineligible.
Identify the reason and keep the selection available for retry. Treat a live
stdin or Follow tab as ineligible in the first release. Valid stdin that has
already become a scratch follows the normal scratch rules.

### Closing a session

The confirmation names the session and counts its scratches, including empty
ones and any retained scratches that could not be loaded. Dirty regular files
use the current Save, Discard, and Cancel checks. Resolve regular-file and live
stream guards before committing a destructive scratch operation.

### Closing with other windows attached

1. Tell the initiating user how many other windows are viewing the session and
   that they will switch to `default` after it closes. Keep **Cancel** focused
   and make **Continue** explicit. Include this warning in the first close
   dialog if scratches or other checks already require a dialog.
2. If another window has unsaved named-file edits, uncheckpointed scratch
   changes, or an unresolved save in this session, stop the close and explain
   what needs attention in that window. Include windows with parked edits even
   if they are looking at another session. Apply the usual guards to the
   initiating window's own edits. Recheck at commit in case another window
   acquires edits or starts viewing after the prompt.
3. After the close commits, switch only windows currently viewing the closed
   session to `default` and show a status message naming the closed session.
   Refresh the session list everywhere. Canceling or failing a pre-commit check
   leaves other windows where they were.

| Choice | Behavior |
| --- | --- |
| **Discard All** | Confirm the destructive choice explicitly with Cancel as the initial focus. Retire all scratches when the close commits. Named files already on disk are left intact. |
| **Save Individually** | Open the existing Save As picker for each scratch in session order, with progress such as `2 of 4`. Close after the final successful save and any remaining guards. If the user cancels or a save fails, keep the session and every unsaved scratch. Successful earlier saves remain on disk as named tabs. A scratch that cannot load blocks this route until it can be recovered or the user chooses another option. |
| **Move All** | Choose an existing destination and transfer all scratches, including retained ones. If the destination cannot accept the complete set, leave the session open and report why. Commit the transfers with the session removal after the close checks. |

For example, a session has three scratches. After saving the first as
`notes.txt`, the user presses Escape in the second Save As picker. The session
stays open with `notes.txt` and two scratches. A later close asks about those
two scratches. Each Save As is a normal file creation that stays on disk if a
later step is canceled. A failed or uncertain Save As keeps the current scratch
available until the result is acknowledged.

Escape or Cancel backs out before commit. Use outside clicks to dismiss
browsing panes, name fields, and destination lists. A click must press and
release outside the same still-valid pane and is consumed there. Keep the
existing explicit choice for destructive confirmations and guarded Save As.
Double-click activation requires two complete clicks on the same current row
within the existing interval. Reordering, resize, scrolling, dismissal, and
unrelated input invalidate stale clicks.

## Implementation research

### Existing boundaries

| Area | Current behavior and consequence |
| --- | --- |
| [Runtime](../../../src/runtime.rs) and [editor](../../../src/editor.rs) | One TTY creates one Editor and one Coordinator. The Coordinator has one active tab and output screen, with tab state parked in a single list. Input epochs authorize queued mutations. Preserve each process's view geometry, active tab, caret, selection, clipboard, and search when introducing the shared tab list. |
| [Tab lifecycle](../../../src/editor/session.rs), [refresh](../../../src/editor/refresh.rs), and [save](../../../src/document/save.rs) | Tab IDs are process-local. Opening the exact same native path spelling focuses an existing ordinary tab. A clean named tab refreshes after an external save. A dirty tab keeps its local edits, and Save checks the current file against its acknowledged baseline. Use a stable tab ID for membership and reuse refresh and save conflict checks for independently edited copies. Cooperating `ede` processes can serialize publication to the same destination and recheck the baseline under that serialization. |
| [Persistent scratches](../../../src/recovery.rs) and [restore](../../../src/editor/recovery.rs) | Each process holds a live owner lock and claims retired owners' scratches on startup. The store checkpoints immutable objects and atomically rewrites the catalog. Startup admits CLI tabs first, restores scratches in remembered order, and leaves overflow in the recovery list. The ownership model and scope supersede the live-instance isolation described in [MVP Stage 05](../001_initial_mvp/05_scratch_recovery.md#instance-ownership). |
| [Panes](../../../src/app/dialogs.rs), [layout](../../../src/ui.rs), and [input routing](../../../src/app.rs) | Tabs has one highlighted row and separate switch, close, and details controls. Layout generates both render and hit targets and already wraps controls. The file picker validates a second click against row, position, revision and the 400 ms interval. Share applicable primitives with Sessions and the destination chooser. Keep focus and hit targets valid at 40×8. |
| [Workspace geometry](../../../src/ui.rs) and [search layout](../../../src/ui/search.rs) | The document origin is currently one row below the header, and the footer already reserves a row for its rule. Move document row offsets to the shared content rectangle so the new divider changes rendering, caret, pointer and floating search geometry together. The current tab-strip width is anchored to the standalone Settings button. Anchor it to the Sessions control in the new header. |
| [Launch](../../../src/lib.rs), [streams](../../../src/editor/streams.rs), and [search](../../../src/editor/search.rs) | The frontend validates its controlling TTY and takes ownership of piped stdin. EOF can turn the same tab into an editable scratch. Keep stream capture with the initiating process, and preserve descriptor ownership, EOF promotion, and signal and TTY cleanup. Session switches revoke stale actions and make **All open tabs** mean tabs in the current session. |

### Shared state and process model

Each process owns local buffers and history. Processes share the session
registry, ordered tab membership, and published contents. For named files the
on-disk file is the published revision. A window sees a peer's save through
normal clean-file refresh. A dirty peer keeps its work and gets a conflict
error on Save.

For scratches, the existing checkpoint supplies a durable revision in place of
a named file. A clean peer refreshes from a new checkpoint. Record
the base revision of each dirty scratch, so publication only succeeds if the
base is still current. If both windows edited the same base, the first durable
checkpoint wins that revision. Keep the other window's text and offer to keep
it as a separate scratch or Save As. A conflict must survive a failed close or
Quit without losing either version. View movement and view-only checkpoint
updates preserve the content revision.

Use the existing `EDE_STATE_DIR` profile and process boundary. The shared
`EDECAT02` catalog stores session and tab IDs, membership, order and content
references. The existing registry lock serializes catalog commits and work
claims. Each process holds an OS-backed instance lease and records pending
work, including parked edits, before admitting a destructive operation.
Named-file publication uses a separate profile lock. Instances discover new
catalog generations by bounded background polling. Attachments initialize
their view from saved metadata and then keep it local. Retain 64 shared
ordinary tabs per session, bounded local buffers, and a session-scoped Recovery
list for retained overflow. [Catalog and leases](02_session_lifecycle_and_restoration.md#catalog-and-objects) · [Reconciliation and conflicts](03_shared_sessions_and_save_conflicts.md#applying-peer-changes)

### Durability and concurrent operations

- Upgrade `EDECAT01` in place under the existing bootstrap lock. Wait for all
  legacy leases to be released. Import the scratch metadata and reference the
  same immutable objects. Atomic replacement makes retries idempotent. The
  legacy reader rejects the V2 magic before it runs maintenance.
  [Legacy upgrade](02_session_lifecycle_and_restoration.md#legacy-upgrade)
- Each catalog mutation rechecks the affected identities, revisions and work
  claims under the registry lock. One atomic catalog replacement commits
  membership and scratch references together. An operation receipt resolves
  uncertain acknowledgement before any retry. A move keeps the tab IDs and
  rebinds local state. A close removes the IDs, revokes stale work, and sends
  affected views to `default` after publication.
  [Move commit](04_move_tabs_between_sessions.md#move-request-and-commit) · [Close commit](05_close_sessions.md#close-plan-and-commit)
- Reopen persisted named paths using current file validation. If a file is
  missing or unreadable, surface it in its owning session and retain enough
  information to retry or remove its entry. Keep the current guarded Quit policy
  for dirty regular files unless separately approved. Scratch recovery retains
  the last durable checkpoint after abnormal exit and flushes all affected
  scratches before a successful normal Quit.

### Interaction references

- tmux provides a session chooser with focused-row navigation. In `ede`, the
  selected tab and viewport belong to each individual window. [tmux getting started](https://github.com/tmux/tmux/wiki/Getting-Started)
- Zellij keeps exited sessions browsable and provides a separate permanent
  removal operation. That makes the distinction between leaving a session and
  closing it useful to make explicit in `ede`. [Zellij session resurrection](https://zellij.dev/documentation/session-resurrection)
- VS Code supports discrete and range selection in Tabs and moves tabs across
  editor groups. Visible marks and keyboard toggles give a terminal equivalent
  even when the terminal reserves mouse modifiers. [VS Code tabs](https://code.visualstudio.com/docs/editing/getting-started/userinterface#_tabs)

## Stages

Implement authorized stages on `stage/` branches from `feat/sessions`, with
their PRs targeting `feat/sessions`. Finalize each stage at its exact version
from the table after final review and explicit human approval. Keep
`Cargo.toml` and the `ede` entry in `Cargo.lock` at that version, and verify
the stage build's `ede --version` before merging into `feat/sessions`. Record
the verified version in the stage's validation record. The integrated stage
finalizes as `0.2.0-stage6`. Finalize the feature as `0.2.0` on `feat/sessions`
after its separate final review and explicit approval, before merging into
`main`.

| Stage | Final stage version | Observable outcome | Validation |
| --- | --- | --- | --- |
| [01 — Workspace layout](01_workspace_layout.md) | `0.2.0-stage1` | Both thin dividers and the compact header are usable at 40×8. Settings opens through Menu. Stage 02 adds the Sessions button. | [01 results](01_workspace_layout.md#validation-record) |
| [02 — Session lifecycle and restoration](02_session_lifecycle_and_restoration.md) | `0.2.0-stage2` | Create, name, browse, and switch sessions. `default`, CLI launch selection, legacy migration, and normal relaunch work. | [02 results](02_session_lifecycle_and_restoration.md#validation-record) |
| [03 — Shared sessions and save conflicts](03_shared_sessions_and_save_conflicts.md) | `0.2.0-stage3` | Two windows see the shared tabs and published changes, edit and navigate independently, recover conflicts, and quit independently. | [03 results](03_shared_sessions_and_save_conflicts.md#validation-record) |
| [04 — Move tabs between sessions](04_move_tabs_between_sessions.md) | `0.2.0-stage4` | Select one or many tabs with mouse or keyboard and move the batch with its contents and local history intact. | [04 results](04_move_tabs_between_sessions.md#validation-record) |
| [05 — Close sessions](05_close_sessions.md) | `0.2.0-stage5` | Close a session with the three scratch choices. Cancel safely, and switch peer windows only after a confirmed close. | [05 results](05_close_sessions.md#validation-record) |
| [06 — Integrated live acceptance](06_integrated_live_acceptance.md) | `0.2.0-stage6` | Verify the complete feature on the macOS host and Ubuntu 26.10 in local UTM, with the same candidate revision and native terminal input. | [06 results](06_integrated_live_acceptance.md#validation-record) |

### Implementer handoff

Read [AGENTS.md](../../../AGENTS.md), this overview, the assigned stage, and the
validation records of its dependencies. Start from `feat/sessions` after the
preceding stages have merged. Stage 01 can start once implementation is
authorized. Keep the work and review scoped to the assigned stage. Use its
acceptance criteria to write and run a focused failing test before the change,
or specify a repeatable manual check when automation is impractical. Record
results, the verified version, and outstanding checks in that stage.

The stage specs define the base design and acceptance. Use the catalog,
migration, work claims, and reconciliation described in stages 02 and 03 for
subsequent moves and close. Record any amendments in the applicable stage.
The integrated stage depends on working native terminal input in both
environments.

## Base design decisions

The approved scope and the design choices below form the implementation
baseline. Record later amendments in the affected stage.

1. **Restore and names.** Restore named file paths, order and initial focus
   alongside scratches. Guard dirty named files on Quit. Use the specified
   rename and uniqueness rules. The Sessions pane is the selection interface
   for prior sessions. A `--session` flag is a follow-on option.
2. **Shared close.** Close removes the session from the profile after guard
   checks. Warn before moving clean peer windows to `default`. Unresolved peer
   work blocks the close. Closed sessions are removed from the registry.
3. **Tab moves.** Preserve unsaved edits and undo. Append in source order and
   keep the current session active. Reject a duplicate path, insufficient room,
   or ineligible tab as a whole batch. A file can have independent buffers in
   different sessions. The chooser lists existing destinations. Live stdin and
   Follow stay in their current session. A stdin tab can move after promotion
   to an editable scratch.
4. **Close and cancel.** Successful Save As steps survive a later cancellation.
   Destructive confirmations and guarded Save As require explicit dismissal.
   If **Move All** cannot fit, keep the whole set in the source and let the user
   choose another existing destination.
5. **Folder scope.** Opening a folder is planned as a follow-on using stable
   session IDs.

## Live acceptance and validation

Use the same candidate revision with isolated fixture and state directories in
native macOS Terminal or iTerm and in Ptyxis in the local Ubuntu 26.10 UTM guest.
Use two real terminal windows for concurrent cases. Repeat the keyboard and
mouse routes on each OS, including native mouse delivery, and record the
revision, terminal, inputs, visible results, file bytes where relevant, and any
blocked case. PTY automation complements these checks. Prior [mouse validation](../../improvements/mouse-selection.md#live-terminals)
recorded graphical targeting failures in both environments. Plan a working
guest-local input route and verify gesture delivery before relying on it.

| Check | User-visible acceptance to exercise on both platforms |
| --- | --- |
| S1 | Open Sessions with the button and keyboard. Create unnamed and custom-named sessions, and verify current-maximum numbering, including after a rename or close. Switch with keyboard and double-click, verify each tab list, and check the session indicator and controls at 40×8. |
| S2 | Upgrade a legacy profile containing multiple scratches, including an empty one. Confirm a single `default`, contents, order, and no duplicates. Quit and relaunch with several open sessions and verify the approved restoration. Check that plain `ede` opens `default` while file, stdin, and Follow launches create new sessions and send their input there. |
| S3 | In two windows in the same session, switch tabs, select text, and scroll independently. Save a named file in one while the other is clean, then repeat with local edits in both. Verify refresh, the save error, intact disk and local bytes, and the approved conflict actions. Verify clean scratch refresh, protection of conflicting scratch edits, and shared membership. Quit one instance and continue editing in the other without a session switch or tab removal. Reopen the session after its last instance quits. |
| S4 | From Tabs, move one scratch, one regular file, and a mixed multi-selection across sessions. Exercise checkboxes and **Select All** with the mouse and Space and **Select All** with the keyboard, including marks outside the viewport. Verify chooser cancellation, order, current edits and undo, and the destination after relaunch. Try a duplicate and a full destination and verify no partial move. |
| S5 | Run each session-close choice on a fresh fixture. Check Discard All, sequential Save As and exact bytes, Move All into another session, and behavior with dirty regular tabs. Cancel each route before commit, including after one successful save. Confirm overflow scratches are included. Check the shared-close warning, cancel, clean-window fallback with a status message, and protection of another window's unsaved work. |
| S6 | Click outside the applicable panes, including the chooser, and verify underlying content and controls receive no click. Test explicit confirmation cancellation, stable versus stale double-clicks, and directory descent and file selection in the existing picker. |
| S7 | At ordinary sizes and 40×8, verify all tab headings and close targets sit above the upper divider alongside **Sessions**, **Tabs**, **Menu**, **Quit** in that order. Check the small vertical gap above and below both rules, status text width, Settings through Menu by mouse and keyboard, and that divider clicks leave the caret and controls alone. Resize while editing, scrolling, selecting, and using Find and Find & Replace, and verify the document, caret and pointer use the same content bounds. |

Automate concurrent launch and number assignment, migration, two saves or
checkpoints of the same base, move versus checkpoint or Save As, and close
versus a stale second-window command with controlled ordering. Verify
that deliberate breaks in data-protection guards fail the expected assertions.
Test clean and interrupted runs, partial or uncertain writes, capacity and
missing files with isolated profiles. Run formatting, Clippy, and the relevant
locked regressions, and obtain independent review under `REVIEW.md` when the
feature is implemented.

### Validation record

- Design evidence reviewed against `main` at `f94760d` (`0.1.8`).
- Independent design review checked the legacy bootstrap and rejection path,
  named-file publication, and the stage contracts. The revised design verifies
  a catalog generation's durability before other windows act on it,
  revalidates a retained scratch before Save As, and clears claims when a
  canceled edit or Undo leaves a clean buffer. The affected stage checks cover
  these orderings. The reviewer rechecked the fixes and found no material
  design findings in those paths.
- On macOS, the existing `clean_named_file_refreshes_without_user_input` and
  `refresh_recovers_after_missing_invalid_and_retargeted_sources` terminal
  tests passed with `cargo test --locked --test terminal`. They exercise clean
  refresh and preservation of local dirty edits and disk contents on conflict.
- The macOS host reports 27.2.1 arm64 and tmux 3.8. UTM lists `Ubu_26_10` as
  running, and its guest lock screen is visible. UTM reported an unavailable
  guest agent. The configured SSH connection timed out. Guest release and
  graphical input delivery are pending.
- Stage 6 live acceptance S1–S7 passed on macOS Terminal and Ubuntu 26.10
  Ptyxis in UTM on 2026-12-13, and the stage was finalized as `0.2.0-stage6`.
  See the [06 results](06_integrated_live_acceptance.md#validation-record).

#### Final feature review

An independent review under [REVIEW.md](../../../REVIEW.md) covered the
integrated diff `f94760d...ac9345f` (`0.2.0-stage6`). Its findings:

- **Fixed:** Quit never finished in a window that had parked a session
  another window then closed. Publishing the parked focus failed with
  `Session no longer exists` on every poll. The window also kept that
  session's tabs loaded. Background observations now report parked sessions
  that no longer exist. The window drops their focus entries and unclaimed
  tabs, and a row Move All carried elsewhere follows its new session. Quit
  skips a parked session once the catalog confirms it is gone. Regressions
  `quit_skips_a_parked_session_closed_after_the_last_observation`,
  `a_parked_session_closed_elsewhere_releases_its_tabs` and
  `a_parked_scratch_moved_elsewhere_follows_its_row` failed before the fix
  and pass after it. In an isolated copy, disabling the Quit skip, the
  release on observation, or the rebinding of moved rows each failed its
  intended assertion.
- **Fixed:** the README now documents the named-file save conflict actions
  and no longer uses "session" for a single run or window, nor does `--help`.
- **Fixed:** the [Stage 2 record](02_session_lifecycle_and_restoration.md#closing-note--final-feature-review)
  now maps its pending draft items to the later evidence.
- **Not changed, by design:** each file, stdin or `--follow` launch creates
  a session that persists until closed, as the requirements specify.

On Linux x86_64 with Rust 1.100.0, `cargo fmt --check`,
`cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`
passed on the fix (545 passed, 18 ignored). The ignored 0.1.8 executable
test passed against an unmodified build of `f94760d`, and the ignored X11
clipboard test passed under Xvfb. Three ignored tmux 3.4 tests fail in
that container on `main` as well, so they are environmental.

The user approved finalizing the feature. `Cargo.toml`, the `ede` entry in
`Cargo.lock` and `ede --version` report `0.2.0`, against `0.1.8` on `main`.
The fix touches observation polling and Quit, which S1–S3 exercised natively
on the Stage 6 build. S1–S7 were not rerun natively on the fixed build; the
automated checks above cover the change.

#### PR review findings

An AI review of [PR #35](https://github.com/rapidclock/ede/pull/35) at
`0c6658e`, posted for the user, reported three issues. Each was reproduced
by a new test that failed before its fix and passes after it.

- **High, fixed: Move All could overwrite a peer's published scratch.** A
  parked buffer can predate a peer's checkpoint. The close compared only the
  surveyed rows, so it treated the old buffer as current. A clean buffer was
  then rebound as loaded, and its next checkpoint replaced the peer's text.
  Edits made on the replaced revision were published over it at once. Close
  now compares each scratch's loaded content with the surveyed revision. A
  stale clean buffer reloads the moved text, and edits on a replaced
  revision refuse the close with `A scratch changed in another window`.
  Regressions `move_all_keeps_a_peer_checkpoint_newer_than_the_parked_buffer`
  and `move_all_refuses_local_edits_on_a_replaced_scratch`. In an isolated
  copy, disabling the refusal or the reload each failed its intended
  assertion.
- **Medium, fixed: Open Saved Version could show the previous file after
  Save As.** The comparison was reused by source tab alone and reopened its
  old path. It is now reused only for the same file in the same session and
  replaced otherwise. Regression `saved_version_follows_the_tab_after_save_as`.
- **Medium, fixed: Close and Quit could name the old file after a peer's
  Save As.** Peer reconciliation updated the label and document path but not
  the path the save prompt shows. Regression
  `peer_save_as_updates_the_prompt_path`.

On Linux x86_64 with Rust 1.100.0, fmt, Clippy with warnings denied and the
locked test suite passed (549 passed, 18 ignored). These fixes were not
rerun natively on macOS or Ubuntu.

A second review at `721656b` reported three issues in the session-close
workflow. Each was reproduced by a new test that failed before its fix.

- **High, fixed: Save Individually could save a different revision or
  convert a scratch in another session.** The picker carried only a local
  tab id, which survives a peer's move and a newer checkpoint, so a
  submitted path wrote the moved scratch in `default` or the peer's newer
  text. The picker is now bound to the scratch's row, session, membership
  and content and to the local revision when it opens. Its path and its
  queued save are both rechecked before any file is created or row
  converted, and a change fails the close with `Review Close again`. This
  window's own idle checkpoint advances the binding, as it does the survey.
  Regressions `save_individually_refuses_a_scratch_moved_while_the_picker_is_open`,
  `save_individually_refuses_a_scratch_changed_while_the_picker_is_open`,
  `save_individually_rechecks_a_queued_save_at_admission` and
  `save_individually_follows_its_own_checkpoint_while_the_picker_is_open`.
- **Medium, fixed: Move All could leave a scratch stuck loading.** A moved
  row with unchanged content was marked loaded even when its first load was
  still running, and that load was then refused for the old membership.
  An unfinished load now reloads from the moved row. Regression
  `move_all_reloads_a_scratch_whose_load_was_in_flight`.
- **Low, fixed: Save Individually showed `2 of 1`.** Any guarded tab that was
  not a scratch counted as saved, including a named file. Only an offered
  scratch that Save As converts counts now. Regression
  `save_individually_progress_skips_a_guarded_named_file`.

An independent review of that fix found that a scratch refreshing to a
peer's checkpoint was offered while it still showed its old text, so every
save from that picker was refused. The picker now waits until the current
row has loaded, and binds to that text. Regressions
`save_individually_offers_a_refreshing_scratch_after_it_loads` and, for the
local revision check that no test covered,
`save_individually_refuses_a_local_edit_while_the_save_is_queued`.

In an isolated copy, each deliberate break failed its intended test:
disabling the recheck, the admission recheck alone, the local revision
check, the checkpoint follow, the wait for a refreshing scratch, the
in-flight reload or the offer-only count. Breaking the admission recheck or
the local revision check failed by timeout waiting for the close to fail,
because the save went ahead, rather than at the test's own assertion. With only the picker-time recheck
disabled, the admission recheck still stopped both reproductions. On Linux
x86_64 with Rust 1.100.0, fmt, Clippy with warnings denied and the locked
test suite passed (557 passed, 18 ignored). These fixes were not
rerun natively on macOS or Ubuntu.
