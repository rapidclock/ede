# 06 — Integrated live acceptance

Final stage version `0.2.0-stage6`. Depends on [stages 01–05](overview.md#stages).
Implementation branch `stage/sessions_live_acceptance`, started from
`feat/sessions` at `ba06001` (`0.2.0-stage5`).

## Outcome

The complete Sessions feature has acceptance evidence from the same candidate
revision running in native terminals on the macOS host and Ubuntu 26.10 in the
local UTM guest. The record covers native mouse and keyboard input, two-window
behavior, durability, and the header layout. The public README describes the
resulting behavior and commands as a self-contained usage guide.

This stage also refines the header, the Sessions pane and the Tabs pane
([R1–R4](#workspace-and-pane-refinements)) before the live run, so the
acceptance evidence covers the final interface.

## Environments and fixtures

- Build the same commit on the macOS host in Terminal or iTerm and in Ptyxis
  in the local Ubuntu 26.10 UTM guest. Record exact OS, terminal, Rust version,
  candidate revision and any tmux or remote transport involved. Use two
  interactive windows per platform for shared cases.
- Isolate state and configuration from personal profiles. Prepare clean and
  legacy profiles, named and scratch tabs, an empty scratch, a mixed Unicode
  and line-ending fixture, a missing file, a full destination, and retained
  overflow. Use isolated files to check save and move bytes. Repeat scenarios
  with fresh fixture state when an earlier action was destructive.
- Build the legacy executable from `f94760d` (`0.1.8`) in a separate checkout.
  Use it with a dedicated `EDE_STATE_DIR` to seed the upgrade profile, then
  retain a pristine copy for both platform runs. Prepare overflow by retaining
  more than 64 scratches across two legacy owners. Use a known Unicode scratch,
  a mixed CRLF/LF fixture, and expected bytes recorded before migration. For
  concurrent scenarios, both windows use the candidate and the same new
  isolated state root. A control window with a different root verifies profile
  isolation. Two named-file conflict windows use the same absolute file path.
- Prove a physical or native terminal mouse path before the scenario run.
  Verify a click, double-click, wheel scroll, and drag in each terminal. Prior
  design checks reached the UTM lock screen. The configured SSH attempt timed
  out and UTM reported the guest agent unavailable. Earlier
  [mouse validation](../improvements/mouse-selection.md#live-terminals) also
  recorded graphical targeting limits. Establish a working guest input route
  and report any remaining blocker with the affected scenario. PTY assertions
  supplement the live checks and use their own evidence entries.

## Workspace and pane refinements

*Amendment requested and approved by the human (2026-12-13). Implement before
the live run.* These requirements supersede the header button and session-name
placement in [Stage 01](01_workspace_layout.md) and
[Stage 02](02_session_lifecycle_and_restoration.md), and the Tabs pane button
set and labels in [Stage 04](04_move_tabs_between_sessions.md). Everything not
named here keeps its earlier behavior.

### R1 — Compact header

- The Sessions button shows the active session's name, for example
  `[Session 1]` or `[Work]`. There is no separate `Sessions` button,
  session-name text or dropdown arrow. Activating the button by click, Enter
  or Space opens the existing Sessions pane. The button keeps its focus
  position before **Tabs**.
- Header buttons are separated by one blank cell at every width. Order:
  session button, **Tabs**, **Menu**, **Quit**.
- The name is shown in full up to 20 cells. A longer name, or one that would
  leave the tab strip fewer than 12 cells, is truncated with `…`. The
  truncated label keeps at least one name cell, as in `[W…]`. Control
  characters render as in the Sessions pane. The Sessions pane continues to
  show the full name and marks the active session with `>`.
- While no session is attached (startup, fallback in progress) the session
  button is absent, as the Sessions button was before.
- Rendering, focus traversal and hit targets use the same geometry. A click on
  the gap cells between buttons does nothing.
- *Implementation amendment (2026-12-13, pending human approval).* The extra
  room let the tab strip fit more tabs at 80 columns, but each heading was
  then clipped, including the active one (`~Untitled 64` showed as
  `~Untitled 6`). The strip now shows the largest number of tabs, up to one
  per 12 cells, whose whole headings fit around the active tab. Only when even
  the active heading alone does not fit is it clipped, as before.

### R2 — Button color coding

Buttons keep the `[Label]` form and the `>Label<` plus bold focus form. The
label text is colored by role:

| Role | Color | Buttons |
| --- | --- | --- |
| Header | Blue, cyan, magenta, red | Session button, **Tabs**, **Menu**, **Quit** respectively |
| Create and confirm | Green | Sessions **New**, **Move Here**, name dialog **OK** |
| Switch | Cyan | Sessions **Switch**; Tabs **Switch** |
| Change | Yellow (standard ANSI yellow, not the bright variant, for contrast on light and dark backgrounds) | Sessions **Rename**; Tabs **Move to another Session** |
| Destructive | Red | Sessions **Close**; close dialog **Discard All** and **Confirm**; Tabs **Close Tab(s)** |
| Neutral | Default foreground | **Details**, **Select All**, **Clear Selection**, **Back**, **Cancel**, **Save Individually**, **Move All**, paging |

The highlighted row of a list is drawn the same way in the Sessions pane, the
destination chooser and the Tabs pane: a full-width cyan background with bold
dark text. The `>` marker keeps its meaning (this window's session in Sessions,
the active tab in Tabs) and is independent of the highlight.

The Sessions pane (including the move and Move All destination chooser), the
New and Rename session dialog and the close session dialogs draw their border
and title in blue. The Tabs pane draws its border and title in
cyan. Other panes keep their current colors. Color is never the only cue: the
label and focus markers stay unchanged.

### R3 — Sessions dialogs: spacing and alignment

Buttons are separated by one blank cell. The Sessions pane, the destination
chooser, the session name dialog, the close dialog and its Discard All
confirmation share the Tabs pane's alignment (R4): the dismiss button
(**Back** or **Cancel**) sits at the left edge of the bottom row, and the other
buttons are right-aligned in the order below. A group that does not fit beside
the dismiss button moves whole to the row above when it fits on one row.
Otherwise its trailing buttons stay beside the dismiss button and the earlier
ones wrap right-aligned onto the rows above. Paging (**Prev**, **Next**) stays
on its own row above the buttons, left-aligned.

*Implementation amendment (2026-12-13, pending human approval).* A button that
does not apply to the highlighted row keeps its slot empty instead of letting
the others slide. For example, highlighting `default` hides **Rename** and
**Close**, and **New** and **Switch** stay where they were. Without this, a
click aimed at **Switch** just after changing the highlight could land on a
different button.

| Dialog | Left | Right-aligned, left to right |
| --- | --- | --- |
| Sessions | — | **New**, **Rename**, **Switch**, **Close** |
| Destination chooser (Move, Move All) | **Back** | **Move Here** |
| New or Rename session | **Cancel** | **OK** |
| Close session, with scratches | **Cancel** | **Save Individually**, **Move All**, **Discard All** |
| Close session, no scratches, or Discard All confirmation | **Cancel** | **Confirm** |
| Close session, blocked | **Cancel** | — |

Focus traversal visits the dismiss button first and then the group from left
to right. Initial focus and availability rules
are unchanged: the list in Sessions and the chooser, the field in the name
dialog, and **Cancel** in the close dialogs. At 40×8 the Sessions buttons fit
on one row (31 of 34 interior cells), and every close dialog choice remains
reachable.

### R4 — Tabs pane layout and batch close

- The first interior row holds **Select All** and **Clear Selection**,
  left-aligned, separated by one cell. They act only on the checkboxes.
  **Clear Selection** is shown only while at least one tab is marked.
- Each list row shows its checkbox on the left, then the active-tab marker and
  label: `[x] > a.txt *`. Clicking the checkbox toggles the mark. Clicking the
  label highlights the row, and double-clicking it switches. Space toggles the
  highlighted row's mark. The bottom border shows `N of M marked`.
- The bottom row places **Back** at the left edge. The other buttons are
  right-aligned, in this order from left to right: **Details**, **Switch**,
  **Move to another Session**, **Close Tab(s)**. Focus traversal follows the
  same visual order: Select All, Clear Selection, list, Back, Details, Switch, Move,
  Close.
- If the full labels do not fit on one row, **Move to another Session** and
  **Close Tab(s)** use the compact labels **Move** and **Close**. If they still
  do not fit, the group wraps as in R3, and **Back** stays on the bottom row.
  At 40×8 the pane shows the selection row, one list row, the group on one row
  and **Back** below it.
- **Details** and **Switch** act on the highlighted row. **Move to another
  Session** and **Close Tab(s)** act on the marked tabs, or on the highlighted
  tab when none are marked. The old **Close Selected Tab** button is removed.
  The `close_selected_tab` command activates **Close Tab(s)**.
- Batch close processes its targets in tab order. Each target runs the existing
  single-tab close: a tab that closes without a prompt today closes
  immediately, and a tab that prompts today (unsaved named file, live stream,
  and so on) shows the same Save, Discard and Cancel or stream confirmation. In a batch of
  more than one tab, the prompt names the progress, for example
  `Close 2 of 3 — notes.md`. **Cancel**, Escape
  or a failed save stops the batch. The tab being guarded and any later
  targets stay open, and their marks are kept. Tabs already closed stay
  closed. When Cancel or Escape stops the batch, the Tabs pane returns with the
  stopped tab highlighted and focus on **Close Tab(s)**. When an error stops it
  (a failed save, a persistence failure, a scratch conflict, or the editor
  refusing a step as busy), the error is shown as for a single close and the
  pane does not return. *Implementation amendment (2026-12-13, pending human
  approval): this matches the existing single-tab close.* When every target has closed, the
  pane closes as a single close did before. Marks of closed tabs are removed.
- A target that disappears during the batch (closed or moved by this or a
  peer window) is skipped.

### Acceptance

| Check | Requirement | Evidence |
| --- | --- | --- |
| U1 | R1 header geometry at 80×24 and 40×8: label, truncation, gap cells, order, hit targets, and the Sessions pane opening from the button by click and keyboard | Unit layout tests and a PTY screen check |
| U2 | R2 colors and the shared row highlight in the header, Sessions pane, chooser and Tabs pane, unchanged focus markers | Unit render tests on buffer cell styles |
| U3 | R3 spacing, alignment, order and focus order in each listed dialog at 80×24 and 40×8 | Unit layout tests |
| U4 | R4 Tabs layout at 80×24 and 40×8, compact labels, wrap, focus order, Clear Selection visibility | Unit layout tests |
| U5 | R4 batch close: clean tabs close, a dirty tab prompts, Cancel stops and keeps later tabs and marks, Discard continues, highlighted-only fallback with no marks | App unit tests with simulated guard replies, a runtime unit test for stopping a sequence, and a PTY test through the editor |

Live checks S1, S4 and S7 below exercise the refined interface.

## Live scenarios

Run S1–S7 on **both** platforms. Where a control offers both input paths, use
mouse and keyboard on each. Keep the observed inputs and outputs in the
validation record so another person can reproduce the checks.

| Check | Required observations on each platform |
| --- | --- |
| S1 — Browse and manage sessions | Open Sessions using the session button (R1) and keyboard route. Create unnamed and custom-named sessions and rename or clear a name. Check distinct numbers, max-plus-one including highest-number reuse, reserved `default`, and active session marking. Switch by Enter and double-click. Verify independent tab lists, the session name in the header button and its truncation, button spacing and colors (R2, R3), and compact controls at 40×8. |
| S2 — Launch and restore | Open a legacy fixture and verify one `default` with the expected text, order, empty scratch, and overflow. Start plain `ede`, file arguments, piped or redirected stdin, and Follow; check routing, stream state, and EOF scratch adoption. Quit and relaunch with several sessions. Compare the session list, tab order, retained text, saved files and initial focus with the expected state. |
| S3 — Share and quit independently | Use two windows in one session with different tabs, carets, selections and viewport positions. Publish a named save and a scratch checkpoint while the peer is clean. Edit the same file and scratch in both windows and preserve both versions through the conflict actions, including **Open Saved Version**. Check shared membership, quit one window and continue in the other, then reopen after the last window quits. |
| S4 — Move tabs | Move one scratch, one named tab with unsaved edits, and a mixed batch using the mouse checkboxes and Select All. Repeat using Space and the keyboard actions. Check off-screen marks, chooser cancellation, order, current edits, Undo, normal Save in the destination, and post-relaunch membership. Reject duplicate-path and capacity failures without partial moves. Verify the R4 layout, then close a marked batch containing a clean and a dirty tab: Cancel at the dirty tab keeps it and later tabs marked, and Discard continues. |
| S5 — Close a session | Run Discard All, individual saves, and Move All on fresh fixtures. Check bytes, dirty named-file guards, recovery overflow, and quitting separately from session close. Cancel each route and cancel individual saving after a successful save. Use two windows to verify warning, cancel, confirmed fallback to `default`, and protection of unsaved peer work. |
| S6 — Pane dismissal and activation | Click outside applicable panes and show that the gesture stops there. Exercise explicit cancellation of destructive confirmations and guarded Save As. Confirm complete double-click activation of current rows, reject stale clicks after scrolling or resizing, and descend into a directory and choose a file in the picker. |
| S7 — Header and rules | At a normal size and 40×8, verify tab headings and close controls share the row with the session button, **Tabs**, **Menu**, **Quit** above the rule, with one-cell gaps and the R2 colors. Inspect subtle vertical spacing around both dividers, full-width status text, Settings through Menu, and inert clicks on the rule rows. Edit, drag, scroll, resize, and use Find and Find & Replace with working caret and pointer mapping. |

## Regression and handoff

- Re-run pending or affected [stage checks](overview.md#stages) against the
  integrated revision. Run `cargo fmt --check`,
  `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`
  and record results and platforms. Verify deterministic concurrency tests and
  the recorded mutation evidence for data guards. Recheck after substantive
  fixes.
- Obtain independent review under [REVIEW.md](../../REVIEW.md), covering the
  integrated diff, destructive and concurrent paths, and the validation
  evidence. Resolve findings and have material fixes reviewed again.
- The human chose (2026-12-13) to keep the branch on
  `0.2.0-stage6.dev.N` until the live checks pass in a local session.
  After review, the live run and explicit human approval, finalize the Stage 06
  PR at `0.2.0-stage6`. Record `Cargo.toml`, the `ede` entry in `Cargo.lock`, and the
  version reported by `ede --version` before merging it into `feat/sessions`.
  Record the exact accepted build commit on both platforms. If finalizing only
  the version changes the tested commit, verify the version and smoke-test
  startup, restore, and Quit on both final binaries. Any behavior change
  requires repeating the affected scenarios on both.
  Separately, recheck the package baseline on `main` for feature release
  finalization, confirm any revised target, and verify the manifest and lockfile
  at `0.2.0` after final review and explicit human approval. Keep the feature PR
  based on `main`.
- Before implementation handoff, record a pass for every live scenario on
  both platforms. If the environment prevents verification, record the exact
  blocked check and its cause. Keep acceptance pending until the check runs
  successfully.

## Validation record

Pending. Record the exact revision, terminal and input route, observed
results, fixture bytes as needed, and limitations with each result. Record
integrated regression results, reviewer evidence, version checks and
outstanding work here.

| Check | macOS | Ubuntu 26.10 UTM |
| --- | --- | --- |
| S1 | Pending | Pending |
| S2 | Pending | Pending |
| S3 | Pending | Pending |
| S4 | Pending | Pending |
| S5 | Pending | Pending |
| S6 | Pending | Pending |
| S7 | Pending | Pending |

### Refinement checks

Branch `stage/sessions_live_acceptance`, version `0.2.0-stage6.dev.1`, on this
Linux container (Rust 1.100.0). `cargo fmt --check`, `cargo clippy --locked
--all-targets -- -D warnings` and `cargo test --locked` passed (514 passed,
18 ignored), and again after the review fixes (518 passed, 18 ignored). CI and the live run are recorded below when done.

The unit tests were written with the implementation rather than before it,
because the layout helpers they exercise did not exist yet. To show that the
tests catch the behavior, three guards were broken one at a time in an
isolated copy and each failed its intended assertion:

- Batch close issuing `RemoveTab` instead of the normal guard for the next tab
  failed both U5 unit tests at the guard assertion.
- Not clearing the batch when a guard is canceled failed
  `Cancel abandons the rest`.
- Laying out only the available Sessions buttons failed `SessionNew moved`.

| Check | Evidence |
| --- | --- |
| U1 | `session_button_shows_and_fits_the_session_name`: `[Session 1]`, a 36-cell name as `[Quarterly planning …]` at 80×24, and `[Sess…]`, `[Work]`, `[Quar…]` at 40×8. The tab strip keeps at least 12 cells, buttons are right-aligned with one-cell gaps, and each gap hits nothing. `session_button_opens_the_sessions_pane`: click and Enter both open Sessions. PTY `workspace_header_buttons_are_spaced_colored_and_reachable`: the same header at 80×24 and 40×8, colors, inert gap clicks, F6 focus `>Session 1<`, and a click on the button opens the pane. |
| U2 | `buttons_borders_and_highlights_use_role_colors`: header blue, cyan, magenta and red; Tabs border cyan; Switch cyan, Move yellow, Close red, the rest default; the highlighted row is a full-width cyan bar with black text and other rows are unchanged; footer `1 of 2 marked`. `sessions_buttons_are_right_aligned_colored_and_stable`: New green, Rename yellow, Switch cyan, Close red, blue border and the same row bar. PTY tests check the cyan bar in Tabs (`tabs_details_preserves_active_document`) and the compact action colors (`real_mouse_overlay_and_resize`). |
| U3 | `sessions_buttons_are_right_aligned_colored_and_stable` at 80×24 and 40×8: exact positions, focus order, and stable slots when `default` hides Rename and Close. `chooser_and_name_dialog_put_dismissal_left`: Back and Cancel at the left, Move Here and OK at the right edge, green. `close_dialog_buttons_put_cancel_left`: Cancel left and first in focus, then Save Individually, Move All and Discard All; at 40×8 Save Individually wraps above. `compact_close_dialog_keeps_warnings_visible` still passes. |
| U4 | `tabs_pane_layout_and_focus_order`: Select All on the top row, Clear Selection only while marked, checkboxes at the left, Back at the bottom left, the four actions right-aligned with full labels at 80×24, compact labels on the row above Back at 40×8 with one list row, and focus order Select All, Clear Selection, list, Back, Details, Switch, Move, Close. |
| U5 | `close_tabs_runs_the_marked_batch_and_stops_on_cancel`: marked tabs close in tab order through `Guard(After::Close)`; the dirty tab prompts `Close 2 of 3 — t2.txt`; Cancel returns to Tabs with the stopped tab highlighted, the batch dropped and later marks kept. `close_tabs_skips_vanished_targets_and_defaults_to_the_highlight`: a target removed by a peer is skipped, the last close ends the batch, and with no marks only the highlighted tab closes. PTY `close_tabs_batch_stops_on_cancel_and_continues_on_discard`: Cancel at `Close 2 of 3` keeps `2 of 2 marked`; Discard at `Close 1 of 2` closes the rest; all three files keep their bytes. |

Independent review under `REVIEW.md` covered `0c45034` against `ba06001`. It
found no path that closes a tab without its guard or after Cancel or Escape,
and checked layouts at widths 40 to 120 and heights 8 to 24 for overlapping or
off-pane targets. Its findings were fixed:

- A busy rejection inside the two-step batch sequence let the next guard run.
  `Intent::Sequence` now stops at the first refused or quitting step
  (`sequence_stops_at_the_first_rejected_or_quitting_step`).
- A one-cell or wide-character session name left a two-cell header gap, part of
  it clickable. The button is now sized from the label it shows (`[A]`,
  `[界界…]` cases in `session_button_shows_and_fits_the_session_name`).
- A live stream's confirmation inside a batch did not show progress. It now
  starts with `Close N of M`, and Escape stops the batch like Cancel
  (`close_tabs_escape_stops_and_stream_prompt_shows_progress`).
- Errors that stop a batch do not bring back the Tabs pane. The spec now
  records this as matching a single close.
- Added the chooser row highlight and border, and the close dialog's
  no-scratch, Discard All confirmation and blocked layouts
  (`close_dialog_other_stages_keep_cancel_left`).

The reviewer rechecked `abbe185` and confirmed each fix. It noted that removing
the rejection counter left every test passing. The runtime test
`refused_batch_removal_does_not_guard_the_next_tab` now saturates a real
editor's queue and runs the two-step batch through `effect`. Removing the
counter fails it with 0 rejections, and continuing past a rejection fails it
with 2.

CI on `abbe185` passed on macOS and failed once on Ubuntu in
`safe_config_stdin_becomes_recoverable_scratch`. The test helper
`open_sessions` clicked as soon as **Tabs** was drawn. During startup no session
is attached, so the session button did not exist yet and the click landed on
the empty header. The `[default]` button then appeared unclicked. This matches
R1, which has no button while no session is attached, so the fault was in the
helper. It now waits for the session button's closing bracket beside **Tabs**.
The terminal suite then passed 3 of 3 full runs locally.

CI on `99923ac` then failed once on macOS in the existing picker test
`picker_retains_draft_through_resize_and_supports_controls_at_minimum_size`.
This stage does not change it. The test sends Enter at 38×7, where the picker
is hidden and Enter is ignored, then resizes straight back to 40×8. Terminal
input and the resize signal reach the editor separately, so on a slow runner
the Enter was read after the resize and opened `entry-139`, as the captured
screen shows. Sending the resize before the Enter reproduces that screen
locally. The test now pauses 300 ms after Enter so the editor reads it at
38×7. An ignored key leaves nothing on screen to wait for.

Existing PTY tests were updated for the new labels (`[Move to another
Session]`, `[Close Tab(s)]`, `Clear Selection`), positions, focus order and the
`N of M marked` footer. The test helpers now open Sessions with the session
button and click Sessions rows below the header, because the header can show
the same session name.
