//! Read-only fetching of `http://` and `https://` URLs for remote tabs.
//!
//! This module owns every rule that decides whether a URL may be fetched:
//!
//! - [`Url`] is a deliberately small parser for absolute HTTP(S) URLs and for
//!   resolving a redirect `Location` against the URL that returned it. It
//!   rejects user information (`user@host`) and every other scheme, and
//!   converts internationalised host names to punycode, so the allowlist
//!   always sees the host that will be contacted.
//! - [`Policy`] is a snapshot of the Remote settings taken when an open
//!   starts. It checks the first URL and every redirect hop against the
//!   enabled protocols, the allowed domains, and the no-downgrade rule.
//! - [`open`] performs the blocking request with `ureq`, following redirects
//!   itself (ureq's own redirect handling is disabled) so each hop is checked.
//!   It returns the response details and a reader for the body; the stream
//!   capture loop in [`crate::stream`] consumes that reader like any other
//!   live source.
//!
//! HTTPS certificates are verified only by the operating system's trust store
//! through `rustls-platform-verifier`, using the `aws-lc-rs` crypto provider.

use std::{
    fmt,
    io::Read,
    net::{Ipv4Addr, Ipv6Addr},
    path::Path,
    sync::Arc,
    time::Duration,
};

/// Time allowed to establish a TCP and TLS connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed between sending a request and receiving its headers.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest pause allowed between two reads of a response body.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest accepted URL, matching common server limits.
const MAX_URL: usize = 8192;
/// Bounds accepted for the Max redirects setting.
pub(crate) const MAX_REDIRECTS: u64 = 20;

/// A supported URL scheme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    /// The lower-case scheme name used in URLs and in the `protocols` setting.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// An absolute `http` or `https` URL without user information or fragment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Url {
    scheme: Scheme,
    /// Lower-case ASCII host; IPv6 literals keep their brackets.
    host: String,
    port: Option<u16>,
    /// Path and query, always starting with `/`.
    target: String,
}

impl Url {
    /// Parse an absolute URL as typed by a person or given on the command line.
    ///
    /// Surrounding whitespace is ignored and a `#fragment` is dropped, because
    /// fragments are never sent to the server.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.len() > MAX_URL {
            return Err(format!("URL is longer than {MAX_URL} bytes"));
        }
        if text.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err("URL contains spaces or control characters".into());
        }
        let (scheme, rest) = text
            .split_once("://")
            .ok_or("expected a URL starting with http:// or https://")?;
        let scheme = if scheme.eq_ignore_ascii_case("http") {
            Scheme::Http
        } else if scheme.eq_ignore_ascii_case("https") {
            Scheme::Https
        } else {
            return Err(format!(
                "unsupported scheme {:?}; use http or https",
                crate::text::safe(scheme)
            ));
        };
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(end);
        let (host, port) = authority_parts(authority)?;
        Ok(Self {
            scheme,
            host,
            port,
            target: normalize_target(target),
        })
    }

    /// Resolve a redirect `Location` value relative to this URL.
    ///
    /// Supports absolute URLs, scheme-relative (`//host/path`), absolute-path
    /// (`/path`), query-only (`?q`), and relative-path references.
    pub(crate) fn resolve(&self, location: &str) -> Result<Self, String> {
        let location = location.trim();
        if let Some((scheme, _)) = location.split_once("://")
            && !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Self::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            return Self::parse(&format!("{}://{rest}", self.scheme.id()));
        }
        if location.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err("redirect location contains spaces or control characters".into());
        }
        let location = location.split('#').next().unwrap_or_default();
        let path = self.target.split('?').next().unwrap_or("/");
        let target = if location.is_empty() {
            self.target.clone()
        } else if location.starts_with('/') {
            location.to_owned()
        } else if location.starts_with('?') {
            format!("{path}{location}")
        } else {
            let directory = &path[..path.rfind('/').map_or(0, |i| i + 1)];
            format!("{directory}{location}")
        };
        Ok(Self {
            target: normalize_target(&target),
            ..self.clone()
        })
    }

    /// The last non-empty path segment, used for the tab label and language detection.
    pub(crate) fn file_name(&self) -> Option<&str> {
        self.target
            .split('?')
            .next()
            .and_then(|path| path.rsplit('/').find(|segment| !segment.is_empty()))
    }

    /// A short tab label: the last path segment, or the host for a bare site.
    /// `host[:port]`, naming the server this URL reaches.
    pub(crate) fn origin(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }

    pub(crate) fn label(&self) -> String {
        crate::text::safe(self.file_name().unwrap_or(&self.host))
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme.id(), self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        f.write_str(&self.target)
    }
}

