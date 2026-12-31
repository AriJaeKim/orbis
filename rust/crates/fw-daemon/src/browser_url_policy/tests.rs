use super::*;
use super::egress::carries_secret;
use crate::preview_routes::{
    BrowserBinary, PreviewCaptureBackend, PreviewCaptureError, PreviewSessionStore, respond_open,
    respond_screenshot_with_backend, validate_preview_url,
};
use chrono::Utc;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use url::Host;

const METADATA: &[&str] = &[
    "http://169.254.169.254/",
    "http://169.254.169.254/latest/meta-data/iam/security-credentials/",
    "https://169.254.169.254:8443/",
    "http://169.254.170.2/v2/credentials",
    "http://169.254.169.253/",
    "http://100.100.100.200/latest/meta-data/",
    // Decimal, hex, octal, mixed and short IPv4 spellings.
    "http://2852039166/",
    "http://0xa9fea9fe/",
    "http://0251.0376.0251.0376/",
    "http://0xa9.254.0251.254/",
    "http://169.254.43518/",
    "http://168.63.129.16/",
    // IPv6 and IPv4 carried inside IPv6.
    "http://[fd00:ec2::254]/",
    "http://[FD00:0EC2:0:0:0:0:0:0254]/",
    "http://[::ffff:169.254.169.254]/",
    "http://[::ffff:a9fe:a9fe]/",
    "http://[::ffff:0:a9fe:a9fe]/",
    "http://[::a9fe:a9fe]/",
    "http://[64:ff9b::a9fe:a9fe]/",
    "http://[64:ff9b:1::a9fe:a9fe]/",
    "http://[64:ff9b:1:a9fe:a9:fe00::]/",
    "http://[64:ff9b:1:a9:fe:a9fe::]/",
    "http://[64:ff9b:1:0:a9:fea9:fe00:0]/",
    "http://[2002:a9fe:a9fe::1]/",
    "http://[2001:0:a9fe:a9fe::1]/",
    "http://[2001:0:102:304::5601:5601]/",
    "http://metadata.google.internal/computeMetadata/v1/",
    "http://METADATA.google.internal/",
    "http://metadata.google.internal./",
    "http://metadata.goog/",
    "http://instance-data/latest/",
];

/// More metadata hosts. Bare names, because the privacy guard rejects unlisted full URLs.
const METADATA_HOSTS: &[&str] =
    &["[fd20:ce::254]", "metadata.azure.internal", "instance-data.ec2.internal"];

const LINK_LOCAL: &[&str] = &[
    "http://169.254.0.1/",
    "http://169.254.255.255:3000/",
    "http://[::ffff:169.254.1.1]/",
    "http://[fe80::1]/",
    "http://[febf:ffff::1]:8080/",
];

const ALLOWED: &[&str] = &[
    "http://localhost:3000",
    "http://app.localhost:3000/",
    "http://127.0.0.1:8447",
    "http://0.0.0.0:3000/",
    "http://[::1]:5173",
    "http://10.0.0.5/",
    "http://172.16.4.1:8080/",
    "http://192.168.1.10",
    "http://100.64.0.1/",
    "http://100.100.1.1:8444",
    "https://box.tail1234.ts.net/",
    "http://[fd7a:115c:a1e0::1]/",
    "http://[fd00::254]/",
    "http://[::ffff:c0a8:10a]/",
    "https://example.com/",
    "https://1.1.1.1/",
    // Neighbours of the blocked ranges.
    "http://169.253.255.255/",
    "http://169.255.0.1/",
    "http://[fec0::1]/",
    // The blocked text outside the host is not a target.
    "https://example.com/169.254.169.254/metadata.google.internal",
    "https://metadata.google.internal.example.com/",
    // A credential-named parameter alone is not a secret.
    "https://example.com/?token=abc",
    "https://example.com/reset?api_key=demo#password=x",
    "https://news.example/sk-hynix-to-build-new-fab",
];

const INVALID: &[&str] = &[
    "",
    "not a url",
    "/relative",
    "//example.com/",
    "http://",
    "http://[::1/",
    "http://[::1%25eth0]/",
    "http://256.1.1.1/",
    "http://1.2.3.4.5/",
    "http://example.com:99999/",
    "file:///etc/passwd",
    "file://C:/Windows/win.ini",
    "javascript:alert(1)",
    "data:text/html,hi",
    "chrome://settings",
    "about:blank",
    "blob:https://example.com/1",
    "view-source:http://169.254.169.254/",
    "ftp://example.com/file",
    "ws://127.0.0.1/",
];

