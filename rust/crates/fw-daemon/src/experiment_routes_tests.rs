use super::*;
use crate::experiment_engine::{BUILTIN_THREAD_RAG_ID, EXPERIMENTS_FILE_NAME};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use crate::live_routes::LiveServices;
use crate::storage::tests::temp_root;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_760_000_000, 0).expect("valid timestamp")
}

fn send(
    services: &LiveServices,
    method: &str,
    target: &str,
    auth: Option<&str>,
    body: &str,
) -> (u16, Value) {
    let auth = auth
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let token = BearerToken::new(TOKEN).unwrap();
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let resp = route_with_live_services(raw.as_bytes(), &snap, Some(services), Some(&token), now());
    (
        resp.status,
        serde_json::from_slice(&resp.body).unwrap_or(Value::Null),
    )
}

fn services(dir: &Path) -> LiveServices {
    LiveServices::default().with_daemon_dir(dir)
}

#[test]
fn experiment_routes_require_private_bearer() {
    let dir = temp_root("fw-experiments-auth");
    let svc = services(&dir);
    for (method, target) in [
        ("GET", EXPERIMENTS_PATH),
        ("GET", EXPERIMENTS_SETTINGS_PATH),
        ("GET", "/v1/experiments/thread-rag-ranking"),
        ("POST", "/v1/experiments/thread-rag-ranking/record-epoch"),
    ] {
        let body = if method == "POST" { "{}" } else { "" };
        assert_eq!(
            send(&svc, method, target, None, body).0,
            401,
            "{method} {target}"
        );
        assert_eq!(
            send(
                &svc,
                method,
                target,
                Some("wrong-token-wrong-token-wrong-tok"),
                body
            )
            .0,
            401
        );
    }
    assert!(!dir.join(EXPERIMENTS_FILE_NAME).exists());
    // No store attached: authenticated requests fail closed with 503.
    assert_eq!(
        send(
            &LiveServices::default(),
            "GET",
            EXPERIMENTS_PATH,
            Some(TOKEN),
            ""
        )
        .0,
        503
    );
    assert_eq!(
        send(&svc, "PATCH", EXPERIMENTS_PATH, Some(TOKEN), "{}").0,
        405
    );
}

#[test]
fn experiment_routes_crud_settings_and_record_epoch() {
    let dir = temp_root("fw-experiments-routes");
    let svc = services(&dir);
    let t = Some(TOKEN);
    let (status, list) = send(&svc, "GET", EXPERIMENTS_PATH, t, "");
    assert_eq!(status, 200);
    assert_eq!(list["settings"]["enabled"], false);
    assert_eq!(list["experiments"][0]["id"], BUILTIN_THREAD_RAG_ID);

    let create = r#"{"id":"my-climb","name":"Mine","domain":"prompt_policy","budget_cap_usd":1.0}"#;
    let (status, created) = send(&svc, "POST", EXPERIMENTS_PATH, t, create);
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["experiment"]["enabled"], false);
    assert_eq!(send(&svc, "POST", EXPERIMENTS_PATH, t, create).0, 409);

    let stale = r#"{"expected_revision":7,"name":"x"}"#;
    let (status, conflict) = send(&svc, "PUT", "/v1/experiments/my-climb", t, stale);
    assert_eq!(
        (status, conflict["current_revision"].as_u64()),
        (409, Some(1))
    );
    let edit = r#"{"expected_revision":1,"enabled":true,"min_heldout_delta":0.05}"#;
    let (status, edited) = send(&svc, "PUT", "/v1/experiments/my-climb", t, edit);
    assert_eq!(
        (status, edited["experiment"]["revision"].as_u64()),
        (200, Some(2))
    );

    let epoch = r#"{"expected_revision":2,"source":"dry_run_fixture","cost_usd":0.25,
            "candidate_params":{"k":2},
            "baseline_case_scores":{"a":0.5,"b":0.5,"c":0.5,"d":0.5},
            "candidate_case_scores":{"a":0.9,"b":0.9,"c":0.9,"d":0.9}}"#;
    let record = "/v1/experiments/my-climb/record-epoch";
    let (status, denied) = send(&svc, "POST", record, t, epoch);
    assert_eq!(
        (status, denied["error"]["code"].as_str()),
        (403, Some("experiments_disabled"))
    );

    let (status, _) = send(
        &svc,
        "PUT",
        EXPERIMENTS_SETTINGS_PATH,
        t,
        r#"{"expected_revision":0,"enabled":true}"#,
    );
    assert_eq!(status, 200);
    let (status, kept) = send(&svc, "POST", record, t, epoch);
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["record"]["verdict"], "keep");
    assert_eq!(kept["experiment"]["baseline"]["epoch"], 1);
    assert_eq!(
        kept["experiment"]["heldout_cases"].as_array().map(Vec::len),
        Some(2)
    );

    // Heldout is frozen once history exists.
    let refreeze = r#"{"expected_revision":3,"heldout_cases":["a"]}"#;
    let (status, frozen) = send(&svc, "PUT", "/v1/experiments/my-climb", t, refreeze);
    assert_eq!(
        (status, frozen["error"]["code"].as_str()),
        (409, Some("heldout_frozen"))
    );

    // Over budget: recorded as budget_stop, never promoted, then further epochs blocked.
    let costly = r#"{"expected_revision":3,"source":"dry_run_fixture","cost_usd":0.9,"candidate_params":{"k":3},
            "candidate_case_scores":{"a":1.0,"b":1.0,"c":1.0,"d":1.0}}"#;
    let (status, stopped) = send(&svc, "POST", record, t, costly);
    assert_eq!(
        (status, stopped["record"]["verdict"].as_str()),
        (200, Some("budget_stop"))
    );
    assert_eq!(stopped["experiment"]["baseline"]["epoch"], 1);
    let again = costly.replace("\"expected_revision\":3", "\"expected_revision\":4");
    let (status, exhausted) = send(&svc, "POST", record, t, &again);
    assert_eq!(
        (status, exhausted["error"]["code"].as_str()),
        (409, Some("budget_exhausted"))
    );

    assert_eq!(
        send(&svc, "DELETE", "/v1/experiments/my-climb", t, "").0,
        400
    );
    assert_eq!(
        send(
            &svc,
            "DELETE",
            "/v1/experiments/my-climb?expected_revision=2",
            t,
            ""
        )
        .0,
        409
    );
    let (status, gone) = send(
        &svc,
        "DELETE",
        "/v1/experiments/my-climb?expected_revision=4",
        t,
        "",
    );
    assert_eq!((status, gone["deleted"].as_bool()), (200, Some(true)));
    assert_eq!(send(&svc, "GET", "/v1/experiments/my-climb", t, "").0, 404);
}

