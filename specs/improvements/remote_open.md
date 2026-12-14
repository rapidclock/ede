# Improvement Spec — Open remote files (HTTP and HTTPS)

**Status** — Complete; CI green on Linux and macOS at `0.2.4`. The user
accepted merging with the deviations below as they are (2026-12-14) and will
reverse them in a later release.
**Release** — Final package version `0.2.4`, a patch from `0.2.3` on `main`,
finalized after both CI jobs passed on `0.2.4-dev.1`, as agreed with the user.
**Branch** — `enhance/remote_open`, based on `main` at `6397938` (0.2.3).

This is the second of four patches that add read-only remote files
(0.2.3 settings layout, 0.2.4 remote open, 0.2.5 remote tabs and polling,
0.2.6 certificate skip). It adds one-shot, read-only opening of `http://` and
`https://` URLs. Polling, session restore, and the certificate skip flag are
out of scope here.

## Current behavior

Ede opens local files, follows a local file (`--follow`, **Follow File…**),
and captures piped stdin. Stdin and Follow tabs are read-only live tabs: a
background thread decodes bytes into a private snapshot, the tab is
highlighted and searchable, and **Export Retained Copy** writes the snapshot
out. At most four live sources read at once. There is no way to open a URL;
`ede https://…` treats the argument as a local path.

## Requested outcome

1. **Off by default.** A new Settings section **Remote Files** (compact label
   **Remote**), between Recovery and Keyboard Shortcuts, controls the feature.
   With it off, opening a URL reports `Remote file opening is disabled
   (Settings > Remote Files)` and does nothing else. Command-line URLs that
   are refused, and fetches that fail, are reported in the same Details
   dialog as a local path that fails to open.
2. **Open URL…** in the File menu, after Follow File…, opens a one-line field
   (like Go To). Enter opens the URL; Esc cancels. The command is bindable as
   `open_url` and has no default shortcut.
3. **Command line.** An argument that starts with `http://` or `https://`
   (ASCII case-insensitive) is a URL. A `./` prefix forces a local path.
   URL tabs open after local paths, once settings have loaded, and count
   toward the existing startup tab limit.
4. **Read-only remote tab.** The tab label is the last path segment, or the
   host when the path is `/`. The tab strip and Tabs pane mark it with `@`.
   No colours or other styling. The text is read-only, searchable, and
   highlighted; **Export Retained Copy** works once the download stops. The
   Follow toggle is not shown for remote tabs.
5. **Status.** The status bar shows `Remote | Connecting`, `Remote | N bytes ·
   read-only` while downloading, then `Remote | Downloaded · N bytes ·
   read-only`, or `Remote | Incomplete download · … | reason` on failure.
6. **Tab Details** adds the URL as entered, each redirect hop with its status
   and target (the last target is the final URL), the final HTTP status, the
   Content-Type, and the certificate state (`Verified by the system trust store` for HTTPS,
   `Not encrypted (HTTP)` for HTTP).
7. **Trust.** HTTPS certificates are verified only against the operating
   system's trust store (rustls with `rustls-platform-verifier`, `aws-lc-rs`
   crypto). No roots are bundled and there is no custom CA setting.
8. **Allowed domains.** A host may be fetched only if it equals an allowed
   domain or ends with `.` plus an allowed domain (`example.com` allows
   `api.example.com`, not `badexample.com`). An empty list allows nothing.
   IP literals, and any host whose last label is numeric, must be listed
   exactly. Hosts must be ASCII; internationalised names must be entered in
   their `xn--` form.
9. **Protocols.** HTTP and HTTPS can each be turned off. Both default on.
10. **Redirects** (curl `-L` style). Follow redirects defaults on, Max
    redirects defaults to 5 (range 1–20). Ede follows `Location` itself so
    every hop is checked: it must use an enabled protocol, must match the
    allowed domains, and must not drop from HTTPS to HTTP. Two toggles, off by
    default, relax this: **Redirects may leave allowed domains** and **Allow
    HTTPS-to-HTTP redirects**. The first URL must always be allowed. A loop or
    a hop past the maximum fails naming the last target. With Follow
    redirects off, a 3xx response fails and names its `Location`.
11. **Responses.** Only `200 OK` opens. Other statuses fail with the status
    code and reason. Bodies use the existing stream decoder, retention quota,
    and UTF-8 validation. `gzip` content encoding is decoded.
12. **Timeouts.** 10 s to connect, 30 s for the response headers, and 30 s
    between body reads. Proxies come from `HTTPS_PROXY`/`HTTP_PROXY`/
    `NO_PROXY` as curl does.
13. **Live slots.** A fetch holds one of the four live-source slots only while
    it runs. A finished remote tab holds none.
14. **Highlighting** detects the language from the final URL's last path
    segment. When that finds nothing, a small Content-Type table supplies one
    (JSON, YAML, TOML, XML, HTML, CSS, JavaScript, Markdown, Python, Rust, C,
    C++, Java, Go, CSV, TSV, reStructuredText). The Language menu still
    overrides it.
15. **No credentials.** URLs with user information (`user@host`) are rejected.
    Authentication and custom headers are out of scope.

## Settings

All rows live in one `[remote]` table, so the config stays flat and readable:

```toml
[remote]
enabled = false
protocols = ["http", "https"]
follow_redirects = true
max_redirects = 5
redirects_leave_allowed_domains = false
redirects_https_to_http = false
allowed_domains = ["example.com"]
```

The sidebar needs one row per section, so with six sections it needs a pane
of at least 64×9; shorter or narrower panes use the one-row header, whose
labels drop their gaps when the pane is too narrow for them (40 columns).

