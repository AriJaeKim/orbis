use super::*;

#[test]
fn http_route_enforces_bearer_auth_methods_and_round_trip() {
    use crate::http::{BearerToken, Snapshot, route_with_dispatch_ledger};

    let dir = temp_root("fw-dispatch-http");
    let store = DispatchLedgerStore::new(&dir);
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let status = json!({"ok": true});
    let providers = json!({"providers": []});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let now = sample_now();

    // Fail closed without configured token or missing Authorization header.
    let req_no_auth = b"GET /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    assert_eq!(
        route_with_dispatch_ledger(req_no_auth, &snap, Some(&store), None, now).status,
        401
    );
    assert_eq!(
        route_with_dispatch_ledger(req_no_auth, &snap, Some(&store), Some(&token), now).status,
        401
    );

    // Wrong method returns 405 after auth.
    let req_del = b"DELETE /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
    assert_eq!(
        route_with_dispatch_ledger(req_del, &snap, Some(&store), Some(&token), now).status,
        405
    );

    // POST upsert with secret in task -> 200 and redacted.
    let fake_ant_token = format!("{}{}", "sk-ant-api03-", "1234567890abcdef123456");
    let body = serde_json::to_vec(&json!({
        "id": "mig-4",
        "owner": "neon",
        "task": format!("Migrate ledger {fake_ant_token}"),
        "repo": "example/project",
        "pr": 1480,
        "dod_profile": "fw_pr"
    }))
    .unwrap();
    let post_req = format!(
        "POST /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        String::from_utf8(body).unwrap()
    );
    let post_resp =
        route_with_dispatch_ledger(post_req.as_bytes(), &snap, Some(&store), Some(&token), now);
    assert_eq!(post_resp.status, 200);
    let post_json: Value = serde_json::from_slice(&post_resp.body).unwrap();
    assert_eq!(post_json["ok"], true);
    assert!(
        !post_json["row"]["task"]
            .as_str()
            .unwrap()
            .contains("1234567890abcdef123456")
    );

    // GET with format=markdown & include_dod_profiles=true.
    let get_req = b"GET /v1/dispatch/ledger?active_only=true&owner=neon\
        &format=markdown&include_dod_profiles=true HTTP/1.1\r\n\
        Host: 127.0.0.1\r\n\
        Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
    let get_resp = route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
    assert_eq!(get_resp.status, 200);
    let get_json: Value = serde_json::from_slice(&get_resp.body).unwrap();
    assert_eq!(get_json["active_count"], 1);
    assert!(get_json["markdown"].as_str().unwrap().contains("`mig-4`"));
    assert!(get_json["dod_profiles"]["fw_pr"]["checklist"].is_array());

    // Unknown field in PATCH -> 400.
    let bad_patch_body = br#"{"id":"mig-4","unknown_key":1}"#;
    let bad_patch = format!(
        "PATCH /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
        bad_patch_body.len(),
        std::str::from_utf8(bad_patch_body).unwrap()
    );
    assert_eq!(
        route_with_dispatch_ledger(bad_patch.as_bytes(), &snap, Some(&store), Some(&token), now)
            .status,
        400
    );

    // Close missing ID -> 404.
    let close_missing_body = br#"{"action":"close","id":"does-not-exist"}"#;
    let close_missing = format!(
        "POST /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
        close_missing_body.len(),
        std::str::from_utf8(close_missing_body).unwrap()
    );
    assert_eq!(
        route_with_dispatch_ledger(
            close_missing.as_bytes(),
            &snap,
            Some(&store),
            Some(&token),
            now
        )
        .status,
        404
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_get_include_dod_profiles_loads_skill_dir_overrides() {
    use crate::http::{BearerToken, Snapshot, route_with_dispatch_ledger};

    let dir = temp_root("fw-dispatch-dod-override");
    let skill_dir = dir.join("skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "dod_profiles": {
                "custom_release": {
                    "checklist": ["Run release smoke.", "Sign artifacts."]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir.clone());
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let status = json!({"ok": true});
    let providers = json!({"providers": []});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let now = sample_now();

    let get_req = b"GET /v1/dispatch/ledger?include_dod_profiles=true HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
    let resp = route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(
        body["dod_profiles"]["custom_release"]["checklist"],
        json!(["Run release smoke.", "Sign artifacts."])
    );
    assert!(body["dod_profiles"]["fw_pr"]["checklist"].is_array());

    // Malformed dod_profiles in config.json must fail closed with 400.
    std::fs::write(
        skill_dir.join("config.json"),
        br#"{"dod_profiles":{"InvalidName":{"checklist":["ok"]}}}"#,
    )
    .unwrap();
    let bad_resp = route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
    assert_eq!(bad_resp.status, 400);

    let _ = std::fs::remove_dir_all(&dir);
}
