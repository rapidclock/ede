//! Unit tests for URL rules, the redirect policy, and fetching from local servers.

use super::test_server::{Route, Server, Tls};
use super::*;

fn policy(domains: &[&str]) -> Policy {
    Policy {
        enabled: true,
        http: true,
        https: true,
        follow_redirects: true,
        max_redirects: 5,
        leave_domains: false,
        https_to_http: false,
        domains: domains.iter().map(|d| (*d).to_owned()).collect(),
        skip_verification: false,
        skip_domains: Vec::new(),
    }
}

/// `policy(domains)` with Skip SSL Verification on for `skipped`.
fn skipping(domains: &[&str], skipped: &[&str]) -> Policy {
    Policy {
        skip_verification: true,
        skip_domains: skipped.iter().map(|d| (*d).to_owned()).collect(),
        ..policy(domains)
    }
}

fn fetch(url: &str, policy: Policy) -> Result<(Fetched, String), String> {
    let request = Request {
        url: Url::parse(url)?,
        policy: Arc::new(policy),
        env_proxy: false,
        validators: Validators::default(),
    };
    let Response::Body(fetched, mut body) = open(&request, &|| false)? else {
        return Err("unexpected 304".into());
    };
    let mut text = String::new();
    body.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok((fetched, text))
}

#[test]
fn parses_absolute_http_urls_and_drops_fragments() {
    let url = Url::parse("  HTTPS://Example.COM:8443/a/b.rs?x=1#frag ").unwrap();
    assert_eq!(url.scheme, Scheme::Https);
    assert_eq!(url.host, "example.com");
    assert_eq!(url.to_string(), "https://example.com:8443/a/b.rs?x=1");
    assert_eq!(url.file_name(), Some("b.rs"));
    assert_eq!(url.label(), "b.rs");
    let bare = Url::parse("http://example.com").unwrap();
    assert_eq!(bare.to_string(), "http://example.com/");
    assert_eq!(bare.label(), "example.com");
    let query = Url::parse("http://example.com?q=1").unwrap();
    assert_eq!(query.to_string(), "http://example.com/?q=1");
    let v6 = Url::parse("http://[::1]:8080/x").unwrap();
    assert_eq!(v6.host, "[::1]");
    assert_eq!(v6.to_string(), "http://[::1]:8080/x");
}

#[test]
fn rejects_credentials_other_schemes_and_bad_hosts() {
    for text in [
        "ftp://example.com/a",
        "file:///etc/passwd",
        "example.com/a",
        "http://user:pw@example.com/",
        "http://user@example.com/",
        "http:///path",
        "http://example.com:0/",
        "http://example.com:99999/",
        "http://-bad.com/",
        "http://exa mple.com/",
        "http://[::1/",
        "http://bad_host.com/",
    ] {
        assert!(Url::parse(text).is_err(), "{text} should be rejected");
    }
}

/// Internationalised host names become punycode before any allowlist check.
#[test]
fn internationalised_hosts_convert_to_punycode() {
    let url = Url::parse("https://Bücher.Example/x").unwrap();
    assert_eq!(url.to_string(), "https://xn--bcher-kva.example/x");
    assert_eq!(
        normalize_domain("BÜCHER.example").unwrap(),
        "xn--bcher-kva.example"
    );
    assert_eq!(
        normalize_domain("*.bücher.example").unwrap(),
        "xn--bcher-kva.example"
    );
    assert!(host_matches(
        "api.xn--bcher-kva.example",
        "xn--bcher-kva.example"
    ));
    assert!(!host_matches(
        "xn--xbcher-kva.example",
        "xn--bcher-kva.example"
    ));
    let policy = Policy {
        enabled: true,
        https: true,
        domains: vec![normalize_domain("bücher.example").unwrap()],
        ..Policy::default()
    };
    assert!(policy.check_start(&url).is_ok());
    assert!(Url::parse("http://a\u{200b}\u{0}.com/").is_err());
}

