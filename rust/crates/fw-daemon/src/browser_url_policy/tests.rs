use super::*;
use crate::preview_routes::{
    BrowserBinary, PreviewCaptureBackend, PreviewCaptureError, PreviewSessionStore, respond_open,
    respond_screenshot_with_backend, validate_preview_url,
};
use chrono::Utc;
use std::sync::atomic::{AtomicUsize, Ordering};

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
];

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
    // The policy allows the dotted spelling; the older syntax check in the route refuses it.
    let dotted = "http://[::ffff:192.168.1.10]/";
    assert_eq!(check_preview_url(dotted), Ok(()));
    assert_eq!(validate_preview_url(dotted), Err("invalid_preview_url"));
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