/// Split `host[:port]`, rejecting credentials and anything that is not an ASCII host.
fn authority_parts(authority: &str) -> Result<(String, Option<u16>), String> {
    if authority.contains('@') {
        return Err("URLs with a user name or password are not supported".into());
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (literal, after) = rest.split_once(']').ok_or("unterminated IPv6 address")?;
        literal
            .parse::<Ipv6Addr>()
            .map_err(|_| "invalid IPv6 address")?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or("invalid host")?),
        };
        (format!("[{}]", literal.to_ascii_lowercase()), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port)),
            None => (authority.to_owned(), None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(port) => Some(
            port.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or("invalid port")?,
        ),
    };
    let host = if host.starts_with('[') {
        host
    } else {
        let host = to_ascii_host(&host)?;
        validate_host(&host)?;
        host
    };
    Ok((host, port))
}

/// Convert a host name to its lower-case ASCII form.
///
/// Internationalised names are converted to punycode (`bücher.example` becomes
/// `xn--bcher-kva.example`) with UTS #46 processing, so the allowlist and the
/// request always see the name that DNS resolves.
fn to_ascii_host(host: &str) -> Result<String, String> {
    if host.is_ascii() {
        return Ok(host.to_ascii_lowercase());
    }
    idna::domain_to_ascii(host).map_err(|_| {
        format!(
            "invalid internationalised host {:?}",
            crate::text::safe(host)
        )
    })
}

/// Accept ASCII DNS names and IPv4 literals.
fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("URL has no host".into());
    }
    let valid = host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(format!("invalid host {:?}", crate::text::safe(host)))
    }
}

/// Ensure the request target starts with `/`.
fn normalize_target(target: &str) -> String {
    if target.starts_with('/') {
        target.to_owned()
    } else {
        format!("/{target}")
    }
}

/// Normalize one Allowed domains entry: trim, lower-case, drop a leading `*.` or `.`.
///
/// Accepts a DNS name, an IPv4 literal, or a bracketed IPv6 literal.
pub(crate) fn normalize_domain(entry: &str) -> Result<String, String> {
    let entry = entry.trim().to_ascii_lowercase();
    let entry = entry
        .strip_prefix("*.")
        .or_else(|| entry.strip_prefix('.'))
        .unwrap_or(&entry)
        .trim_end_matches('.');
    let converted;
    let entry = if entry.is_ascii() {
        entry
    } else {
        converted = to_ascii_host(entry).map_err(|_| {
            format!(
                "{:?} is not a domain name; use names like example.com",
                crate::text::safe(entry)
            )
        })?;
        converted.as_str()
    };
    if let Some(literal) = entry.strip_prefix('[').and_then(|e| e.strip_suffix(']')) {
        literal
            .parse::<Ipv6Addr>()
            .map_err(|_| format!("{entry:?} is not a valid IPv6 address"))?;
        return Ok(entry.to_owned());
    }
    validate_host(entry).map_err(|_| {
        format!(
            "{:?} is not a domain name; use names like example.com",
            crate::text::safe(entry)
        )
    })?;
    Ok(entry.to_owned())
}

