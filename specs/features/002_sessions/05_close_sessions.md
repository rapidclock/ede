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

## Implementation notes

These notes record how the candidate implements the design above. Items under
**Proposed amendments** differ from the text above. They need the human's
approval before this stage is finalized.

- The registry adds `close_survey`, `Change::Close` and `finish_close`
  ([`registry/closing.rs`](../../../src/recovery/catalog/registry/closing.rs)).
  The survey reads rows, live peer presence (`active` and `attaching`) and peer
  claims without reserving anything. The commit names the membership revision,
  every row's authority and scratch content revision, and the warned viewer
  instances. One generation then removes the session record and either retires
  its rows or moves its scratches. Moved scratches keep their stable IDs, source
  order, contents, format, Recovery placement and diagnostics. Retained
  scratches count against the destination's 64 slots. Discarded objects are
  reclaimed under the existing cleanup rules.
- The coordinator keeps one close plan
  ([`shared/closing.rs`](../../../src/editor/shared/closing.rs)). The plan is bound
  to the survey and a plan number that the UI echoes in every command.
  Dirty named files and live streams use the ordinary guards through
  `After::CloseSession`. The covered document revision is recorded when the
  Discard, Save or Stop decision is made, not when the UI continues. **Save
  Individually** uses the guarded create-only Save As with `k of n` progress.
  Before publishing, a fresh survey must show no blockers, no unwarned viewer,
  no new rows, and the same scratch set and revisions. A survey after **Save
  Individually** must show no scratches. Busy local work refuses the commit.
  Unsaved local scratch text is checkpointed for **Move All**. For **Discard
  All**, the coordinator records each open scratch's local revision when the
  user confirms. An edit after that refuses the commit with `A scratch was
  edited after Discard All. Review Close again.` **Save Individually** takes
  open and retained scratches in session order. An uncertain publication is
  resolved by its receipt and is never replayed. While its sync is retried, the
  dialog shows `Retrying close sync: …`. The coordinator reports when
  publication starts. Before that, Escape drops the plan and any waiting close
  guard. After it, Escape is ignored, and the outcome is always reported. Discard
  All is bound whenever it is chosen, including after a refused Move All
  destination on the same plan. Cleanup failures after confirmed
  publication are reported as `Closed NAME. Cleanup will finish later: …`,
  not as a failed close. A refused Move All destination, full or changed,
  carries a typed marker, not a message match, so the chooser stays open for
  another choice.
- A peer whose active session reports not found first confirms its absence
  under the registry lock and clears its presence. Only then does it drop its
  unclaimed views of that session, attach `default` and show
  `NAME was closed. Switched to default.` If the absence check fails, the
  peer keeps its view and retries with the normal refresh backoff. Each peer
  read verifies the catalog with its own directory sync, so a peer that polls
  after the rename but before the sync succeeds keeps its view.
- If attaching `default` fails after a close, in either the peer or the
  initiating window, the window keeps retrying with the same backoff and
  shows the close notice once it attaches. Until then it refuses to open or
  create tabs with `Busy`, so no text is accepted without a session to
  protect it. Any successful attach ends the retry.
- The initiating window's own idle checkpoint can publish a dirty scratch
  while the close dialog is open. The registry accepts it only over the
  content the plan reviewed, so the plan follows that one row to the published
  content instead of refusing with `Session changed`. Discard All stays bound
  to the local revisions the user confirmed. A peer checkpoint, a promotion or
  any other change still requires a new review.
- A stream that promotes to a scratch during the plan refuses the commit with
  `Session changed. Review Close again.` The new review counts the scratch and
  offers the scratch choices. The spec asks to "refresh the plan and ask for
  the applicable guard"; this follows the same re-review pattern as amendment
  3. *Approved by the human (2026-12-12): one extra Close is preferred to
  closing work the user has not reviewed.* A stream started after a choice gets
  its own stream guard before the commit.
