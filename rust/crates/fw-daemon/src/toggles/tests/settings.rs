use super::*;

#[test]
fn dashboard_engine_apply_round_trips_and_rejects_form_data() {
    let store = ToggleStore::new(temp_root("dashboard-engine"));
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let send = |body: &Value| {
        let bytes = body.to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bytes.len());
        route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &headers, bytes.as_bytes()),
            &snap,
            Some(&store),
            Some(&bearer()),
            at_now(),
        )
    };
    let mut body = json!({"pq_tls":"hybrid_preferred", "engine_settings":{
        "disk_free_gb":50, "tailscale_enabled":true, "tailscale_hosts":"pc.tail.ts.net",
        "phone_https_bridge":false, "parallel_streams":null,
        "slot_refill":{"enabled":true,"min_active_streams":2,"max_active_streams":4,"max_ram_pct":80},
        "limits":{"max_concurrent_agents":null,"max_open_prs":5,"max_backlog_items":null}
    }});
    assert_eq!(send(&body).status, 200);
    let saved = store.load().unwrap();
    assert_eq!(
        serde_json::to_value(&saved.engine_settings).unwrap(),
        body["engine_settings"]
    );
    for (key, value) in [
        ("disk_free_gb", json!(501)),
        ("tailscale_hosts", json!("workstation.example.com")),
        ("controls", json!({"#automationEdit":"private"})),
        ("parallel_streams", json!(0)),
    ] {
        let mut bad = body.clone();
        bad["engine_settings"][key] = value;
        assert_eq!(send(&bad).status, 400);
        assert_eq!(store.load().unwrap(), saved);
    }
    for (key, value) in [
        ("future_option", json!(true)),
        ("max_active_streams", json!(1)),
        ("max_active_streams", json!(100_001)),
        ("max_ram_pct", json!(9)),
        ("max_ram_pct", json!(96)),
        ("max_ram_pct", json!(80.5)),
        ("max_ram_pct", json!("80")),
        ("max_open_prs", json!(30)),
    ] {
        let mut bad = body.clone();
        bad["engine_settings"]["slot_refill"][key] = value;
        assert_eq!(send(&bad).status, 400);
        assert_eq!(store.load().unwrap(), saved);
    }
    for (max, ram, open_prs) in [
        (json!(2), 10, json!(1)),
        (json!(100_000), 95, json!(30)),
        (json!(4), 85, json!(100)),
        (Value::Null, 90, Value::Null),
    ] {
        body["engine_settings"]["limits"]["max_open_prs"] = open_prs.clone();
        let refill = &mut body["engine_settings"]["slot_refill"];
        refill["max_active_streams"] = max.clone();
        refill["max_ram_pct"] = json!(ram);
        assert_eq!(send(&body).status, 200);
        let saved_engine = store.load().unwrap().engine_settings.unwrap();
        let loaded = json!(saved_engine.slot_refill);
        assert_eq!(loaded["max_active_streams"], max);
        assert_eq!(loaded["max_ram_pct"], ram);
        assert_eq!(json!(saved_engine.limits.max_open_prs), open_prs);
    }
    for (sent, status) in [(json!(30_001), 400), (json!(-1), 400), (json!("5"), 400), (json!(5_000), 200)] {
        body["engine_settings"]["prefix_stagger_ms"] = sent;
        assert_eq!(send(&body).status, status);
    }
    assert_eq!(store.load().unwrap().engine_settings.unwrap().prefix_stagger_ms, Some(5_000));
    body["engine_settings"]["prefix_stagger_ms"] = Value::Null;
    assert_eq!(send(&body).status, 200);
    assert_eq!(store.load().unwrap().engine_settings.unwrap().prefix_stagger_ms, None);
    body["engine_settings"]["disk_free_gb"] = Value::Null;
    assert_eq!(send(&body).status, 200);
    assert_eq!(
        store.load().unwrap().engine_settings.unwrap().disk_free_gb,
        None
    );
}