/// Whether `host` equals `domain` or is a subdomain of it on a dot boundary.
///
/// Hosts that may be read as IP addresses only ever match exactly, so `2.3.4`
/// never allows `1.2.3.4` or `01.2.3.4`. Like browsers, a host whose last
/// label is numeric is treated as an address.
pub(crate) fn host_matches(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    let numeric_tail = host
        .rsplit('.')
        .next()
        .is_some_and(|label| label.bytes().all(|b| b.is_ascii_digit()));
    if host.starts_with('[') || numeric_tail || host.parse::<Ipv4Addr>().is_ok() {
        return false;
    }
    host.strip_suffix(domain)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

/// The Remote settings in force when an open started.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub http: bool,
    pub https: bool,
    pub follow_redirects: bool,
    pub max_redirects: u64,
    pub leave_domains: bool,
    pub https_to_http: bool,
    pub domains: Vec<String>,
    /// Skip SSL Verification: certificates of hosts matching
    /// [`Self::skip_domains`] are not validated.
    pub skip_verification: bool,
    /// Only for these domains: the hosts (and their subdomains) whose
    /// certificates are skipped while [`Self::skip_verification`] is on.
    pub skip_domains: Vec<String>,
}

impl Policy {
    /// Message shown when the feature is off.
    pub(crate) const DISABLED: &'static str =
        "HTTP(S) is turned off. Turn it on in Settings > Remote > HTTP.";

    fn allows_scheme(&self, scheme: Scheme) -> bool {
        match scheme {
            Scheme::Http => self.http,
            Scheme::Https => self.https,
        }
    }

    fn allows_host(&self, host: &str) -> bool {
        self.domains.iter().any(|domain| host_matches(host, domain))
    }

    /// Whether a connection to `host` accepts any certificate.
    ///
    /// True only while Skip SSL Verification is on and `host` matches an
    /// entry of Only for these domains by the [`host_matches`] rules. An
    /// empty list skips nothing.
    pub(crate) fn skips_certificate(&self, host: &str) -> bool {
        self.skip_verification
            && self
                .skip_domains
                .iter()
                .any(|domain| host_matches(host, domain))
    }

    /// Check the URL a person asked for.
    pub(crate) fn check_start(&self, url: &Url) -> Result<(), String> {
        if !self.enabled {
            return Err(Self::DISABLED.into());
        }
        if !self.allows_scheme(url.scheme) {
            return Err(format!(
                "{} is turned off in Settings > Remote > HTTP",
                url.scheme.id().to_ascii_uppercase()
            ));
        }
        if !self.allows_host(&url.host) {
            return Err(format!(
                "{} is not in Allowed domains (Settings > Remote > HTTP)",
                url.host
            ));
        }
        Ok(())
    }

    /// Check one redirect hop from `from` to `to`.
    pub(crate) fn check_hop(&self, from: &Url, to: &Url) -> Result<(), String> {
        if !self.allows_scheme(to.scheme) {
            return Err(format!(
                "redirect to {to} uses {}, which is turned off",
                to.scheme.id().to_ascii_uppercase()
            ));
        }
        if from.scheme == Scheme::Https && to.scheme == Scheme::Http && !self.https_to_http {
            return Err(format!("redirect from HTTPS to HTTP refused: {to}"));
        }
        if !self.leave_domains && !self.allows_host(&to.host) {
            return Err(format!(
                "redirect to {to} leaves Allowed domains ({} is not listed)",
                to.host
            ));
        }
        Ok(())
    }
}

/// Cache validators from a previous `200 OK`, sent so an unchanged
/// resource can answer `304 Not Modified` without a body.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Validators {
    /// The `ETag` header, sent back as `If-None-Match`.
    pub etag: Option<String>,
    /// The `Last-Modified` header, sent back as `If-Modified-Since`.
    pub last_modified: Option<String>,
    /// `host[:port]` of the server that issued them. Validators are sent
    /// only to that server, never to another host met on a redirect.
    pub origin: Option<String>,
}

impl Validators {
    /// Whether there is anything to send.
    pub(crate) fn is_empty(&self) -> bool {
        self.etag.is_none() && self.last_modified.is_none()
    }
}

