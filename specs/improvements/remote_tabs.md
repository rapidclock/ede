# Improvement Spec — Remote tabs: polling, tab controls, and restore

**Status** — Approved 2026-12-14; implementation in progress.
**Release** — Target `0.2.5`, a patch from `0.2.4` on `main` (confirmed).
Development builds use `0.2.5-dev.N`; the final `0.2.5` is set once both CI
jobs are green on the ready PR (approved in advance by the user).
**Branch** — `enhance/remote_tabs`, based on `main` at `6ecbfc0` (0.2.4).

This is the third of four patches that add read-only remote files (0.2.3
settings layout, 0.2.4 remote open, 0.2.5 remote tabs and polling, 0.2.6
certificate skip). It adds polling, per-tab Poll, Refresh, and Follow
controls, session restore of remote tabs, a restructured Remote settings
section with an Allowed domains list page, and reverses most deviations
accepted only for 0.2.4 (see
[remote_open.md](remote_open.md#deviations-from-the-assessment-accepted-for-024-to-be-reverted)).

## Current behavior (0.2.4)

- A remote tab downloads once. When the body ends it shows `Remote |
  Downloaded · N bytes · read-only` and holds no live slot. It cannot be
  fetched again.
- Stdin and Follow tabs show a **Pause View** / **Resume Follow** button at
  the bottom right of the editor area, only when the pane is at least 64
  columns wide. Remote tabs show no toggle.
- Stream tabs, remote included, are not restored after a restart.
- Settings → **Remote Files** (compact label **Web**) is one flat `[remote]`
  table. **Allowed domains** is an inline comma-separated text field, sorted on
  load. Non-ASCII host names are rejected. The compact section header has no
  room for longer labels at 40 columns.

## Requested outcome

### 1. Polling

- **Poll remote tabs** (on/off, default off) and **Poll delay** (10–10,000
  seconds, default 60) in Settings → Remote → Polling.
- Each remote tab has its own Poll state. The delay counts from the moment the
  tab's previous check finishes (success or failure), so a tab never has more
  than one request in flight.
- **Master switch.** While **Poll remote tabs** is on, newly opened remote tabs
  start with Poll on. Turning it off sets Poll off in every open remote tab
  and cancels their timers (an in-flight check finishes). Turning it back on
  changes no open tab; each tab opts in again with its own toggle. While it is
  off, a tab's Poll toggle refuses with `Polling is off (Settings > Remote)`.
- **Delay changes** apply to every open remote tab from its next scheduling
  decision; a pending timer is recomputed from the last check's finish time.
- **A check** is a conditional GET (`If-None-Match` / `If-Modified-Since` from
  the last successful response) through the same policy, redirect checks,
  timeouts, and proxies as an open, using the settings in force at that check.
  - `304 Not Modified`, or a `200` body identical to the current text: the tab
    is unchanged; status `Remote | Checked HH:MM:SS · unchanged · N bytes ·
    read-only`.
  - A changed `200` body is downloaded in full first and then replaces the
    text in one step. The viewport keeps its top line number (clamped to the
    new length); a selection is cleared; Find results refresh. Status
    `Remote | Updated HH:MM:SS · N bytes · read-only`.
  - Failure (network, timeout, policy, non-200, decode, quota): the old text
    stays; status `Remote | Check failed HH:MM:SS · reason`; polling continues
    at the normal delay. A partial body never replaces the text.
- **Live slots.** Any number of tabs may have Poll on. A check holds one of the
  four live-source slots only while it runs (shared with Stdin and Follow
  tabs). When all four are busy, the check waits for a free slot: status
  `Remote | Waiting for a free live slot` and the button reads **Poll:
  Waiting**. It runs as soon as a slot frees.

### 2. Per-tab controls

- The rule row directly under the tab strip carries the tab's controls at its
  right end:
  - Remote tabs: `[Refresh] [Poll: On]` / `[Refresh] [Poll: Off]` /
    `[Refresh] [Poll: Waiting]`.
  - Stdin and Follow tabs: `[Follow: On]` / `[Follow: Off]`. This replaces
    the bottom-right **Pause View** / **Resume Follow** button.
  - The controls are hidden when the editor area is narrower than 40 columns.
- **Refresh** runs one check now, with Poll on or off and whatever the master
  switch says. While a check is in flight or waiting for a slot it does
  nothing and reports `Check already running`. After a manual check, a polling
  tab schedules its next check one delay later.
- **Commands** (bindable, no default shortcuts), in **Menu → Streams**:
  - `toggle_poll` — **Poll Remote Tab**.
  - `refresh_remote` — **Refresh Now**.
  - `toggle_follow` keeps its id; its label becomes **Follow Live Tab**.
  Commands not applicable to the active tab are disabled in menus and report
  why when run from a shortcut.
- **Status bar.** Remote tabs show a clickable `Poll: On|Off|Waiting` segment;
  Stdin/Follow tabs show `Follow: On|Off`. Clicking toggles.
- **Tab Details** for a remote tab shows Poll state, delay, last check time and
  outcome, and the next check time, plus **Poll On/Off** and **Refresh**
  buttons. For Stdin/Follow tabs it shows Follow state and a **Follow On/Off**
  button.

### 3. Session restore

- Remote tabs are recorded in the session catalog with their URL, final URL,
  validators (ETag, Last-Modified), fetch details, syntax hint, and saved time,
  plus a cached copy of the last good body in the recovery store (same 2 GiB
  per-source cap; the catalog skips the cache if it cannot be written, and the
  tab then restores empty with the message below).
- After a restart they reopen read-only with the cached copy, Poll off, and
  status `Remote | Cached copy · saved YYYY-MM-DD HH:MM · read-only`.
  `[Refresh] [Poll: Off]` work as for any remote tab. Refresh is refused with
  the usual message if Remote is disabled or the host is no longer allowed;
  the cached copy stays.
- Closing a remote tab deletes its cache. Stdin and Follow tabs are still not
  restored.

### 4. Settings → Remote

The section is renamed **Remote** (sidebar and compact header). Its pages are
nested so SSH or FTP can be added later as siblings of HTTP:

```text
Remote
  General   Open remote files
  Polling   Poll remote tabs · Poll delay
  HTTP ›
Remote › HTTP
  Protocols  HTTP · HTTPS
  Redirects  Follow redirects · Max redirects ·
             Redirects may leave allowed domains · Allow HTTPS-to-HTTP redirects
  Allowed domains (N) ›
Remote › HTTP › Allowed domains
  [ + ]
  [ - ] website.domain-a.com
  [ - ] domain-b.example.com
```

- The pane title shows the breadcrumb. Enter or a click on a `›` row opens the
  page; **Back**, Esc, or Left (sidebar layout) returns one level.
- **Compact header.** When the six section buttons do not fit, the header
  scrolls sideways with `‹` and `›` arrows; the active section stays visible.
  Labels: Editor, Syntax, Clip, Rec, Remote, Keys. Labels never change with
  width.
- **Allowed domains page.**
  - A green `[ + ]` and a red `[ - ]` per domain. Up/Down and Tab move between
    buttons and rows.
  - Activating `[ + ]` hides it in place (no horizontal shift of the row) and
    opens a text field with `[Add] [Cancel]` at the right end of the row.
    Enter/**Add** inserts the domain directly below the `[ + ]` row, pushing
    existing rows down, and restores `[ + ]`. Esc/**Cancel** blanks the row
    and restores `[ + ]`.
  - Activating `[ - ]` hides it in place and shows `[Delete] [Cancel]` at the
    right end of that row. Delete removes it; Esc/Cancel restores `[ - ]`.
    The Delete key on a selected row starts the same confirmation.
  - Enter on a domain edits it in place with `[Save] [Cancel]`.
  - Entries are trimmed, lower-cased, converted to punycode, and validated as
    host names. An invalid entry or a duplicate keeps the field open with the
    typed text and shows the error in red on the Settings message line.
  - Order is kept as entered (newest first) and saved in that order.
  - The list scrolls when it is longer than the pane.
- **Internationalised domains** in allowed domains and URLs are converted to
  punycode with the `idna` crate before matching; the original form is kept in
  Tab Details for URLs.

### 5. Config file

```toml
[remote]
enabled = false

[remote.polling]
enabled = false
delay_seconds = 60

[remote.http]
protocols = ["http", "https"]
allowed_domains = ["example.com"]

[remote.http.redirects]
follow = true
max = 5
leave_allowed_domains = false
https_to_http = false
```

- 0.2.4's flat keys (`protocols`, `allowed_domains`, `follow_redirects`,
  `max_redirects`, `redirects_leave_allowed_domains`,
  `redirects_https_to_http` directly in `[remote]`) still load. A file setting
  both an old key and its new equivalent is rejected. On the next save from
  Settings the old keys are removed and written in the new layout, keeping
  comments where `toml_edit` can.
- `allowed_domains` keeps file order; duplicates after normalization are
  rejected with the duplicated entry named.

## Constraints

- No overlapping requests per tab; cancellation on tab close is checked before
  each request and between body reads, as in 0.2.4. Closing a tab cancels its
  timer.
- Polling never edits a document the user can type in; remote tabs stay
  read-only.
- 0.2.4 config files and session catalogs must still load.
- One new dependency: `idna` (current release).
- Settings rows keep their keyboard, mouse, and footer behaviour.

## Kept from 0.2.4 (decided)

- Max redirects 1–20 with a separate Follow redirects toggle.
- rustls with the `aws-lc-rs` provider.

## Approved decisions (2026-12-14)

- Version `0.2.5`; PR opened (not merged), marked ready when done; `0.2.5`
  set after both CI jobs pass; later failures fixed at `0.2.5`.
- Sub-tables for config (§5); IDNA via `idna`; scrolling compact header with
  label **Remote**.
- Polling off by default, 60 s; master-switch semantics (§1); delay changes
  apply to all open tabs.
- Conditional GET; failures keep old text and keep polling.
- Waiting for a slot is shown in the status bar and the Poll button.
- One **Refresh** button and command; no separate Reload. Restored tabs show
  the cache with Poll off and do not poll automatically.
- Follow: On/Off replaces Pause View / Resume Follow; controls hidden below
  40 columns.
- Allowed domains list with `[ + ]` / `[ - ]`, inline Add/Delete/Save with
  Cancel, newest first, duplicates refused.
- Remote › HTTP › Allowed domains page structure; General and Polling stay
  at the Remote level.
- Allowed domains keep the entered order (newest first); duplicates in the
  file are rejected.

## Acceptance criteria

1. A polling tab makes exactly one request per cycle; the next request starts
   no earlier than `delay` after the previous finished (controlled clock).
2. `304` and identical bodies leave the text untouched; a changed body
   replaces it atomically; a failure or partial body keeps the old text and
   polling continues.
3. Master switch off sets all tabs off and cancels timers; on changes none;
   new tabs follow the switch; the per-tab toggle refuses while off.
4. A delay change reschedules open tabs.
5. With four slots busy, a due check reports waiting and runs when a slot
   frees.
6. Refresh works with Poll off and is refused while a check runs.
7. Closing a tab during a wait, a timer, or a check stops all further
   requests.
8. Top-right controls render as specified for remote and live tabs, are hidden
   below 40 columns, and respond to click and keyboard; the bottom-right
   button is gone. Status-bar segment and Tab Details buttons toggle.
9. A remote tab survives a restart with its cached copy, Poll off, and
   working Refresh; closing it deletes the cache; a 0.2.4 catalog still loads.
10. Config: new layout round-trips; 0.2.4 flat keys load and migrate on save;
    mixed old/new keys and invalid values are rejected.
11. Settings: Remote › HTTP › Allowed domains navigation, add/edit/delete with
    confirmation, duplicate and invalid entries refused, no horizontal shift,
    scrolling list, compact header scrolling with the active section visible
    at 40×8.
12. IDNA host names match their punycode allowlist entries; look-alike
    suffixes still fail.
13. README describes the current behaviour (Follow toggle, polling, Refresh,
    restore, settings layout, config).
14. `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D
    warnings`, and `cargo test --workspace --locked` pass; CI green on Linux
    and macOS.
15. A separate review per `REVIEW.md`; findings fixed and re-checked.

## Validation record

| Check | Result |
| --- | --- |
| Spec drafted | 2026-12-14 |
| Acceptance criteria 1–15 | Pending |