/// Key-shaped value assembled at run time so the source holds no literal key.
fn synthetic_key() -> String {
    ["sk-", "proj-", "Zx9Qm2Lp7Wv4Rt8Yb3Nc6"].concat()
}

fn secret_urls() -> Vec<String> {
    let key = synthetic_key();
    let encoded = key.replace('-', "%2D");
    vec![
        "https://user:pass@example.com/".into(),
        "https://user@example.com/".into(),
        "http://:pass@127.0.0.1:3000/".into(),
        "http://user:pass@169.254.169.254/".into(),
        format!("https://example.com/?q={key}"),
        format!("https://example.com/?q={encoded}"),
        format!("https://example.com/?q={}", encoded.replace('%', "%25")),
        format!("https://example.com/{key}/x"),
        format!("https://example.com/#{key}"),
        format!("http://localhost:3000/?access={key}"),
    ]
}

#[test]
fn preview_policy_blocks_metadata_in_every_spelling() {
    for url in METADATA {
        assert_eq!(check_preview_url(url), Err(UrlBlock::Metadata), "{url}");
    }
}

#[test]
fn preview_and_public_policies_block_every_metadata_host() {
    for host in METADATA_HOSTS {
        let url = format!("http://{host}/metadata/instance");
        assert_eq!(check_preview_url(&url), Err(UrlBlock::Metadata), "{url}");
        assert_eq!(parse_public_url(&url), Err(UrlBlock::Metadata), "{url}");
    }
}

#[test]
fn preview_policy_blocks_link_local() {
    for url in LINK_LOCAL {
        assert_eq!(check_preview_url(url), Err(UrlBlock::LinkLocal), "{url}");
    }
}

#[test]
fn preview_policy_allows_local_lan_tailscale_and_public() {
    for url in ALLOWED {
        assert_eq!(check_preview_url(url), Ok(()), "{url}");
        assert!(validate_preview_url(url).is_ok(), "{url}");
    }
    // Unified WHATWG parsing eliminates the old manual-vs-WHATWG differential: both accept
    // and canonicalize the dotted IPv4-mapped IPv6 spelling for local previews.
    let dotted = "http://[::ffff:192.168.1.10]/";
    assert_eq!(check_preview_url(dotted), Ok(()));
    assert_eq!(
        validate_preview_url(dotted).as_deref(),
        Ok("http://[::ffff:c0a8:10a]/")
    );
}

#[test]
fn public_policy_blocks_loopback_private_cgnat_link_local_metadata_and_embedded_v6() {
    for url in METADATA {
        assert_eq!(parse_public_url(url), Err(UrlBlock::Metadata), "{url}");
    }
    for url in LINK_LOCAL {
        assert_eq!(parse_public_url(url), Err(UrlBlock::LinkLocal), "{url}");
    }
    for host in [
        "localhost:3000",
        "app.localhost:3000",
        "127.0.0.1:8447",
        "127.255.255.254",
        "2130706433",
        "0x7f000001",
        "0.0.0.0:3000",
        "[::1]:5173",
        "[::]",
        "10.0.0.5",
        "172.16.4.1:8080",
        "192.168.1.10",
        "100.64.0.1",
        "100.127.255.254",
        "198.18.0.1",
        "240.0.0.1",
        "[fd7a:115c:a1e0::1]",
        "[fc00::1]",
        "[fec0::1]",
        "[::ffff:127.0.0.1]",
        "[::ffff:10.0.0.1]",
        "[::ffff:192.168.1.10]",
        "[::ffff:100.64.0.1]",
        "[64:ff9b::127.0.0.1]",
        "[2002:7f00:0001::1]",
        "intranet",
        "printer.local",
        "service.internal",
        "router.lan",
        "nas.home.arpa",
    ] {
        let url = format!("http://{host}/");
        assert_eq!(
            parse_public_url(&url),
            Err(UrlBlock::PrivateAddress),
            "{url}"
        );
    }
    for url in [
        "https://example.com/",
        "https://x.com/user/status/123",
        "https://github.com/AriJaeKim/orbis",
        "https://1.1.1.1/",
        "https://[2606:4700:4700::1111]/",
    ] {
        assert!(parse_public_url(url).is_ok(), "{url}");
    }
    // Post-DNS IP checks match URL checks.
    assert_eq!(
        check_public_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))),
        Err(UrlBlock::PrivateAddress)
    );
    assert_eq!(
        check_public_ip(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))),
        Err(UrlBlock::PrivateAddress)
    );
    assert_eq!(
        check_public_ip(IpAddr::V4(Ipv4Addr::new(100, 100, 1, 1))),
        Err(UrlBlock::PrivateAddress)
    );
    assert_eq!(
        check_public_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))),
        Err(UrlBlock::Metadata)
    );
    assert_eq!(
        check_public_ip(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))),
        Err(UrlBlock::LinkLocal)
    );
    assert_eq!(
        check_public_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))),
        Ok(())
    );
}