/// Everything needed to start one fetch on a background thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Request {
    pub url: Url,
    pub policy: Arc<Policy>,
    /// Use `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`. Tests turn this off.
    pub env_proxy: bool,
    /// Validators of the copy already shown; a check sends them so the
    /// server may answer `304 Not Modified`. Empty for a first open.
    pub validators: Validators,
}

impl Request {
    /// A request that honours proxy environment variables.
    pub(crate) fn new(url: Url, policy: Arc<Policy>) -> Self {
        Self {
            url,
            policy,
            env_proxy: true,
            validators: Validators::default(),
        }
    }
}

/// One followed redirect: the status that redirected and the URL it led to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hop {
    /// The redirect target.
    pub url: String,
    pub status: u16,
    /// A relaxed check the target needed, such as leaving the allowed domains.
    pub note: Option<&'static str>,
}

/// Response details reported in Tab Details and used for language detection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Fetched {
    pub final_url: Url,
    pub hops: Vec<Hop>,
    pub status: u16,
    pub content_type: Option<String>,
    /// Validators of this response, for the next check.
    pub validators: Validators,
    /// Hosts reached over HTTPS without verifying their certificate, in
    /// the order the request met them (the first URL, then redirect hops).
    pub unverified: Vec<String>,
    /// Rebuilt from a cached copy after a restart: no connection was made.
    pub cached: bool,
}

impl Fetched {
    /// A human description of how the connection was secured.
    pub(crate) fn certificate(&self) -> &'static str {
        match self.final_url.scheme {
            _ if self.cached => "Cached copy (not checked since restart)",
            Scheme::Http => "Not encrypted (HTTP)",
            Scheme::Https if self.unverified.contains(&self.final_url.host) => {
                "Not verified (Skip SSL Verification); encrypted, handshake signature checked"
            }
            Scheme::Https => "Verified by the system trust store",
        }
    }

    /// Whether any connection of this request skipped certificate checks.
    pub(crate) fn certificate_skipped(&self) -> bool {
        !self.unverified.is_empty()
    }
}

/// The response body as a blocking reader.
pub(crate) type Body = Box<dyn Read + Send>;

/// What a fetch returned.
pub(crate) enum Response {
    /// `200 OK`, with the body still to read.
    Body(Fetched, Body),
    /// `304 Not Modified` to a request that sent validators: keep the copy shown.
    NotModified(Fetched),
}

/// The ureq agent for one open or check.
///
/// Certificates are verified by the system trust store, except that while
/// the policy skips any host, connections to those hosts go through
/// [`tls::agent`], which checks only handshake signatures.
fn agent(policy: &Arc<Policy>, proxy: Option<ureq::Proxy>) -> Result<ureq::Agent, String> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider.clone())
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .timeout_per_read(Some(READ_TIMEOUT))
        .proxy(proxy)
        .user_agent(concat!("ede/", env!("CARGO_PKG_VERSION")))
        .build();
    if policy.skip_verification && !policy.skip_domains.is_empty() {
        tls::agent(config, policy.clone(), provider)
    } else {
        Ok(config.new_agent())
    }
}

/// Describe a transport failure without ureq's internal type names.
fn describe(error: ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "timed out".into(),
        ureq::Error::Rustls(error) => format!("TLS: {error}"),
        ureq::Error::Io(error) => error.to_string(),
        ureq::Error::ConnectProxyFailed(reason) => format!("proxy: {reason}"),
        other => other.to_string(),
    }
}

