# Improvement Spec — Remote tabs: polling, tab controls, and restore

**Status** — Draft. Awaiting answers to the open questions below; no tests or
implementation yet.
**Release** — Target `0.2.5`, a patch from `0.2.4` on `main` (to be confirmed;
see Q1). Development builds use `0.2.5-dev.N`.
**Branch** — `enhance/remote_tabs`, based on `main` at `6ecbfc0` (0.2.4).

This is the third of four patches that add read-only remote files (0.2.3
settings layout, 0.2.4 remote open, 0.2.5 remote tabs and polling, 0.2.6
certificate skip). It adds polling, per-tab Poll and Follow toggles, session
restore of remote tabs, and reverses deviations accepted only for 0.2.4 (see
[remote_open.md](remote_open.md#deviations-from-the-assessment-accepted-for-024-to-be-reverted)).

## Current behavior (0.2.4)

- A remote tab downloads once. When the body ends it shows `Remote |
  Downloaded · N bytes · read-only` and holds no live slot. There is no way to
  fetch it again.
- Stdin and Follow tabs show a **Pause View** / **Resume Follow** button at
  the bottom right of the editor area (only when the pane is at least 64
  columns wide). Remote tabs show no toggle.
- Stream tabs, remote included, are not restored after a restart.
- Settings → Remote Files is one flat `[remote]` table. **Allowed domains** is
  an inline comma-separated text field. Max redirects is 1–20 with a separate
  Follow redirects toggle. Non-ASCII host names are rejected. The compact
  header label is **Web**; a 64×8 pane uses the compact header.

## Requested outcome

### 1. Polling setting

- **Remote Files** gains two rows: **Poll remote tabs** (on/off) and **Poll
  delay** (10–10,000 seconds, inline number field).
- The delay counts from the moment the previous check finishes (success or
  failure), so checks never overlap and each tab has at most one request in
  flight.
- The setting only sets the default for newly opened remote tabs. Changing it
  does not change tabs already open. *(Proposal: the delay change does apply
  to open tabs at their next scheduled check — Q4.)*

### 2. Per-tab Poll toggle and Refresh Now

- A **Poll: On** / **Poll: Off** button sits at the top right of the editor
  area, on the rule row directly under the tab strip.
- The same toggle is available from a menu command, a clickable status-bar
  segment, and a button in Tab Details. A **Refresh Now** command runs one
  check immediately (Q7).
- Turning polling off cancels the pending timer; a check already in flight
  finishes. Turning it on schedules the next check one delay after the last
  check finished (or immediately if that is already past).

### 3. Follow tabs

- Stdin and Follow tabs get the same top-right toggle labelled **Follow: On**
  / **Follow: Off**. It replaces the bottom-right **Pause View** / **Resume
  Follow** button. The command keeps its `toggle_follow` id; its menu label
  changes to match. README updated.

### 4. Session restore

- Remote tabs are recorded in the session catalog with their URL and a cached
  copy of the last successful body. After a restart they reopen read-only,
  showing the cached copy and a **Reload** button. Polling does not resume
  until the user reloads (Q9).

### 5. Settings

- Polling rows in Remote Files.
- **Allowed domains** becomes a visual list (Q11).
- Other 0.2.4 deviations are reversed as agreed (Q2).

## Open questions

Each carries a recommendation; answers will be recorded under
*Approved decisions*.

1. **Version.** The request says "final version 0.2.4"; `main` is already
   0.2.4. Recommend final `0.2.5` (patch).
2. **0.2.4 deviations to reverse in this release.** Recommend:
   a. `[remote.redirects]` sub-table (`follow`, `max`, `leave_allowed_domains`,
      `https_to_http`) and `[remote.polling]` (`enabled`, `delay_seconds`);
      0.2.4's flat keys are still read and rewritten into the new layout on the
      next save.
   b. Max redirects 0–20, where 0 means do not follow; drop the separate
      Follow redirects toggle. A flat `follow_redirects = false` migrates to 0.
   c. Allowed domains list page (item 11).
   d. Convert internationalised host names to punycode with the `idna` crate
      (new dependency, maintained by the Servo/url project).
   e. Keep **Web** and the compact header at 64×8 (a scrolling sidebar adds
      risk for no new function), or add a scrolling sidebar so the label can
      be **Remote**?
   f. Keep `aws-lc-rs` (ring provider is deprecated in rustls).
3. **Polling defaults.** Recommend off by default, delay 60 s.
4. **Delay change** applies to open tabs at their next check (recommend yes),
   while the on/off default applies only to new tabs?
5. **What a check does.** Recommend a conditional GET (`If-None-Match` /
   `If-Modified-Since` from the previous response). `304` or an identical body
   keeps the tab as is; a changed `200` body replaces the text. Viewport keeps
   the same line number (clamped) and selection is cleared. Status shows
   `Remote | Updated HH:MM:SS · N bytes · read-only` / `Checked HH:MM:SS ·
   unchanged`.
6. **Failed check.** Recommend: keep the previous text, show `Remote | Check
   failed · reason` and keep polling at the normal delay (no backoff). A
   redirect that now fails the policy counts as a failed check. A download
   that fails mid-body never replaces the old text.
7. **Commands.** Recommend `toggle_poll` ("Poll Remote Tab") and
   `refresh_remote` ("Refresh Now") in the Streams menu, bindable, no default
   shortcuts. Refresh Now while a check is in flight does nothing (reports
   "Check already running"). Refresh Now works with polling off.
8. **Live slots.** Recommend a check holds a live slot only while running; if
   all four are busy it waits and retries at the next free slot rather than
   failing.
9. **Restore.** Recommend: cache the last good body in the recovery store
   (same 2 GiB per-source cap); restore shows it with `Remote | Cached copy ·
   saved HH:MM · read-only`; **Reload** is shown in the top-right slot instead
   of Poll until the first reload, which then restores the tab's saved Poll
   setting. Reload is refused with the usual message if Remote Files is now
   disabled or the host is no longer allowed. Stdin/Follow tabs are still not
   restored. Should a restored tab poll automatically instead?
10. **Follow toggle scope.** Applies to Stdin and Follow tabs. Remote tabs show
    only the Poll toggle (they do not tail). Minimum width for the top-right
    button: hide it when the rule row is narrower than 40 columns (the
    command, status bar and Tab Details still work)?
11. **Allowed domains list.** Recommend a sub-page opened from the row (shows
    `N domains`): one domain per row, **Add** (inline field at the bottom),
    Enter to edit a row, Delete/**Remove** to delete, **Back** to return.
    Entries are validated and normalised as today; duplicates are refused with
    a message; order is kept as entered. OK?
12. **Pull request.** CI only runs on pull requests. OK to open a PR from
    `enhance/remote_tabs` to `main` (not merged) so CI can run?

## Approved decisions (2026-12-14)

- Q1: final version `0.2.5` (patch).
- Q2a: `[remote.redirects]` and `[remote.polling]` sub-tables; 0.2.4 flat keys
  still load and are rewritten on the next save.
- Q2b: keep Max redirects 1–20 with the separate Follow redirects toggle.
- Q2c: Allowed domains list page (Q11).
- Q2d: convert internationalised host names to punycode with `idna`.
- Q2e: pending (explanation requested).
- Q2f: keep `aws-lc-rs`.
- Q3: polling off by default, delay 60 s.
- Q4: a delay change applies to every open remote tab from its next
  scheduled check (eventual consistency is fine).
- Q5, Q6: as recommended.
- Q7: as recommended, plus a **Refresh** button beside the Poll toggle in the
  top-right slot.
- Q8: a check waits for a free live slot and the UI shows that it is waiting.
- Q9: as recommended (cache in recovery store; **Reload** until first reload;
  no automatic polling after restore).
- Q10: as recommended.
- Q11: list page with a green **+** button to add and a red **−** button per
  row to remove; removal asks Yes/No inline in the row being removed.
  Duplicates refused; entry order kept.
- Q12: open a PR (not merged). Mark it ready when done so both CI jobs run.
  Set `0.2.5` once both jobs are green on the ready PR; fix any later failure
  keeping `0.2.5`.

## Constraints

- No overlapping requests per tab; cancellation on tab close is checked before
  each request and between body reads, as in 0.2.4.
- Polling uses the policy from settings in force at each check.
- 0.2.4 config files must still load.
- No new dependencies beyond any approved in Q2d.

## Acceptance criteria

Drafted after the open questions are answered.

## Validation record

| Check | Result |
| --- | --- |
| Spec drafted | 2026-12-14 |
| All checks | Pending |