- The UI adds **Close** to Sessions for regular sessions and a close dialog
  titled `Close NAME` with **Discard All**, **Move All**, **Save Individually**
  and **Cancel**. Below 64 columns it uses two button rows, and below 12 rows it
  uses the full terminal height. The text lists the peer warning first, then
  unsaved files, then scratch counts, so the warnings stay visible at 40×8
  ([`app/closing.rs`](../../../src/app/closing.rs)). Cancel has the initial focus. The
  dialog and the Discard All confirmation ignore outside clicks. The Move All
  chooser reuses the Sessions list without the closing session. Escape, Back
  or an outside click return to the dialog. A full destination keeps the
  chooser open with the reason. Sessions paging controls moved to their own
  row so **Close** fits at 40 columns.
- A window that shows no tab selects the first row that arrives in its
  session, for example after another window's Move All into `default`, so the
  body matches the tab bar ([`editor/shared.rs`](../../../src/editor/shared.rs)).
  Only catalog polling does this; attaching a session keeps choosing its own
  remembered tab.
  Before this, such a peer kept `No open tabs` until the user switched tabs.
  The behavior dates from Stage 03 and was fixed here at the human's request.
- A press on **Save** in Save As survives a redraw before its release when only
  the listing or highlight changed, such as a background lookup reply or a
  checkpoint. It survives only while Save would submit the same path field
  from the same picker request, the terminal keeps its size and Save keeps its
  cells ([`app.rs`](../../../src/app.rs)). Any other change still drops the press
  and only focuses Save, as before.

### Proposed amendments

1. **Visible target.** *Approved by the human as implemented (2026-12-12).* For unsaved-file and stream guards, and for **Save
   Individually**, the initiating window switches to the closing session so
   the prompt and picker show the affected tab. Canceling then leaves that
   window in the closing session. After a successful close the window returns
   to the session it viewed when Close started, or to `default` if that was
   the closed session or can no longer be attached.
2. **Retained scratches in Save Individually.** *Approved by the human as implemented for this stage (2026-12-12). A later improvement may replace it, either with one temporary extra tab during the close or with a soft tab limit.* A retained scratch is restored
   into an ordinary tab with the existing Recovery restore before Save As. This
   uses a shared slot rather than a separate preparation slot. If no slot is
   free or the object cannot load, the close stops with the reason. The user can
   then choose Discard All or Move All. The spec's slot-free preparation and
   retire-after-save path are not implemented.
3. **Reconfirmation.** *Approved by the human as implemented (2026-12-12).* A viewer that joins after the warning fails the commit
   with `Another window started viewing this session. Review Close again.` and
   the user starts Close again with a fresh count. A peer that is still
   attaching is reported as busy.
4. **Bounds and parked views.** *Approved by the human as implemented (2026-12-12).* One close examines at most 4096 rows. A peer
   with only parked, clean views of a closed session that it is not viewing
   keeps them unreachable in memory until it exits. They hold no claim and do
   not prompt on Quit.

## Validation record

Branch `stage/sessions_close` started at `96e4707` on `feat/sessions`. The
candidate reported `0.2.0-stage5.dev.1`. The version was finalized as
`0.2.0-stage5` with the human's approval at `8bf86d3`. Application code changed
afterwards to add the remaining checks and the `default` retry, so the branch
returned to `0.2.0-stage5.dev.2`. After the live checks below, the human
asked to finalize the stage, and `Cargo.toml`, `Cargo.lock` and `ede --version`
report `0.2.0-stage5`.