#[test]
fn resolves_redirect_locations() {
    let base = Url::parse("https://example.com/dir/file.txt?a=1").unwrap();
    let cases = [
        ("https://other.org/x", "https://other.org/x"),
        ("//cdn.example.com/y", "https://cdn.example.com/y"),
        ("/root", "https://example.com/root"),
        ("?b=2", "https://example.com/dir/file.txt?b=2"),
        ("sibling.txt", "https://example.com/dir/sibling.txt"),
        (
            "sub/x?y=http://z",
            "https://example.com/dir/sub/x?y=http://z",
        ),
        ("http://example.com/plain", "http://example.com/plain"),
    ];
    for (location, expected) in cases {
        assert_eq!(base.resolve(location).unwrap().to_string(), expected);
    }
    assert!(base.resolve("ftp://example.com/").is_err());
    assert!(base.resolve("https://user@example.com/").is_err());
}

#[test]
fn domains_match_themselves_and_subdomains_on_a_dot_boundary() {
    assert!(host_matches("example.com", "example.com"));
    assert!(host_matches("api.example.com", "example.com"));
    assert!(host_matches("a.b.example.com", "example.com"));
    assert!(!host_matches("badexample.com", "example.com"));
    assert!(!host_matches("example.com.evil.org", "example.com"));
    assert!(!host_matches("1.2.3.4", "2.3.4"));
    assert!(
        !host_matches("01.2.3.4", "2.3.4"),
        "numeric tails are addresses"
    );
    assert!(!host_matches("x.10", "10"));
    assert!(host_matches("127.0.0.1", "127.0.0.1"));
    assert!(host_matches("[::1]", "[::1]"));
}

#[test]
fn domain_entries_are_normalized_and_validated() {
    for (entry, expected) in [
        (" Example.com", "example.com"),
        ("*.api.example.org ", "api.example.org"),
        (".x.io.", "x.io"),
        ("[::1]", "[::1]"),
        ("127.0.0.1", "127.0.0.1"),
    ] {
        assert_eq!(normalize_domain(entry).unwrap(), expected, "{entry}");
    }
    for bad in [
        "http://example.com",
        "exa mple.com",
        "a/b",
        "[nope]",
        "",
        "a..b",
    ] {
        assert!(normalize_domain(bad).is_err(), "{bad}");
    }
}

#[test]
fn start_checks_enabled_protocols_and_allowlist() {
    let url = Url::parse("https://api.example.com/x").unwrap();
    assert_eq!(
        Policy::default().check_start(&url).unwrap_err(),
        Policy::DISABLED
    );
    assert!(
        policy(&[]).check_start(&url).is_err(),
        "empty list allows nothing"
    );
    assert!(policy(&["example.com"]).check_start(&url).is_ok());
    assert!(policy(&["other.com"]).check_start(&url).is_err());
    let mut https_off = policy(&["example.com"]);
    https_off.https = false;
    assert!(https_off.check_start(&url).unwrap_err().contains("HTTPS"));
}

#[test]
fn hops_refuse_downgrades_and_foreign_hosts_unless_relaxed() {
    let from = Url::parse("https://example.com/a").unwrap();
    let downgrade = Url::parse("http://example.com/a").unwrap();
    let foreign = Url::parse("https://cdn.other.net/a").unwrap();
    let mut rules = policy(&["example.com"]);
    assert!(
        rules
            .check_hop(&from, &downgrade)
            .unwrap_err()
            .contains("HTTPS to HTTP")
    );
    assert!(
        rules
            .check_hop(&from, &foreign)
            .unwrap_err()
            .contains("leaves")
    );
    rules.https_to_http = true;
    rules.leave_domains = true;
    assert!(rules.check_hop(&from, &downgrade).is_ok());
    assert!(rules.check_hop(&from, &foreign).is_ok());
    rules.http = false;
    assert!(
        rules.check_hop(&from, &downgrade).is_err(),
        "disabled protocol"
    );
}

#[test]
fn content_types_map_to_detectable_names() {
    assert_eq!(
        content_type_name("application/json; charset=utf-8"),
        Some(Path::new("remote.json"))
    );
    assert_eq!(
        content_type_name("application/vnd.api+json"),
        Some(Path::new("remote.json"))
    );
    assert_eq!(
        content_type_name("TEXT/X-PYTHON"),
        Some(Path::new("remote.py"))
    );
    assert_eq!(content_type_name("text/plain"), None);
    assert_eq!(content_type_name("application/octet-stream"), None);
}