/// Fetch `request`, checking every redirect hop, and return the body reader.
///
/// Blocks for at most the connect and response timeouts per hop, and stops
/// between hops once `cancelled` returns true. A `200 OK` returns its body.
/// When the request carries validators, they are sent on every hop and a
/// final `304 Not Modified` returns [`Response::NotModified`]. Any other
/// final status is an error.
pub(crate) fn open(request: &Request, cancelled: &dyn Fn() -> bool) -> Result<Response, String> {
    let policy = &request.policy;
    policy.check_start(&request.url)?;
    let proxy = if request.env_proxy {
        ureq::Proxy::try_from_env()
    } else {
        None
    };
    let agent = agent(policy, proxy)?;
    let mut url = request.url.clone();
    let mut hops: Vec<Hop> = Vec::new();
    let mut seen = vec![url.to_string()];
    let mut unverified: Vec<String> = Vec::new();
    loop {
        if cancelled() {
            return Err("cancelled".into());
        }
        // The connector makes the same decision for this connection.
        if url.scheme == Scheme::Https
            && policy.skips_certificate(&url.host)
            && !unverified.contains(&url.host)
        {
            unverified.push(url.host.clone());
        }
        let mut call = agent.get(url.to_string());
        let issuer = request
            .validators
            .origin
            .as_deref()
            .is_none_or(|origin| origin == url.origin());
        if issuer {
            if let Some(etag) = &request.validators.etag {
                call = call.header(ureq::http::header::IF_NONE_MATCH, etag);
            }
            if let Some(modified) = &request.validators.last_modified {
                call = call.header(ureq::http::header::IF_MODIFIED_SINCE, modified);
            }
        }
        let response = call
            .call()
            .map_err(|error| format!("{url}: {}", describe(error)))?;
        let status = response.status();
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty() && value.len() <= 1024)
                .map(str::to_owned)
        };
        let validators = Validators {
            etag: header(ureq::http::header::ETAG),
            last_modified: header(ureq::http::header::LAST_MODIFIED),
            origin: Some(url.origin()),
        };
        if status == ureq::http::StatusCode::NOT_MODIFIED
            && issuer
            && !request.validators.is_empty()
        {
            return Ok(Response::NotModified(Fetched {
                final_url: url,
                hops,
                status: status.as_u16(),
                content_type: None,
                // A 304 may omit validators; keep the ones that matched.
                validators: Validators {
                    etag: validators.etag.or_else(|| request.validators.etag.clone()),
                    last_modified: validators
                        .last_modified
                        .or_else(|| request.validators.last_modified.clone()),
                    origin: validators.origin,
                },
                unverified,
                cached: false,
            }));
        }
        if status.is_redirection() && status.as_u16() != 304 {
            let location = response
                .headers()
                .get(ureq::http::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| format!("{url}: redirect {} without a location", status.as_u16()))?;
            let next = url
                .resolve(location)
                .map_err(|error| format!("{url}: redirect: {error}"))?;
            if !policy.follow_redirects {
                return Err(format!(
                    "{url} redirects ({}) to {next}; Follow redirects is off",
                    status.as_u16()
                ));
            }
            if hops.len() as u64 >= policy.max_redirects {
                return Err(format!(
                    "more than {} redirects; last target {next}",
                    policy.max_redirects
                ));
            }
            let key = next.to_string();
            if seen.contains(&key) {
                return Err(format!("redirect loop at {next}"));
            }
            policy.check_hop(&url, &next)?;
            let skipped = next.scheme == Scheme::Https && policy.skips_certificate(&next.host);
            let note = match (!policy.allows_host(&next.host), skipped) {
                (true, true) => Some("left Allowed domains; certificate not verified"),
                (true, false) => Some("left Allowed domains"),
                (false, true) => Some("certificate not verified"),
                (false, false) if url.scheme == Scheme::Https && next.scheme == Scheme::Http => {
                    Some("dropped from HTTPS to HTTP")
                }
                (false, false) => None,
            };
            hops.push(Hop {
                url: key.clone(),
                status: status.as_u16(),
                note,
            });
            seen.push(key);
            url = next;
            continue;
        }
        if status != ureq::http::StatusCode::OK {
            return Err(format!(
                "{url}: HTTP {} {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("")
            )
            .trim_end()
            .to_owned());
        }
        let content_type = response
            .body()
            .mime_type()
            .map(|mime| mime.to_ascii_lowercase());
        let body: Body = Box::new(response.into_body().into_reader());
        return Ok(Response::Body(
            Fetched {
                final_url: url,
                hops,
                status: status.as_u16(),
                content_type,
                validators,
                unverified,
                cached: false,
            },
            body,
        ));
    }
}