#[test]
fn public_policy_ipv6_global_unicast_allowlist_and_domain_dot_syntax() {
    let http_host = |h: &str| format!("http://{h}/");
    // Blocked special-purpose IPv6 ranges and IPv4 192.88.99.0/24.
    for host in [
        "192.88.99.1",
        "192.88.99.254",
        "[64:ff9b:1::1.1.1.1]",
        "[64:ff9b:1::93.184.216.34]",
        "[64:ff9b::127.0.0.1]",
        "[64:ff9b::10.0.0.1]",
        "[100::1]",
        "[5f00::1]",
        "[2001:db8::1]",
        "[2001:2::1]",
        "[2001:10::1]",
        "[2001:1f::1]",
        "[2001:20::1]",
        "[2001:2f::1]",
        "[3fff::1]",
        "[3fff:0fff::1]",
        "[2001:0:4136:e378:8000:63bf:3fff:fdd2]",
        "[2002:0101:0101::1]",
        "[4000::1]",
        "[::ffff:1.1.1.1]",
    ] {
        let blocked = http_host(host);
        assert_eq!(
            parse_public_url(&blocked),
            Err(UrlBlock::PrivateAddress),
            "{blocked}"
        );
    }

    // Allowed Global Unicast 2000::/3 outside special ranges, well-known NAT64 with public v4,
    // and single trailing FQDN dot.
    for allowed in [
        "https://[2606:4700:4700::1111]/",
        "https://[2001:4860:4860::8888]/",
        "https://[2001:30::1]/",
        "https://[2001:3::1]/",
        "https://[3fff:1000::1]/",
        "https://[64:ff9b::93.184.216.34]/",
        "https://example.com./",
        "http://cdn.example.com/it's.js",
        "https://example.com/search?q=it's",
    ] {
        assert!(parse_public_url(allowed).is_ok(), "{allowed}");
    }
    assert_eq!(
        parse_public_url("http://it's.example.com/"),
        Err(UrlBlock::Unparseable)
    );

    // Multiple trailing dots fail syntax validation instead of being silently stripped.
    for host in [
        "example.com..",
        "metadata.google.internal..",
        "localhost..",
        ".",
    ] {
        let bad_dots = http_host(host);
        assert_eq!(
            parse_public_url(&bad_dots),
            Err(UrlBlock::Unparseable),
            "{bad_dots}"
        );
        assert_eq!(
            check_preview_url(&bad_dots),
            Err(UrlBlock::Unparseable),
            "{bad_dots}"
        );
    }

    // Expired deadline fails closed with Timeout before hanging on DNS.
    let parsed = parse_public_url("https://example.com/").unwrap();
    let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
    assert_eq!(
        resolve_public_addrs_with_deadline(&parsed, expired),
        Err(UrlResolveError::Timeout)
    );
}

#[test]
fn preview_policy_blocks_credentials() {
    for url in secret_urls() {
        assert_eq!(check_preview_url(&url), Err(UrlBlock::SecretInUrl), "{url}");
    }
}

#[test]
fn preview_policy_fails_closed_on_bad_schemes_and_malformed_urls() {
    for url in INVALID {
        assert_eq!(check_preview_url(url), Err(UrlBlock::Unparseable), "{url}");
        assert_eq!(validate_preview_url(url), Err("invalid_preview_url"), "{url}");
    }
}

#[derive(Default)]
struct CountingBackend(AtomicUsize);

impl PreviewCaptureBackend for CountingBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        None
    }

    fn capture_png(&self, _: &str, _: u32, _: u32) -> Result<Vec<u8>, PreviewCaptureError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(b"\x89PNG\r\n\x1a\nshot".to_vec())
    }
}

