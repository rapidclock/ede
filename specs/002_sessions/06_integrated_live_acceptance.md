# 06 — Integrated live acceptance

Final stage version `0.2.0-stage6`. Depends on [stages 01–05](overview.md#stages).
Implementation branch `stage/sessions_live_acceptance` when authorized.

## Outcome

The complete Sessions feature has acceptance evidence from the same candidate
revision running in native terminals on the macOS host and Ubuntu 26.10 in the
local UTM guest. The record covers native mouse and keyboard input, two-window
behavior, durability, and the header layout. The public README describes the
resulting behavior and commands as a self-contained usage guide.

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

## Live scenarios

Run S1–S7 on **both** platforms. Where a control offers both input paths, use
mouse and keyboard on each. Keep the observed inputs and outputs in the
validation record so another person can reproduce the checks.

| Check | Required observations on each platform |
| --- | --- |
| S1 — Browse and manage sessions | Open Sessions using its button and keyboard route. Create unnamed and custom-named sessions and rename or clear a name. Check distinct numbers, max-plus-one including highest-number reuse, reserved `default`, and active session marking. Switch by Enter and double-click. Verify independent tab lists and compact controls at 40×8. |
| S2 — Launch and restore | Open a legacy fixture and verify one `default` with the expected text, order, empty scratch, and overflow. Start plain `ede`, file arguments, piped or redirected stdin, and Follow; check routing, stream state, and EOF scratch adoption. Quit and relaunch with several sessions. Compare the session list, tab order, retained text, saved files and initial focus with the expected state. |
| S3 — Share and quit independently | Use two windows in one session with different tabs, carets, selections and viewport positions. Publish a named save and a scratch checkpoint while the peer is clean. Edit the same file and scratch in both windows and preserve both versions through the conflict actions, including **Open Saved Version**. Check shared membership, quit one window and continue in the other, then reopen after the last window quits. |
| S4 — Move tabs | Move one scratch, one named tab with unsaved edits, and a mixed batch using the mouse checkboxes and Select All. Repeat using Space and the keyboard actions. Check off-screen marks, chooser cancellation, order, current edits, Undo, normal Save in the destination, and post-relaunch membership. Reject duplicate-path and capacity failures without partial moves. |
| S5 — Close a session | Run Discard All, individual saves, and Move All on fresh fixtures. Check bytes, dirty named-file guards, recovery overflow, and quitting separately from session close. Cancel each route and cancel individual saving after a successful save. Use two windows to verify warning, cancel, confirmed fallback to `default`, and protection of unsaved peer work. |
| S6 — Pane dismissal and activation | Click outside applicable panes and show that the gesture stops there. Exercise explicit cancellation of destructive confirmations and guarded Save As. Confirm complete double-click activation of current rows, reject stale clicks after scrolling or resizing, and descend into a directory and choose a file in the picker. |
| S7 — Header and rules | At a normal size and 40×8, verify tab headings and close controls share the row with **Sessions**, **Tabs**, **Menu**, **Quit** above the rule. Inspect subtle vertical spacing around both dividers, full-width status text, Settings through Menu, and inert clicks on the rule rows. Edit, drag, scroll, resize, and use Find and Find & Replace with working caret and pointer mapping. |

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
- After review and explicit human approval, finalize the Stage 06 PR at
  `0.2.0-stage6`. Record `Cargo.toml`, the `ede` entry in `Cargo.lock`, and the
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
