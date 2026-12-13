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
([R1–R5](#workspace-and-pane-refinements)) before the live run, so the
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
  [mouse validation](../../improvements/mouse-selection.md#live-terminals) also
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
- The tab strip follows [R5](#r5--tab-strip-truncation-and-scrolling).

### R2 — Button color coding

Buttons keep the `[Label]` form and the `>Label<` plus bold focus form. The
label text is colored by role:

| Role | Color | Buttons |
| --- | --- | --- |
| Header | Blue, cyan, magenta, red | Session button, **Tabs**, **Menu**, **Quit** respectively |
| Create and confirm | Green | Sessions **New**, **Move Here**, name dialog **OK** |
| Switch | Cyan | Sessions **Switch**; Tabs **Switch** |
| Change | Yellow (standard ANSI yellow, not the bright variant, for contrast on light and dark backgrounds) | Sessions **Rename**; Tabs **Move to another Session** |
| Destructive | Red | Sessions **Close Session**; close dialog **Discard All** and **Confirm**; Tabs **Close Tab(s)** |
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

*Implementation amendment (2026-12-13, approved by the human 2026-12-13).* A
button that does not apply to the highlighted row keeps its slot empty instead of letting
the others slide. For example, highlighting `default` hides **Rename** and
**Close**, and **New** and **Switch** stay where they were. Without this, a
click aimed at **Switch** just after changing the highlight could land on a
different button.

| Dialog | Left | Right-aligned, left to right |
| --- | --- | --- |
| Sessions | **Back** | **New**, **Rename**, **Switch**, **Close Session** |
| Destination chooser (Move, Move All) | **Back** | **Move Here** |
| New or Rename session | **Cancel** | **OK** |
| Close session, with scratches | **Cancel** | **Save Individually**, **Move All**, **Discard All** |
| Close session, no scratches, or Discard All confirmation | **Cancel** | **Confirm** |
| Close session, blocked | **Cancel** | — |

Focus traversal visits the dismiss button first and then the group from left
to right. Initial focus and availability rules
are unchanged: the list in Sessions and the chooser, the field in the name
dialog, and **Cancel** in the close dialogs. Every close dialog choice remains
reachable at 40×8.

*Decision (human, 2026-12-13).* The Sessions pane gets a **Back** button,
which acts like Escape, and its **Close** button is labelled **Close Session**.
When the full labels and **Back** do not fit on one row, **Close Session**
uses the compact label **Close**, as in the Tabs pane (R4). At 40×8 the group
then moves whole to the row above **Back**, so the list shows one row fewer.
If that would leave the list no row (at 40×8 with both a notice and paging
shown), **Back** is omitted and Escape or an outside click still dismisses the
pane. Earlier stages had no **Back** here: the pane closed only with Escape or
an outside click.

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
  (a failed save, a persistence failure or a scratch conflict), the error is
  shown as for a single close. *Decision (human, 2026-12-13):* dismissing that
  error (**Cancel**, **Close**, **Keep Editing** or Escape) returns to the
  Tabs pane with the stopped tab highlighted, focus on **Close Tab(s)** and the
  marks kept. This applies to a single close started from the Tabs pane too.
  Choices that continue the error's own flow (**Save As**, **Retry**, **Keep
  Separate Scratch** and similar) proceed as before and do not reopen the pane.
  When the editor refuses a later batch step as busy, the refusal is shown as
  an error, and dismissing it returns to the pane with the tab the batch would
  have guarded next highlighted. When every target has closed, the
  pane closes as a single close did before. Marks of closed tabs are removed.
- A target that disappears during the batch (closed or moved by this or a
  peer window) is skipped.

### R5 — Tab strip truncation and scrolling

*Decision (human, 2026-12-13).* Replaces the earlier rule that clipped headings
to 24 cells and dropped tabs that did not fit.

- A heading's label (markers and name, with its trailing space) is shown in full
  up to 30 cells, followed by its `×` close target. A longer label is truncated
  with `…`.
- When the headings do not all fit, labels shrink toward 16 cells (or their
  full width if shorter) before any tab is hidden. Spare cells go back to the
  shrunk labels evenly.
- When tabs are still hidden, an arrow with a count marks each side that has
  hidden tabs: `‹2` at the left edge, `3›` at the right edge of the strip,
  each separated from the headings by at least one blank cell (the left one
  sits in its fixed slot, below). A side with no hidden tabs has no arrow.
- Clicking an arrow shifts the strip by one tab in that direction. The mouse
  wheel over the strip (vertical or horizontal) does the same, one tab per
  notch: up or left shows earlier tabs, down or right shows later ones. The
  strip never scrolls past the point where the last tab is visible.
- By default the strip ends with the active tab, as before. Switching to a
  different tab (by any means) returns the strip to that default, so the
  active tab is visible, and switching back later does not restore an older
  scroll position. Scrolling does not change the active tab. Clicking a
  visible heading switches without moving the strip while tabs are hidden;
  when every tab fits, nothing is remembered, so a narrower window still
  follows the active tab.
- The arrows are focusable in visual order and activate with Enter or Space.
  When a focused arrow disappears because the strip reached that end, focus
  moves to the heading at that end.
- When the strip is too narrow for an arrow and a heading of at least three
  cells, the arrows are omitted and the active heading is shown truncated.
  This is decided once for the strip's width, allowing two-digit counts on
  both sides (11 cells with the slot), so arrows never come and go, and the
  headings never move, while scrolling.
- *Decision (human, 2026-12-13).* A divider separates the strip, arrows
  included, from the header buttons: `│` and a blank cell before the session
  button (amended: the blank before the divider was dropped, so the right
  arrow reads `2›│ [Work]`). The strip's 12-cell minimum (R1) includes it.
  It is shown whenever the strip has tabs.
- *Decision (human, 2026-12-13).* Every visible heading has a divider on
  both sides: `│a.txt ×│b.txt ×│`. When the last heading's right divider
  would fall in the header divider's column, the two share one `│`; when it
  would fall right beside it, that cell is left blank (`× │`), so a doubled
  `││` never appears.
- *Decision (human, 2026-12-13).* While any tab is hidden, the left edge of
  the strip keeps a fixed four-cell slot: the left arrow (`‹` with up to two
  digits) and the first heading's left divider in the fourth cell, for
  example `‹3 │` and `‹10│`. The headings do not shift when the arrow
  appears or disappears while scrolling. Two digits cover the 64-tab limit.
  When every tab fits there is no slot, and the first heading's left divider
  is at the left edge. When the arrows are omitted for lack of room, so is
  the slot. The right arrow sits directly before the header divider.

### Acceptance

| Check | Requirement | Evidence |
| --- | --- | --- |
| U1 | R1 header geometry at 80×24 and 40×8: label, truncation, gap cells, order, hit targets, and the Sessions pane opening from the button by click and keyboard | Unit layout tests and a PTY screen check |
| U2 | R2 colors and the shared row highlight in the header, Sessions pane, chooser and Tabs pane, unchanged focus markers | Unit render tests on buffer cell styles |
| U3 | R3 spacing, alignment, order and focus order in each listed dialog at 80×24 and 40×8 | Unit layout tests |
| U4 | R4 Tabs layout at 80×24 and 40×8, compact labels, wrap, focus order, Clear Selection visibility | Unit layout tests |
| U5 | R4 batch close: clean tabs close, a dirty tab prompts, Cancel stops and keeps later tabs and marks, Discard continues, highlighted-only fallback with no marks; dismissing an error after a stopped close returns to Tabs | App unit tests with simulated guard replies, a runtime unit test for stopping a sequence, and a PTY test through the editor |
| U6 | R5 truncation, shrinking, arrows with counts, arrow clicks, wheel scrolling, bounds, return to the active tab on switch | Unit layout and app tests and a PTY test |

Live checks S1, S4 and S7 below exercise the refined interface.

## Live scenarios

Run S1–S7 on **both** platforms. Where a control offers both input paths, use
mouse and keyboard on each. Keep the observed inputs and outputs in the
validation record so another person can reproduce the checks.

| Check | Required observations on each platform |
| --- | --- |
| S1 — Browse and manage sessions | Open Sessions using the session button (R1) and keyboard route. Create unnamed and custom-named sessions and rename or clear a name. Check distinct numbers, max-plus-one including highest-number reuse, reserved `default`, and active session marking. Switch by Enter and double-click. Verify independent tab lists, the session name in the header button and its truncation, button spacing and colors (R2, R3), and compact controls at 40×8. Open more tabs than fit at 80 columns and check heading truncation, the overflow arrows and counts, arrow clicks, wheel scrolling over the strip in both directions, and that switching tabs brings the active tab back into view (R5). |
| S2 — Launch and restore | Open a legacy fixture and verify one `default` with the expected text, order, empty scratch, and overflow. Start plain `ede`, file arguments, piped or redirected stdin, and Follow; check routing, stream state, and EOF scratch adoption. Quit and relaunch with several sessions. Compare the session list, tab order, retained text, saved files and initial focus with the expected state. |
| S3 — Share and quit independently | Use two windows in one session with different tabs, carets, selections and viewport positions. Publish a named save and a scratch checkpoint while the peer is clean. Edit the same file and scratch in both windows and preserve both versions through the conflict actions, including **Open Saved Version**. Check shared membership, quit one window and continue in the other, then reopen after the last window quits. |
| S4 — Move tabs | Move one scratch, one named tab with unsaved edits, and a mixed batch using the mouse checkboxes and Select All. Repeat using Space and the keyboard actions. Check off-screen marks, chooser cancellation, order, current edits, Undo, normal Save in the destination, and post-relaunch membership. Reject duplicate-path and capacity failures without partial moves. Verify the R4 layout, then close a marked batch containing a clean and a dirty tab: Cancel at the dirty tab keeps it and later tabs marked, and Discard continues. Make a save fail during a batch close and check that dismissing the error returns to the Tabs pane with the marks kept. |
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
- Obtain independent review under [REVIEW.md](../../../REVIEW.md), covering the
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

The [final live acceptance](#final-live-acceptance--2026-12-13) covers
S1–S7 on macOS Terminal and Ubuntu 26.10 Ptyxis in UTM. Earlier records
below describe the observations and gaps at the time of each run.

| Check | macOS Terminal | Ubuntu 26.10 in UTM |
| --- | --- | --- |
| S1 | Passed | Passed |
| S2 | Passed | Passed |
| S3 | Passed | Passed |
| S4 | Passed | Passed |
| S5 | Passed | Passed |
| S6 | Passed | Passed |
| S7 | Passed | Passed |

*Superseded:* the status below records the stopped run of 2026-12-12. The
[final live acceptance](#final-live-acceptance--2026-12-13) passed S1–S7 on
both platforms, and the stage was finalized as `0.2.0-stage6`.

*Status (human decision, 2026-12-12):* the live run S1–S7 was stopped for lack
of time after the blank-editor defect was fixed. No scenario has passed on
either platform. Observed on Ubuntu 26.10 in Ptyxis 50.1 at 80×24 and 40×8
on `b48bed7`, with keys and mouse sent through the UTM window:
- The native mouse path worked: click, double-click and drag. Synthetic wheel
  events did not reach the guest.
- Session lifecycle: unnamed and named sessions, ordinals continuing past a
  renamed session, clearing a name back to `Session 2`, rejection of
  `default` and `Session 9`, highest-number reuse after a close, and switching
  by Enter and by double-click.
- Header: the truncated session name, colors and one-cell gaps.
- Sessions pane: layout at 80×24 and 40×8, including the compact Close and
  Back.
- Tab strip: arrows with counts, the fixed left slot, arrow click and
  Enter/Space activation, F8 bringing the active tab into view, and 30-cell
  headings once all tabs fit.

The S1 wheel check, the rest of S1 and all of S2–S7 remain pending on both
platforms. The macOS route needs the human to type, because the agent can
only click in Terminal. On the guest, the agent has to send one key at a time,
and `.` does not arrive.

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
- Errors that stop a batch did not bring back the Tabs pane. This was first
  recorded as matching a single close; the human then decided that dismissing
  the error returns to Tabs (R4, checked below).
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

### Tab strip and error return checks (`0.2.0-stage6.dev.2`)

After the human's decisions on R4 (dismissing an error returns to Tabs) and R5
(tab strip truncation and scrolling), on the same container: `cargo fmt
--check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test
--locked` passed (523 passed, 18 ignored).

| Check | Evidence |
| --- | --- |
| U5 (error return) | `dismissing_a_close_error_returns_to_tabs`: a failed save in a two-tab batch, dismissed by Escape or **Cancel**, returns to Tabs with the stopped tab highlighted, **Close Tab(s)** focused, the batch dropped and both marks kept; **Save As** opens the save picker and canceling it does not reopen Tabs; a persistence failure in a single close from Tabs returns the same way from **Cancel**; **Retry** continues the close, and a later unrelated open error does not reopen Tabs. `busy_refusal_in_a_batch_returns_to_tabs_and_other_errors_do_not`: a busy refusal after the first close returns to Tabs with the next target highlighted; **Keep Editing** on a scratch conflict returns, **Keep Separate Scratch** does not; an error outside a Tabs close leaves no pane. |
| U6 | `tab_strip_truncates_and_marks_hidden_tabs`: a 32-character name shows as `quarterly-release-planning-1… ×` in a 30-cell label; six such tabs at 80×24 show `‹4` and two shrunk headings of 16 to 29 cells, no right arrow, and the arrow first in focus order; at 40×8 `‹5` and one truncated heading with its `×`. `tab_strip_scrolls_by_arrow_wheel_and_keyboard`: a left arrow click shows `‹3 … 1›` without switching; wheel up and left each move one tab and stop at the first tab; wheel right stops at the last tab, the stored position survives a narrower window, and one notch back moves; Enter on a focused arrow scrolls; clicking a visible heading keeps the strip; a switch made elsewhere shows the active tab with `4›`. PTY `tab_strip_overflow_arrows_and_wheel`: `5›` at startup, SGR wheel down and right, wheel up, arrow clicks on `‹1` and `5›`, and F7 to the last tab showing `‹5`, with the active document unchanged while scrolling. |

The strip keeps one blank cell before the header buttons; previously a full
strip could touch the session button. (Superseded by the divider below.)

Mutation checks in an isolated copy, each failing its intended assertion:

- Never remembering the Tabs return failed the first return assertion.
- Keeping the return after **Retry** failed the unrelated-error assertion. The
  first version of the test pressed Close against a stale layout, so its Retry
  case never started from Tabs and this mutation passed; the test now rebuilds
  the layout and asserts the guard.
- Not clamping a scroll past the end failed the narrower-window assertion
  (added after this mutation first passed: the layout clamps the window too).
- Applying a scroll after the active tab changed failed the active-tab
  assertion.
- Not keeping the strip on a heading click failed the visible-heading
  assertion.

### Sessions Back and Close Session (`0.2.0-stage6.dev.3`)

After the human's decision to add **Back** to the Sessions pane and label
**Close** as **Close Session** (R3): `cargo fmt --check`, `cargo clippy
--locked --all-targets -- -D warnings` and `cargo test --locked` passed
(524 passed, 18 ignored).

| Check | Evidence |
| --- | --- |
| U3 | `sessions_buttons_are_right_aligned_colored_and_stable`: at 80×24 `[Back]` at the bottom left in the default color and `[New] [Rename] [Switch] [Close Session]` right-aligned on the same row; at 40×8 the group with `[Close]` moves whole to the row above Back and a list row remains; focus order list, Back, New, Rename, Switch, Close; slots stay put when `default` hides Rename and Close; Back activated by keyboard dismisses the pane. `sessions_back_yields_the_last_list_row`: at 40×8 with a notice and paging, Back is left out and one list row remains; at 80×24 Back is shown. PTY `workspace_header_buttons_are_spaced_colored_and_reachable`: `[Close Session]` at 80×24, `[Close]` at 40×8, and a click on `[Back]` closes the pane. |

Removing the rule that leaves Back out fails
`sessions_back_yields_the_last_list_row` at its Back assertion.

### Review of the tab strip and error return

Independent review under `REVIEW.md` covered `78fb59a` against `828e39b`. It
ran a randomized geometry check of the strip (widths 40 to 196, 1 to 64 tabs,
labels of 1 to 34 cells including wide characters, scrolling both ways) with
no panic, overlap, out-of-strip target or bound violation, and found no stale
error-return path. Its findings:

- A scroll position came back after switching to another tab and back, which
  could hide the active tab. The position is now forgotten as soon as another
  tab becomes active, except while a switch started from the strip is pending.
- A heading click or wheel notch with every tab visible remembered a position,
  so a narrower window could hide the active tab. Nothing is remembered now
  unless tabs are hidden.
- Keyboard focus left the strip when Enter on an arrow scrolled it to the end
  and the arrow disappeared. Focus now moves to the heading at that end.
- When the editor refuses the removal step of a batch as busy, dismissing the
  error highlights the tab the batch would guard next rather than the one
  still waiting for removal. Both stay marked, so Close Tab(s) retries them.
  Accepted as recorded in R4.
- Test gaps for the named-file save conflict and Escape on a conflict were
  filled.

`tab_strip_scroll_is_forgotten_and_keeps_keyboard_focus` covers the first
three; removing the forgetting, pinning without hidden tabs, or the focus
handoff each fails it. `busy_refusal_in_a_batch_returns_to_tabs_and_other_errors_do_not`
now also covers a save conflict: Keep Editing and Escape return to Tabs, and
Open Saved Version does not. After these fixes, fmt, Clippy and the full
suite passed (525 passed, 18 ignored).

### Divider, left-arrow slot and pin lifetime (`0.2.0-stage6.dev.4`)

The human approved the strip divider and the fixed left-arrow slot (R5).
`tab_strip_divider_and_steady_left_slot` checks ` │ [Work]` with no tabs
hidden and the headings starting at the left edge; with six long tabs the
first heading stays at column 4 for every scroll position, including with no
left arrow; and `‹18` fits the same slot. The strip assertions in the earlier
tests now expect the slot (`‹4  quarterly-`). PTY tests:
- `tab_strip_closes_inactive_tab_by_id` now detects tab dividers by `×│`,
  since the divider before the header buttons is always drawn.
- `tab_strip_overflow_arrows_and_wheel` expects ` │ [Session 1]` and the slot,
  and that clicking a visible heading while scrolled switches without moving
  the strip.

The reviewer's recheck of `83a2060` confirmed the earlier fixes and the
Sessions **Back** change. It found that a heading click whose switch never
landed, for example because it was refused as busy, kept its position and
could hide the active tab after a resize. It also found that a quick switch
away and back, with no screen showing the other tab, could restore an old
scroll position. The strip position now records the editor sequence of its
own switch. It is forgotten when a screen arrives without that switch
accepted, or after the editor handled it without landing, and as soon as any
other tab switch is accepted. Tests:
- `tab_strip_pins_end_with_their_switch` covers refused, no-op, landed and
  other switches.
- `submitted_tab_switches_reach_the_strip` covers the runtime wiring with a
  real editor.

Mutation checks, each failing its intended assertion: a pending switch that
never expires, other switches keeping the position, and the runtime not
reporting submitted switches. fmt, Clippy and the full suite passed
(528 passed, 18 ignored).

The reviewer's recheck of `92493f3` reran the geometry fuzz with the divider
and slot invariants (6864 cases, no failures) and confirmed the pin-lifetime
fixes. It found one regression: clicking the already-active heading in a
scrolled strip sent a switch to the same tab, which counted as another switch
and reset the strip. Clicking or pressing Enter on the active heading now sends
no switch. `tab_strip_pins_end_with_their_switch` covers it and failed before
the fix. A second click before the first switch lands can briefly show the
first tab's default window; both clicked tabs stay visible, so this is
accepted.
After the fix, fmt, Clippy and the full suite passed (528 passed, 18 ignored).

### Tab dividers on both sides (`0.2.0-stage6.dev.5`)

The human asked to drop the blank before the header divider and to give
every visible heading a divider on both sides (R5). The slot keeps four
cells, now holding the arrow and the first heading's left divider (`‹3 │`,
`‹10│`), so headings keep column 5 while tabs are hidden, or column 2 with
the leading divider when every tab fits. Checks:
- `tab_strip_divider_and_steady_left_slot`: `│notes.md ×│todo.txt ×│` with
  `│ [Work]` after it, the header divider's cell is a divider target and the
  blank after it hits nothing; the heading column stays fixed while
  scrolling; `‹18│` fits the slot; and over widths 40 to 120 with one to six
  long tabs, no `││` appears and the right arrow ends at the header divider.
  Letting the last divider sit beside the header divider fails the `││`
  assertion.
- The earlier strip tests now expect `‹4 │quarterly-` and `1›│ [Work]`.
- PTY: `workspace_header_buttons_are_spaced_colored_and_reachable` finds the
  left divider in column 1 and the active heading after it;
  `tab_strip_overflow_arrows_and_wheel` expects `5›│ [Session 1]`, `‹1 │` and
  the other counts; `tab_strip_closes_inactive_tab_by_id` counts `×│` to tell
  a divider between tabs from the last heading's own.

fmt, Clippy and the full suite passed (528 passed, 18 ignored).

The reviewer's recheck of `e2e8ea0` reran its geometry fuzz for the divider
layout (11,745 cases; no overlap, no `││`, dividers on both sides of every
heading, right arrow ending at the header divider). It found that on the
narrowest strips (10 cells, with a long session name and many tabs) the
arrows were dropped only while a count had two digits, so scrolling moved the
headings between columns 2 and 5 and the counts vanished when most needed.
The decision is now made once per strip width for two-digit counts. The
assertion added to `tab_strip_divider_and_steady_left_slot` scrolls 13 long
tabs at 40 to 42 columns with a long session name and requires a single
heading column and arrow state; it failed before the fix.
After the fix, fmt, Clippy and the full suite passed (528 passed, 18 ignored).

### External review findings (`ea8dac9`)

The human forwarded seven findings from another AI review and asked for each
to be checked before fixing. All seven were confirmed in the code and fixed,
each with a test that failed first:

| Finding | Confirmed cause | Fix and test |
| --- | --- | --- |
| Batch close stalls when a peer removes a scratch while its prompt is open and Save is pressed | `save_for_guard` returned without any event for a vanished tab (single close had the same gap). Cancel still worked, but the batch silently stopped | A close target that is gone answers the guard with `Proceed`, and the batch continues and skips it. `save_guard_for_a_vanished_tab_proceeds`. Proceeding before the tab check fails 4 existing tests, so the save path stays guarded |
| A failed final removal loses the return to Tabs | `proceed` dropped the batch before requesting the last removal | The batch lingers, holding the last target, until a screen shows that tab gone. `failed_final_removal_returns_to_tabs`, including that a later error after the removal does not open Tabs |
| The stream warning can be hidden at 40×8 | The `Close N of M` line plus a long source name used all three text rows | Progress and source share one line, truncated to the dialog width. `compact_stream_prompt_keeps_its_warning` |
| Space does not activate the session button or arrows | Space reaches the app as text and was ignored on header controls | Space on a focused workspace control (header buttons, strip arrows and headings, welcome actions) acts like Enter. `space_activates_header_and_strip_controls`, through the real key mapping |
| Clicking B then A quickly loses the A click | The early return for the active heading compared with the screen, which still showed A | The strip always sends its switch and marks it as its own, so it keeps its position; a refused one is dropped at the next screen. `tab_strip_pins_end_with_their_switch` |
| A wide window keeps an obsolete scroll position | The position survived layouts where every tab fit | It is forgotten once every tab fits. Same test |
| The Tabs highlight misses the checkbox | The bar was drawn over the label area only | The highlight style extends over the checkbox and gap. `buttons_borders_and_highlights_use_role_colors` |

After these fixes, fmt, Clippy and the full suite passed (532 passed, 18 ignored).

The reviewer's check of `31de706` confirmed six of the fixes, rerunning its
strip fuzz with the strict heading-column check: 6525 cases, no failures. It
found that a close started from the workspace while a batch was still
waiting on its final removal inherited the batch's return to Tabs, on Cancel
or on an error. Starting any other guard now ends the lingering batch
(`workspace_close_after_a_batch_does_not_reopen_tabs`, which failed first).
It also noted that the same "Save on a vanished tab never answers" gap
applied to quitting a tab and closing a session. `save_for_guard` now answers
any guarded target that is gone, matching how `check_guard` treats a missing
target; `save_guard_for_a_vanished_tab_proceeds` covers all three.
fmt, Clippy and the full suite passed (533 passed, 18 ignored).

### Live defect: blank editor after Close Tab(s) (`0.2.0-stage6.dev.8`, `dev.9`)

Found during S1 on Ubuntu 26.10 in Ptyxis (`b48bed7`). In a session with
twelve files, marking seven inactive tabs in **Tabs** and pressing **Close
Tab(s)** closed them. The editor area was then blank, and the status showed
`Ln …, Col …`, until the next key. Marking one inactive tab reproduced it.
Closing an inactive tab with its `×` in the strip did not.

Cause: when the pane closes, the runtime sends `Size` for the new layout
generation. Admitting `RemoveTab` advances the layout epoch, which cancels
that queued `Size` layout. Removing an inactive tab never laid the active tab
out again, so it kept no view. A trace of the editor showed `Guard`, `Size`
(cancelled), then `RemoveTab`, and every later screen had no view. `main`'s
single close from Tabs (`Close Selected Tab`) took the same path, so the
defect predates this stage. The strip's `×` sends no `Size` in between.

Fix in `dev.8` (`4948971`): `remove_tab` laid the active tab out again
after removing another tab. Independent review under `REVIEW.md` confirmed
the cause and that fix. It also found the same blank view after other actions
whose admission advances the layout epoch but which leave the active tab
unchanged:
- `Switch` to the active tab, which a click on the active heading sends after
  a resize;
- `CycleTab` with one tab;
- `RemoveTab` of a missing id;
- `RemoveTab` followed by the next batch `Guard`;
- `Guard` followed by `CancelGuard`.

The review also found that the PTY test could click **Tabs** before the other
startup loads finished (3 of 28 runs).

Fix in `dev.9`: `Coordinator::action` now wraps the dispatch. After `Guard`,
`Switch`, `CycleTab` or `RemoveTab`, a loaded active tab with no view is laid
out again. The `remove_tab` branch was removed.
- Unit test `actions_after_a_resize_keep_the_active_view` covers all six
  cases. With the relayout disabled it fails at the first case with no view.
- The PTY test `close_tabs_of_inactive_tab_keeps_active_document_drawn` now
  waits until no tab shows `↓` or `…`. It passed 32 of 32 parallel runs under
  load.
- fmt, Clippy and the full suite passed on macOS (532 passed, 17 ignored).

Accepted limitation: the relayout uses a plain layout. When the cancelled
`Size` would have kept a current search match above an expanded search
window, that placement is not restored until the next view request.

### Live-run preparation (`3e017ba`, `0.2.0-stage6.dev.7`)

Regression checks on `3e017ba` (`0.2.0-stage6.dev.6`):

| Platform | Result |
| --- | --- |
| Ubuntu 26.10 aarch64 UTM guest (`rt-mbp-ubu`), Rust 1.100.0 | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` passed with no failures. |
| macOS 27.2.1 arm64, Rust 1.100.0 | fmt and Clippy passed. Four full runs of the terminal suite failed in two, once each in `mouse_tabs_overflow_and_stale_release` (at `Tabs — Enter to switch` after clicking **Tabs**) and in `close_tabs_batch_stops_on_cancel_and_continues_on_discard`. Both pass alone. Six more runs failed twice, both in `close_tabs_batch_stops_on_cancel_and_continues_on_discard`. |

Cause of the `close_tabs_batch_stops_on_cancel_and_continues_on_discard`
failures: the test, added in this stage, waits for `Ready` and then presses
F8. Startup still loads the later files in the background after `Ready`. The
loading tab shows a read-only preview with its text, and typing into it is
ignored, as it has been since 001 Stage 04 (`App::ready`, `fb5b8c2`). The test typed
`edited ` as soon as the preview showed `two.txt`, and the editor dropped the
first characters (`ited two.txt`) or all of them. A temporary trace at the
drop site recorded `loading=true`, no document, and tab 2 for every dropped
key. This is a test race, not a product change. The test now waits for the
visible caret, which is drawn only once the tab has loaded and no edit is
pending. Sixteen parallel copies of the test under load failed 13 of 48
times before the change and 0 of 48 after it.

`mouse_tabs_overflow_and_stale_release` did not fail again in 48 parallel
runs or 10 full suite runs. Its failure message from the first run was not
kept, so its cause is not confirmed. One of those 10 suite runs, made while
the legacy fixture was being seeded, failed the earlier
`settings_diagnostic_opens_and_returns_to_settings`, which this stage does
not change. It clicks `[›]` right after `[Keys]` without waiting for the Keys
page. Both are recorded as load-sensitive tests outside this stage's changes.

Legacy fixture: Ede `0.1.8` built from `f94760d` in a separate worktree
(`ede --version` reports `ede 0.1.8`). Two legacy instances ran at the same
time on one isolated `EDE_STATE_DIR` (mode 0700) with an empty
`XDG_CONFIG_HOME`. Owner A retained an EOF scratch with mixed line endings,
`crlf line one\r\nlf line two\nmixed ü 界\r\nlast no newline` (bytes checked in
the retained object), a Unicode scratch `Unicode: héllo 界 e◌́ Ω ü` (a
combining acute), an empty scratch, the named file `legacy-named.txt` and 36
filler scratches. Owner B retained 36 filler scratches. That is 75 retained
scratches in all, more than 64. A first seeding attempt typed filler text
too soon after Ctrl+N and left 24 scratches empty, for the same reason as
above, so it was discarded and seeded again with a settle delay. A pristine
copy is kept for each platform run.

On `0.2.0-stage6.dev.7` on macOS, fmt, Clippy and the full suite passed
(530 passed, 17 ignored; Linux runs three more tests).

Independent review under `REVIEW.md` covered `c4d6517` against `3e017ba` and
found no defect in the change. It confirmed the cause: a loading tab draws its
preview, and `App::ready` gates typing the same way on `main`. It also
confirmed the wait. The caret is drawn only when the tab is not loading and
no action is pending, which also means no switch is pending. Once the preview
row has matched, the rest of that frame hides the caret, so a caret at the
document start can only come from a loaded `two.txt` frame. It found no other
new or changed test that types right after switching into a loading tab. It
did find that the test binary under `target/` was older than its source
according to cargo's timestamps: it still panicked at the pre-change line
(7198) and failed 13 of 48 parallel runs. A fresh build in a separate target
failed 0 of 48. After the test file was touched and the repository build
refreshed, 48 parallel runs failed 0, and the full suite passed again (530
passed, 0 failed, 17 ignored). The review also noted the same race in
`cancel_quit_preserves_tabs_after_earlier_discard_choice`, a test unchanged
since `main`. It types after F8 once the strip shows `second.txt`, which can
still be a loading preview. That is left as a separate follow-up.


### Peer move during a guarded tab close

Independent review reproduced a failure of R4 on `b00ba0d`. Open a scratch
close prompt, choose Save, then move the scratch to another session from a
peer before confirming Save As. After the source window observes the move,
the pending save can promote the destination scratch and the old close can
remove it. The close must advance without creating a file, discarding the
scratch, or removing it from the destination. The same rule applies if the
peer moves the scratch before the source presses Discard or before the final
removal runs. Regression and mutation results appear below.

Re-review of the first fix reproduced a second queued-save failure. After
a cancelled guard, a peer can move the scratch away and back before a new
close. The stale queued save must not prevent the new guard from showing
Save As.

Independent re-review confirmed that quitting can also wait on an obsolete
queued save. The quit guard must resume when that save is skipped.


### December 13 live observations

Native sessions ran on macOS 27.2.1 arm64 in Terminal 2.15 and Ubuntu 26.10
aarch64 in Ptyxis 50.1 with VTE 0.84.1 in the UTM guest. Both used Rust
1.100.0 and isolated copies of the test state and files. The native UI work
used `b00ba0d` for the first session and overflow checks, `b0e661a` for the
macOS follow-up and guest startup routes, and `0800bb3` for later guest
checks. Terminal and Ptyxis both received native keyboard input. macOS used
the host accessibility input and guest keys entered through the guest input
device. The UTM console delivered a host mouse click to the Sessions button.
Guest wheel and stale pointer gestures still need verification.

| Check | macOS observations | Ubuntu observations | Remaining live evidence |
| --- | --- | --- | --- |
| S1 | The session button opened by click and Space. Created a long name and saw `Long Session Name F…` in the header and the full name in the pane. Double-click switched to Session 1. At 80×24, twelve long tabs showed `10›`. Wheel input changed the counts to `‹3` and `7›` while the active document stayed on long tab 01. Closing the renamed highest session and creating an unnamed session reused Session 2. | Opened Sessions by click and Space, created the long custom name and verified its header truncation and full pane label. Switched by arrow and Enter to the independent list containing long tab 01 and overflow. | Complete reserved-name and rename checks, native arrow and wheel directions, guest double-click in this run and remaining compact controls. |
| S2 | Plain startup attached to `default`. File arguments, pipe, redirected input and Follow attached to Session 1 in fresh roots. The named and redirected fixture showed the expected four lines and `mixed ü 界`. The pipe showed both lines and changed to `Editable scratch`. Follow showed waiting, read-only state. The legacy fixture restored `default` with B filler 36 active and an overflowed strip. | Same fresh-root launch routing, pipe conversion, mixed text display and read-only Follow. The transferred legacy copy initially stopped on an invalid owner name. The copy included macOS `._*` metadata beside the owner files. Recopying with only those transfer artifacts excluded restored `default` with B filler 36 active. | Enumerate retained overflow and verify the expected legacy order and empty scratch. Compare the full multi-session state and focus after relaunch. |
| S3 | Both native windows attached to the same `default`. They showed the shared named file after a save, and the second window showed `checkpoint host` after the background checkpoint. The peer stayed open after Quit in the first window. | A second native window showed the shared named save and `checkpoint guest` on switching to the scratch. Quitting it left the first window on that scratch. | Independent carets, selections and viewports, both conflict routes and reopen after the last window quits. |
| S4 | Select All marked twelve named tabs. Cancelling the chooser kept all marks. A keyboard move to the named destination emptied Session 1 and the destination showed the first moved file. In a separate batch, the clean first tab closed and the scratch prompted at `Close 2 of 2`. Escape returned to Tabs with `1 of 1 marked` and Discard completed it. | The same clean-first and guarded second-tab batch returned to Tabs with `1 of 1 marked` after Escape. Discard finished the batch. | Native mixed and single-tab moves, mouse checkbox route, Undo and Save, destination capacity and duplicate rejection, failed-save return, and relaunch verification. |
| S5 | A scratch survived cancelling the Discard All confirmation. Confirming Discard All on a second attempt showed the closed-session status and the `default` fallback. | An isolated scratch survived cancelling Discard All. Confirming it showed `Closed Session 1` and the `default` fallback. | Individual save and Move All paths, their cancel paths and bytes, dirty named-file guards, overflow and the two-window close warning and protection. |
| S6 | The native picker descended into `picker/alpha/beta` and opened `chosen.txt`. Escape cancelled a marked close guard and a session discard confirmation. | The same picker path and file opened, and Escape cancelled both confirmations. | Outside-click consumption, current-row and stale gestures, and guarded Save As cancellation. |
| S7 | The normal and 40×8 displays showed the shared header, dividers and status. Opened Find and Find & Replace from the keyboard and checked the compact layout during resize. | Ptyxis with an isolated larger font reported an actual 8-row, 40-column terminal. The display showed the shortened session label, spaced buttons and both rule rows. Find at 46×13 reached the Unicode match at line 3. | Complete native color, pointer and caret checks with drag, wheel and rule clicks, both Settings routes, and guest Find & Replace. |

Acceptance stays pending. PTY and unit checks exercise several remaining
paths and are recorded separately from the native observations.

### Guard regressions and CI

The guarded close changes are in `b0e661a`, `0800bb3` and `cdf7274`.
Independent review confirmed the final fixes. The tests cover a peer move
during Save As and Discard, a move away and back, a skipped target advancing
without removal, a failed removal returning to the correct row, a vanished
target in the save queue, a cancelled queued save remaining bound to its
source, a new close getting its own Save As, and Quit resuming when a stale
save drops. The Quit test forces both orderings around guard admission.
Isolated mutations failed the intended assertions when source membership,
queue handling, the skipped-close response, failure-row selection, or the
stale-save retry and quit checks were removed.

On `cdf7274`, Ubuntu 26.10 passed fmt, Clippy and the locked suite with 542
passing tests and 18 ignored. The macOS CI job on that commit failed
`move_tabs_duplicate_keeps_marks_across_resize_and_dismissal` while waiting
for the duplicate-path rejection. The trace still showed the original
destination highlight. The test now waits for the previous chooser to close
and for the intended destination's cyan highlight after Down before
submitting the move. The original passed 48 local stress attempts, so the
specific timing of the CI failure remains unconfirmed. The revised check
passed alone and on all 48 runs with up to 16 concurrent copies.

Additional native observations after the first table:

- S2 on both platforms, the Recovery pane listed Scratch 65 through Scratch
  75. The overflow counts and visible headings together accounted for 64
  attached tabs. On macOS, opening the first attached row displayed
  `B filler 01`, and startup had restored `B filler 36` as active.
- S3 on both platforms, two windows edited the same absolute named file.
  The source saved `source base mac\n` or `source base guest\n`. The peer
  retained its dirty `peer base …` tab, showed the save conflict, and opened
  the source bytes in a separate **Open Saved Version** tab.
- S4 and S6 on `cdf7274` behavior in both terminals, a peer moved a scratch
  while the source displayed the guarded Save As picker. The source submitted
  a fresh output path after the move. The picker closed without creating the
  file, and a fresh window attached to `default` still showed the empty
  scratch. On macOS, native checkbox clicks marked a named file and a
  scratch, and the mixed move left the remaining named tabs in the source.
  An outside click dismissed Tabs and did not change the caret column.
- S5 on both platforms, Save Individually closed the session and wrote the
  exact scratch text without a trailing newline. Escape from the Move All
  chooser returned to the close dialog with the scratch still present. A
  second attempt moved the scratch, closed the session and showed the
  original scratch text in `default`.
- S7 on macOS, clicks on the two rule rows kept the caret on column 1. A
  drag began in the editor, the wheel scrolled, and **Menu → Settings**
  opened the Recovery settings page. Find & Replace for `lazy` showed
  matches on successive lines. The macOS wheel also moved the tab strip in
  both directions without changing the active document.

The full locked suite on macOS at `8c0cc50` passed with 539 tests and 17
ignored. The additional observations narrow the pending live checks. The
complete S1–S7 acceptance matrix remains open.

### Live testing follow-up — 2026-12-13

Built PR #34 head `00b87274482aeff3f4316e56286c993a37dd05da` with Rust
1.100.0 on macOS 27.2.1 arm64 in Terminal 2.15 and on Ubuntu 26.10 arm64
in Ptyxis 50.1 in UTM. Used isolated state, native keyboard and mouse
events, and no tmux. SSH launched the guest terminal and retrieved the
transcript. Earlier observations in this record and the follow-up together
exercise S1–S7 on both platforms. The application source is identical from
`cdf7274` through `00b8727`; the intervening changes are a PTY test and
the validation record.

| Check | Follow-up result |
| --- | --- |
| S1, S7 | At a measured 40×8 on both platforms, the Sessions and Tabs panes displayed a list row, the compact action group, and Back. The close dialog showed Save Individually above Cancel, Move All and Discard All. macOS Terminal rendered the expected header, pane and button role colors with `NO_COLOR` unset for the isolated Ede process. At 80×24 a native click on the left overflow arrow changed the count from 11 to 10 while keeping the scratch active. |
| S2 | With three sessions, quit from Session 1 and relaunch with no arguments. Startup attached to default. Sessions showed default, Session 1 and Restore Work in order. Session 1 reopened on the saved second tab with its caret at line 1, column 7. The Tabs pane kept `first.txt` before `second.txt`, and `second.txt` held exactly `saved-second file baseline\n`. Restore Work reopened with the original `persisted work scratch` text. Both platforms agreed. |
| S3 | In both terminals the peer saw `first checkpoint` in the shared scratch. After the first window quit, the peer appended ` plus peer` and quit. The next launch restored `first checkpoint plus peer`. |
| S4 | Select All on macOS marked twelve named tabs and a scratch. In the guest it marked all twelve long tabs, including those hidden in the header. Cancelling the Move chooser kept every mark. Confirming a mixed move emptied the source. After Quit and relaunch, the macOS destination showed all twelve named tabs in order followed by the scratch. The guest mixed fixture restored its two named files followed by the scratch, and opening the scratch showed `mixed transfer scratch`. The earlier duplicate, capacity, failure, Undo and Save results remain part of this run's evidence. |
| S5 | On both platforms a close survey counted the initiating window's unsaved named file. Confirm opened the file's Save, Discard and Cancel guard. Cancel kept the dirty editor buffer and the original on-disk bytes. A separate fixture placed one migrated, retained scratch into a disposable regular session. The close dialog reported `1 scratch (1 in Recovery)`. Cancel left it in the next survey, and Discard All with confirmation closed the session, fell back to default and removed the session from the catalog. |
| S6 | In Ptyxis, clicks in the editor outside Tabs and Sessions dismissed the pane and left the active text and its caret at line 1, column 1. The earlier reports cover picker navigation, guarded Save As cancellation, a valid double-click, and stale mouse releases. |

The
[macOS and Ubuntu CI run for `00b8727`](https://github.com/rapidclock/ede/actions/runs/49093472432)
completed successfully on both jobs.

### Final live acceptance — 2026-12-13

Both platforms ran stage build `0.2.0-stage6.dev.9` with isolated state and
configuration. Final replays used the binary built from `00b8727`. The saved
native evidence from `cdf7274` and `8c0cc50` covers the same application
source. That commit range changes only a PTY test and this record. No tmux
was involved in the final run. Terminal on macOS received keyboard and
pointer events from the host. Ptyxis received keyboard, wheel and pointer events from the guest input
subsystem and pointer events through the UTM console.

| Scenario | macOS Terminal and Ubuntu 26.10 Ptyxis results |
| --- | --- |
| S1 | Used click and keyboard to open Sessions, created generated and custom names, rejected `default`, renamed a custom session or cleared its name back to its ordinal, and reused the highest number after closing it. Enter and a double-click switched to independent tab lists. Checked active markers, compact controls, truncated headings and counts, arrow clicks, wheel in both directions, and active-tab visibility after a tab switch. |
| S2 | Replayed plain, named arguments, redirected input, a live pipe that reached EOF, and read-only Follow. Migrated independent copies of the pristine pre-sessions registry. Both runs restored B filler 36 as active, matched all 75 scratch payloads in order byte for byte, and showed Scratch 65 through 75 in Recovery. The payloads included an empty scratch, mixed CRLF/LF, and combining Unicode. The three-session Quit/relaunch check in the previous table matched the list, tab order, active tab and caret, and exact named and scratch content. |
| S3 | Two windows maintained independent tabs, selections, carets and viewports. A clean peer observed the named save and scratch checkpoint. The native conflict routes kept dirty local edits, opened the saved version separately, and kept conflicting scratch text as a separate scratch. Quitting one window left the peer editable. The scratch text appended by the last window survived its Quit and relaunch. |
| S4 | For mouse and keyboard separately, moved one scratch, one dirty named file, and a mixed batch. Clicked checkboxes and Select All, and repeated with Space and keyboard actions. Checked both sessions after each move, cancelled both a single move and a mixed move in the chooser, and verified all five destination entries in order and an empty source after Quit and relaunch. Undo removed a pending one-character edit after the move and an ordinary Save wrote exactly `sbeta named baseline\n`. The off-screen mark, duplicate path, full destination, partial batch close, Cancel and Discard, and failed-save return checks preserved the intended rows, marks and bytes. |
| S5 | Discard All, Save Individually and Move All passed with fresh fixtures. The cancel paths kept the source session open, including after one successful individual save. The local named-file guard preserved edits on Cancel. The close survey counted retained overflow and re-surveyed it after cancellation. A dirty peer blocked close, and after the peer saved, Cancel left it in place while confirmation sent it to `default`. |
| S6 | Checked outside clicks on Actions, Sessions, Tabs, the move choosers, the ordinary picker, Go to, Help, Recovery, About, Tab Details, Language, Syntax Theme, Find, Find & Replace, Search Details, Settings, an open-error Details pane and Settings Details. The first click was consumed and the editor retained its caret and text. Confirmations and guarded Save As stayed open until explicit cancellation. A fresh double-click switched to a current row, release after a resize or scroll left zero marks, and a native directory descent opened the selected file. |
| S7 | Checked the shared header, full-width rules and status, gaps, colors and compact controls at 80×24 and 40×8. Native rule clicks were inert. Editing, drag selection, wheel scrolling and resizing kept the expected caret and viewport mapping. Opened Settings from Menu and used Find and Find & Replace. |

The final replays reproduced no new application defect.
