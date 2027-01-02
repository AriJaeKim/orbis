use super::*;
use fw_contract::settings::ProviderPacingMode;

#[test]
fn pre_reset_burn_window_persists_per_provider_and_rejects_invalid_patches() {
    let dir = crate::storage::tests::temp_root("pacing-reset-window");
    let store = ToggleStore::new(&dir);
    let patch = parse_toggle_patch(br#"{"provider_pacing":{"claude":{"pre_reset_burn_window_mins":0},"codex":{"pre_reset_burn_window_mins":180}}}"#).unwrap();
    store.apply_patch(&patch, 1).unwrap();
    let saved = ToggleStore::new(&dir).load().unwrap();
    assert_eq!(
        saved.provider_pacing["claude"].pre_reset_burn_window_mins,
        Some(0)
    );
    assert_eq!(
        saved.provider_pacing["codex"].pre_reset_burn_window_mins,
        Some(180)
    );
    assert!(
        parse_toggle_patch(br#"{"provider_pacing":{"codex":{"pre_reset_burn_window_mins":181}}}"#)
            .is_err()
    );

    let clear = parse_toggle_patch(
        br#"{"provider_pacing":{"claude":{"pre_reset_burn_window_mins":null}}}"#,
    )
    .unwrap();
    let saved = store.apply_patch(&clear, 2).unwrap();
    assert_eq!(
        saved.provider_pacing["claude"].pre_reset_burn_window_mins,
        None
    );
    assert_eq!(
        saved.provider_pacing["codex"].pre_reset_burn_window_mins,
        Some(180)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn provider_pacing_daily_cu_cap_validates_bounds_and_persists() {
    let root = temp_root("fw-toggles-provider-pacing-cu");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // Direct validator accepts 1..=3000 and rejects 0, <1, negative, NaN, Inf, >3000.
    for valid in [1.0, 1.5, 200.0, 500.0, 3000.0] {
        assert!(validate_daily_cu_cap(valid), "expected valid: {valid}");
    }
    for invalid in [
        0.0,
        -0.0,
        0.5,
        0.999,
        -1.0,
        -50.0,
        3000.001,
        3001.0,
        1e9,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(
            !validate_daily_cu_cap(invalid),
            "expected invalid: {invalid}"
        );
    }

    // Valid updates via /v1/toggles for 1, 200, 3000, and null.
    for (payload, expected) in [
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":1}}}"#.as_slice(),
            json!(1.0),
        ),
        (
            br#"{"provider_pacing":{"colab":{"always_active":true,"daily_cu_cap":500}}}"#,
            json!(500.0),
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":3000}}}"#,
            json!(3000.0),
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":null}}}"#,
            Value::Null,
        ),
    ] {
        let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &h, payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(payload));
        let body = parsed_body(&resp);
        assert_eq!(body["ok"], true);
        assert_eq!(
            body["provider_pacing"]["colab"]["daily_cu_cap"], expected,
            "{body}"
        );
        assert_eq!(
            body["toggles"]["provider_pacing"]["colab"]["daily_cu_cap"],
            expected
        );
        // Existing always_active stays preserved once set.
        if expected == json!(3000.0) || expected.is_null() {
            assert_eq!(body["provider_pacing"]["colab"]["always_active"], true);
        }
    }

    // Reloading from disk preserves provider_pacing state.
    let get_resp = route_with_toggles(
        &req_bytes("GET", "/v1/toggles", &hdr, b""),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(get_resp.status, 200);
    let get_body = parsed_body(&get_resp);
    assert_eq!(get_body["provider_pacing"]["colab"]["always_active"], true);
    assert!(get_body["provider_pacing"]["colab"]["daily_cu_cap"].is_null());

    // Set a known cap, then verify invalid caps fail closed without mutating persisted state.
    let seed = br#"{"provider_pacing":{"colab":{"daily_cu_cap":250}}}"#;
    let seed_h = format!("{hdr}Content-Length: {}\r\n", seed.len());
    assert_eq!(
        route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &seed_h, seed),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        )
        .status,
        200
    );

    for (bad_payload, expected_code) in [
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":0}}}"#.as_slice(),
            "invalid_daily_cu_cap",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":0.5}}}"#,
            "invalid_daily_cu_cap",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":-10}}}"#,
            "invalid_daily_cu_cap",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":3001}}}"#,
            "invalid_daily_cu_cap",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":3000.1}}}"#,
            "invalid_daily_cu_cap",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":"NaN"}}}"#,
            "invalid_request",
        ),
        (
            br#"{"provider_pacing":{"colab":{"daily_cu_cap":NaN}}}"#,
            "invalid_json",
        ),
    ] {
        let h = format!("{hdr}Content-Length: {}\r\n", bad_payload.len());
        let bad = route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &h, bad_payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(bad.status, 400, "{}", String::from_utf8_lossy(bad_payload));
        assert_eq!(
            parsed_body(&bad)["error"]["code"],
            expected_code,
            "{}",
            String::from_utf8_lossy(bad_payload)
        );
    }

    // Persisted state remains untouched at 250.0.
    let after = store.load().unwrap();
    assert_eq!(after.provider_pacing["colab"].daily_cu_cap, Some(250.0));

    // Corrupt on-disk out-of-range cap fails closed with StoreUnavailable (503).
    let corrupt = concat!(
        r#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"#,
        r#""ad_hoc_mode":false,"gate_queue_enabled":false,"#,
        r#""providers":{},"provider_pacing":{"colab":{"always_active":true,"daily_cu_cap":3001}},"updated_at_ms":0}"#,
).as_bytes();
    fs::write(store.path(), corrupt).unwrap();
    assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
    assert_eq!(fs::read(store.path()).unwrap(), corrupt);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn post_toggles_accepts_ui_provider_pacing_with_burn_mode_aliases() {
    let root = temp_root("toggles-pace-burn-mode");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    let payload = br#"{"provider_pacing":{"claude":{"mode":"burn"},"gemini":{"mode":"never_hold_slow"},"codex":{"mode":"never_hold"}},"burn_mode":{"anthropic":true,"gemini":false}}"#;
    let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
    let resp = route_with_toggles(
        &req_bytes("POST", "/v1/toggles", &h, payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(resp.status, 200);
    let body = parsed_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["provider_pacing"]["claude"]["mode"], "burn");
    assert_eq!(body["provider_pacing"]["gemini"]["mode"], "never_hold_slow");
    assert_eq!(store.load().unwrap().provider_pacing["gemini"].mode.as_deref(), Some("never_hold_slow"));
    assert_eq!(body["provider_pacing"]["codex"]["mode"], "never_hold");
    assert_eq!(store.load().unwrap().provider_pacing["codex"].mode.as_deref(), Some("never_hold"));
    assert_eq!(body["toggles"]["providers"]["claude"]["burn_mode"], true);
    assert_eq!(body["toggles"]["providers"]["gemini"]["burn_mode"], false);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn streams_patch_round_trip_preserves_fractional_reserve_mode_and_saved_cap() {
    let root = temp_root("partial-pacing");
    let store = ToggleStore::new(&root);
    for mode in ["normal", "slow"] {
        let baseline = json!({"provider_pacing":{"codex":{
            "mode":mode, "reserve_5h_pct":75.5, "hard_cap_pct":85
        }}});
        store
            .apply_patch(
                &parse_toggle_patch(baseline.to_string().as_bytes()).unwrap(),
                1,
            )
            .unwrap();
        let update = ProviderPacingPatch {
            max_streams: Some(Some(3)),
            ..Default::default()
        };
        let patch = json!({"provider_pacing":{"codex":update}});
        assert_eq!(patch["provider_pacing"]["codex"], json!({"max_streams":3}));
        let saved = store
            .apply_patch(
                &parse_toggle_patch(patch.to_string().as_bytes()).unwrap(),
                2,
            )
            .unwrap();
        let persisted = ToggleStore::new(&root).load().unwrap();
        assert_eq!(saved.provider_pacing, persisted.provider_pacing);
        let settings = &persisted.provider_pacing["codex"];
        assert_eq!(settings.hard_cap_pct, Some(85.0));
        assert_eq!(settings.reserve_5h_pct, Some(75.5));
        assert_eq!(settings.mode.as_deref(), Some(mode));
        assert_eq!(settings.max_streams, Some(3));
    }
    let clear = ProviderPacingPatch {
        hard_cap_pct: Some(None),
        ..Default::default()
    };
    assert_eq!(json!(clear), json!({"hard_cap_pct":null}));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn toggle_patch_distinguishes_missing_and_explicitly_cleared_cap() {
    let mut patch = ProviderTogglePatch {
        burn_mode: Some(false),
        ..Default::default()
    };
    assert_eq!(json!(patch), json!({"burn_mode": false}));
    patch.daily_cu_cap = Some(None);
    assert_eq!(json!(patch), json!({"burn_mode": false, "daily_cu_cap": null}));
}

/// Applies each patch to one store and returns the saved state.
fn applier(name: &str) -> (std::path::PathBuf, impl Fn(serde_json::Value) -> ToggleState) {
    let dir = crate::storage::tests::temp_root(name);
    let store = ToggleStore::new(&dir);
    (dir, move |value: serde_json::Value| {
        let patch = parse_toggle_patch(value.to_string().as_bytes()).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        store.load().unwrap()
    })
}

fn saved_mode<'a>(state: &'a ToggleState, provider: &str) -> Option<&'a str> {
    state.provider_pacing.get(provider)?.mode.as_deref()
}

#[test]
fn every_canonical_pacing_mode_saves_and_reloads() {
    let (_, apply) = applier("pacing-all-modes");
    for mode in ProviderPacingMode::ALL.map(|mode| mode.as_str()) {
        let state = apply(json!({"provider_pacing":{"codex":{"mode":mode}}}));
        assert_eq!(saved_mode(&state, "codex"), Some(mode));
    }
    for bad in ["Never_Hold_Auto", " burn", "never-hold", ""] {
        let patch = json!({"provider_pacing":{"codex":{"mode":bad}}}).to_string();
        assert!(parse_toggle_patch(patch.as_bytes()).is_err(), "{bad:?}");
    }
}

#[test]
fn alias_mode_write_replaces_sibling_modes_except_hold() {
    for (key, sibling) in [
        ("claude", "anthropic"), ("openai", "codex"), ("gemini", "antigravity"),
        ("antigravity", "agy"), ("agy", "gemini"),
    ] {
        let (_, apply) = applier("pacing-alias-write");
        for (saved, expected) in [
            ("slow", "never_hold_auto"), ("burn", "never_hold_auto"),
            ("never_hold", "never_hold_auto"), ("hold", "hold"),
        ] {
            apply(json!({"provider_pacing":{sibling:{"mode":saved}}}));
            let state = apply(json!({"provider_pacing":{key:{"mode":"never_hold_auto"}}}));
            assert_eq!(saved_mode(&state, sibling), Some(expected), "{key} over {sibling}={saved}");
            assert_eq!(saved_mode(&state, key), Some("never_hold_auto"));
            assert_eq!(crate::web_host_routes::never_hold(&json!({}), Some(&state), key), saved != "hold");
        }
        // Naming both in one request sets both.
        let state = apply(json!({"provider_pacing":{key:{"mode":"burn"},sibling:{"mode":"slow"}}}));
        assert_eq!((saved_mode(&state, key), saved_mode(&state, sibling)), (Some("burn"), Some("slow")));
        // Clearing one alias keeps a sibling mode that is not a bypass.
        let state = apply(json!({"provider_pacing":{key:null}}));
        assert_eq!(saved_mode(&state, sibling), Some("slow"));
    }
}

#[test]
fn group_write_keeps_a_member_that_does_not_answer_to_the_group() {
    let (_, apply) = applier("pacing-local-group");
    for mode in ["slow", "never_hold", "never_hold_slow", "never_hold_auto"] {
        apply(json!({"provider_pacing":{"bonsai":{"mode":mode}}}));
        for local_patch in [
            json!({"mode":"burn"}), json!({"mode":"normal"}),
            json!({"mode":"hold"}), json!({"mode":null}), json!(null),
        ] {
            let state = apply(json!({"provider_pacing":{"local":local_patch}}));
            assert_eq!(saved_mode(&state, "bonsai"), Some(mode), "bonsai={mode}, local={local_patch}");
        }
    }
}

#[test]
fn hold_and_burn_do_not_copy_onto_sibling_aliases_and_release_cleanly() {
    for (key, sibling) in [("claude", "anthropic"), ("codex", "openai"), ("gemini", "antigravity")] {
        let (_, apply) = applier("pacing-hold-burn-alias");
        // Hold on one alias holds the provider without copying hold onto the sibling,
        // so releasing that alias releases the provider cleanly.
        apply(json!({"provider_pacing":{sibling:{"mode":"normal"}}}));
        let held = apply(json!({"provider_pacing":{key:{"mode":"hold"}}}));
        assert_eq!(saved_mode(&held, key), Some("hold"));
        assert_eq!(saved_mode(&held, sibling), Some("normal"));
        let mut modes = json!({});
        crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, Some(&held));
        assert!(crate::web_host_routes::held_with_modes(&json!({}), &Value::Null, Some(&held), key, &modes));
        assert!(crate::web_host_routes::held_with_modes(&json!({}), &Value::Null, Some(&held), sibling, &modes));

        let released = apply(json!({"provider_pacing":{key:{"mode":"normal"}}}));
        assert_eq!((saved_mode(&released, key), saved_mode(&released, sibling)), (Some("normal"), Some("normal")));
        let mut modes = json!({});
        crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, Some(&released));
        assert!(!crate::web_host_routes::held_with_modes(&json!({}), &Value::Null, Some(&released), key, &modes));
        assert!(!crate::web_host_routes::held_with_modes(&json!({}), &Value::Null, Some(&released), sibling, &modes));

        // Burn clears non-hold siblings instead of copying burn, and clearing burn leaves no stale burn.
        apply(json!({"provider_pacing":{sibling:{"mode":"slow"}}}));
        let burned = apply(json!({"provider_pacing":{key:{"mode":"burn"}}}));
        assert_eq!(saved_mode(&burned, key), Some("burn"));
        assert_eq!(saved_mode(&burned, sibling), None);
        for clear in [json!({"mode":null}), json!(null)] {
            apply(json!({"provider_pacing":{sibling:{"mode":"burn"}}}));
            let cleared = apply(json!({"provider_pacing":{key:clear}}));
            assert_eq!(saved_mode(&cleared, key), None);
            assert_eq!(saved_mode(&cleared, sibling), None, "{key} clear={clear}");
        }
    }
}

