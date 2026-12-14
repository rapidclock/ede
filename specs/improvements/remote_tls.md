# Improvement Spec — Remote: skip certificate verification for listed domains

**Status** — In progress on `enhance/remote_tls` (see
[Validation record](#validation-record)).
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
  **Remote** opens its first page (Protocols). The sidebar shows `Protocols`
  and `HTTP` indented under `Remote` at all times; the active page is marked
  like the active shortcut group. Keyboard Shortcuts moves down two rows.
- Narrow or short panes (compact header) show a `‹ Protocols ›` / `‹ HTTP ›`
  selector at the top of the body, like the shortcut group selector.
- The pane title keeps the breadcrumb: `Remote › Protocols`,
  `Remote › HTTP`, `Remote › HTTP › Only for these domains`.
- Esc, **Back**, or Left on a list page returns to its link row. Protocols
  and HTTP are first-level pages: Esc there behaves as on any other section.
- **Only for these domains** uses the Allowed domains list controls
  (`[ + ]`, `[ - ]`, inline Add/Save/Delete with Cancel, newest first,
  duplicates and invalid entries refused, scrolling). Its explanation line
  reads `Certificates are not checked for these domains and their
  subdomains`.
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

- Off by default; no change to behavior unless both settings are set.
- Never disable handshake signature verification. Do not use ureq's
  `disable_verification`, which skips signature checks too.
- No new crates. ureq is pinned to an exact version because the custom TLS
  connector uses its `unversioned` transport API.
- Proxies (`HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`), timeouts, and redirects
  behave as before for both kinds of connection.

## Approved decisions

- Version `0.2.6`; branch `enhance/remote_tls`; PR into `main`, not merged
  by the agent; finalize the version once CI is green, then re-check CI.
- Setting names: **Skip SSL Verification** (default Off) and **Only for
  these domains**. Status bar and Tab Details show the warning; the tab
  strip does not change.

## Decisions made while drafting (open to change)

- **Page contents.** The request lists the tree without its leaf settings.
  Protocols › HTTP holds the HTTP and HTTPS toggles; HTTP › General holds
  Open remote files. Allowed Domains and SSL keep their list pages as a
  third level.
- **Config location.** `[remote.http.ssl]`, beside `[remote.http.redirects]`.
- **Restored tabs.** The catalog row format does not change. A tab restored
  from its cached copy shows `Certificate: Cached copy (not checked since
  restart)` and no warning until its next open or check.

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
| 1–9 | — | Pending |
