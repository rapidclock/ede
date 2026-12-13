# Improvement Spec — Remote clipboard delivery and size settings

The confirmed patch target is 0.1.4 from main 0.1.3. This spec covers both
the reported delivery failure and the requested remote copy limit.

## Observed behavior and reproduction

Windows 11 Enterprise, Windows Terminal, Ubuntu 24.04 WSL, OpenSSH 9.6p1,
SSH to Ubuntu 24.04, remote tmux 3.4, set-clipboard external, Ms present,
TERM tmux-256color. In ede 0.1.3 select a few lines and invoke Copy.
The photo shows “Copied internally | system write failed”. In the same
pane outside ede, running `printf 'ede-clipboard-test' | tmux load-buffer -w -`
and pasting into Windows Notepad succeeds. This establishes a working
tmux path. Attach two writable interactive clients with the same active
pane. The user observed two identical `%74 0 0` rows for pane %74 using
`tmux list-clients -F '#{pane_id} #{client_readonly} #{client_control_mode}'`.
In src/terminal/tmux.rs, unique_client rejects two matching clients after
owner and tty filtering. This stops the handoff before load-buffer.
The diagnostic did not include owner or tty fields.

Separately, ede skips external requests above 8,192 UTF-8 bytes before
trying tmux or preparing OSC 52. This work supersedes the fixed limit in
[the previous tmux defect](../defects/tmux-clipboard.md) and
[the clipboard requirements](../features/001_initial_mvp/11_extras.md).

## Requirements and acceptance criteria

1. Copy a small selection from the affected pane into Notepad unchanged
   without changing tmux settings. Preserve client targeting, foreground,
   cancellation and privacy checks. Distinguish ambiguous clients, timeout
   and command failure without exposing text or client identifiers.
   Report a sent request without promising client delivery.
2. In Settings display the remote copy limit as one row with a numeric
   field directly followed by a dropdown listing KB, MB and GB.
   Open with a click or Enter, select with mouse or arrows
   and Enter, and dismiss with Escape or an outside click.
   Default to 10 MB for existing and new configurations without a value.
   Save applies immediately and persists both fields across restart.
   Cancel leaves the applied limit unchanged.
3. Apply the inclusive limit to original UTF-8 bytes before encoding on
   remote Copy and Cut, including tmux. Above it skip external delivery
   and show the configured limit. Always retain the complete internal
   selection after successful staging and committed Copy or Cut. Preserve
   undo, native clipboard, private mode and incoming paste behavior.
4. Keep memory bounded independently of the configured limit. Avoid
   constructing a full encoded frame for tmux. Preserve responsiveness,
   cancellation and terminal framing on slow or interrupted writes.
   Terminal-specific limits may still prevent delivery.

5. Add a “Copy to all tmux clients active on this pane” toggle in Settings
   for the targeted tmux external route. Default off for new and existing
   configurations. Save applies immediately and persists across restart.
   Cancel preserves the previous value. Explain that copied or cut text
   may reach other computers, including clients attached later.
   - Off: require exactly one eligible client. For multiple matches keep
     the internal copy and show the client count and remedy below.
   - On: request one write per writable, same-user interactive client
     with a valid tty and this pane active at copy time. Recheck eligibility
     before each handoff. Skip disconnected or switched clients. Never
     expand the recipient list during a copy. With no matches keep the
     copy internal. Report partial requests sent without claiming delivery.
   - Respect private mode, tmux clipboard policy and the size limit.
     Leave ordinary OSC 52 forwarding and incoming paste unchanged.

6. After successful retention, start with “Copied internally” or “Cut
   internally”. Follow with the specific reason and action. Use actual
   counts and configured units. Examples for the remaining status text:
   - “2 tmux clients active on this pane. Detach one or enable ‘Copy to
     all tmux clients active on this pane’ in Settings.” For more than two,
     say “Detach all but one”. Keep the cause visible on narrow terminals
     and make the complete guidance accessible.
   - “No writable tmux client active on this pane. Focus this pane in a
     writable client.” Use only when that cause is known.
   - “Selection exceeds the 10 MB remote copy limit. Raise it in Settings.”
   - “tmux timed out. Check the destination clipboard before retrying.”
   - “tmux rejected the clipboard request. Check tmux clipboard settings.”
     Distinguish an explicit rejection from “tmux clipboard command failed.”
   - “Clipboard requests sent to 1 of 2 tmux clients.” Include the known
     reason for the remaining failure. Never report confirmed delivery.

7. Apply the same validation to Settings and direct config.toml edits.
   Require positive whole numbers for sizes and any configurable timeout.
   Reject negatives, zero, fractions, wrong types, unsupported units and
   values that overflow conversion to bytes or a timer deadline. Check
   before unsigned conversion. Require a TOML boolean for sharing.
   Block invalid saves without changing active settings or the file.
   On config load report the offending key and expected value through
   existing config errors. Never silently clamp, enable sharing or rewrite
   invalid input. Defaults apply only to omitted settings.

8. Make the tmux timeout configurable in Settings and TOML. Default to
   2 seconds. Use one row with the numeric field and the ms/s dropdown.
   Use one deadline for
   client discovery and all handoffs in a single request. Changes apply
   when saved.

## Implementation decisions

- Use decimal units (10 MB = 10,000,000 bytes).
- Require a known same-user UID. Exclude suspended clients and clients with
  independent pane focus because tmux 3.4 reports the shared active pane for
  the latter.
- For raw OSC 52, allow up to 10 seconds after the first byte with a
  one-second inactivity deadline. A termination interrupts an incomplete
  write. Job-control signals wait for the frame or its deadline.

## Validation record

- 1 and 5. On Windows, the user confirmed the direct tmux control and the
  ede 0.1.3 workaround of detaching the extra client. Seven isolated tmux
  checks passed on macOS arm64 with each of tmux 3.4 and 3.8. They covered
  one and two clients, opt-in Copy and Cut, unrelated and read-only clients,
  private mode, policy changes, client switching, partial handoff and
  suspend/resume. The patched build still needs a Windows Terminal retest.
- 2 and 7. The PTY Settings test passed at 40 and 80 columns. It rejects a
  negative value, saves the fields, discards an unsaved change and verifies
  values after restart. Config parser tests covered negatives, zero,
  fractions, unit and type errors, and overflow. The schema test failed
  on the baseline because the new setting was unknown.
- 2 and 8. The updated PTY test failed against the cycle controls because
  the unit options were absent. It passed with dropdowns and checked the
  complete size menu at 40×8, mouse selection, keyboard opening and
  selection, Escape, and dismissal without applying a choice.
- 2 and 8. The same-row PTY assertions failed against the separate unit
  rows and passed with both composite rows at 40×8. The test also verifies
  that the unit picker accepts valid pending numeric input and preserves
  invalid input for correction.
- 3 and 4. PTY tests passed at the exact 32,000-byte limit with a paced
  reader and over the configured limit with multibyte text and exact
  retained paste. Encoder and renderer tests passed for bounded chunks,
  short writes, intact UTF-8 and incomplete frames. Signal exit and stale
  transfer checks passed. End-to-end checks compared captured OSC output.
- 6 and 8. Isolated tmux checks verified the multiple-client count, target
  rejection, partial send count and configured timeout. The tests inspect
  both terminal output and visible status.
- Independent review verified in isolated builds that removing the tmux
  policy, independent-focus or same-pane check caused the corresponding
  no-OSC assertion to fail.
- Formatting, Clippy with warnings denied and the full default workspace
  test suite passed. Reviewed against main 0.1.3 at `958afe3`. The user
  approved finalizing the manifest and lockfile at `0.1.4`.