/// What an older binary sees when it meets a newer mode: the whole store is unavailable until
/// the newer binary saves a mode both know. Rollback notes depend on this.
#[test]
fn older_mode_set_rejects_store_until_mode_is_reset() {
    let (dir, apply) = applier("pacing-rollback");
    apply(json!({"provider_pacing":{"codex":{"mode":"never_hold_auto"}}}));
    let path = dir.join("toggles.json");
    let newer = fs::read_to_string(&path).unwrap();
    assert!(newer.contains("never_hold_auto"));
    fs::write(&path, newer.replace("never_hold_auto", "never_hold_later")).unwrap();
    assert_eq!(ToggleStore::new(&dir).load().unwrap_err(), ToggleError::StoreUnavailable);
    fs::write(&path, newer).unwrap();
    let state = apply(json!({"provider_pacing":{"codex":{"mode":"never_hold_slow"}}}));
    assert_eq!(saved_mode(&state, "codex"), Some("never_hold_slow"));
    assert!(!fs::read_to_string(&path).unwrap().contains("never_hold_auto"));
}

#[test]
fn provider_holds_clear_sibling_bypasses_and_override_snapshot() {
    let dir = crate::storage::tests::temp_root("pacing-alias-clear");
    let store = ToggleStore::new(&dir);
    let apply = |value: serde_json::Value| {
        let patch = parse_toggle_patch(value.to_string().as_bytes()).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        store.load().unwrap()
    };
    for clear in [json!(null), json!({"mode":null})] {
        apply(json!({"provider_pacing":{"openai":{"mode":"never_hold_slow"}}}));
        let state = apply(json!({"provider_pacing":{"codex":clear}}));
        assert!(state.provider_pacing.get("openai").and_then(|p| p.mode.as_ref()).is_none());
    }
    let state = apply(json!({"provider_pacing":{"codex":{"mode":"normal"}}}));
    let status = json!({"provider_pacing_modes":{"openai":"never_hold"}});
    assert!(crate::web_host_routes::never_hold(&status, None, "openai"));
    assert!(!crate::web_host_routes::never_hold(&status, Some(&state), "openai"));
}

