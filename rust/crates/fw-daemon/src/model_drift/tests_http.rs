//! HTTP tests for `/v1/models/drift*`: auth, methods, strict validation, wiring.

use crate::{
    http::{BearerToken, Response, Snapshot, route_with_provider_eval},
    provider_eval::ProviderEvalStore,
    storage::tests::temp_root,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Harness {
    store: ProviderEvalStore,
    token: BearerToken,
    status: Value,
    providers: Value,
    now: DateTime<Utc>,
}

impl Harness {
    fn new(name: &str) -> Self {
        Self {
            store: ProviderEvalStore::new(temp_root(&format!("model_drift_http_{name}"))),
            token: BearerToken::new(TOKEN).unwrap(),
            status: json!({"snapshot_at": "2026-12-10T05:00:00Z"}),
            providers: json!({}),
            now: Utc.with_ymd_and_hms(2026, 12, 10, 5, 0, 0).unwrap(),
        }
    }

    fn send(&self, method: &str, path: &str, body: Option<&str>, auth: bool) -> Response {
        let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if auth {
            raw.push_str(&format!("Authorization: Bearer {TOKEN}\r\n"));
        }
        if let Some(b) = body {
            raw.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        raw.push_str("\r\n");
        if let Some(b) = body {
            raw.push_str(b);
        }
        let snap = Snapshot {
            status: &self.status.clone().into(),
            providers: &self.providers,
        };
        route_with_provider_eval(
            raw.as_bytes(),
            &snap,
            Some(&self.store),
            Some(&self.token),
            self.now,
        )
    }

    fn ok(&self, method: &str, path: &str, body: Option<&str>) -> Value {
        let resp = self.send(method, path, body, true);
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        serde_json::from_slice(&resp.body).unwrap()
    }

    fn err(&self, method: &str, path: &str, body: Option<&str>, status: u16) -> String {
        let resp = self.send(method, path, body, true);
        assert_eq!(
            resp.status,
            status,
            "{}",
            String::from_utf8_lossy(&resp.body)
        );
        let v: Value = serde_json::from_slice(&resp.body).unwrap();
        v.pointer("/error/code")
            .or_else(|| v.get("error"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn enable(&self) {
        self.ok(
            "PATCH",
            "/v1/models/drift/config",
            Some(r#"{"enabled":true}"#),
        );
    }
}

fn allow(resp: &Response) -> Option<&str> {
    resp.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Allow"))
        .map(|(_, v)| v.as_str())
}

#[test]
fn drift_endpoints_require_auth_and_default_to_disabled() {
    let h = Harness::new("defaults");
    for (m, p) in [
        ("GET", "/v1/models/drift"),
        ("POST", "/v1/models/drift/outcome"),
        ("PATCH", "/v1/models/drift/config"),
    ] {
        assert_eq!(h.send(m, p, Some("{}"), false).status, 401, "{m} {p}");
    }
    let v = h.ok("GET", "/v1/models/drift", None);
    assert_eq!(v["enabled"], false);
    assert_eq!(v["advisory_only"], true);
    assert_eq!(v["config"]["canaries_enabled"], false);
    assert_eq!(v["max_canary_tokens"], 160);
    assert_eq!(v["canary_tokens_spent_total"], 0);
    assert_eq!(v["models"], json!([]));
    let head = h.send("HEAD", "/v1/models/drift", None, true);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
}

#[test]
fn wrong_methods_and_queries_are_rejected() {
    let h = Harness::new("methods");
    for (m, p, a) in [
        ("POST", "/v1/models/drift", "GET, HEAD"),
        ("GET", "/v1/models/drift/outcome", "POST"),
        ("PUT", "/v1/models/drift/config", "PATCH"),
    ] {
        let resp = h.send(m, p, None, true);
        assert_eq!(resp.status, 405, "{m} {p}");
        assert_eq!(allow(&resp), Some(a));
    }
    assert_eq!(
        h.err("GET", "/v1/models/drift?x=1", None, 400),
        "unknown_query_parameter"
    );
}

#[test]
fn config_patch_is_strict() {
    let h = Harness::new("config");
    let path = "/v1/models/drift/config";
    let v = h.ok(
        "PATCH",
        path,
        Some(r#"{"enabled":true,"canary_cooldown_secs":3600}"#),
    );
    assert_eq!(v["config"]["enabled"], true);
    assert_eq!(v["config"]["canary_cooldown_secs"], 3600);
    assert_eq!(
        h.err("PATCH", path, Some(r#"{"enabld":true}"#), 400),
        "invalid_request"
    );
    assert_eq!(h.err("PATCH", path, Some("[1]"), 400), "invalid_request");
    assert_eq!(h.err("PATCH", path, Some("{"), 400), "invalid_json");
    assert_eq!(h.err("PATCH", path, Some("{}"), 400), "empty_patch");
    assert_eq!(
        h.err("PATCH", path, Some(r#"{"canary_cooldown_secs":60}"#), 400),
        "invalid_canary_cooldown_secs"
    );
    assert_eq!(
        h.err(
            "PATCH",
            path,
            Some(r#"{"degraded_enter_health":0.79}"#),
            400
        ),
        "hysteresis_gap_too_small"
    );
    let big = format!(r#"{{"enabled":true,"pad":"{}"}}"#, "x".repeat(4096));
    assert_eq!(h.send("PATCH", path, Some(&big), true).status, 413);
    // Rejected patches never change persisted state.
    assert_eq!(
        h.ok("GET", "/v1/models/drift", None)["config"]["canary_cooldown_secs"],
        3600
    );
}

#[test]
fn outcome_post_records_and_validates() {
    let h = Harness::new("outcome");
    let path = "/v1/models/drift/outcome";
    let body =
        r#"{"provider":"anthropic","model":"claude-sonnet-4","ttft_ms":420,"http_status":200}"#;
    let v = h.ok("POST", path, Some(body))["outcome"].clone();
    assert_eq!(v["recorded"], false, "disabled engine records nothing");
    h.enable();
    let v = h.ok("POST", path, Some(body))["outcome"].clone();
    assert_eq!(v["recorded"], true);
    assert_eq!(v["load_state"], "unknown");
    assert_eq!(v["canary"]["ran"], false);
    let bad = |b: &str| h.err("POST", path, Some(b), 400);
    assert_eq!(
        bad(r#"{"provider":"anthropic","model":"claude-sonnet-4"}"#),
        "no_signal"
    );
    assert_eq!(
        bad(r#"{"provider":"anthropic","model":"claude-sonnet-4","ttft_ms":-1}"#),
        "invalid_ttft_ms"
    );
    assert_eq!(
        bad(r#"{"provider":"anthropic","model":"claude-sonnet-4","http_status":42}"#),
        "invalid_http_status"
    );
    assert_eq!(
        bad(r#"{"provider":"anthropic","model":"m","ttft_ms":1,"cost":3}"#),
        "invalid_request"
    );
    assert_ne!(bad(r#"{"provider":"../etc","model":"m","ttft_ms":1}"#), "");
    assert_eq!(h.err("POST", path, None, 400), "empty_body");

    let view = h.ok("GET", "/v1/models/drift", None);
    let models = view["models"].as_array().unwrap();
    assert_eq!(models.len(), 1);
    let m = &models[0];
    assert_eq!(m["task_kind"], "general");
    assert_eq!(m["load_state"], "unknown");
    // Unknown telemetry is null, never zero.
    assert!(m["health"].is_null());
    assert!(m["telemetry"]["tokens_per_sec"]["live"].is_null());
    assert!(m["telemetry"]["user_retry_rate"]["live"].is_null());
}

#[test]
fn telemetry_reports_the_frozen_baseline_sample_count() {
    let h = Harness::new("baseline_samples");
    h.enable();
    let send = |status: u16| {
        let body = format!(
            r#"{{"provider":"anthropic","model":"claude-sonnet-4","ttft_ms":400,"http_status":{status}}}"#
        );
        h.ok("POST", "/v1/models/drift/outcome", Some(&body));
    };
    let ttft =
        || h.ok("GET", "/v1/models/drift", None)["models"][0]["telemetry"]["ttft_ms"].clone();
    send(200);
    assert_eq!(ttft()["samples"], 1);
    assert_eq!(ttft()["baseline_samples"], 1);
    // Rate limiting makes the model unhealthy, which freezes the baseline only.
    for _ in 0..40 {
        send(429);
    }
    let frozen = ttft();
    assert_eq!(frozen["samples"], 41);
    let baseline = frozen["baseline_samples"].as_u64().unwrap();
    assert!((1..41).contains(&baseline), "{frozen}");
    send(429);
    assert_eq!(ttft()["samples"], 42);
    assert_eq!(ttft()["baseline_samples"], baseline);
}

#[test]
fn provider_outcome_path_feeds_drift_passively() {
    let h = Harness::new("wiring");
    let outcome = r#"{"provider":"anthropic","model":"claude-sonnet-4","category":"coding","outcome":"pass","latency_ms":100}"#;
    h.ok("POST", "/v1/providers/outcome", Some(outcome));
    assert!(
        h.ok("GET", "/v1/models/drift", None)["models"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    h.enable();
    h.ok("POST", "/v1/providers/outcome", Some(outcome));
    let view = h.ok("GET", "/v1/models/drift", None);
    let m = &view["models"][0];
    assert_eq!(m["task_kind"], "coding");
    assert_eq!(m["samples"], 1);
    // latency_ms is end-to-end, never misreported as TTFT.
    assert!(m["telemetry"]["ttft_ms"]["live"].is_null());
    assert_eq!(view["canary_tokens_spent_total"], 0);
}

#[test]
fn invalid_persisted_config_is_503_but_invalid_payload_stays_400() {
    let h = Harness::new("persisted_config");
    let path = "/v1/models/drift/config";
    h.enable();
    // An invalid incoming payload is the caller's fault: 400.
    h.err("PATCH", path, Some(r#"{"max_canaries_per_day":0}"#), 400);
    // The same invalid value already on disk is a store fault: 503, never 400.
    let file = h.store.drift().path();
    let text = std::fs::read_to_string(&file).unwrap();
    let corrupt = text.replace("\"max_canaries_per_day\":12", "\"max_canaries_per_day\":0");
    assert_ne!(text, corrupt);
    std::fs::write(&file, corrupt).unwrap();
    assert_eq!(
        h.err("GET", "/v1/models/drift", None, 503),
        "store_unavailable"
    );
    assert_eq!(
        h.err("PATCH", path, Some(r#"{"enabled":false}"#), 503),
        "store_unavailable"
    );
}

#[test]
fn drift_config_rejects_valid_browser_cookie_without_private_bearer() {
    use crate::{http::route_with_web_host_and_auto_stores, web_host_routes::WebHostConfig};
    let h = Harness::new("cookie");
    let host = WebHostConfig::new().with_web_ui_index_path(h.store.state_dir().join("index.html"));
    let snap = Snapshot {
        status: &h.status.clone().into(),
        providers: &h.providers,
    };
    let body = r#"{"enabled":true,"canaries_enabled":true}"#;
    let legacy = h.token.legacy_browser_cookie();
    let send = |method: &str, path: &str| {
        let body = if method == "GET" { "" } else { body };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: fw_session={legacy}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        route_with_web_host_and_auto_stores(
            raw.as_bytes(),
            &snap,
            &host,
            None,
            Some(&h.store),
            Some(&h.token),
            h.now,
        )
        .status
    };
    assert_eq!(send("GET", "/v1/models/drift"), 200);
    assert_eq!(send("PATCH", "/v1/models/drift/config"), 401);
    assert!(!h.store.drift().load().unwrap().config.canaries_enabled);
}

#[test]
fn provider_outcome_skips_disabled_or_busy_drift_store() {
    use std::time::{Duration, Instant};
    let h = Harness::new("busy");
    let send = || {
        h.ok(
            "POST",
            "/v1/providers/outcome",
            Some(r#"{"provider":"qwen4","model":"test","outcome":"pass"}"#),
        )
    };
    let lock = h.store.drift().path().with_extension("json.lock");
    send();
    assert!(!lock.exists(), "disabled telemetry acquired the sidecar");
    h.enable();
    let _guard = fw_core::storage::lock_sidecar(&lock, Duration::ZERO, Duration::ZERO).unwrap();
    std::thread::scope(|scope| {
        let start = Instant::now();
        scope.spawn(send).join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    });
    assert!(h.store.drift().load().unwrap().models.is_empty());
}

#[test]
fn canary_checks_expose_real_grades_and_respect_safety_switch() {
    use super::store::ModelDriftStore;
    use super::tests_engine::{MODEL, ScriptedRunner, feed, spike_until_unhealthy, turn};
    for (label, correct, enabled) in [
        ("pass", true, true),
        ("fail", false, true),
        ("off", true, false),
    ] {
        let h = Harness::new(label);
        h.ok(
            "PATCH",
            "/v1/models/drift/config",
            Some(r#"{"enabled":true,"canaries_enabled":true}"#),
        );
        let mut t = h.now.timestamp_millis();
        if !enabled {
            crate::toggles::ToggleStore::new(h.store.state_dir())
                .apply_patch(
                    &serde_json::from_value(
                        json!({"safety_guardrails":{"mutation_and_drift_canaries":false}}),
                    )
                    .unwrap(),
                    t,
                )
                .unwrap();
        }
        let runner = ScriptedRunner::new(120, correct);
        let store = ModelDriftStore::with_runner(h.store.state_dir(), runner.clone());
        feed(&store, &turn(MODEL, 400.0), 20, &mut t);
        spike_until_unhealthy(&store, &mut t);
        let view = h.ok("GET", "/v1/models/drift", None);
        assert_eq!(view["mutation_and_drift_canaries"], enabled);
        assert_eq!(view["canaries_enabled"], enabled);
        assert_eq!(runner.calls(), u32::from(enabled));
        let check = &view["models"][0]["canary_check"];
        if enabled {
            assert_eq!(check["status"], label);
            assert_eq!(check["last_checked_at"], t);
            assert!(!check["canary_id"].as_str().unwrap().is_empty());
        } else {
            assert_eq!(
                check,
                &json!({"canary_id":null,"last_checked_at":null,"status":null})
            );
            assert_eq!(view["canary_tokens_spent_total"], 0);
        }
    }
}