| Check | Evidence |
| --- | --- |
| Q1 | Registry: the default session refuses close. Discard All removes the rows and objects, leaves named files on disk and survives relaunch. A new session reuses ordinal 1 with a new ID. Editor: a viewing peer stays in place during the survey, switches to `default` only after commit with the notice, and has no views of the closed rows. A stale step from a finished plan is refused. A viewer that joins after the warning fails the commit, and both windows keep their sessions. A dirty named file prompts with the normal guard and shows its session. An edit after the Discard decision refuses the commit. A fresh decision closes the session and leaves the disk file intact. UI: Close is absent for `default`, and Cancel has the initial focus. All choices are reachable at 40×8, and outside clicks do not dismiss the dialog. |
| Q2 | Save Individually saved scratch 1 of 3 as exactly `one\r\n` and then canceled at `2 of 3`. The named file and two scratches remained. A later Discard All closed the session and kept the file. A retained scratch was restored and saved as `1 of 1`. A missing retained object stopped the close with the reason and kept the session. Move All appended the two open scratches in order, kept the retained scratch in Recovery with its diagnostic, preserved exact bytes and survived relaunch. Unsaved local text moved with its Undo history. A destination with room for 2 refused a set of 3 with the catalog unchanged. The UI chooser excluded the target, returned on Back and Escape, chose by double-click and kept the error for retry. |
| Q3 | A peer's live dirty claim, including parked work, blocks the survey and the commit without changing the catalog. A newer peer checkpoint after the review refuses Discard All at both the editor and registry layers. A peer attaching to the target returns `WouldBlock`. An injected directory-sync failure after rename yields an uncertain status. That close is published once, and a later replay with the same request closes nothing. After commit a late peer claim on a removed row fails. |
| Mutation | In an isolated copy, removing each guard failed its intended assertion: the registry scratch-revision check (`Review Close`), the unwarned-viewer check (`started viewing`), the peer-work check (commit unexpectedly succeeded), the capacity check (`room for 2`), the editor approval-revision check (later edit committed), and the editor scratch-set comparison (late checkpoint discarded). |
| Review fixes | Independent review findings were fixed with regressions. At 40×8 the close dialog and the Discard All confirmation render the peer warning, the unsaved-file notice and `Named files stay on disk` (`compact_close_dialog_keeps_warnings_visible`). Escape is inert while publishing, `Retrying close sync` is shown, and a late success is still reported (`working_close_ignores_escape_and_reports_waiting`). A scratch edit after Discard All is confirmed refuses the commit. A guarded close started from another session returns there (`discard_all_rechecks_scratch_edits_and_returns_to_the_origin`). An uncertain local save refuses the commit (`close_refuses_a_busy_tab_at_commit`). After re-review, Escape before publication drops the plan and ignores a late Save As (`working_close_can_be_canceled_before_publication`, `cancel_drops_the_plan_before_publication`), and Discard All after a refused destination closes (`discard_all_after_a_refused_destination_binds_the_current_text`). A changed destination keeps the Move All plan for another choice (`move_all_can_choose_again_after_the_destination_changes`). The registry capacity refusal is typed. In an isolated copy, disabling each new guard failed its assertion: the Discard All recheck, the origin return, the typed retry, the busy check, the compact height, the Escape guard while publishing, Escape cancelling before publication, and the Discard All rebinding. |
| Remaining checks | `peer_keeps_its_view_until_a_failing_close_sync_is_confirmed` runs a peer on its own thread. A fault fails every directory sync after the close's catalog rename until released. The release waits until at least 6 syncs have failed, then 300 ms more while the peer keeps polling. The initiator reports `CloseCommitting` and `Retrying close sync`, the close is published once, and the peer switches exactly once, after release, with the notice. `falling_back_to_default_retries_after_a_failure`: a failed attach of `default` is retried and shows the notice, and New and typing are refused until it attaches. `a_stream_started_during_the_plan_is_guarded_before_commit`: a stream added after the file decision receives a stream guard and the session stays. `stream_promotion_during_the_plan_requires_a_new_review`: a stdin stream promoted at end of input refuses the commit, and a new survey counts one scratch. The four new tests passed 20 of 20 repeated runs. In an isolated copy: removing both peer sync confirmations (snapshot and absence check) failed `the peer switched before the sync was confirmed`, which also exposed and drove the `default` retry fix. Removing the retry failed `default was never attached`. Removing the admission gate failed the `Busy` assertion. Removing the stream guard condition failed `closed past a live stream`. Removing the empty-scratch check for Close failed the promotion test. Disabling the waiting notice failed `the user saw the retry`. The commit-time unapproved-stream check cannot be reached, because the guard scan runs immediately before it in the same step. It remains as a defensive check. |
| Terminal | `close_session_compact_save_individually_moves_peer` runs two PTY windows at 40×8. Escape and Cancel back out, the dialog warns about the other window, and Save Individually writes exactly `draft`. The peer switches to `default` with the notice, and only `default` remains with no Close control. |