#[test]
fn fetches_a_file_through_checked_redirects() {
    let server = Server::http(vec![
        Route::redirect("/start", 301, "/middle"),
        Route::redirect("/middle", 302, "data/file.rs"),
        Route::ok("/data/file.rs", Some("text/plain"), b"fn main() {}\n"),
    ]);
    let (fetched, body) =
        fetch(&server.url("127.0.0.1", "/start"), policy(&["127.0.0.1"])).unwrap();
    assert_eq!(body, "fn main() {}\n");
    assert_eq!(fetched.status, 200);
    assert_eq!(fetched.final_url.file_name(), Some("file.rs"));
    assert_eq!(fetched.content_type.as_deref(), Some("text/plain"));
    assert_eq!(
        fetched
            .hops
            .iter()
            .map(|hop| hop.status)
            .collect::<Vec<_>>(),
        [301, 302]
    );
    assert_eq!(fetched.certificate(), "Not encrypted (HTTP)");
    let status = Status {
        requested: Url::parse(&server.url("127.0.0.1", "/start")).unwrap(),
        fetched: Some(fetched),
    };
    let details = status.details();
    assert!(details.contains("Redirect 1: 301 →"), "{details}");
    assert!(details.contains("Redirect 2: 302 →"), "{details}");
    assert!(details.contains("HTTP status: 200"), "{details}");
    assert_eq!(status.name_hint(), Some(Path::new("file.rs")));
}

#[test]
fn redirect_limits_loops_and_disabled_following_fail() {
    let server = Server::http(vec![
        Route::redirect("/a", 302, "/b"),
        Route::redirect("/b", 302, "/a"),
        Route::redirect("/1", 302, "/2"),
        Route::redirect("/2", 302, "/3"),
        Route::redirect("/3", 302, "/4"),
        Route::ok("/4", None, b"done"),
    ]);
    let allowed = policy(&["127.0.0.1"]);
    let error = fetch(&server.url("127.0.0.1", "/a"), allowed.clone()).unwrap_err();
    assert!(error.contains("redirect loop"), "{error}");
    let mut two = allowed.clone();
    two.max_redirects = 2;
    let error = fetch(&server.url("127.0.0.1", "/1"), two).unwrap_err();
    assert!(error.contains("more than 2 redirects"), "{error}");
    assert!(error.ends_with("/4"), "names the last target: {error}");
    let mut three = allowed.clone();
    three.max_redirects = 3;
    assert_eq!(
        fetch(&server.url("127.0.0.1", "/1"), three).unwrap().1,
        "done"
    );
    let mut off = allowed;
    off.follow_redirects = false;
    let error = fetch(&server.url("127.0.0.1", "/1"), off).unwrap_err();
    assert!(error.contains("Follow redirects is off"), "{error}");
}

#[test]
fn redirect_to_an_unlisted_host_is_refused_by_default() {
    // The target server is reached as localhost, which is not on the list.
    let target = Server::http(vec![Route::ok("/b", None, b"elsewhere")]);
    let location = target.url("localhost", "/b");
    let server2 = Server::http(vec![Route::redirect("/a", 302, &location)]);
    let mut rules = policy(&["127.0.0.1"]);
    let error = fetch(&server2.url("127.0.0.1", "/a"), rules.clone()).unwrap_err();
    assert!(error.contains("leaves Allowed domains"), "{error}");
    rules.leave_domains = true;
    let (fetched, body) = fetch(&server2.url("127.0.0.1", "/a"), rules).unwrap();
    assert_eq!(body, "elsewhere");
    assert_eq!(fetched.hops[0].note, Some("left Allowed domains"));
}

#[test]
fn cancellation_stops_before_the_next_hop() {
    let server = Server::http(vec![Route::ok("/x", None, b"body")]);
    let request = Request {
        url: Url::parse(&server.url("127.0.0.1", "/x")).unwrap(),
        policy: Arc::new(policy(&["127.0.0.1"])),
        env_proxy: false,
        validators: Validators::default(),
    };
    assert_eq!(open(&request, &|| true).err().as_deref(), Some("cancelled"));
}