#[test]
fn preview_handlers_share_codes_and_never_reach_the_browser() {
    let backend = CountingBackend::default();
    let store = PreviewSessionStore::new();
    let now = Utc::now();
    let dir = crate::storage::tests::temp_root("preview-url-policy");
    store.open("http://127.0.0.1:3000/".into(), None, None, now);
    let before = store.snapshot();

    let cases = METADATA
        .iter()
        .map(|u| ((*u).to_owned(), UrlBlock::Metadata))
        .chain(LINK_LOCAL.iter().map(|u| ((*u).to_owned(), UrlBlock::LinkLocal)))
        .chain(INVALID.iter().map(|u| ((*u).to_owned(), UrlBlock::Unparseable)))
        .chain(secret_urls().into_iter().map(|u| (u, UrlBlock::SecretInUrl)));
    for (url, block) in cases {
        let body = serde_json::to_vec(&serde_json::json!({ "url": url })).unwrap();
        let expected = serde_json::json!({
            "schema_version": crate::http::SCHEMA_VERSION,
            "error": { "code": block.code() },
        });
        for response in [
            respond_open(None, &body, &store, now),
            respond_screenshot_with_backend(None, &body, &store, &dir, &backend, now),
        ] {
            assert_eq!(response.status, 400, "{url}");
            // Exact body: the refused URL and any key in it are not echoed.
            let actual: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(actual, expected, "{url}");
        }
    }
    assert_eq!(store.snapshot(), before);
    assert_eq!(backend.0.load(Ordering::SeqCst), 0);

    // The same backend is reached for an allowed URL.
    let ok = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
    assert_eq!(ok.status, 200);
    assert_eq!(backend.0.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_screenshot_rechecks_the_stored_session_url() {
    let backend = CountingBackend::default();
    let store = PreviewSessionStore::new();
    let now = Utc::now();
    let dir = crate::storage::tests::temp_root("preview-stored-url");
    store.open("http://169.254.169.254/".into(), None, None, now);
    let response = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
    assert_eq!(response.status, 400);
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["error"]["code"], "preview_url_metadata_blocked");
    assert_eq!(backend.0.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hosts every configured-endpoint check must refuse, in spellings each parser accepts.
const REFUSED_ENDPOINT_HOSTS: &[&str] = &[
    "169.254.169.254",
    "169.254.170.2",
    "100.100.100.200",
    "168.63.129.16",
    "2852039166",
    "0xa9fea9fe",
    "0.0.0.0",
    "255.255.255.255",
    "224.0.0.1",
    "metadata.google.internal",
    "METADATA.goog",
    "metadata.azure.internal",
    "instance-data",
    "instance-data.ec2.internal",
    "[fd00:ec2::254]",
    "[fd20:ce::254]",
    "[fe80::1]",
    "[ff02::1]",
    "[::]",
    "[::ffff:169.254.169.254]",
    "[::ffff:0:a9fe:a9fe]",
    "[::a9fe:a9fe]",
    "[64:ff9b::a9fe:a9fe]",
    "[64:ff9b:1::a9fe:a9fe]",
    "[2002:a9fe:a9fe::1]",
    "[2001:0:a9fe:a9fe::1]",
    // Empty labels, which a check that strips one trailing dot would let through.
    "metadata.google.internal..",
    "localhost..",
    "...",
    ".",
    "api..example.com",
    ".example.com",
];

const ALLOWED_ENDPOINT_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "[::1]",
    "192.168.1.10",
    "100.64.0.1",
    "[fd7a:115c:a1e0::1]",
    "[64:ff9b:1::c0a8:105]",
    "api.example.com",
    "box.tail1234.ts.net",
];

#[test]
fn every_configured_endpoint_check_applies_the_shared_policy() {
    use crate::provider_ingest::{CustomProviderKind, validate_provider_base_url};
    type Check = fn(&str) -> bool;
    let checks: [(&str, Check); 3] = [
        ("rag", crate::modular_choices::validate_external_rag_url),
        ("mcp", crate::mcp_manager::valid_url),
        ("provider", |url| {
            validate_provider_base_url(CustomProviderKind::OpenaiCompatible, url).is_ok()
        }),
    ];
    for (caller, allowed) in checks {
        for host in REFUSED_ENDPOINT_HOSTS {
            assert!(!allowed(&format!("https://{host}/v1")), "{caller}: {host}");
            assert!(!allowed(&format!("https://{host}:8443/v1")), "{caller}: {host}");
        }
        for host in ALLOWED_ENDPOINT_HOSTS {
            assert!(allowed(&format!("https://{host}:8443/v1")), "{caller}: {host}");
        }
        for port in ["00443", "0443", "0", "65536", ""] {
            assert!(!allowed(&format!("https://api.example.com:{port}/v1")), "{caller}: {port}");
        }
    }
}

#[test]
fn every_policy_refuses_a_name_with_an_empty_label() {
    let deadline = Instant::now() + DEFAULT_DNS_TIMEOUT;
    for policy in [EgressPolicy::Public, EgressPolicy::Preview, EgressPolicy::Endpoint] {
        for name in
            ["metadata.google.internal..", "localhost..", "...", ".", "", "a..example.com", ".example.com"]
        {
            let host = Host::Domain(name);
            assert_eq!(policy.check_host(&host), Err(UrlBlock::Unparseable), "{policy:?}: {name}");
            assert_eq!(policy.check_host_text(name), Err(UrlBlock::Unparseable), "{policy:?}: {name}");
            let resolved = policy.resolve(&host, 443, deadline);
            assert_eq!(resolved, Err(UrlResolveError::Blocked(UrlBlock::Unparseable)), "{policy:?}: {name}");
        }
        assert_eq!(policy.check_host_text("example.com."), Ok(()), "{policy:?}");
        assert_eq!(policy.check_host_text("metadata.google.internal."), Err(UrlBlock::Metadata));
    }
    for host in ["localhost..", "metadata.google.internal..", "..."] {
        let url = format!("http://{host}/");
        assert_eq!(check_preview_url(&url), Err(UrlBlock::Unparseable), "{url}");
        assert_eq!(parse_public_url(&url), Err(UrlBlock::Unparseable), "{url}");
    }
}

#[test]
fn one_refused_dns_answer_refuses_the_name() {
    let at = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 443);
    let public = at("93.184.216.34");
    let v6 = at("2606:4700:4700::1111");
    for policy in [EgressPolicy::Public, EgressPolicy::Preview, EgressPolicy::Endpoint] {
        for bad in ["169.254.169.254", "::ffff:169.254.169.254", "fd20:ce::254", "fe80::1"] {
            let answer = policy.check_resolved("rebind.example.com", vec![public, at(bad)]);
            assert!(matches!(answer, Err(UrlResolveError::Blocked(_))), "{policy:?}: {bad}");
        }
        assert_eq!(policy.check_resolved("example.com", vec![v6, public]), Ok(vec![public, v6]));
        assert_eq!(policy.check_resolved("example.com", vec![]), Err(UrlResolveError::DnsFailed));
        assert_eq!(
            policy.check_resolved("localhost", vec![public]),
            Err(UrlResolveError::Blocked(UrlBlock::PrivateAddress))
        );
    }
    let lan = vec![at("192.168.1.10")];
    assert!(EgressPolicy::Public.check_resolved("nas.example.com", lan.clone()).is_err());
    assert!(EgressPolicy::Preview.check_resolved("nas.example.com", lan).is_ok());
}

#[test]
fn held_credentials_are_found_raw_and_encoded() {
    // Not key-shaped, so only the comparison with held values can catch it.
    let held = vec!["correct/horse+battery".to_owned()];
    let once = "correct%2Fhorse%2Bbattery";
    for value in [held[0].as_str(), once, &once.replace('%', "%25"), "%63orrect/horse%2bbattery"] {
        let url = format!("https://example.com/?q={value}");
        assert!(carries_secret(&url, &held), "{url}");
        assert!(!carries_secret(&url, &[]), "{url}");
    }
    assert!(!carries_secret("https://example.com/?q=100%&r=%zz", &held));
}

#[test]
fn a_url_carrying_one_of_our_own_credentials_is_refused() {
    const INNER: &str = "FW_TEST_HELD_SECRET_INNER";
    const VALUE: &str = "plain-words-not-key-shaped";
    if std::env::var_os(INNER).is_none() {
        // Run this test again in a process that really holds the credential.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "browser_url_policy::tests::a_url_carrying_one_of_our_own_credentials_is_refused"])
            .env("FW_TEST_HELD_SECRET_INNER", "1")
            .env("FW_LOCAL_API_TOKEN", VALUE)
            .status();
        assert!(status.unwrap().success());
        return;
    }
    let url = format!("https://example.com/?q={VALUE}");
    assert_eq!(parse_public_url(&url), Err(UrlBlock::SecretInUrl));
    assert_eq!(check_preview_url(&url), Err(UrlBlock::SecretInUrl));
}

#[test]
fn screenshot_browser_is_pinned_and_cannot_be_redirected_to_metadata() {
    use crate::preview_routes::pinned_resolver_rules;
    let rules = pinned_resolver_rules("http://localhost:3000/").unwrap();
    for host in ["169.254.*", "168.63.129.16", "metadata.google.internal", "fd00:ec2::254"] {
        assert!(rules.contains(&format!("MAP {host} ~NOTFOUND")), "{host}: {rules}");
    }
    // Chromium ignores bracketed patterns, and must keep trying both loopback families.
    assert!(!rules.contains('[') && !rules.contains("MAP localhost"));
    assert_eq!(
        pinned_resolver_rules("http://169.254.169.254/"),
        Err(PreviewCaptureError::Blocked(UrlBlock::Metadata))
    );
}