#[test]
fn experiment_routes_builtin_is_editable_and_reset_on_delete() {
    let dir = temp_root("fw-experiments-builtin");
    let svc = services(&dir);
    let t = Some(TOKEN);
    let item = "/v1/experiments/thread-rag-ranking";
    let (status, edited) = send(
        &svc,
        "PUT",
        item,
        t,
        r#"{"expected_revision":0,"max_epochs":3,"eval_command":"fw rag eval"}"#,
    );
    assert_eq!(
        (status, edited["experiment"]["max_epochs"].as_u64()),
        (200, Some(3))
    );
    let rename = r#"{"expected_revision":1,"id":"other"}"#;
    let (status, renamed) = send(&svc, "PUT", item, t, rename);
    assert_eq!(
        (status, renamed["experiment"]["id"].as_str()),
        (200, Some("other"))
    );
    let (status, reset) = send(
        &svc,
        "DELETE",
        "/v1/experiments/other?expected_revision=2",
        t,
        "",
    );
    assert_eq!((status, reset["reset"].as_bool()), (200, Some(true)));
    assert_eq!(reset["experiment"]["max_epochs"].as_u64(), Some(20));
    assert_eq!(reset["experiment"]["revision"].as_u64(), Some(3));
    assert_eq!(send(&svc, "GET", item, t, "").0, 200);
}

#[test]
fn experiment_routes_reject_cookie_mutations_and_unconfigured_bearer_before_body() {
    use crate::http::route_with_web_host;
    use crate::web_host_routes::WebHostConfig;
    let token = BearerToken::new(TOKEN).unwrap();
    let snap = Snapshot {
        status: &Value::Null.into(),
        providers: &Value::Null,
    };
    let host =
        WebHostConfig::new().with_web_ui_index_path(temp_root("experiment-web").join("index.html"));
    let legacy = token.legacy_browser_cookie();
    let cookie = format!("fw_session={legacy}");
    assert!(token.authorizes_cookie(Some(&cookie)));
    for (method, path) in [
        ("GET", EXPERIMENTS_PATH),
        ("POST", EXPERIMENTS_PATH),
        ("PUT", EXPERIMENTS_SETTINGS_PATH),
        ("PUT", "/v1/experiments/test"),
        ("DELETE", "/v1/experiments/test?expected_revision=0"),
        ("POST", "/v1/experiments/test/record-epoch"),
    ] {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n",
            MAX_EXPERIMENT_BODY_BYTES + 1
        );
        for auth in [None, Some(&token)] {
            assert_eq!(
                route_with_web_host(raw.as_bytes(), &snap, &host, auth, now()).status,
                if method == "GET" && auth.is_some() { 413 } else { 401 },
                "{method} {path}"
            );
        }
    }
}