/// A check sends the previous validators; `304` keeps them, a new `200`
/// returns new ones, and a `304` to a request without validators is an error.
#[test]
fn conditional_requests_send_validators_and_accept_not_modified() {
    let server = test_server::Server::scripted(|seen| {
        if seen.header("if-none-match") == Some("\"v1\"") {
            Route::status(&seen.target, 304)
        } else {
            let mut route = Route::ok(&seen.target, Some("text/plain"), b"v1 body");
            route.headers.extend([
                ("ETag".into(), "\"v1\"".into()),
                (
                    "Last-Modified".into(),
                    "Mon, 14 Dec 2026 10:00:00 GMT".into(),
                ),
            ]);
            route
        }
    });
    let mut request = Request {
        url: Url::parse(&server.url("127.0.0.1", "/f.txt")).unwrap(),
        policy: Arc::new(policy(&["127.0.0.1"])),
        env_proxy: false,
        validators: Validators::default(),
    };
    let Ok(Response::Body(fetched, _)) = open(&request, &|| false) else {
        panic!("first fetch returns the body");
    };
    assert_eq!(fetched.validators.etag.as_deref(), Some("\"v1\""));
    request.validators = fetched.validators.clone();
    let Ok(Response::NotModified(unchanged)) = open(&request, &|| false) else {
        panic!("matching validators return 304");
    };
    assert_eq!(unchanged.validators, fetched.validators);
    let seen = server.requests();
    assert_eq!(seen[0].header("if-none-match"), None);
    assert_eq!(seen[1].header("if-none-match"), Some("\"v1\""));
    assert_eq!(
        seen[1].header("if-modified-since"),
        Some("Mon, 14 Dec 2026 10:00:00 GMT")
    );

    // Through a redirect, only the server that issued them sees them.
    let front = Server::http(vec![Route::redirect(
        "/f.txt",
        302,
        &server.url("127.0.0.1", "/f.txt"),
    )]);
    request.url = Url::parse(&front.url("127.0.0.1", "/f.txt")).unwrap();
    assert!(matches!(
        open(&request, &|| false),
        Ok(Response::NotModified(_))
    ));
    assert_eq!(front.requests()[0].header("if-none-match"), None);
    assert_eq!(server.requests()[2].header("if-none-match"), Some("\"v1\""));

    let plain = Server::http(vec![Route::status("/x", 304)]);
    let error = fetch(&plain.url("127.0.0.1", "/x"), policy(&["127.0.0.1"])).unwrap_err();
    assert!(error.contains("HTTP 304"), "{error}");
}

#[test]
fn non_success_statuses_fail_with_the_status() {
    let server = Server::http(vec![Route::status("/gone", 410)]);
    let error = fetch(&server.url("127.0.0.1", "/gone"), policy(&["127.0.0.1"])).unwrap_err();
    assert!(error.contains("HTTP 410 Gone"), "{error}");
    let error = fetch(&server.url("127.0.0.1", "/missing"), policy(&["127.0.0.1"])).unwrap_err();
    assert!(error.contains("HTTP 404"), "{error}");
}

#[test]
fn https_with_an_untrusted_certificate_fails() {
    let server = Server::https(vec![Route::ok("/x", None, b"secret")]);
    let error = fetch(&server.url("localhost", "/x"), policy(&["localhost"])).unwrap_err();
    assert!(error.contains("certificate"), "{error}");
}

#[test]
fn skipped_hosts_accept_untrusted_certificates_over_tls13_and_tls12() {
    for tls12 in [false, true] {
        let server = Server::https_with(
            vec![Route::ok("/x", None, b"secret")],
            Tls {
                tls12,
                ..Tls::default()
            },
        );
        let url = server.url("localhost", "/x");
        let (fetched, body) = fetch(&url, skipping(&["localhost"], &["localhost"]))
            .unwrap_or_else(|error| panic!("tls12={tls12}: {error}"));
        assert_eq!(body, "secret");
        assert_eq!(fetched.unverified, vec!["localhost".to_owned()]);
        assert!(fetched.certificate().starts_with("Not verified"));
        // A subdomain entry does not cover its parent.
        let error = fetch(&url, skipping(&["localhost"], &["a.localhost"])).unwrap_err();
        assert!(error.contains("certificate"), "{error}");
    }
}

