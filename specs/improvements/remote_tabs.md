# Improvement Spec — Remote tabs: polling, tab controls, and restore

**Status** — Approved 2026-12-14; implemented and reviewed on
`enhance/remote_tabs`; version finalized at `0.2.5` after both CI jobs passed
on the ready PR (see [Validation record](#validation-record)). Not merged.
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

## As built (2026-12-14)

Where the implementation differs from or refines the requested outcome:

- **Menu availability.** ede has no way to dim menu items, so **Poll Remote
  Tab**, **Refresh Now**, and **Follow Live Tab** stay enabled in every tab and
  report why they cannot run: `Poll applies to remote tabs`, `Refresh applies
  to remote tabs`, `Follow applies to Stdin and Follow tabs`,
  `Polling is off (Settings > Remote)`, `Check already running`.
- **Layout.** The top-right buttons sit right-aligned in fixed slots (Refresh
  9 cells, Poll 15, Follow 13), so a label change never moves its neighbour;
  the rule is blanked behind them. The status-bar segment needs 64 columns
  (as the old Pause View button did) and keeps a fixed 16-cell slot. Tab
  Details buttons read `[Poll: On|Off|Waiting] [Refresh]` or
  `[Follow: On|Off]` and act on the tab the dialog describes, parked or not.
  Tab Details adds `Poll: on|off|checking now|waiting…; delay N s`, the last
  check time and outcome, the next check time, and any cached-copy note.
- **Settings headings.** Remote: **General**, **Polling**, **Connections**
  (holding `HTTP ›`). Remote › HTTP: **Protocols**, **Redirects**, **Access**
  (holding `Allowed domains (N) ›`). **Back** sits in the utilities row on
  the HTTP and Allowed domains pages.
- **Restore mechanism.** A remote catalog row (new kind 4; 0.2.4 rows keep
  kind 3) stores the requested URL and, once a body is complete, a cached
  object in the recovery store with the final URL, Content-Type, ETag,
  Last-Modified, and save time. Each complete first download and each
  changed check rewrites the cache on a worker thread; an unchanged check
  does not. Redirect hops are not stored, so a restored tab's details list
  only the final URL.
  - When the owning window exits (Quit or crash), the next window that
    attaches the session **adopts** the row instead of reaping it and reads
    the cached object back through a stream reader that holds no live slot.
    Refresh is refused (`Check already running`) until that read ends, and
    a Poll turned on meanwhile starts timing only then; the digest of the cached text detects an identical body later.
  - A remote row without a cache (download never completed, body over
    2 GiB, or a 0.2.4 row) is reaped as before rather than restored empty.
  - Quit no longer asks about remote tabs whose body is cached; Close still
    asks, and closing deletes the cache through the catalog's object
    reclamation. A failed cache write is shown in Tab Details as
    `Cached copy not saved: reason`.
- **IDNA in Tab Details.** URLs keep only their converted (`xn--`) host;
  Tab Details shows that form rather than the original Unicode spelling.
- **Validators** go only to the server that issued them (`host[:port]`), not
  to other hosts on a redirect chain. They are dropped after an incomplete
  first download or an unreadable cached copy, so the next check fetches the
  whole body instead of answering `304` for text that is not shown.
- **Find after an update.** A replaced body drops the tab's current match and
  highlights; Find All rows from the old text stay listed until the next
  search (they are not re-run).
- **Unreadable cache.** If the cached copy cannot be opened, the tab and its
  row stay, the status reads `Remote | Cached copy unavailable · …`, and
  Refresh fetches the body. A partial cached read shows its phase rather than
  `Cached copy`.
- **Quit** finishes cache writes still in progress before deciding which tabs
  will come back, and polling stops once Quit is ready.
- **Known limitations.** A failed cache write is retried only with the next
  changed body; an unchanged check does not rewrite the stored validators
  (the digest still detects an identical body after a restore). A 0.2.4
  window running on the same profile cannot read catalog rows of kind 4 or
  the new config tables, and refuses changes rather than losing data. A
  restored row whose cache object is missing keeps pointing at it until a
  Refresh saves a new copy, so each restart shows `Cached copy unavailable`
  and Quit does not ask about it.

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

Environment: Linux container (x86_64), rustc 1.100.0, on the work branch.
macOS is covered by CI only.

| # | Check | Result |
| --- | --- | --- |
| — | Spec drafted; decisions approved | 2026-12-14 |
| 1 | `editor::polling::tests::checks_are_serial_and_spaced_by_the_delay` (real clock: asserts no overlap and a minimum gap of one delay, rather than a controlled clock); mutation allowing overlapping checks fails with "requests overlapped" | Pass |
| 2 | `checks_replace_changed_text_and_keep_unchanged_text`, `identical_body_without_validators_is_unchanged`, `failed_checks_keep_text_and_polling_continues`; mutation letting a partial body replace the text fails the outcome assertion | Pass |
| 3 | `master_switch_turns_tabs_off_and_tabs_opt_back_in`; `ui::tests::live_tab_controls_sit_top_right_and_act_on_the_tab` (refusal while off) | Pass |
| 4 | `delay_change_reschedules_open_tabs` | Pass |
| 5 | `due_check_waits_for_a_free_live_slot` | Pass |
| 6 | `refresh_checks_once_and_refuses_while_running`; UI refusal in `live_tab_controls_sit_top_right_and_act_on_the_tab` | Pass |
| 7 | `closing_a_tab_stops_its_checks` (waiting), `closing_a_tab_during_a_check_frees_its_slot` (running check); a pending timer is dropped with the tab state | Pass |
| 8 | `live_tab_controls_sit_top_right_and_act_on_the_tab`, `tab_details_describe_polling_and_act_on_their_tab`, `status_bar_preserves_visible_feedback_and_controls` | Pass |
| 9 | `remote_tabs_restore_from_their_cache_after_a_restart`, `remote_rows_without_a_cache_are_not_restored`, `recovery::catalog::codec::tests::remote_rows_round_trip_and_0_2_4_rows_still_decode`; mutations dropping cache objects from catalog tracking and removing the Quit exemption each fail the restore test | Pass |
| 10 | `settings::file::tests::remote_settings_parse_validate_and_round_trip`, `flat_remote_settings_from_0_2_4_load_and_migrate_on_save` | Pass |
| 11 | `app::settings_ui` tests `remote_rows_toggle_flags`, `domain_fields_add_newest_first_and_refuse_duplicates`, `remote_pages_nest_with_breadcrumbs_and_return_one_level`, `domain_list_adds_edits_and_deletes_in_place`; `ui::tests::compact_settings_header_scrolls_to_the_active_section`, `domain_list_renders_colored_buttons_and_scrolls`, `settings_section_geometry_and_footer_colors` | Pass |
| 12 | `remote::tests::internationalised_hosts_convert_to_punycode`, `domain_entries_are_normalized_and_validated` | Pass |
| 13 | README rewritten; `settings::keys::tests::documented_default_catalog_matches_dispatch` | Pass |
| 14 | `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` (lib 419 + integration; tmux tests ignored as on `main`) on Linux; terminal tests `remote_tab_returns_from_its_cache_after_a_restart` (real restart) and `piped_input_displays_incrementally_and_becomes_editable_at_eof` (Follow toggle) added | Pass locally; CI Linux and macOS green on the ready PR (run 49274604561, code identical to head `96f1a0d`); green again on Linux and macOS at `6ad309d` after the `0.2.5` bump |
| 15 | Separate review per `REVIEW.md` (fresh agent, base `6ecbfc0`, head `a35241e`). Confirmed: (1) layout not rebuilt when Poll/Follow labels change width; (2) Tab Details buttons past the frame at 40–42 columns; (3) an unreadable cache deleted the restored row; (4) stale "Incomplete download" after an update. Also addressed: partial cached read shown as `Cached copy`, polling during Quit, validators sent across redirect hosts, missing doc comments. Fixed with tests `stream_label_changes_rebuild_the_layout`, `tab_details_buttons_stay_inside_a_narrow_dialog`, `an_unreadable_cache_keeps_the_restored_tab`, `an_update_supersedes_an_incomplete_first_download` (which also caught validators kept after a partial body), and the redirect case in `conditional_requests_send_validators_and_accept_not_modified`. Remaining items are listed under Known limitations. | Fixed; re-checked by the reviewer at `0fdb042` (fmt, clippy, lib tests, remote terminal tests pass; guard mutation of the unreadable-cache fix fails its test) |