#[test]
fn slot_refill_burn_min_streams_http_round_trips_and_validates() {
    let store = ToggleStore::new(temp_root("dashboard-engine-burn-min"));
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let send = |body: &Value| {
        let bytes = body.to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bytes.len());
        route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &headers, bytes.as_bytes()),
            &snap,
            Some(&store),
            Some(&bearer()),
            at_now(),
        )
    };
    let engine_with = |max_streams: Value, burn_min: Value| {
        json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
            "phone_https_bridge":false, "parallel_streams":null,
            "slot_refill":{
                "enabled":true,
                "min_active_streams":1,
                "max_active_streams":max_streams,
                "burn_min_streams":burn_min,
                "max_ram_pct":85
            },
            "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
        }})
    };

    // Set burn_min_streams to 3, then explicit 1, then clear to null.
    for (burn_val, expected) in [
        (json!(3), std::num::NonZeroU32::new(3)),
        (json!(1), std::num::NonZeroU32::new(1)),
        (Value::Null, None),
    ] {
        let resp = send(&engine_with(json!(4), burn_val.clone()));
        assert_eq!(resp.status, 200, "burn_min_streams={burn_val}");
        let loaded = store.load().unwrap().engine_settings.unwrap().slot_refill;
        assert_eq!(loaded.burn_min_streams, expected);
    }

    // Seed burn_min_streams = 3, then reject > max_active_streams and 0 with HTTP 400.
    assert_eq!(send(&engine_with(json!(4), json!(3))).status, 200);
    let saved = store.load().unwrap();
    for bad in [json!(5), json!(0), json!(100_001)] {
        let resp = send(&engine_with(json!(4), bad.clone()));
        assert_eq!(resp.status, 400, "burn_min_streams={bad}");
        assert_eq!(store.load().unwrap(), saved);
    }
}

#[test]
fn future_toggle_fields_are_tolerated_only_on_disk() {
    let mut state = json!(ToggleState::default());
    state["engine_settings"] = json!(super::super::state::EngineSettings::default());
    state["maximize_usage"] = json!({
        "enabled": true, "modules": MaximizeUsageModules::default(),
        "cache_quote": {"provider":"lab","model":"tiny","next_turn_probability":0.9,
            "refresh_output_tokens":1,"input_usd_per_token":0.01,
            "cache_read_usd_per_token":0.001,"output_usd_per_token":0.02}
    });
    let patch = |settings: &Value| {
        let body = json!({"maximize_usage": settings});
        parse_toggle_patch(body.to_string().as_bytes())
    };
    assert!(patch(&state["maximize_usage"]).is_ok());
    state["maximize_usage"]["cache_quote"]["cache_ttl_secs"] = json!(301);
    assert!(patch(&state["maximize_usage"]).is_err());
    state["maximize_usage"]["cache_quote"]["cache_ttl_secs"] = json!(3600);
    assert!(patch(&state["maximize_usage"]).is_ok());
    state["engine_settings"]["slot_refill"]["future_option"] = json!(true);
    state["maximize_usage"]["cache_quote"]["future_rate"] = json!(1);
    assert!(patch(&state["maximize_usage"]).is_err());
    let loaded: ToggleState = serde_json::from_value(state).unwrap();
    assert_eq!(loaded.maximize_usage.unwrap().cache_quote.unwrap().model, "tiny");
    assert_eq!(loaded.engine_settings.unwrap().slot_refill.min_active_streams.get(), 1);
}

#[test]
fn engine_numeric_limits_match_dashboard_ceiling() {
    let mut body = json!({"engine_settings":{
        "disk_free_gb":null, "tailscale_enabled":true, "tailscale_hosts":"",
        "phone_https_bridge":false, "parallel_streams":100_000,
        "slot_refill":{"enabled":true,"min_active_streams":100_000},
        "limits":{"max_concurrent_agents":100_000,"max_open_prs":100_000,"max_backlog_items":100_000}
    }});
    let validate = |body: &Value| {
        serde_json::from_value::<TogglePatch>(body.clone())
            .unwrap()
            .validate()
    };
    validate(&body).unwrap();
    for path in [
        "/parallel_streams",
        "/slot_refill/min_active_streams",
        "/limits/max_concurrent_agents",
        "/limits/max_open_prs",
        "/limits/max_backlog_items",
    ] {
        let field = format!("/engine_settings{path}");
        *body.pointer_mut(&field).unwrap() = json!(100_001);
        assert!(validate(&body).is_err(), "{path}");
        *body.pointer_mut(&field).unwrap() = json!(100_000);
    }
}