/// A synthetic file name for a Content-Type, used when the URL path has no
/// recognizable name. Returns `None` for unknown or generic types.
pub(crate) fn content_type_name(content_type: &str) -> Option<&'static Path> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let name = match mime.as_str() {
        "application/json" | "text/json" => "remote.json",
        "application/yaml" | "application/x-yaml" | "text/yaml" | "text/x-yaml" => "remote.yaml",
        "application/toml" | "text/x-toml" => "remote.toml",
        "application/xml" | "text/xml" => "remote.xml",
        "text/html" | "application/xhtml+xml" => "remote.html",
        "text/css" => "remote.css",
        "text/javascript" | "application/javascript" | "application/ecmascript" => "remote.js",
        "text/markdown" | "text/x-markdown" => "remote.md",
        "text/x-python" | "application/x-python" | "text/x-script.python" => "remote.py",
        "text/rust" | "text/x-rust" => "remote.rs",
        "text/x-c" | "text/x-csrc" | "text/x-chdr" => "remote.c",
        "text/x-c++" | "text/x-c++src" | "text/x-c++hdr" => "remote.cpp",
        "text/x-java" | "text/x-java-source" => "remote.java",
        "text/x-go" => "remote.go",
        "text/csv" => "remote.csv",
        "text/tab-separated-values" => "remote.tsv",
        "text/x-rst" | "text/prs.fallenstein.rst" => "remote.rst",
        other if other.ends_with("+json") => "remote.json",
        other if other.ends_with("+xml") => "remote.xml",
        _ => return None,
    };
    Some(Path::new(name))
}

/// Display and detection state of one remote tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Status {
    /// The URL as requested.
    pub requested: Url,
    /// Response details, once the headers have arrived.
    pub fetched: Option<Fetched>,
}

impl Status {
    /// The URL whose path names the content: the final URL once known.
    fn current(&self) -> &Url {
        self.fetched
            .as_ref()
            .map_or(&self.requested, |fetched| &fetched.final_url)
    }

    /// File name taken from the final URL's last path segment.
    pub(crate) fn name_hint(&self) -> Option<&Path> {
        self.current().file_name().map(Path::new)
    }

    /// Synthetic file name from the Content-Type, if any.
    pub(crate) fn type_hint(&self) -> Option<&'static Path> {
        self.fetched
            .as_ref()
            .and_then(|fetched| fetched.content_type.as_deref())
            .and_then(content_type_name)
    }

    /// Multi-line description for Tab Details.
    pub(crate) fn details(&self) -> String {
        let mut text = format!("URL: {}", crate::text::safe(&self.requested.to_string()));
        if let Some(fetched) = &self.fetched {
            for (index, hop) in fetched.hops.iter().enumerate() {
                text.push_str(&format!(
                    "\nRedirect {}: {} → {}",
                    index + 1,
                    hop.status,
                    crate::text::safe(&hop.url)
                ));
                if let Some(note) = hop.note {
                    text.push_str(&format!(" ({note})"));
                }
            }
            text.push_str(&format!("\nHTTP status: {}", fetched.status));
            if let Some(kind) = &fetched.content_type {
                text.push_str(&format!("\nContent-Type: {}", crate::text::safe(kind)));
            }
            text.push_str(&format!("\nCertificate: {}", fetched.certificate()));
            // Name the skipped hosts unless the Certificate line already
            // says the final (and only skipped) host was not verified.
            let final_only = fetched.final_url.scheme == Scheme::Https
                && fetched.unverified == [fetched.final_url.host.clone()];
            if !fetched.unverified.is_empty() && !final_only {
                text.push_str(&format!(
                    "\nCertificates not verified: {}",
                    crate::text::safe(&fetched.unverified.join(", "))
                ));
            }
        }
        text
    }
}

mod tls;

#[cfg(test)]
pub(crate) mod test_server;

#[cfg(test)]
mod tests;
