mod drain;
mod feed_body;
mod outbox;

use super::fetch::{is_public_ip, split_status_for_test};
use super::*;
use crate::storage::tests::TempDir;
use std::{collections::HashMap, fs, net::IpAddr};
use url::Url;

const ATOM: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>dextune</title>
  <entry><id>tag:github.com,2008:PushEvent/2</id><title>pushed &amp; tagged</title>
    <link type="text/html" rel="alternate" href="https://github.com/dextune/a/compare/2"/></entry>
  <entry><id>tag:github.com,2008:PushEvent/1</id><title><![CDATA[first <b>one</b>]]></title>
    <link href="https://github.com/dextune/a/compare/1"/></entry>
</feed>"#;

const RSS: &str = r#"<rss version="2.0"><channel><title>x</title>
  <item><guid>a2</guid><title>post two</title><link>https://x.com/dextune/status/1002</link></item>
  <item><guid>a1</guid><title>post one</title><link>https://x.com/dextune/status/1001</link></item>
</channel></rss>"#;

const STARRED: &str = r#"[{"full_name":"o/r","name":"r","description":"d","html_url":"https://github.com/o/r"}]"#;

#[derive(Default)]
struct FakeFetch {
    bodies: Mutex<HashMap<String, Result<Vec<u8>, String>>>,
    calls: Mutex<Vec<(String, Option<String>)>>,
}

impl FakeFetch {
    fn set(&self, url: &str, body: Result<&str, &str>) {
        self.bodies.lock().unwrap().insert(
            url.to_owned(),
            body.map(|b| b.as_bytes().to_vec()).map_err(str::to_owned),
        );
    }
}

impl Fetch for FakeFetch {
    fn get(&self, url: &Url, _accept: &str, bearer: Option<&str>) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((url.to_string(), bearer.map(str::to_owned)));
        self.bodies
            .lock()
            .unwrap()
            .get(url.as_str())
            .cloned()
            .unwrap_or_else(|| Err("http_404".into()))
    }
}

fn no_env(_: &str) -> Option<String> {
    None
}

fn token_env(name: &str) -> Option<String> {
    (name == "X_API_BEARER_TOKEN").then(|| "secret-token-value".to_owned())
}

fn head<'a>(method: &'a str, body: &'a [u8]) -> Head<'a> {
    Head {
        tls_group: "unknown",
        secure_cookie: false,
        host: None,
        origin: None,
        method,
        path: PATH,
        query: None,
        range: None, if_range: None, if_match: None,
        if_none_match: None,
        if_modified_since: None,
        authorization: None,
        cookie: None,
        accept: None,
        accept_encoding: None,
        last_event_id: None,
        fw_run_id: None,
        content_type: None,
        content_length: None,
        body_start: 0,
        body,
    }
}