#[test]
fn skip_needs_the_switch_and_a_listed_host() {
    let server = Server::https(vec![Route::ok("/x", None, b"secret")]);
    let url = server.url("localhost", "/x");
    for (name, policy) in [
        ("switch off", {
            let mut policy = skipping(&["localhost"], &["localhost"]);
            policy.skip_verification = false;
            policy
        }),
        ("empty list", skipping(&["localhost"], &[])),
        ("other host", skipping(&["localhost"], &["example.com"])),
        ("suffix only", skipping(&["localhost"], &["calhost"])),
    ] {
        let error = fetch(&url, policy).unwrap_err();
        assert!(error.contains("certificate"), "{name}: {error}");
    }
    // The skip list never grants access by itself.
    let error = fetch(&url, skipping(&["example.com"], &["localhost"])).unwrap_err();
    assert!(error.contains("Allowed domains"), "{error}");
}

#[test]
fn mismatched_handshake_signatures_fail_even_when_skipped() {
    for tls12 in [false, true] {
        let server = Server::https_with(
            vec![Route::ok("/x", None, b"secret")],
            Tls {
                tls12,
                mismatched_key: true,
            },
        );
        let error = fetch(
            &server.url("localhost", "/x"),
            skipping(&["localhost"], &["localhost"]),
        )
        .unwrap_err();
        assert!(error.starts_with("https://localhost"), "{error}");
        assert!(
            error.to_ascii_lowercase().contains("signature"),
            "tls12={tls12}: {error}"
        );
    }
}

#[test]
fn redirects_leaving_the_skip_list_are_verified() {
    let target = Server::https(vec![Route::ok("/x", None, b"secret")]);
    let start = Server::https(vec![Route::redirect(
        "/start",
        302,
        &target.url("127.0.0.1", "/x"),
    )]);
    let url = start.url("localhost", "/start");
    let allowed = ["localhost", "127.0.0.1"];
    // The first host is skipped; the redirect target is not, and fails.
    let error = fetch(&url, skipping(&allowed, &["localhost"])).unwrap_err();
    assert!(error.starts_with("https://127.0.0.1"), "{error}");
    assert!(error.contains("certificate"), "{error}");
    // Listing both reaches the body and reports both hosts.
    let (fetched, body) = fetch(&url, skipping(&allowed, &allowed)).unwrap();
    assert_eq!(body, "secret");
    assert_eq!(fetched.unverified, vec!["localhost", "127.0.0.1"]);
    assert_eq!(
        fetched.hops[0].note,
        Some("certificate not verified"),
        "{:?}",
        fetched.hops
    );
}

#[test]
fn skip_matching_follows_the_allowlist_rules() {
    let policy = skipping(&[], &["example.com", "10.0.0.1"]);
    assert!(policy.skips_certificate("example.com"));
    assert!(policy.skips_certificate("api.example.com"));
    assert!(!policy.skips_certificate("badexample.com"));
    assert!(policy.skips_certificate("10.0.0.1"));
    assert!(!policy.skips_certificate("1.10.0.0.1"));
    let off = Policy {
        skip_verification: false,
        ..policy
    };
    assert!(!off.skips_certificate("example.com"));
}

