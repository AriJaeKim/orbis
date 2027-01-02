use super::*;
use chrono::TimeZone;

#[test]
fn demo_query_requires_explicit_opt_in() {
    assert!(is_demo_query(Some("demo=1")));
    assert!(is_demo_query(Some("demo=true")));
    assert!(is_demo_query(Some("foo=bar&demo=1")));
    assert!(is_demo_query(Some("demo=TRUE")));
    assert!(!is_demo_query(None));
    assert!(!is_demo_query(Some("")));
    assert!(!is_demo_query(Some("demo=0")));
    assert!(!is_demo_query(Some("demo=false")));
    assert!(!is_demo_query(Some("other=1")));
}

#[test]
fn synthetic_status_is_deterministic_and_unmistakably_labeled() {
    let now = Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap();
    let a = synthetic_status(now);
    let b = synthetic_status(now);
    assert_eq!(a, b);
    assert_eq!(a["demo_mode"], true);
    assert_eq!(a["synthetic"], true);
    assert_eq!(a["demo_banner"], DEMO_BANNER);
    assert!(is_demo_snapshot(&a));
    for meter in ["claude", "codex", "gemini", "local_llm"] {
        assert_eq!(a["meters"][meter]["demo"], true);
        assert_eq!(a["meters"][meter]["synthetic"], true);
    }
}

#[test]
fn synthetic_providers_require_zero_api_keys() {
    let providers = synthetic_providers();
    let map = providers.as_object().expect("providers object");
    assert_eq!(map.len(), 4);
    for (_, entry) in map {
        assert_eq!(entry["demo"], true);
        assert_eq!(entry["synthetic"], true);
        assert_eq!(entry["api_key_required"], false);
    }
}

#[test]
fn http_demo_query_serves_synthetic_without_polluting_normal_status() {
    let now = Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap();
    let real_status = json!({"level": "UNKNOWN", "error": null});
    let real_providers = json!({});
    let snap = fw_http_proto::Snapshot {
        status: &real_status.into(),
        providers: &real_providers,
    };
    let normal_req = b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let normal = crate::http::route_at(normal_req, &snap, None, now);
    assert_eq!(normal.status, 200);
    let normal_json: Value = serde_json::from_slice(&normal.body).unwrap();
    assert!(normal_json.get("demo_mode").is_none());
    assert_eq!(normal_json["status"]["level"], "UNKNOWN");

    let demo_req = b"GET /v1/status?demo=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let demo = crate::http::route_at(demo_req, &snap, None, now);
    assert_eq!(demo.status, 200);
    let demo_json: Value = serde_json::from_slice(&demo.body).unwrap();
    assert_eq!(demo_json["demo_mode"], true);
    assert_eq!(demo_json["synthetic"], true);
    assert_eq!(demo_json["demo_banner"], DEMO_BANNER);
    assert_eq!(demo_json["status"]["meters"]["claude"]["demo"], true);

    let dash_req = b"GET /v1/dashboard/snapshot?demo=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let dash = crate::http::route_at(dash_req, &snap, None, now);
    assert_eq!(dash.status, 200);
    let dash_json: Value = serde_json::from_slice(&dash.body).unwrap();
    assert_eq!(dash_json["demo_mode"], true);
    assert_eq!(
        dash_json["providers"]["claude-demo"]["api_key_required"],
        false
    );
}

#[test]
fn demo_root_is_unique_private_and_detached_from_user_state() {
    let root = DemoRoot::create().unwrap();
    let other = DemoRoot::create().unwrap();
    let state = root.0.join("daemon");
    assert_ne!(root.0, other.0);
    assert_eq!(
        crate::runtime::resolve_skill_dir_for_state_dir(&state),
        Some(root.0.clone())
    );
    drop(root);
    assert!(!state.exists());
    assert!(other.0.exists());
}

