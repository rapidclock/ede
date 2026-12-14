# Improvement Spec — Open remote files (HTTP and HTTPS)

**Status** — In progress.
**Release** — Development version `0.2.4-dev.1`; final `0.2.4` once both CI
jobs pass, as agreed with the user.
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
   (Settings > Remote Files)` and does nothing else.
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
6. **Tab Details** adds the URL as entered, the final URL, each redirect hop
   with its status, the final HTTP status, the Content-Type, and the
   certificate state (`Verified by the system trust store` for HTTPS,
   `Not encrypted (HTTP)` for HTTP).
7. **Trust.** HTTPS certificates are verified only against the operating
   system's trust store (rustls with `rustls-platform-verifier`, `aws-lc-rs`
   crypto). No roots are bundled and there is no custom CA setting.
8. **Allowed domains.** A host may be fetched only if it equals an allowed
   domain or ends with `.` plus an allowed domain (`example.com` allows
   `api.example.com`, not `badexample.com`). An empty list allows nothing.
   IP literals must be listed exactly. Hosts must be ASCII; internationalised
   names must be entered in their `xn--` form.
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

## Deviations from the assessment

- Config is one flat `[remote]` table rather than `[remote.redirects]`; the
  0.2.5 polling keys join the same table.
- Max redirects is 1–20 with a separate Follow toggle, instead of 0–20.
- Allowed domains is an inline comma-separated field, not a list page.
- Internationalised host names are not converted to punycode; they are
  rejected with a message asking for the `xn--` form.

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