#[test]
fn certificate_details_name_skipped_hosts() {
    let fetched = |final_url: &str, unverified: &[&str], cached: bool| Fetched {
        final_url: Url::parse(final_url).unwrap(),
        hops: Vec::new(),
        status: 200,
        content_type: None,
        validators: Validators::default(),
        unverified: unverified.iter().map(|host| (*host).to_owned()).collect(),
        cached,
    };
    let details = |fetched: Fetched| {
        Status {
            requested: Url::parse("https://a.test/").unwrap(),
            fetched: Some(fetched),
        }
        .details()
    };
    let verified = fetched("https://b.test/x", &[], false);
    assert!(!verified.certificate_skipped());
    assert_eq!(verified.certificate(), "Verified by the system trust store");
    assert!(!details(verified).contains("not verified"));

    let skipped = fetched("https://b.test/x", &["b.test"], false);
    assert!(skipped.certificate_skipped());
    let text = details(skipped);
    assert!(
        text.contains(
            "Certificate: Not verified (Skip SSL Verification); \
             encrypted, handshake signature checked"
        ),
        "{text}"
    );
    assert!(!text.contains("Certificates not verified"), "{text}");

    // Only an earlier hop skipped: the final host stays verified, and the
    // skipped host is named.
    let earlier = fetched("https://b.test/x", &["a.test"], false);
    assert!(earlier.certificate_skipped());
    let text = details(earlier);
    assert!(
        text.contains("Certificate: Verified by the system trust store"),
        "{text}"
    );
    assert!(text.contains("Certificates not verified: a.test"), "{text}");

    // A skipped host that redirected to plain HTTP is still named.
    let downgraded = fetched("http://b.test/x", &["b.test"], false);
    let text = details(downgraded);
    assert!(text.contains("Certificate: Not encrypted (HTTP)"), "{text}");
    assert!(text.contains("Certificates not verified: b.test"), "{text}");

    let restored = fetched("https://b.test/x", &[], true);
    assert_eq!(
        restored.certificate(),
        "Cached copy (not checked since restart)"
    );
    assert_eq!(
        fetched("http://b.test/x", &[], false).certificate(),
        "Not encrypted (HTTP)"
    );
}

/// An HTTPS proxy whose host is on the skip list is still verified: the
/// list covers the servers files come from, not the route to them.
#[test]
fn https_proxies_are_verified_even_when_listed() {
    // The "proxy" is a TLS server with the untrusted test certificate.
    let proxy = Server::https(Vec::new());
    let target = Server::https(vec![Route::ok("/x", None, b"secret")]);
    let policy = Arc::new(skipping(&["localhost"], &["localhost"]));
    let proxy = ureq::Proxy::new(&format!("https://localhost:{}", proxy.port)).unwrap();
    let agent = agent(&policy, Some(proxy)).unwrap();
    let error = agent
        .get(target.url("localhost", "/x"))
        .call()
        .unwrap_err()
        .to_string();
    assert!(error.contains("certificate"), "{error}");
}

/// The connector decides from ureq's view of the host; it must agree with
/// the `Url` host the policy and the warning use, for case, ports, IPv6
/// literals, and internationalised names.
#[test]
fn connector_and_policy_see_the_same_host() {
    for (text, host) in [
        ("HTTPS://LocalHost:8443/x", "localhost"),
        ("https://[::1]/", "[::1]"),
        ("https://[0:0::1]:9/", "[0:0::1]"),
        ("https://[FE80::1]/", "[fe80::1]"),
        ("https://Bücher.Example/a", "xn--bcher-kva.example"),
        ("https://10.0.0.1:443/", "10.0.0.1"),
    ] {
        let url = Url::parse(text).unwrap();
        assert_eq!(url.host, host, "{text}");
        let uri: ureq::http::Uri = url.to_string().parse().unwrap();
        assert_eq!(
            uri.host().map(str::to_ascii_lowercase).as_deref(),
            Some(host),
            "{text}"
        );
    }
    let policy = skipping(&[], &["[::1]", "localhost"]);
    assert!(policy.skips_certificate("[::1]"));
    assert!(!policy.skips_certificate("[::2]"));
    assert!(
        !policy.skips_certificate("[0:0::1]"),
        "only the written form"
    );
    assert!(policy.skips_certificate("api.localhost"));
}

/// A real IPv6 connection: a listed `[::1]` accepts the untrusted
/// certificate and an unlisted one is verified. Hosts without IPv6 (some
/// containers, some self-hosted CI) cannot run it. GitHub-hosted runners
/// have `::1`, so there (`RUNNER_ENVIRONMENT=github-hosted`) a missing IPv6
/// loopback fails instead of skipping.
#[test]
fn ipv6_literals_skip_only_when_listed() {
    let Some(server) = Server::https_ipv6(vec![Route::ok("/x", None, b"secret")]) else {
        assert!(
            std::env::var_os("RUNNER_ENVIRONMENT").is_none_or(|runner| runner != "github-hosted"),
            "GitHub-hosted runners must run this test, but this one has no IPv6 loopback"
        );
        eprintln!("skipping the connection: this host has no IPv6 loopback");
        return;
    };
    let url = server.url("[::1]", "/x");
    let (fetched, body) = fetch(&url, skipping(&["[::1]"], &["[::1]"])).unwrap();
    assert_eq!(body, "secret");
    assert_eq!(fetched.unverified, ["[::1]"]);
    let error = fetch(&url, skipping(&["[::1]"], &["localhost"])).unwrap_err();
    assert!(error.contains("certificate"), "{error}");
}

