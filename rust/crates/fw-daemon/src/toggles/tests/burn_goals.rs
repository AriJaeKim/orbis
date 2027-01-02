use super::*;

#[test]
fn burn_goals_crud_legacy_load_and_partial_toggle() {
    let root = temp_root("toggles-burn-goals-crud");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // 1. Existing toggles.json without burn_goals loads cleanly with an empty map.
    let legacy = json!({
        "schema_version": 1,
        "auto_clear": true,
        "auto_restore": true,
        "ad_hoc_mode": false,
        "gate_queue_enabled": false,
        "providers": {},
        "updated_at_ms": 100
    });
    fs::write(store.path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let loaded = store.load().unwrap();
    assert!(loaded.burn_goals.is_empty());

    // 2. PATCH creates both by_deadline (with default target_pct=95.0) and to_on_pace goals.
    let payload = serde_json::to_vec(&json!({
        "burn_goals": {
            "codex": {
                "enabled": true,
                "mode": "by_deadline",
                "target_reset_at": "2026-12-09T00:00:00-08:00",
                "note": "banked reset"
            },
            "gemini": {
                "enabled": true,
                "mode": "to_on_pace",
                "target_pct": 80.0
            },
            "gpt-6.3-astra": {
                "enabled": true,
                "mode": "by_deadline",
                "target_reset_at": "2026-12-08T20:00:00Z",
                "target_pct": 90.0
            }
        }
    }))
    .unwrap();
    let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
    let resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &h, &payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = parsed_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["toggles"]["burn_goals"]["codex"]["target_pct"], 95.0);
    assert_eq!(body["toggles"]["burn_goals"]["codex"]["note"], "banked reset");
    assert_eq!(body["burn_goals"]["gemini"]["mode"], "to_on_pace");
    assert_eq!(body["burn_goals"]["gpt-6.3-astra"]["target_pct"], 90.0);

    // 3. GET /v1/toggles returns persisted goals identically.
    let get_resp = route_with_toggles(
        &req_bytes("GET", TOGGLES_PATH, &hdr, b""),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(get_resp.status, 200);
    let get_body = parsed_body(&get_resp);
    assert_eq!(get_body["toggles"]["burn_goals"].as_object().unwrap().len(), 3);
    assert_eq!(get_body["burn_goals"]["codex"]["enabled"], true);

    // 4. Partial PATCH disables one goal (`enabled: false`) while preserving its fields,
    //    and deletes another goal (`null`).
    let update = br#"{"burn_goals":{"codex":{"enabled":false},"gemini":null}}"#;
    let uh = format!("{hdr}Content-Length: {}\r\n", update.len());
    let up_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &uh, update),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(up_resp.status, 200);
    let state = ToggleStore::new(&root).load().unwrap();
    assert_eq!(state.burn_goals.len(), 2);
    assert!(!state.burn_goals["codex"].enabled);
    assert_eq!(state.burn_goals["codex"].mode, BurnGoalMode::ByDeadline);
    assert_eq!(
        state.burn_goals["codex"].target_reset_at.as_deref(),
        Some("2026-12-09T00:00:00-08:00")
    );
    assert_eq!(state.burn_goals["codex"].note.as_deref(), Some("banked reset"));
    assert!(!state.burn_goals.contains_key("gemini"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn burn_goals_validation_rejects_invalid_inputs_and_corrupt_disk() {
    let root = temp_root("toggles-burn-goals-validation");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    let send_patch = |body_val: Value| {
        let payload = serde_json::to_vec(&body_val).unwrap();
        let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
        route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &h, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        )
    };

    let long_note = "a".repeat(MAX_BURN_GOAL_NOTE_LEN + 1);
    for (patch, expected_code) in [
        (
            json!({"burn_goals": {"../escape": {"enabled": true, "mode": "to_on_pace"}}}),
            "invalid_burn_goal_key",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "by_deadline"}}}),
            "missing_burn_goal_deadline",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "by_deadline", "target_reset_at": "not-a-timestamp"}}}),
            "invalid_burn_goal_deadline",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "to_on_pace", "target_pct": 0.5}}}),
            "invalid_burn_goal_target_pct",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "to_on_pace", "target_pct": 100.5}}}),
            "invalid_burn_goal_target_pct",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "to_on_pace", "note": long_note}}}),
            "invalid_burn_goal_note",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": true, "mode": "to_on_pace", "note": "bad\nctrl"}}}),
            "invalid_burn_goal_note",
        ),
        (
            json!({"burn_goals": {"codex": {"enabled": false}}}),
            "missing_burn_goal_mode",
        ),
    ] {
        let resp = send_patch(patch.clone());
        assert_eq!(resp.status, 400, "{patch}");
        assert_eq!(parsed_body(&resp)["error"]["code"], expected_code, "{patch}");
    }
    assert!(!store.path().exists());

    // Corrupt on-disk burn_goals fails closed with StoreUnavailable.
    let corrupt = json!({
        "schema_version": 1,
        "auto_clear": true,
        "auto_restore": true,
        "ad_hoc_mode": false,
        "gate_queue_enabled": false,
        "providers": {},
        "burn_goals": {
            "codex": {
                "enabled": true,
                "mode": "by_deadline",
                "target_reset_at": "bad-date",
                "target_pct": 95.0
            }
        },
        "updated_at_ms": 0
    });
    fs::write(store.path(), serde_json::to_vec(&corrupt).unwrap()).unwrap();
    assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);

    let _ = fs::remove_dir_all(root);
}