#[test]
fn overview_burn_then_pacing_mode_switch_clears_burn_mode_and_restores_limits() {
    use crate::slot_refill_concurrency::{
        burn_raises_quota_cap, burn_requests_parallel, stream_concurrency,
    };
    use crate::slot_refill_publisher::live::pacing_gate_with_toggles;
    use fw_core::pacing_concurrency::StreamConcurrency;
    use fw_core::slot_refill::ProviderGateDecision;

    let root = temp_root("pacing-overview-burn-clear");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("config.json"),
        json!({
            "providers": {
                "anthropic": {"auth_mode": "subscription", "protocol": "anthropic"}
            }
        })
        .to_string(),
    )
    .unwrap();

    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon.clone(), skill.clone());

    let post = |path: &str, payload: &Value| {
        let bytes = payload.to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bytes.len());
        let request = req_bytes("POST", path, &headers, bytes.as_bytes());
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            out
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < deadline {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let raw = String::from_utf8(client.join().unwrap()).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200"), "{path} -> {raw}");
    };

    let now = Utc::now();
    let over_pace_status = |five_h_pct: f64| {
        json!({
            "meters": {
                "claude": {
                    "as_of": now.to_rfc3339(),
                    "ok": true,
                    "stale": false,
                    "five_hour": {
                        "pct": five_h_pct,
                        "window_min": 300,
                        "resets_at": (now + chrono::Duration::minutes(240)).to_rfc3339()
                    },
                    "seven_day": {
                        "pct": 70.0,
                        "window_min": 10_080,
                        "resets_at": (now + chrono::Duration::days(6)).to_rfc3339()
                    }
                }
            }
        })
    };
    let load_effective = || {
        let toggles = ToggleStore::new(&daemon).load().unwrap();
        let config: Value =
            serde_json::from_slice(&fs::read(skill.join("config.json")).unwrap()).unwrap();
        let mut modes = json!({});
        crate::runtime::overlay_persisted_pacing_modes(&mut modes, &config, Some(&toggles));
        (toggles, modes)
    };

    // 1. Overview turns on Burn for claude (sets provider_pacing + legacy burn_mode alias)
    //    with a 99% hard_cap_pct. The saved cap applies up to the 95% global cap.
    post(
        "/v1/toggles",
        &json!({
            "provider_pacing": {"claude": {"mode": "burn", "hard_cap_pct": 99}},
            "burn_mode": {"anthropic": true}
        }),
    );
    let (toggles, modes) = load_effective();
    assert!(toggles.providers["claude"].burn_mode);
    assert!(burn_raises_quota_cap(&modes, Some(&toggles), "claude"));
    for (used, expected) in [(94.9, ProviderGateDecision::Allow), (95.0, ProviderGateDecision::Hold)] {
        assert_eq!(
            pacing_gate_with_toggles(&over_pace_status(used), &modes, Some(&toggles), "claude"),
            expected
        );
    }
    assert_eq!(
        stream_concurrency(
            &over_pace_status(30.0),
            &modes,
            &Value::Null,
            Some(&toggles),
            "claude",
            false,
            now
        ),
        StreamConcurrency::Parallel
    );

    // 2. Switch to never_hold_auto via /v1/providers/pacing-mode: burn_mode clears,
    //    the saved cap stays, and over-pace runs Serial.
    post(
        "/v1/providers/pacing-mode",
        &json!({"provider_id": "anthropic", "mode": "never_hold_auto"}),
    );
    let (toggles, modes) = load_effective();
    assert!(!toggles.providers["claude"].burn_mode);
    assert!(!burn_raises_quota_cap(&modes, Some(&toggles), "claude"));
    assert!(!burn_requests_parallel(&modes, Some(&toggles), "claude"));
    assert_eq!(
        pacing_gate_with_toggles(&over_pace_status(94.9), &modes, Some(&toggles), "claude"),
        ProviderGateDecision::Allow
    );
    assert_eq!(
        pacing_gate_with_toggles(&over_pace_status(95.0), &modes, Some(&toggles), "claude"),
        ProviderGateDecision::Hold
    );
    assert_eq!(
        stream_concurrency(
            &over_pace_status(30.0),
            &modes,
            &Value::Null,
            Some(&toggles),
            "claude",
            false,
            now
        ),
        StreamConcurrency::Serial
    );

    // 3. Re-enable Overview burn, then switch to normal via /v1/providers/pacing-mode:
    //    burn_mode clears, the saved cap stays and Normal concurrency is restored.
    post(
        "/v1/toggles",
        &json!({
            "provider_pacing": {"claude": {"mode": "burn"}},
            "burn_mode": {"anthropic": true}
        }),
    );
    assert!(ToggleStore::new(&daemon).load().unwrap().providers["claude"].burn_mode);
    post(
        "/v1/providers/pacing-mode",
        &json!({"provider_id": "anthropic", "mode": "normal"}),
    );
    let (toggles, modes) = load_effective();
    assert!(!toggles.providers["claude"].burn_mode);
    assert!(!burn_raises_quota_cap(&modes, Some(&toggles), "claude"));
    assert!(!burn_requests_parallel(&modes, Some(&toggles), "claude"));
    assert_eq!(
        pacing_gate_with_toggles(&over_pace_status(95.0), &modes, Some(&toggles), "claude"),
        ProviderGateDecision::Hold
    );
    assert_eq!(
        stream_concurrency(
            &over_pace_status(30.0),
            &modes,
            &Value::Null,
            Some(&toggles),
            "claude",
            false,
            now
        ),
        StreamConcurrency::Normal
    );

    // 4. Respects same_provider (local never clears bonsai) and explicit burn_mode=true in same patch.
    post(
        "/v1/toggles",
        &json!({"providers": {"bonsai": {"burn_mode": true}, "qwen4": {"burn_mode": true}}}),
    );
    post(
        "/v1/toggles",
        &json!({"provider_pacing": {"local": {"mode": "normal"}}}),
    );
    let after_local = ToggleStore::new(&daemon).load().unwrap();
    assert!(after_local.providers["bonsai"].burn_mode);
    assert!(!after_local.providers["qwen4"].burn_mode);

    post(
        "/v1/toggles",
        &json!({
            "provider_pacing": {"claude": {"mode": "normal"}},
            "providers": {"claude": {"burn_mode": true}}
        }),
    );
    assert!(ToggleStore::new(&daemon).load().unwrap().providers["claude"].burn_mode);

    post(
        "/v1/toggles",
        &json!({"provider_pacing": {"claude": {"mode": null}}}),
    );
    assert!(!ToggleStore::new(&daemon).load().unwrap().providers["claude"].burn_mode);

    let _ = fs::remove_dir_all(root);
}