/// A hop that both leaves Allowed domains and reaches a skipped host
/// carries both notes.
#[test]
fn hops_note_leaving_the_allowlist_and_a_skipped_certificate() {
    let target = Server::https(vec![Route::ok("/x", None, b"secret")]);
    let start = Server::https(vec![Route::redirect(
        "/start",
        302,
        &target.url("127.0.0.1", "/x"),
    )]);
    let policy = Policy {
        leave_domains: true,
        ..skipping(&["localhost"], &["localhost", "127.0.0.1"])
    };
    let (fetched, body) = fetch(&start.url("localhost", "/start"), policy).unwrap();
    assert_eq!(body, "secret");
    assert_eq!(
        fetched.hops[0].note,
        Some("left Allowed domains; certificate not verified")
    );
    let details = Status {
        requested: Url::parse(&start.url("localhost", "/start")).unwrap(),
        fetched: Some(fetched),
    }
    .details();
    assert!(
        details.contains("(left Allowed domains; certificate not verified)"),
        "{details}"
    );
}

/// A redirect without a `Location`, or with one that is not a usable URL,
/// fails with the status and the reason instead of being followed.
#[test]
fn redirects_without_a_usable_location_fail() {
    let server = Server::http(vec![
        Route::status("/none", 302),
        Route::redirect("/ftp", 301, "ftp://127.0.0.1/file"),
        Route::redirect("/space", 307, "/a b"),
        Route::ok("/", None, b"root"),
    ]);
    let rules = policy(&["127.0.0.1"]);
    let error = fetch(&server.url("127.0.0.1", "/none"), rules.clone()).unwrap_err();
    assert!(
        error.ends_with("/none: redirect 302 without a location"),
        "{error}"
    );
    let error = fetch(&server.url("127.0.0.1", "/ftp"), rules.clone()).unwrap_err();
    assert!(
        error.contains("/ftp: redirect: unsupported scheme"),
        "{error}"
    );
    let error = fetch(&server.url("127.0.0.1", "/space"), rules).unwrap_err();
    assert!(
        error.contains("/space: redirect: redirect location contains spaces"),
        "{error}"
    );
}

/// With HTTPS to HTTP allowed, the hop that drops to HTTP is noted in the
/// tab details. The hop that stays on HTTPS carries no drop note: its only
/// note is the unverified certificate this test server needs.
#[test]
fn an_allowed_drop_from_https_to_http_is_noted() {
    let plain = Server::http(vec![Route::ok("/x", None, b"plain")]);
    let secure = Server::https(vec![
        Route::redirect("/start", 302, &plain.url("127.0.0.1", "/x")),
        Route::redirect("/same", 302, "/start"),
    ]);
    let rules = Policy {
        https_to_http: true,
        ..skipping(&["127.0.0.1"], &["127.0.0.1"])
    };
    let (fetched, body) = fetch(&secure.url("127.0.0.1", "/same"), rules).unwrap();
    assert_eq!(body, "plain");
    let notes: Vec<_> = fetched.hops.iter().map(|hop| hop.note).collect();
    assert_eq!(
        notes,
        [
            Some("certificate not verified"),
            Some("dropped from HTTPS to HTTP")
        ]
    );
}

/// A URL may be exactly the length limit, surrounding whitespace aside,
/// but not one byte longer.
#[test]
fn urls_are_limited_to_8_kib() {
    let prefix = "http://example.com/";
    let at_limit = format!("{prefix}{}", "a".repeat(MAX_URL - prefix.len()));
    assert_eq!(at_limit.len(), MAX_URL);
    assert!(Url::parse(&format!("  {at_limit}\n")).is_ok());
    let error = Url::parse(&format!("{at_limit}a")).unwrap_err();
    assert_eq!(error, "URL is longer than 8192 bytes");
}