#[test]
fn demo_skips_workers_stores_and_poll_even_with_live_options() {
    let user = DemoRoot::create().unwrap();
    let dir = user.0.join("daemon");
    let mut options = Options::default();
    options.hook_timers.enabled = true;
    options.rag_auto_sync = Some(std::time::Duration::from_secs(1));
    options.pr_watch_enabled = true;
    options.slot_refill = true;
    options.schedules.enabled = true;
    options.delegate_runner.enabled = true;
    options.enable_demo_mode();
    assert!(!options.hook_timers.enabled && options.rag_auto_sync.is_none());
    assert!(!options.slot_refill && !options.pr_watch_enabled);
    assert!(!options.schedules.enabled && !options.delegate_runner.enabled);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            stop.store(true, Ordering::Release);
        });
        crate::runtime::run_with_options(
            &dir,
            std::time::Duration::from_millis(10),
            &stop,
            || panic!("live poll in demo"),
            &options,
        )
        .unwrap();
    });
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn demo_live_and_status_never_mix_live_fields() {
    let now = Utc::now();
    let real = json!({"private": "sentinel"});
    let demo = synthetic_status(now);
    let root = DemoRoot::create().unwrap();
    let key = crate::storage::nonce().unwrap();
    let token = crate::http::BearerToken::new(&key).unwrap();
    let store = crate::toggles::ToggleStore::new(&root.0);
    for (status, suffix) in [(&real, "?demo=1"), (&demo, "")] {
        let snap = Snapshot {
            status: &status.clone().into(),
            providers: &real,
        };
        for path in ["/v1/status", "/v1/live"] {
            let req = format!(
                "GET {path}{suffix} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {key}\r\n\r\n"
            );
            let resp = crate::http::route_with_toggles(
                req.as_bytes(),
                &snap,
                Some(&store),
                Some(&token),
                now,
            );
            assert_eq!(resp.status, 200);
            let value: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(value["demo_banner"], DEMO_BANNER);
            assert_eq!(value["synthetic"], true);
            assert_eq!(value["demo_mode"], true);
            assert_eq!(value["status"], demo);
            assert!(!value.to_string().contains("sentinel"));
            for key in [
                "toggles",
                "provider_slots",
                "worktrees",
                "hooks",
                "tls_group",
            ] {
                assert!(value.get(key).is_none());
            }
        }
    }
}

#[test]
fn demo_server_labels_health_and_ready_and_denies_live_routes() {
    use std::io::{Read, Write};
    let key = crate::storage::nonce().unwrap();
    let token = crate::http::BearerToken::new(&key).unwrap();
    let mut server = crate::http::LoopbackServer::bind(0, Some(token)).unwrap();
    let root = DemoRoot::create().unwrap();
    let index = root.0.join("index.html");
    fs::write(&index, "<html lang='en'><head></head></html>").unwrap();
    server = server.with_web_ui_index_path(index.clone());
    server.enable_demo_mode();
    let addr = server.local_addr().unwrap();
    let server = Arc::new(server);
    let _dispatch = server
        .start_dispatch(
            &Snapshot {
                status: &synthetic_status(Utc::now()).into(),
                providers: &synthetic_providers(),
            },
            None,
            None,
            None,
        )
        .unwrap();
    let request = |path: &str, auth: &str| {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n\r\n"
        )
        .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        raw
    };
    for path in ["/v1/health", "/v1/ready", "/v1/live"] {
        let raw = request(path, &format!("Authorization: Bearer {key}"));
        assert!(raw.starts_with("HTTP/1.1 200"), "{raw}");
        let body: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["demo_mode"], true);
        assert_eq!(body["demo_banner"], DEMO_BANNER);
        assert_eq!(body["synthetic"], true);
    }
    for path in ["/", "/?demo=1"] {
        let raw = request(path, "");
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(
            body.starts_with(
                r#"<html data-fw-demo-mode="true" data-fw-demo-daemon="true" lang='en'>"#
            ),
            "{raw}"
        );
        let cookies: Vec<_> = headers
            .lines()
            .filter_map(|line| line.strip_prefix("Set-Cookie: "))
            .collect();
        assert_eq!(cookies.len(), 1);
        let cookie = cookies[0].split(';').next().unwrap();
        assert!(cookie.starts_with("fw_demo_session="));
        let auth = format!("Cookie: fw_session=live; {cookie}");
        assert!(request("/v1/live?demo=1", &auth).starts_with("HTTP/1.1 200"));
    }
    fs::remove_file(index).unwrap();
    assert!(request("/v1/toggles", "").starts_with("HTTP/1.1 403"));
}

#[test]
fn demo_index_and_embedded_script_load_without_asset_directory() {
    use crate::web_host_routes::{WebHostConfig, respond_web_ui_asset, respond_web_ui_index};
    let root = DemoRoot::create().unwrap();
    let index = root.0.join("index.html");
    fs::write(&index, "<html>demo</html>").unwrap();
    let host = WebHostConfig::new().with_web_ui_index_path(&index);
    assert_eq!(
        respond_web_ui_index(Some("demo=1"), Some(&host)).status,
        200
    );
    assert_eq!(
        respond_web_ui_index(Some("demo=1&bad=1"), Some(&host)).status,
        400
    );
    let asset = respond_web_ui_asset("oss_onboarding.js", None, Some(&host), None, None);
    assert_eq!(asset.status, 200);
    assert!(
        String::from_utf8(asset.body)
            .unwrap()
            .contains("enterDemoMode")
    );
    fs::remove_file(index).unwrap();
}
