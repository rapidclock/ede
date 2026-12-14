# Improvement Spec — Remote: skip certificate verification for listed domains

**Status** — Implemented and reviewed on `enhance/remote_tls`; CI green on
Linux and macOS at `5267142` (`0.2.6-dev.1`); version finalized at `0.2.6`
(see [Validation record](#validation-record)). Not merged.
**Release** — Target `0.2.6`, a patch from `0.2.5` on `main` (given by the
user). Development builds use `0.2.6-dev.N`; the final `0.2.6` is set after
both CI jobs pass on the PR, then CI is confirmed green again (approved in
advance by the user). The user merges.
**Branch** — `enhance/remote_tls`, based on `main` at `0d27c79` (0.2.5).

This is the last of four patches that add read-only remote files (0.2.3
settings layout, 0.2.4 remote open, 0.2.5 remote tabs and polling, 0.2.6
certificate skip). It adds a curl `-k` style switch limited to a list of
domains, and regroups Settings › Remote.

## Current behavior (0.2.5)

- Every HTTPS connection, including each redirect hop, is verified against
  the operating system's trust store (rustls with `rustls-platform-verifier`).
  A self-signed or otherwise untrusted certificate fails the open or check
  with a `TLS: …certificate…` error. There is no way to accept one.
- Tab Details shows `Certificate: Verified by the system trust store` for
  HTTPS and `Not encrypted (HTTP)` for HTTP.
- Settings › Remote is one sidebar entry. Its main page holds General
  (Open remote files), Polling, and a `HTTP ›` link; `Remote › HTTP` holds
  Protocols, Redirects, and an `Allowed domains (N) ›` link to the list page.

## Requested outcome

### 1. Skip flag

- **Skip SSL Verification** (on/off, default off) and **Only for these
  domains** (a list, default empty) in Settings › Remote › HTTP › SSL.
- The skip applies to a host only while the switch is on **and** the host
  equals a listed domain or is a subdomain of it, with the same matching
  rules as Allowed domains (dot boundary; IP literals and numeric-tailed
  hosts match only exactly). An empty list skips nothing. The switch on its
  own never skips anything.
- The list does not grant access: a host must still pass Allowed domains,
  protocols, and redirect rules.

### 2. Checks still made

- For a skipped host the connection is still TLS (same rustls configuration,
  protocol versions, and cipher suites) and the server's handshake signature
  is still verified against the public key in the certificate it presents
  (TLS 1.2 and TLS 1.3). Only the certificate chain, its trust anchor,
  validity dates, and name are not validated.
- The decision is made per connection from the host being contacted. A
  redirect from a skipped host to a host not on the list is verified
  normally and fails on an untrusted certificate. The skip list is part of
  the settings snapshot used for an open or a check, like the other Remote
  settings.

### 3. Visibility

- A tab whose last open or check connected to any host without verifying
  its certificate (the final host or a redirect hop) shows
  `Certificate not verified` in the status bar right after `Remote |`, for
  example `Remote | Certificate not verified | Updated 12:00:00 · 9 bytes ·
  read-only`.
- Tab Details shows `Certificate: Not verified (Skip SSL Verification);
  encrypted, handshake signature checked` for a skipped final host, and a
  `(certificate not verified)` note on each redirect hop to a skipped host.
  When only an earlier hop was skipped, the final line stays `Verified by
  the system trust store` and a line `Certificates not verified: host, …`
  names the skipped hosts (also for a skipped first URL that redirected).
- The tab strip and Tabs pane do not change.

### 4. Settings › Remote

The sidebar lists the first level of Remote's pages under **Remote**, as the
shortcut groups appear under Keyboard Shortcuts. Deeper levels open in the
main pane as today.

```text
Remote
  Protocols        (sidebar)
    HTTP           heading: HTTP · HTTPS toggles
  HTTP             (sidebar)
    General        Open remote files
    Redirects      Follow redirects · Max redirects ·
                   Redirects may leave allowed domains ·
                   Allow HTTPS-to-HTTP redirects
    Polling        Poll remote tabs · Poll delay
    Allowed Domains  Allowed domains (N) ›
    SSL            Skip SSL Verification · Off
                   Only for these domains (N) ›
Remote › HTTP › Allowed domains          (list page, unchanged)
Remote › HTTP › Only for these domains   (list page, same controls)
```

- The `HTTP ›` link row and the Remote main page are removed. Selecting
  **Remote** opens its first page (Protocols). While Remote is selected the
  sidebar lists `Protocols` and `HTTP` indented directly under `Remote`,
  exactly as shortcut groups appear under Keyboard Shortcuts, and Keyboard
  Shortcuts moves down two rows. The active page is marked like the active
  shortcut group and stays marked on its domain list pages.
- Panes too narrow (compact header) or too short (under 11 rows) for those
  rows show a `‹ Protocols ›` / `‹ HTTP ›` selector at the top of the body,
  like the shortcut group selector.
- Keyboard: Left from a row focuses the page; Up/Down move between pages;
  Up from Protocols focuses Remote, Down from HTTP selects the next section;
  Right enters the rows. Choosing a page from a domain list (with no field
  open) returns to that page's rows.
- The pane title keeps the breadcrumb: `Remote › Protocols`,
  `Remote › HTTP`, `Remote › HTTP › Only for these domains`.
- Esc, **Back**, or Left on a list page returns to its link row. Protocols
  and HTTP are first-level pages: Esc there behaves as on any other section.
- **Only for these domains** uses the Allowed domains list controls
  (`[ + ]`, `[ - ]`, inline Add/Save/Delete with Cancel, newest first,
  duplicates and invalid entries refused, scrolling). Its explanation line
  reads `Each domain also skips its subdomains` (fits 40 columns).
- Turning Skip SSL Verification on with an empty list shows `Add domains
  under Only for these domains; an empty list skips nothing`.

### 5. Config file

```toml
[remote.http.ssl]
skip_verification = false
domains = ["dev.example.com"]
```

- Values are validated like Allowed domains (normalized, punycode,
  duplicates rejected naming the entry). Unknown keys are rejected.
- Files written by 0.2.5 load unchanged; a save writes only what changed.

## Constraints

- **System certificates only (user requirement, 2026-12-14).** ede does
  not maintain, bundle, or persist any certificate store: no bundled roots,
  no custom CA setting, no pinned or remembered certificates. Every
  verified connection uses the operating system's trust store through
  `rustls-platform-verifier`. A skipped host is checked against no store;
  only its handshake signature is verified.
- Off by default; no change to behavior unless both settings are set.
- Never disable handshake signature verification. Do not use ureq's
  `disable_verification`, which skips signature checks too.
- No new crates. ureq is pinned to an exact version because the custom TLS
  connector uses its `unversioned` transport API.
- Proxies (`HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`), timeouts, and redirects
  behave as before for both kinds of connection. The TLS connection to an
  HTTPS proxy itself is always verified, even if its host is listed: the
  list names the servers files come from, not the route to them.

## Approved decisions

- Version `0.2.6`; branch `enhance/remote_tls`; PR into `main`, not merged
  by the agent; finalize the version once CI is green, then re-check CI.
- Setting names: **Skip SSL Verification** (default Off) and **Only for
  these domains**. Status bar and Tab Details show the warning; the tab
  strip does not change.

## As built

- **One generalized sidebar level.** Shortcut groups and Remote pages share
  `settings_ui::Group`, so layout, rendering, keyboard, mouse, wheel, and the
  compact selector are one code path.
- **TLS connector.** Only when the switch is on and the list is non-empty,
  the agent is built with a connector chain (CONNECT proxy, TCP, skip-list
  TLS, then ureq's rustls). The skip-list TLS layer uses the same rustls
  provider and all protocol versions, with a verifier that accepts the
  certificate and verifies handshake signatures with
  `rustls::crypto::verify_tls12_signature` / `verify_tls13_signature`.
  Otherwise the agent is exactly the 0.2.5 one. The skipped handshake's
  timeout is measured from the start of TLS rather than from the TCP
  connect (ureq keeps that hook private), so it can take up to the full
  connect timeout again.
- **Status warning.** `Certificate not verified` is inserted after
  `Remote | ` for any message of a tab whose latest response skipped a
  check. It clears after a later `200` that skipped none. A `304` keeps the
  shown body's details (final URL, Content-Type) but records how it
  connected: hosts it reached unverified are added, so an earlier warning
  is kept and a new one shown, and a restored copy stops reading
  `Cached copy (not checked since restart)`.
- **Tab Details** names the skipped hosts (`Certificates not verified: …`)
  whenever the Certificate line does not already say so, including a
  skipped host that redirected to plain HTTP. A hop that both leaves
  Allowed domains and reaches a skipped host carries both notes.
- **Settings group selection** settles an open number or domain field
  first, exactly as a section change does: a valid value is kept, an
  invalid one stays open with its error. A page step past either end
  (Right/End/`›`/wheel on the last page) does nothing, so it never leaves
  a domain list.
- **Compact domain lists** show no `‹ page ›` selector (the title names the
  page), so at 40×8 a list keeps `[Back] [Reload] [Restore Defaults]` and
  Remote pages keep Reload and Restore Defaults, as in 0.2.5. Up from a
  list's `[ + ]` then focuses the section header.

## Decisions approved as built (2026-12-14)

The user approved these, and every point under [As built](#as-built),
after implementation:

- **Sidebar.** Protocols and HTTP are listed under Remote only while Remote
  is selected, like shortcut groups; short or narrow panes use the
  `‹ page ›` selector.
- **Page contents.** The request lists the tree without its leaf settings.
  Protocols › HTTP holds the HTTP and HTTPS toggles; HTTP › General holds
  Open remote files. Allowed Domains and SSL keep their list pages as a
  third level.
- **Config location.** `[remote.http.ssl]`, beside `[remote.http.redirects]`.
- **Restored tabs.** The catalog row format does not change. A tab restored
  from its cached copy shows `Certificate: Cached copy (not checked since
  restart)` and no warning until its next open or check.
- **Additions.** An HTTPS proxy's own connection is always verified; Tab
  Details names every unverified host; the empty-list hint; the warning
  wording; a `304` keeps an earlier warning; ureq pinned to `=3.6.0`.

## Acceptance criteria

1. With the switch on and the host listed, an HTTPS fetch from a server with
   a self-signed certificate succeeds over TLS 1.3 and TLS 1.2; with the
   switch off, with an empty list, or with the host not listed, it fails as
   before.
2. A server whose handshake is signed by a key that does not match its
   certificate fails even when its host is skipped (TLS 1.3 and TLS 1.2).
3. A redirect from a skipped host to an untrusted host not on the list
   fails; subdomains match on a dot boundary only.
4. `Fetched` reports the unverified hosts; the status bar and Tab Details
   show the warning text in §3; a verified fetch shows none.
5. Config: `[remote.http.ssl]` round-trips, rejects invalid, duplicate, and
   unknown values, and 0.2.5 files still load.
6. Settings: sidebar lists Protocols and HTTP under Remote and selects them
   by click and keyboard; compact header shows the page selector;
   breadcrumbs; HTTP page row order; Skip SSL toggle; the SSL domain list
   adds, edits, deletes, and refuses duplicates like Allowed domains.
7. README describes the new settings, config, and warning.
8. `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D
   warnings`, and `cargo test --workspace --locked` pass; CI green on Linux
   and macOS.
9. A separate review per `REVIEW.md`; findings fixed and re-checked.

## Validation record

Environment: Linux container (x86_64), rustc 1.100.0, on the work branch.
macOS is covered by CI only.

| # | Check | Result |
| --- | --- | --- |
| — | Spec drafted | 2026-12-14 |
| 1 | `remote::tests::skipped_hosts_accept_untrusted_certificates_over_tls13_and_tls12`, `skip_needs_the_switch_and_a_listed_host`, `https_with_an_untrusted_certificate_fails` | Pass |
| 2 | `mismatched_handshake_signatures_fail_even_when_skipped` (TLS 1.3 and 1.2). Mutations making `verify_tls13_signature` or `verify_tls12_signature` return success each fail it (the bad server's body is returned) | Pass |
| 3 | `redirects_leaving_the_skip_list_are_verified`, `skip_matching_follows_the_allowlist_rules` | Pass |
| 4 | `certificate_details_name_skipped_hosts`; `editor::streams::tests::skipped_certificates_warn_in_status_and_details` | Pass |
| 5 | `settings::file::tests::ssl_skip_settings_parse_validate_and_round_trip`; existing remote config tests | Pass |
| 6 | `app::settings_ui` tests `sections_and_general_rows_follow_the_documented_order`, `remote_rows_toggle_flags`, `domain_fields_add_newest_first_and_refuse_duplicates`, `remote_pages_sit_under_remote_in_the_sidebar`, `compact_remote_pages_use_an_inline_selector`, `domain_list_adds_edits_and_deletes_in_place`; `ui::tests::remote_settings_render_pages_under_remote` | Pass |
| 7 | README: Remote files, config example, Settings layout | Done |
| 8 | `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` on Linux | Pass locally; CI Linux and macOS green on PR #43 at `5267142` (`0.2.6-dev.1`); green again on Linux and macOS at `88c7b4d` after the `0.2.6` bump (run 49356443524) |
| 9 | Separate review per `REVIEW.md` (fresh agent, base `0d27c79`, head `e1b1566`). TLS security verified (host matching incl. IPv6/punycode, pooling, redirects, CONNECT proxy experiment, store), mutations reproduced. Findings: (1) choosing a Remote page with a number field open left a misplaced field and lost the value; (2) Down from Keyboard Shortcuts no longer reached the inline group selector in short panes; (3) Tab Details did not name a skipped host after a same-host HTTPS-to-HTTP redirect; (4) a listed HTTPS proxy's own certificate was skipped unreported; (5) a test doc comment was split. Fixed with tests `choosing_a_page_settles_an_open_number_field`, `down_from_a_section_reaches_its_inline_selector`, the downgrade case in `certificate_details_name_skipped_hosts`, and `https_proxies_are_verified_even_when_listed` (removing the proxy exemption fails it with `CONNECT proxy failed`); (5) fixed. | Fixed; re-checked by the reviewer at `5267142`: no findings remain (fmt, clippy, full test suite pass; proxy-exemption mutation fails its test) |
| 10 | Second review round per `REVIEW.md` (fresh agent, base `0d27c79`, code at `bd2e9c6`/`e148043`). Confirmed: (1) a `304` dropped how it connected, so a restored tab refreshed over a skipped host showed no warning and still read "not checked"; (2) at 40×8 Remote pages lost Reload/Restore Defaults and domain lists lost Back; (3) a clamped page step left a domain list. Fixed with tests `editor::polling::tests::a_not_modified_check_reports_how_it_connected`, `app::settings_ui::tests::minimum_size_remote_pages_keep_their_utilities`, `clamped_page_steps_keep_a_domain_list_open`. Coverage gaps it listed, now tested: `reload_on_the_ssl_list_clamps_against_that_list`, `confirmation_from_the_ssl_list_returns_to_it`, `read_only_ssl_settings_only_move_focus`, `page_and_section_changes_settle_a_domain_field_alike`, `remote_page_keyboard_edges` (also caught a focus regression from fix 2, fixed), `remote::tests::hops_note_leaving_the_allowlist_and_a_skipped_certificate`, failed-check warning in `certificate_warning_follows_the_text_shown`. Mutations of the reset clamp, the compact Up focus, the field settling, and the clamped-step guard each fail their test. Added earlier in this round: `certificate_warning_follows_the_text_shown`, `connector_and_policy_see_the_same_host`, `ipv6_literals_skip_only_when_listed` (real `[::1]` connection; returns early on hosts without IPv6, runs on CI), `ui::tests::remote_pages_respond_to_the_mouse`, terminal `settings_ssl_skip_list_saves_from_the_remote_pages`. Re-check at `97df28e` confirmed fixes 1–3 and found one regression from fix 2: moving from the Remote header into a compact or inline domain list (Down/Right/Enter) focused the page selector, which lists no longer draw. Fixed by focusing the selector only when drawn, else the list; test `header_to_domain_list_focuses_a_drawn_control` (40×8, 50×16, 64×9, 76×10, 76×11, 100×30) failed before the fix and passes after. | Fixed and re-checked |