On this Linux container (Rust 1.100.0), formatting, all-target Clippy with
warnings denied and the locked workspace suite passed (501 passed, 18 ignored).
CI on the initial candidate `552286c` passed on the draft (macOS, run
49025684243) and after it was marked ready (macOS and Ubuntu, run 49026063712). Both review-fix commits passed on macOS and Ubuntu. A
documentation-only commit then failed once on macOS in the Stage 4 PTY test
`move_tabs_stale_double_click_cannot_transfer`: it clicked Sessions while the
window was still attaching the session it had just created. The test now
waits for the new session name and for `working` to clear.

### Live checks

Run on `67b87ad` and then on the fix below, at 40×8, with an isolated profile
(`EDE_STATE_DIR`, `XDG_CONFIG_HOME`) and two windows A and B. Each window
attached a dedicated tmux server pinned to 40×8. Keyboard input and SGR mouse
press and release went through that tmux server, as in Stage 04. The app's
background clicks reach Terminal only through accessibility, not as terminal
mouse events, and its full-screen control prompt restarted the desktop app, so
no native clicks were sent.

| Step | macOS 27.2 arm64, Terminal | Ubuntu 26.10 arm64 in UTM, Ptyxis |
| --- | --- | --- |
| 1. Permanent default | `default` shows Switch and New only. `Work` shows Close. The `>` marks the window's current session and the color marks the highlighted row. | Same. |
| 2. Warnings and Cancel | `Close Work` reads `1 other window will switch to default. 1 unsaved file will ask to save first. 2 scratches.` with Cancel focused. Tab cycles all four buttons. An outside click is ignored. Escape and a mouse click on Cancel back out. B stays in `Work`. | Same. |
| 3. Discard All | The confirmation names 2 scratches and `Named files stay on disk`. Confirm opened the unsaved-file guard for `notes.txt`. Discard closed `Work`. B shows `Work was closed. Switched to default.` `notes.txt` still holds `saved on disk\n`. | Same. |
| 4. Save Individually | `1 of 2` saved `first.txt` as exactly `first text`. Cancel at `2 of 2` kept that file and the session with the second scratch. Closing again showed `1 of 1` and saved `second text`. A new two-scratch session saved `line one\nline two` and `z` exactly. | Same. |
| 5. Move All | The chooser lists only other sessions. An outside click, Escape and Back return to the dialog. Move Here appended the scratches to `default` in order, and Undo changed the moved text. | Same, including the idle-checkpoint timing below. |
| 6. Keyboard and mouse | Every button of the dialog, the Discard All confirmation and the chooser takes Tab focus and a click. In Save As, Tab completes the path and the mouse reaches Up, Save and Cancel. Nothing is cut off at 40×8. | Same. |

The first macOS Move All refused with `Session changed. Review Close again.`
The window's idle checkpoint had published the scratch typed just before Close,
so the content ID no longer matched the reviewed survey. The regression
`own_checkpoint_during_the_plan_keeps_the_review` failed with that message
before the fix and passes after it, for Move All and for Discard All. With the
fix, waiting 6 s in the dialog before Move All closed the session on both
systems. `peer_work_and_late_checkpoints_refuse_discard` still refuses a peer's
newer checkpoint.