#[test]
fn pace_goal_round_trip_and_bounds() {
    let mut body = json!({"pace_goal":{"selected":0,"profiles":[
        {"name":"Optimal","strategy":"optimal","weight":75,"budget_usd":0}
    ]}});
    let patch = parse_toggle_patch(body.to_string().as_bytes())
        .ok()
        .unwrap();
    let store = ToggleStore::new(temp_root("fw-pace-goal"));
    store.apply_patch(&patch, 1).unwrap();
    assert_eq!(store.load().unwrap().pace_goal, patch.pace_goal);
    body["pace_goal"]["profiles"][0]["weight"] = json!(101);
    assert!(parse_toggle_patch(body.to_string().as_bytes()).is_err());
}

#[test]
fn auto_delegation_round_trip_and_bounds() {
    let store = ToggleStore::new(temp_root("fw-auto-delegation"));
    let valid = json!({
        "auto_delegation": {
            "enabled": true,
            "mode": "full",
            "max_streams": "12",
            "agent_count": "auto"
        }
    });
    let patch = parse_toggle_patch(valid.to_string().as_bytes()).unwrap();
    store.apply_patch(&patch, 1).unwrap();
    assert_eq!(
        serde_json::to_value(store.load().unwrap().auto_delegation).unwrap(),
        valid["auto_delegation"]
    );

    // Another client disables delegation and changes the agent count before
    // the original client submits its stream-only edit.
    for edit in [
        json!({"enabled": false, "mode": "off", "agent_count": "9"}),
        json!({"max_streams": "3"}),
    ] {
        let patch = parse_toggle_patch(json!({"auto_delegation": edit}).to_string().as_bytes()).unwrap();
        store.apply_patch(&patch, 2).unwrap();
    }
    assert_eq!(
        serde_json::to_value(store.load().unwrap().auto_delegation).unwrap(),
        json!({"enabled": false, "mode": "off", "agent_count": "9", "max_streams": "3"})
    );

    for invalid in [
        json!({"auto_delegation": {}}),
        json!({"auto_delegation": {"mode": "off"}}),
        json!({"auto_delegation": {"enabled": false}}),
        json!({"auto_delegation": {"max_streams": null}}),
        json!({"auto_delegation": {"enabled": true, "mode": "off", "max_streams": "auto", "agent_count": "auto"}}),
        json!({"auto_delegation": {"enabled": false, "mode": "smart", "max_streams": "auto", "agent_count": "auto"}}),
        json!({"auto_delegation": {"enabled": true, "mode": "bogus", "max_streams": "auto", "agent_count": "auto"}}),
        json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "0", "agent_count": "auto"}}),
        json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "65", "agent_count": "auto"}}),
        json!({"auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "auto", "agent_count": "unlimited"}}),
    ] {
        assert!(parse_toggle_patch(invalid.to_string().as_bytes()).is_err());
    }
}

#[test]
fn build_tempo_round_trip_and_bounds() {
    let store = ToggleStore::new(temp_root("fw-build-tempo"));
    for tempo in ["safe", "fast"] {
        let patch =
            parse_toggle_patch(json!({"build_tempo": tempo}).to_string().as_bytes()).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        assert_eq!(store.load().unwrap().build_tempo.as_deref(), Some(tempo));
    }
    assert!(parse_toggle_patch(json!({"build_tempo": "turbo"}).to_string().as_bytes()).is_err());
}