Rows, in order: Open remote files, HTTP, HTTPS, Follow redirects, Max
redirects, Redirects may leave allowed domains, Allow HTTPS-to-HTTP redirects,
Allowed domains. Toggles flip on Enter or click like Copy to all tmux clients.
Max redirects uses the inline number field. Allowed domains uses an inline
text field holding a comma-separated list; entries are trimmed, lower-cased,
de-duplicated, and validated as host names (letters, digits, `-`, `.`, or a
bracketed IPv6 literal). Domains are stored as a TOML array.

## Design

- `src/remote.rs`: URL parsing and relative resolution, the allowlist
  matcher, the redirect policy, the Content-Type table, and the blocking fetch
  built on `ureq` 3 with redirects disabled so each hop is checked.
- `stream::Source::Remote` feeds the existing capture loop from the response
  body. End of body sets a new `Phase::Downloaded`; the tab stays read-only
  and stopped, so Export works and the slot is released.
- `StreamStatus.remote` carries the URL, fetch details, and the syntax hint
  for the strip marker, status line, Tab Details, and language detection.
- The recovery catalog gets `StreamSource::Remote` (code 3). Like other
  stream tabs, remote tabs are not restored after a restart in this patch.
- The App builds the policy from applied settings when a URL is opened and
  sends it with `Action::OpenUrl`, so a redirect is always checked against
  the settings in force when the open started.

## Deviations from the assessment (accepted for 0.2.4, to be reverted)

Each of these was decided during implementation without the user's approval.
The user accepted them for 0.2.4 only and plans to undo them in a later
release; they are not approved design decisions.

- Config is one flat `[remote]` table rather than `[remote.redirects]`; the
  0.2.5 polling keys join the same table.
- Max redirects is 1–20 with a separate Follow toggle, instead of 0–20.
- Allowed domains is an inline comma-separated field, not a list page.
- Internationalised host names are not converted to punycode; they are
  rejected with a message asking for the `xn--` form.
  The assessment called for converting them before matching (needs the
  `idna` crate); the recommendation is to do that.
- The compact label for Remote Files is **Web** so the header fits at 40
  columns. The 64×8 pane now uses the compact header because six sidebar
  rows do not fit (forced by geometry; a scrolling sidebar is the
  alternative).
- TLS uses rustls's `aws-lc-rs` provider rather than `ring`, because rustls
  0.23.48 deprecated its `ring` provider (no post-quantum key exchange).

## Limitations

- A download blocked in a body read notices a closed tab only when that read
  returns (at most 30 s). Between redirect hops, cancellation is checked
  before each request.
- A session catalog written by 0.2.4 while a remote tab is open uses stream
  source code 3, which 0.2.3 and earlier reject if they read that catalog
  before the tab closes.
- Closing a remote tab asks to discard retained stream history, as for other
  live tabs.

## Acceptance criteria

- With the feature off, a URL argument or Open URL… reports it is disabled.
- URL parsing, resolution, and the allowlist reject credentials, unknown
  schemes, non-ASCII hosts, and look-alike suffixes.
- Redirect hops outside the allowlist, to a disabled protocol, or from HTTPS
  to HTTP fail by default and succeed with the matching toggle.
- A redirect loop and a chain past the maximum fail.
- A local HTTP server's file opens read-only with the `@` marker, highlights
  from its extension or Content-Type, and can be exported.
- HTTPS to a server with a self-signed certificate fails with a certificate
  error.
- Settings round-trip through `config.toml` and reject invalid values.
- `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D
  warnings`, and `cargo test --workspace --locked` pass.

## Validation record

| Check | Result |
| --- | --- |
| Spec drafted | 2026-12-14 |
| URL parsing, resolution, allowlist, policy (`remote::tests`, 14 tests) | Pass |
| Fetch through redirects, loops, limits, unlisted hosts, non-200, cancellation, untrusted self-signed HTTPS (local servers) | Pass |
| Allowlist guard mutation (drop dot boundary; skip hop domain check) | 3 tests fail as intended |
| Remote tab read-only, `Downloaded` status, slot released, export, URL/Content-Type language detection (`editor::streams::tests`) | Pass |
| Failed open removes the tab | Pass |
| `[remote]` parse/validate/round-trip with comments (`settings::file::tests`) | Pass |
| Settings rows, toggles, domains field (`settings_ui::tests`) | Pass |
| Section geometry at 40×8, 64×8, 80×8, 64×9, 80×24 (`ui::tests`) | Pass |
| Open URL… field, Tab Details, no follow toggle (`app::tests`) | Pass |
| Startup URLs wait for settings and report refusals | Pass |
| CLI URL detection and `./` escape (`lib` tests) | Pass |
| PTY: URL argument disabled then opened as `@ main.rs`, read-only (`remote_url_argument_opens_read_only_tab`) | Pass |
| `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings` | Pass |
| `cargo test --workspace --locked` (Linux container, `ulimit -Sn 256`) | Pass: lib 395, terminal 128 (+13 ignored), other suites green |
| Ignored tmux tests (Linux, tmux 3.4, `--skip tmux_mouse_copy_reaches_attached_client`) | Pass |
| Review | Self-review per REVIEW.md (a separate review agent could not be started in this session). Fixed: startup URLs never opened in safe mode; numeric-tail hosts could suffix-match; no cancellation between redirect hops. |
| CI (ubuntu-latest, macos-latest) on `0.2.4-dev.1` (`8a8063e`) | Pass |