Once on macOS, the first click on Save in Save As only focused the button and
a second click saved. A later macOS run reproduced it every time by typing a
file name and clicking Save at once. The picker's reply to the typed name
redrew the listing between press and release, so the layout generation
changed and the release was dropped. A 0.3 s pause before the click saved
normally. `save_click_survives_only_a_listing_refresh` failed on the listing
case before the fix and passes after it. Deliberately removing each new check
(same press, same request, same field text, field target, same terminal size)
fails its own case. After the fix, typing a name and clicking at once saved
`s1.txt` as `alpha one` and `s2.txt` as `beta two` with one click each.

A peer viewing a session with no selected tab kept the empty-session screen
and `No open tabs` while the tab bar listed tabs that arrived from another
window, for example after Move All into `default`. This dated from Stage 03
and was fixed in this stage at the human's request.
`an_empty_peer_selects_a_tab_that_arrives` failed with no active tab before
the fix and passes after it. `move_tabs_mixed_peer_save_and_relaunch` had
pressed F8 to show the first arrival; it now expects the arrival to show
without F8, and fails on that expectation without the fix. Live on macOS,
window B in an empty `default` showed `gamma three` as soon as A moved it in.

That fix exposed a test-only deadlock. All windows in one test process share
the process-wide limit of two live layouts, which production spends on its
single window. Now that a peer renders the rows it receives, two parallel
multi-window unit tests could each hold one window's layout while waiting for
their other window to render. Two of five library runs hung with every stuck
thread in `LayoutLease::acquire`. The 13 unit tests that run two or more
windows now hold a shared test lock (`editor::tests::windows`), so only one of
them runs at a time. The production limit is unchanged.

On macOS 27.2 arm64 with Rust 1.100.0, formatting, all-target Clippy with
warnings denied and the locked suite passed (499 passed, 17 ignored). On
Ubuntu 26.10 arm64 in UTM, formatting and Clippy passed and the suite passed
except two existing terminal tests: `safe_config_uses_bundled_theme_and_queries`
and `settings_sections_and_menu_about_at_minimum_size` (500 passed, 18 ignored).
Both create their fixtures with `tempdir_in("/tmp")`, and the guest's `/tmp` is
at its user quota from earlier runs. Both pass on macOS. A private `/tmp` mount
was not possible without privileges, so they were not rerun on Ubuntu. The
Ubuntu desktop stayed locked, so the Ptyxis windows were driven and read
through their tmux clients but not inspected on screen.

After the peer, Save click and test-lock fixes, formatting and all-target
Clippy with warnings denied passed on both systems. On macOS the full locked
suite passed 10 consecutive times (501 passed, 17 ignored each) with no hang.
On Ubuntu six full runs showed no hang and 501 or 502 passed with 18 ignored.
Every run failed the same two `/tmp`-quota tests. The first two runs also
failed `sixty_four_highlighted_tabs_keep_foreground_budget` on its 5 s load
timeout while the host ran the macOS loop and the guest disk was full. With
the host idle and disk space freed, that test passed 10 of 10 times on both
`f81ef3a` and the fixed tree. A final idle run passed 502 tests, failing only
the two `/tmp`-quota tests. The peer change does not reach that test, whose
window has no shared session.

CI on `427af4c` failed once on Ubuntu in
`named_save_conflict_preserves_disk_text_and_local_undo`. Save As on the
read-only saved-version tab correctly showed `Document is read-only`, but by
design the next editor publication replaces a local notice. Here a background
publication in that window arrived before the test read the screen. The test
passed 40 of 40 times locally. Making the other window save 100 ms after F4
reproduced the CI screen every time. The test now presses F4 until the
notice is seen, which passes under the same forced timing. Keeping local
notices across background publications was tried and rejected:
`export_feedback_reaches_the_first_supported_frame` and
`clipboard_feedback_survives_newer_layout_ack` specify the current
replacement.

On `0ba057e`, after `cargo clean` freed the guest's `/tmp` quota held by an
old build, the full locked suite passed on Ubuntu with no exceptions (504
passed, 18 ignored), including the two `/tmp` tests listed above. macOS passed
501 with 17 ignored.

All four amendments are approved. The stage is finalized as `0.2.0-stage5`.