#[test]
fn mcp_manager_wave_maximize_usage_round_trips_through_toggles() {
    let root = temp_root("fw-maximize-usage");
    let store = ToggleStore::new(&root);
    assert!(store.load().unwrap().maximize_usage.is_none());
    let settings = json!({
        "enabled": false,
        "modules": {
            "kickoff": true, "glidePath": true, "endBurn": false,
            "cacheBatch": true, "spillover": false
        }
    });
    let body = json!({"maximize_usage": settings, "expected_maximize_usage": null}).to_string();
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let bearer = bearer();
    let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), body.len());
    let request = req_bytes("POST", TOGGLES_PATH, &headers, body.as_bytes());
    let response = route_with_toggles(&request, &snap, Some(&store), Some(&bearer), at_now());
    assert_eq!(response.status, 200);
    // A second first-time writer can no longer replace the newly stored value.
    let stale = route_with_toggles(&request, &snap, Some(&store), Some(&bearer), at_now());
    assert_eq!(stale.status, 409);
    let reopened = ToggleStore::new(&root);
    let request = req_bytes("GET", TOGGLES_PATH, &auth_hdr(), b"");
    let response = route_with_toggles(&request, &snap, Some(&reopened), Some(&bearer), at_now());
    assert_eq!(
        parsed_body(&response)["toggles"]["maximize_usage"],
        settings
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn maximize_usage_pacing_routes_compute_glide_and_preserve_unknown() {
    let root = temp_root("maximize-routes");
    let store = ToggleStore::new(&root);
    let now = at_now();
    let obs = now.timestamp();
    let mut status = json!({"meters":{"codex":{"ok":true,"as_of":obs,
        "primary":{"pct":20,"window_min":300,"resets_at_epoch":obs+3600},
        "secondary":{"pct":25,"window_min":10080,"resets_at_epoch":obs+302400}
    }}});
    let read = |path: &str, status: &Value| {
        let providers = json!({});
        let snap = Snapshot {
            status: &status.clone().into(),
            providers: &providers,
        };
        let request = req_bytes("GET", path, &auth_hdr(), b"");
        let response = route_with_toggles(&request, &snap, Some(&store), Some(&bearer()), now);
        assert_eq!(response.status, 200);
        parsed_body(&response)["pacing"].clone()
    };
    assert!(read("/v1/pacing", &status).get("maximize_usage").is_none());
    let patch = serde_json::from_value(json!({
        "maximize_usage":{"enabled":true,"modules":{
            "kickoff":false,"glidePath":true,"endBurn":false,"cacheBatch":false,"spillover":false}},
        "burn_mode":{"codex":true},"burn_mode_models":{"gpt-6.2-sol":false}
    }))
    .unwrap();
    store.apply_patch(&patch, now.timestamp_millis()).unwrap();
    for path in ["/v1/pacing", "/v1/dashboard/snapshot"] {
        let view = read(path, &status);
        let plan = &view["maximize_usage"]["codex"];
        assert_eq!(
            plan["levers"][1]["action"]["weekly_glide_path"]["gap_pct"], -25.0,
            "{plan}"
        );
        let rows = view["pace_models"].as_array().unwrap();
        assert!(rows.iter().any(|r| r["provider"] == "qwen4" && r["tier"] == "light"));
        let burn = |id: &str| rows.iter().find(|r| r["model"] == id).unwrap()["burn_mode"].clone();
        assert_eq!(burn("gpt-6.2-sol"), false);
        assert_eq!(burn("gpt-6-luna"), true);
    }
    status["meters"]["codex"]["stale"] = json!(true);
    assert_eq!(
        read("/v1/pacing", &status)["maximize_usage"]["codex"]["status"],
        "unknown"
    );
}

#[test]
fn project_pool_settings_round_trip_survive_older_clients_and_reject_invalid_values() {
    let store = ToggleStore::new(temp_root("project-pool-settings"));
    let (status, providers) = snap_values();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let send = |refill: Value| {
        let bytes = json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
            "phone_https_bridge":false, "parallel_streams":null, "slot_refill":refill,
            "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
        }}).to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bytes.len());
        route_with_toggles(
            &req_bytes("POST", "/v1/toggles", &headers, bytes.as_bytes()),
            &snap, Some(&store), Some(&bearer()), at_now(),
        ).status
    };
    let refill = |pools: Value| json!({"enabled":true,"min_active_streams":2,"project_pools":pools});
    let saved = || json!(store.load().unwrap().engine_settings.unwrap().slot_refill)["project_pools"].clone();
    let full = json!([{"project_id":"pmh-sidekick","label":"PMH Sidekick","enabled":true,"min_workers":1,
        "max_workers":null,"priority_weight":250,"stretch_enabled":false,"preferred_hosts":["desktop-1"],
        "refill_mode":"always"}]);
    assert_eq!(send(refill(full.clone())), 200);
    // The default mode is accepted but not written, so 0.6.0 can still read the settings.
    let mut stored = full;
    stored[0].as_object_mut().unwrap().remove("refill_mode");
    assert_eq!(saved(), stored);
    for bad in [
        json!([{"project_id":"orbis","max_worker":2}]),
        json!([{"project_id":"Orbis"}]),
        json!([{"project_id":"orbis"},{"project_id":"orbis"}]),
        json!([{"project_id":"orbis","min_workers":3,"max_workers":2}]),
        json!([{"project_id":"orbis","priority_weight":0}]),
        json!([{"label":"No ID"}]),
        json!({"project_id":"orbis"}),
    ] {
        assert_eq!(send(refill(bad.clone())), 400, "{bad}");
        assert_eq!(saved(), stored);
    }
    assert_eq!(send(json!({"enabled":false,"min_active_streams":3})), 200);
    assert_eq!(saved(), stored, "a client without pool support must not remove them");
    assert_eq!(send(refill(json!([{"project_id":"orbis"}]))), 200);
    assert_eq!(saved()[0]["priority_weight"], 100);
    assert_eq!(send(refill(json!([]))), 200);
    assert_eq!(store.load().unwrap().engine_settings.unwrap().slot_refill.pools(), []);

    let guards = |list: Value| json!({"enabled":true,"min_active_streams":2,"host_guards":list});
    let kept = || json!(store.load().unwrap().engine_settings.unwrap().slot_refill)["host_guards"].clone();
    let list = json!([{"host":"*","max_cpu_pct":85,"max_ram_pct":80},{"host":"tower","max_cpu_pct":90,"max_ram_pct":null},
        {"host":"laptop","max_cpu_pct":95,"max_ram_pct":null}]);
    assert_eq!(send(guards(list.clone())), 200);
    for bad in [
        json!([{"host":"tower","max_cpu":90}]),
        json!([{"host":"tower"}]),
        json!([{"host":"tower","max_cpu_pct":101}]),
        json!([{"host":"tower","max_cpu_pct":90},{"host":"Tower","max_cpu_pct":95}]),
    ] {
        assert_eq!(send(guards(bad.clone())), 400, "{bad}");
    }
    assert_eq!(send(json!({"enabled":false,"min_active_streams":3})), 200);
    assert_eq!(kept(), list, "a client without guard support must not remove them");
    assert_eq!(send(guards(json!([]))), 200);
    assert_eq!(kept(), json!([]));
}