#[test]
fn experiment_routes_protect_newer_schema_and_reject_untrusted_fields() {
    let dir = temp_root("experiment-schema");
    let svc = services(&dir);
    let path = dir.join(EXPERIMENTS_FILE_NAME);
    let t = Some(TOKEN);
    for body in [
        r#"{"id":"a","history":[]}"#,
        r#"{"id":"a","id":"b"}"#,
        r#"{"id":"settings"}"#,
        r#"{"id":"a","heldout_cases":["q","q"]}"#,
        r#"{"id":"a","budget_cap_usd":-1}"#,
        r#"{"id":"a","candidate_params":[]}"#,
    ] {
        assert_eq!(
            send(&svc, "POST", EXPERIMENTS_PATH, t, body).0,
            400,
            "{body}"
        );
    }
    assert!(!path.exists());
    let newer = br#"{"schema_version":99,"future":true}"#;
    std::fs::write(&path, newer).unwrap();
    for (method, target, body) in [
        ("GET", EXPERIMENTS_PATH, ""),
        ("POST", EXPERIMENTS_PATH, r#"{"id":"x"}"#),
        (
            "PUT",
            EXPERIMENTS_SETTINGS_PATH,
            r#"{"enabled":true,"expected_revision":0}"#,
        ),
        (
            "DELETE",
            "/v1/experiments/thread-rag-ranking?expected_revision=0",
            "",
        ),
    ] {
        let (status, result) = send(&svc, method, target, t, body);
        assert_eq!(status, 503);
        assert_eq!(
            result["error"]["code"],
            "experiment_store_unsupported_schema"
        );
        assert_eq!(std::fs::read(&path).unwrap(), newer);
    }
}

#[test]
fn experiment_settings_and_epoch_require_named_revision_and_measured_inputs() {
    let dir = temp_root("experiment-boundaries");
    let svc = services(&dir);
    let t = Some(TOKEN);
    let item = "/v1/experiments/thread-rag-ranking";
    for bad in [
        r#"[0,true]"#,
        r#"{"enabled":true}"#,
        r#"{"expected_revision":0,"enabled":true,"extra":true}"#,
    ] {
        assert_eq!(send(&svc, "PUT", EXPERIMENTS_SETTINGS_PATH, t, bad).0, 400);
    }
    for query in [
        "expected_revision=0&expected_revision=0",
        "expected_revision=+0",
        "other=0",
    ] {
        assert_eq!(
            send(&svc, "DELETE", &format!("{item}?{query}"), t, "").0,
            400
        );
    }
    assert_eq!(
        send(
            &svc,
            "PUT",
            EXPERIMENTS_SETTINGS_PATH,
            t,
            r#"{"enabled":true,"expected_revision":0}"#
        )
        .0,
        200
    );
    assert_eq!(
        send(
            &svc,
            "PUT",
            EXPERIMENTS_SETTINGS_PATH,
            t,
            r#"{"enabled":false,"expected_revision":0}"#
        )
        .0,
        409
    );
    assert_eq!(
        send(
            &svc,
            "PUT",
            item,
            t,
            r#"{"expected_revision":0,"enabled":true}"#
        )
        .0,
        200
    );
    let epoch = json!({"expected_revision":1,"source":"dry_run_fixture","cost_usd":0.125,
        "candidate_params":{"weight":2},"candidate_case_scores":{"a":0.7,"b":0.9},
        "baseline_case_scores":{"a":0.5,"b":0.6}});
    for required in [
        "expected_revision",
        "source",
        "cost_usd",
        "candidate_case_scores",
        "baseline_case_scores",
        "candidate_params",
    ] {
        let mut missing = epoch.clone();
        missing.as_object_mut().unwrap().remove(required);
        assert_eq!(
            send(
                &svc,
                "POST",
                &format!("{item}/record-epoch"),
                t,
                &missing.to_string()
            )
            .0,
            400,
            "{required}"
        );
    }
    let (_, current) = send(&svc, "GET", item, t, "");
    assert_eq!(current["experiment"]["history"], json!([]));
    assert_eq!(current["experiment"]["revision"], 1);
}
