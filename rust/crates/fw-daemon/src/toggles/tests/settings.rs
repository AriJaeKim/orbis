use super::*;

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
    assert_eq!(store.load().unwrap().auto_delegation, patch.auto_delegation);

    for invalid in [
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
    let body = json!({"maximize_usage": settings}).to_string();
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let bearer = bearer();
    let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), body.len());
    let request = req_bytes("POST", TOGGLES_PATH, &headers, body.as_bytes());
    let response = route_with_toggles(&request, &snap, Some(&store), Some(&bearer), at_now());
    assert_eq!(response.status, 200);
    let reopened = ToggleStore::new(&root);
    let request = req_bytes("GET", TOGGLES_PATH, &auth_hdr(), b"");
    let response = route_with_toggles(&request, &snap, Some(&reopened), Some(&bearer), at_now());
    assert_eq!(
        parsed_body(&response)["toggles"]["maximize_usage"],
        settings
    );
    fs::remove_dir_all(root).unwrap();
}