fn body(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).expect("json body")
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-18T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn setup(config: Value) -> (TempDir, PathBuf) {
    let tmp = TempDir::new("fw-x-watch");
    let fw = tmp.path().join(".fleet-watch");
    fs::create_dir_all(&fw).unwrap();
    fs::write(fw.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
    (tmp, fw)
}

fn live_like() -> Value {
    json!({
        "schema_version": 1,
        "interval_seconds": 3600,
        "orbis_thread_id": "link-investigation-triage",
        "routing": {"keep": "me"},
        "accounts": [{
            "handle": "dextune",
            "enabled": true,
            "interval_seconds": 3600,
            "source_options": {
                "rss_atom_url": null,
                "x_api_v2_enabled": false,
                "x_api_v2_user_id": null,
                "x_api_v2_secret_ref": "env:X_API_BEARER_TOKEN",
                "github_login": "dextune",
                "github_atom_url": "https://github.com/dextune.atom",
                "github_starred_url": null
            },
            "single_tweet_lookup": {"provider": "unused"},
            "seen_status_ids": ["1001"]
        }]
    })
}

fn saved(fw: &Path) -> Value {
    serde_json::from_slice(&fs::read(fw.join(CONFIG_FILE)).unwrap()).unwrap()
}

fn tick(fw: &Path, fetch: &FakeFetch, at: DateTime<Utc>) -> (TickReport, Vec<(String, Value)>) {
    let mut out = Vec::new();
    let mut deliver = |batch: &PendingWakes| {
        out.extend(batch.items.iter().map(|d| (batch.thread_id.clone(), d.payload())));
        true
    };
    let report = run_tick(fw, fetch, &no_env, &mut deliver, at);
    (report, out)
}

#[test]
fn parses_atom_and_rss_with_entities_and_cdata() {
    let atom = feed::parse_feed(ATOM.as_bytes()).unwrap();
    assert_eq!(atom.len(), 2);
    assert_eq!(atom[0].title, "pushed & tagged");
    assert_eq!(atom[0].link.as_deref(), Some("https://github.com/dextune/a/compare/2"));
    assert_eq!(atom[1].title, "first <b>one</b>");
    let rss = feed::parse_feed(RSS.as_bytes()).unwrap();
    assert_eq!(rss[1].id, "a1");
    assert_eq!(feed::status_id(&rss[1]).as_deref(), Some("1001"));
    assert!(feed::parse_feed(b"<html><body>login</body></html>").is_none());
    assert!(feed::parse_feed(b"<feed><entry>").is_none() || feed::parse_feed(b"<feed><entry>").unwrap().is_empty());
}

#[test]
fn parses_starred_and_x_api() {
    let starred = feed::parse_github_starred(STARRED.as_bytes()).unwrap();
    assert_eq!(starred[0].id, "starred:o/r");
    let timeline = br#"{"data":[{"id":"1003","text":"hi"}],"meta":{"result_count":1}}"#;
    let posts = feed::parse_x_timeline(timeline, "dextune").unwrap();
    assert_eq!(posts[0].link.as_deref(), Some("https://x.com/dextune/status/1003"));
    assert_eq!(feed::parse_x_timeline(br#"{"meta":{"result_count":0}}"#, "d"), Some(vec![]));
    assert!(feed::parse_x_timeline(b"not json", "d").is_none());
}

#[test]
fn rejects_unsafe_urls() {
    for (raw, code) in [
        ("ftp://example.com/feed", "unsupported_url_scheme"),
        ("file:///etc/passwd", "unsupported_url_scheme"),
        ("javascript:alert(1)", "unsupported_url_scheme"),
        ("https://user:pw@example.com/", "url_credentials_forbidden"),
        ("https://example.com:8443/", "url_port_forbidden"),
        (concat!("http://local", "host/feed"), "private_url_forbidden"),
        (concat!("http://127.0.", "0.1/feed"), "private_url_forbidden"),
        (concat!("http://10.0.", "0.5/feed"), "private_url_forbidden"),
        (concat!("http://169.254.", "169.254/latest"), "private_url_forbidden"),
        (concat!("http://[::", "1]/feed"), "private_url_forbidden"),
        (concat!("http://[fd00:", ":1]/feed"), "private_url_forbidden"),
        (concat!("http://printer.", "local/feed"), "private_url_forbidden"),
        (concat!("http://intra", "net/feed"), "private_url_forbidden"),
        ("not a url", "invalid_url"),
    ] {
        assert_eq!(validate_url(raw).err(), Some(code), "{raw}");
    }
    assert!(validate_url("https://github.com/dextune.atom").is_ok());
    assert!(!is_public_ip("100.64.0.1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("::ffff:192.168.0.1".parse::<IpAddr>().unwrap()));
    assert!(is_public_ip("140.82.112.3".parse::<IpAddr>().unwrap()));
}

#[test]
fn splits_curl_status_trailer() {
    assert_eq!(split_status_for_test(b"body\n200").unwrap(), (200, b"body".to_vec()));
    assert!(split_status_for_test(b"no trailer").is_err());
}

#[test]
fn get_reports_awaiting_feed_without_leaking_tokens() {
    let (_tmp, fw) = setup(live_like());
    let resp = respond_with(&head("GET", b""), Some(&fw), &no_env);
    assert_eq!(resp.status, 200);
    let v = body(&resp);
    assert_eq!(v["status"], STATUS_AWAITING);
    assert_eq!(v["target_thread_id"], "link-investigation-triage");
    let account = &v["accounts"][0];
    assert_eq!(account["x_status"], STATUS_AWAITING);
    assert_eq!(account["last_checked_at"], Value::Null);
    assert_eq!(account["next_check_at"], Value::Null);
    assert_eq!(account["seen_status_count"], 1);
    assert_eq!(account["seen_feed_count"], Value::Null, "unknown is null, not 0");
    assert_eq!(account["sources"]["x_api_v2_token_present"], Value::Null);

    let mut config = live_like();
    config["accounts"][0]["source_options"]["x_api_v2_enabled"] = json!(true);
    config["accounts"][0]["source_options"]["x_api_v2_user_id"] = json!("42");
    let (_tmp2, fw2) = setup(config);
    let text = String::from_utf8(respond_with(&head("GET", b""), Some(&fw2), &token_env).body).unwrap();
    assert!(!text.contains("secret-token-value"));
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["status"], STATUS_ACTIVE);
    assert_eq!(v["accounts"][0]["sources"]["x_api_v2_token_present"], true);
    let v = body(&respond_with(&head("GET", b""), Some(&fw2), &no_env));
    assert_eq!(v["accounts"][0]["x_status"], "x_api_v2_token_missing");
}

#[test]
fn get_without_config_is_unconfigured_and_creates_nothing() {
    let tmp = TempDir::new("fw-x-watch-empty");
    let fw = tmp.path().join(".fleet-watch");
    fs::create_dir_all(&fw).unwrap();
    let v = body(&respond_with(&head("GET", b""), Some(&fw), &no_env));
    assert_eq!(v["status"], "unconfigured");
    let (report, out) = tick(&fw, &FakeFetch::default(), now());
    assert_eq!(report, TickReport::default());
    assert!(out.is_empty());
    assert!(!fw.join(CONFIG_FILE).exists());
}

#[test]
fn patch_validates_and_persists_atomically_keeping_unknown_fields() {
    let (_tmp, fw) = setup(live_like());
    for (patch, code) in [
        (concat!(r#"{"rss_atom_url":"http://10.1."#, r#"1.1/x"}"#), "private_url_forbidden"),
        (r#"{"github_atom_url":"ftp://github.com/x"}"#, "unsupported_url_scheme"),
        (r#"{"interval_seconds":60}"#, "invalid_interval_seconds"),
        (r#"{"handle":"bad handle!"}"#, "invalid_handle"),
        (r#"{"token":"x"}"#, "invalid_json"),
    ] {
        let resp = respond_with(&head("PATCH", patch.as_bytes()), Some(&fw), &no_env);
        assert_eq!(resp.status, 400, "{patch}");
        assert_eq!(body(&resp)["error"]["code"], code, "{patch}");
    }
    let before = saved(&fw);
    assert_eq!(before, live_like(), "rejected patches never write");

    let patch = br#"{"rss_atom_url":"https://feeds.example.com/dextune.xml","interval_seconds":7200,"enabled":true}"#;
    let resp = respond_with(&head("PATCH", patch), Some(&fw), &no_env);
    assert_eq!(resp.status, 200);
    assert_eq!(body(&resp)["accounts"][0]["x_status"], STATUS_ACTIVE);
    let after = saved(&fw);
    assert_eq!(after["routing"], json!({"keep": "me"}));
    assert_eq!(after["accounts"][0]["single_tweet_lookup"], json!({"provider": "unused"}));
    assert_eq!(after["accounts"][0]["source_options"]["github_login"], "dextune");
    assert_eq!(after["accounts"][0]["source_options"]["x_api_v2_secret_ref"], "env:X_API_BEARER_TOKEN");
    assert_eq!(after["accounts"][0]["interval_seconds"], 7200);
    assert!(!fw.join(format!("{CONFIG_FILE}.tmp")).exists());

    let clear = respond_with(&head("PATCH", br#"{"rss_atom_url":null}"#), Some(&fw), &no_env);
    assert_eq!(body(&clear)["accounts"][0]["x_status"], STATUS_AWAITING);

    let created = respond_with(&head("PATCH", br#"{"handle":"@other_one","enabled":false}"#), Some(&fw), &no_env);
    assert_eq!(body(&created)["accounts"][1]["handle"], "other_one");
    let ambiguous = respond_with(&head("PATCH", br#"{"enabled":true}"#), Some(&fw), &no_env);
    assert_eq!(body(&ambiguous)["error"]["code"], "handle_required");
}

#[test]
fn patch_returns_conflict_while_locked() {
    let (_tmp, fw) = setup(live_like());
    let _held = lock(&fw.join(LOCK_FILE)).unwrap().unwrap();
    let resp = respond_with(&head("PATCH", br#"{"enabled":false}"#), Some(&fw), &no_env);
    assert_eq!(resp.status, 409);
}

#[test]
fn tick_baselines_then_dispatches_only_new_items_once() {
    let mut config = live_like();
    config["accounts"][0]["source_options"]["rss_atom_url"] = json!("https://feeds.example.com/d.xml");
    let (_tmp, fw) = setup(config);
    let fetch = FakeFetch::default();
    fetch.set("https://github.com/dextune.atom", Ok(ATOM));
    fetch.set("https://feeds.example.com/d.xml", Ok(RSS));

    // First poll seeds silently: no history replay.
    let (report, out) = tick(&fw, &fetch, now());
    assert_eq!(report.fetched, 2);
    assert!(out.is_empty());
    let s = saved(&fw);
    let account = &s["accounts"][0];
    assert_eq!(account["seen_status_ids"], json!(["1001", "1002"]));
    assert_eq!(account["seen_feed_ids"].as_array().unwrap().len(), 2);
    assert_eq!(account["last_result"]["github_atom"]["ok"], true);
    assert_eq!(account["last_checked_at"], now().to_rfc3339());

    // Not due again inside the interval.
    let (report, _) = tick(&fw, &fetch, now() + chrono::Duration::minutes(30));
    assert_eq!(report.fetched, 0);

    let newer = RSS.replace(
        "<item><guid>a2</guid>",
        "<item><guid>a3</guid><title>post three</title><link>https://x.com/dextune/status/1003</link></item><item><guid>a2</guid>",
    );
    fetch.set("https://feeds.example.com/d.xml", Ok(&newer));
    let later = now() + chrono::Duration::hours(1);
    let (report, out) = tick(&fw, &fetch, later);
    assert_eq!(report.delivered, 1);
    assert_eq!(out[0].0, "link-investigation-triage");
    assert_eq!(out[0].1["url"], "https://x.com/dextune/status/1003");
    assert_eq!(out[0].1["source_kind"], "x_post");

    let (_, out) = tick(&fw, &fetch, later + chrono::Duration::hours(1));
    assert!(out.is_empty(), "seen IDs never dispatch twice");
}

#[test]
fn awaiting_feed_never_fetches_x_and_github_still_polls() {
    let (_tmp, fw) = setup(live_like());
    let fetch = FakeFetch::default();
    fetch.set("https://github.com/dextune.atom", Ok(ATOM));
    let (report, _) = tick(&fw, &fetch, now());
    assert_eq!(report.fetched, 1);
    let calls = fetch.calls.lock().unwrap();
    assert!(calls.iter().all(|(url, _)| !url.contains("x.com")));
    assert_eq!(saved(&fw)["accounts"][0]["last_result"].get("x_post"), None);
}

#[test]
fn tick_records_errors_and_retries_failed_deliveries() {
    let mut config = live_like();
    config["accounts"][0]["source_options"]["github_starred_url"] =
        json!("https://api.github.com/users/dextune/starred");
    let (_tmp, fw) = setup(config);
    let fetch = FakeFetch::default();
    fetch.set("https://github.com/dextune.atom", Err("http_503"));
    fetch.set("https://api.github.com/users/dextune/starred", Ok("[]"));
    tick(&fw, &fetch, now());
    let s = saved(&fw);
    assert_eq!(s["accounts"][0]["last_result"]["github_atom"]["error"], "http_503");
    assert_eq!(s["accounts"][0]["last_result"]["github_atom"]["new_count"], Value::Null);

    fetch.set("https://api.github.com/users/dextune/starred", Ok(STARRED));
    let mut deliver = |_: &PendingWakes| false;
    let at = now() + chrono::Duration::hours(1);
    let report = run_tick(&fw, &fetch, &no_env, &mut deliver, at);
    assert_eq!(report.failed, 1);
    let feed_ids = saved(&fw)["accounts"][0]["seen_feed_ids"].clone();
    assert!(!feed_ids.as_array().unwrap().contains(&json!("github_starred:starred:o/r")));
    let (_, out) = tick(&fw, &fetch, at + chrono::Duration::hours(1));
    assert_eq!(out.len(), 1, "a failed delivery retries next tick");
}

#[test]
fn x_api_uses_env_bearer_and_never_persists_it() {
    let mut config = live_like();
    config["accounts"][0]["source_options"]["x_api_v2_enabled"] = json!(true);
    config["accounts"][0]["source_options"]["x_api_v2_user_id"] = json!("42");
    config["accounts"][0]["source_options"]["github_atom_url"] = json!(null);
    let (_tmp, fw) = setup(config);
    let fetch = FakeFetch::default();
    fetch.set(
        "https://api.x.com/2/users/42/tweets?max_results=20",
        Ok(r#"{"data":[{"id":"1001","text":"old"}]}"#),
    );
    let mut deliver = |_: &PendingWakes| true;
    run_tick(&fw, &fetch, &token_env, &mut deliver, now());
    let calls = fetch.calls.lock().unwrap();
    assert_eq!(calls[0].1.as_deref(), Some("secret-token-value"));
    let text = fs::read_to_string(fw.join(CONFIG_FILE)).unwrap();
    assert!(!text.contains("secret-token-value"));
}

#[test]
fn seen_lists_stay_bounded() {
    let mut list: Vec<String> = (0..MAX_SEEN_IDS).map(|i| i.to_string()).collect();
    push_bounded(&mut list, "new".into());
    assert_eq!(list.len(), MAX_SEEN_IDS);
    assert_eq!(list[0], "1");
    assert_eq!(list.last().unwrap(), "new");
}

#[test]
fn spawn_tick_if_due_skips_thread_when_unconfigured() {
    let tmp = TempDir::new("fw-x-watch-unconfigured-spawn");
    let fw = tmp.path().join(".fleet-watch");
    fs::create_dir_all(&fw).unwrap();
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    let watcher = XWatcher::new(fw.clone(), Arc::new(FakeFetch::default()));
    assert!(!watcher.spawn_tick_if_due(&inbox, ()));
    assert!(!watcher.running.load(Ordering::Acquire));
    assert!(!fw.join(CONFIG_FILE).exists());
}