#[test]
fn project_pool_patch_preserves_saved_refill_mode_when_older_client_omits_it() {
    let store = ToggleStore::new(temp_root("project-pool-refill-mode-compat"));
    let (status, providers) = snap_values();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let patch = |pools: Value| {
        let bytes = json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
            "phone_https_bridge":false, "parallel_streams":null,
            "slot_refill":{"enabled":true,"min_active_streams":2,"project_pools":pools},
            "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
        }})
        .to_string();
        let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bytes.len());
        route_with_toggles(
            &req_bytes("PATCH", "/v1/toggles", &headers, bytes.as_bytes()),
            &snap, Some(&store), Some(&bearer()), at_now(),
        )
        .status
    };
    let saved = || json!(store.load().unwrap().engine_settings.unwrap().slot_refill)["project_pools"].clone();

    assert_eq!(patch(json!([{"project_id":"orbis","label":"Orbis","refill_mode":"burn_until_on_pace"}])), 200);
    assert_eq!(saved()[0]["refill_mode"], "burn_until_on_pace");

    // Older client updates label/priority without sending `refill_mode`; saved mode must survive.
    assert_eq!(patch(json!([
        {"project_id":"orbis","label":"Orbis Updated","priority_weight":200},
        {"project_id":"elnath","label":"Elnath"}
    ])), 200);
    assert_eq!(saved()[0]["label"], "Orbis Updated");
    assert_eq!(saved()[0]["refill_mode"], "burn_until_on_pace");
    // The default mode is not written.
    assert_eq!(saved()[1].get("refill_mode"), None);

    // Explicit `refill_mode: "always"` clears it back to always.
    assert_eq!(patch(json!([{"project_id":"orbis","label":"Orbis","refill_mode":"always"}])), 200);
    assert_eq!(saved()[0].get("refill_mode"), None);
    assert_eq!(store.load().unwrap().engine_settings.unwrap().slot_refill.pools()[0].refill_mode,
        fw_core::elastic_pools::RefillMode::Always);
}
