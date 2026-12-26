use super::*;

const NOW: f64 = 1_800_000_000.0;

fn balance_meter(window: &str, minutes: u32) -> Value {
    json!({
        "provider": "openai", "account": "local", "meter": "codex", "window": window,
        "usage_percent": 23, "usage_upper_pct": 24, "task_cost_upper_pct": 1,
        "usage_state": "known", "freshness": "fresh", "observed_at": NOW,
        "reset_at": NOW + 3600.0, "window_minutes": minutes, "window_is_fixed": true
    })
}

fn balance_row(candidate: &Value) -> Value {
    evaluate_candidate_row("openai", candidate.as_object(), NOW, 1800., false, false).0
}

#[test]
fn complete_scope_requires_the_plans_actual_windows() {
    let weekly = balance_meter("weekly", 10080);
    let short = balance_meter("five_hour", 300);
    let mut candidate = json!({
        "provider": "openai", "plan": "plus", "scope_complete": true,
        "meters": [weekly, short]
    });
    assert_eq!(balance_row(&candidate)["known"], true);
    for meters in [
        json!([weekly]),
        json!([short]),
        json!([weekly, short, short]),
        json!([weekly, balance_meter("five_hour", 301)]),
        json!([weekly, balance_meter("other", 300)]),
        json!([weekly, weekly]),
    ] {
        candidate["meters"] = meters;
        let row = balance_row(&candidate);
        assert_eq!(row["known"], false, "{candidate}");
        assert_eq!(row["reason"], "incomplete_data");
        assert!(row["used_pct"].is_null());
    }
    candidate["meters"] = json!([weekly, short]);
    for plan in [Value::Null, json!("unknown"), json!("prolite")] {
        candidate["plan"] = plan;
        assert_eq!(balance_row(&candidate)["state"], "unknown");
    }
}

#[test]
fn weekly_only_balance_requires_consistent_plan_evidence() {
    let mut candidate = json!({
        "provider": "openai", "plan": "pro", "scope_complete": true,
        "meters": [balance_meter("weekly", 10080)]
    });
    assert_eq!(balance_row(&candidate)["known"], false);
    candidate["five_hour_applicable"] = json!(false);
    let row = balance_row(&candidate);
    assert_eq!(row["known"], true);
    assert_eq!(row["five_hour_applicable"], false);
    assert!(row["line"]
        .as_str()
        .unwrap()
        .contains("five_hour=not_applicable"));
    candidate["plan"] = json!("plus");
    assert_eq!(balance_row(&candidate)["known"], false);
    candidate["plan"] = json!("prolite");
    assert_eq!(balance_row(&candidate)["known"], true);
    candidate["meters"]
        .as_array_mut()
        .unwrap()
        .push(balance_meter("five_hour", 300));
    assert_eq!(balance_row(&candidate)["known"], false);
}

fn live_codex() -> Value {
    json!({"updated_at": NOW, "meters": {"codex": {
        "ok": true, "stale": false, "as_of": NOW, "checked_at": NOW,
        "primary": {"window_min": 10080, "pct": 37, "resets_at_epoch": NOW + 86400.0}
    }}})
}

fn live_row(doc: &Value) -> Value {
    let candidates = live_candidates(doc.as_object().unwrap(), NOW);
    let candidate = candidates.first().and_then(Value::as_object);
    evaluate_candidate_row("openai", candidate, NOW, 1800., false, true).0
}

#[test]
fn live_weekly_only_needs_a_fresh_uncontradicted_boolean() {
    let mut doc = live_codex();
    assert_eq!(live_row(&doc)["known"], false);
    for flag in [json!(true), json!("false"), Value::Null] {
        doc["meters"]["codex"]["five_hour_applicable"] = flag;
        assert_eq!(live_row(&doc)["known"], false);
    }
    doc["meters"]["codex"]["five_hour_applicable"] = json!(false);
    let row = live_row(&doc);
    assert_eq!(row["used_pct"], 37.0);
    assert_eq!(row["five_hour_applicable"], false);
    assert!(crate::compact::pace_text(&json!({"ok": true, "providers": [row]})).contains("5h=n/a"));
    doc["meters"]["codex"]["stale"] = json!(true);
    assert_eq!(live_row(&doc)["known"], false);
    doc["meters"]["codex"]["stale"] = json!(false);
    doc["meters"]["codex"]["session_pct"] = json!(100);
    let row = live_row(&doc);
    assert_eq!(row["known"], false);
    assert!(row.get("five_hour_applicable").is_none());
    doc["meters"]["codex"]["session_pct"] = Value::Null;
    assert_eq!(live_row(&doc)["known"], true);
    doc["meters"]["codex"]["secondary"] =
        json!({"window_min": 300, "pct": 1, "resets_at_epoch": NOW + 600.0});
    assert_eq!(live_row(&doc)["known"], false);
}

#[test]
fn live_weekly_only_rejects_unexpected_slots_in_either_order() {
    let mut doc = live_codex();
    let weekly = doc["meters"]["codex"]["primary"].clone();
    doc["meters"]["codex"]["plan_type"] = json!("pro");
    doc["meters"]["codex"]["five_hour_applicable"] = json!(false);
    for (slot, other) in [("primary", "secondary"), ("secondary", "primary")] {
        doc["meters"]["codex"][slot] = weekly.clone();
        doc["meters"]["codex"][other] = Value::Null;
        assert_eq!(live_row(&doc)["used_pct"], 37.0);
        for unexpected in [
            json!({"window_min": 2880, "pct": 10, "resets_at_epoch": NOW + 600.0}),
            json!({}),
            weekly.clone(),
        ] {
            doc["meters"]["codex"][other] = unexpected;
            let row = live_row(&doc);
            assert_eq!(row["known"], false, "{doc}");
            assert!(row["used_pct"].is_null());
        }
    }
}

#[test]
fn live_codex_requires_boolean_applicability_even_without_a_plan() {
    let mut doc = live_codex();
    doc["meters"]["codex"]["secondary"] =
        json!({"window_min": 300, "pct": 1, "resets_at_epoch": NOW + 600.0});
    assert_eq!(live_row(&doc)["known"], true);
    doc["meters"]["codex"]["five_hour_applicable"] = json!(true);
    assert_eq!(live_row(&doc)["known"], true);
    for flag in [json!("false"), json!("true"), json!(0), Value::Null] {
        doc["meters"]["codex"]["five_hour_applicable"] = flag;
        let row = live_row(&doc);
        assert_eq!(row["known"], false, "{doc}");
        assert_eq!(row["reason"], "incomplete_data");
    }
}

#[test]
fn small_negative_pace_gap_displays_and_serializes_as_positive_zero() {
    let mut doc = live_codex();
    doc["meters"]["codex"]["five_hour_applicable"] = json!(false);
    doc["meters"]["codex"]["primary"]["pct"] = json!(49.49);
    doc["meters"]["codex"]["primary"]["resets_at_epoch"] = json!(NOW + 3.5 * 86400.0);
    let row = live_row(&doc);
    assert_eq!(row["even_pct"], 49.5);
    assert_eq!(row["gap_pts"].to_string(), "0.0");
    assert!(row["line"].as_str().unwrap().contains("gap +0.0"));
    assert!(crate::compact::pace_text(&json!({"ok": true, "providers": [row]})).contains("gap+0.0"));
}

#[test]
fn live_codex_checks_plan_metadata_against_observed_windows() {
    let mut doc = live_codex();
    doc["meters"]["codex"]["plan_type"] = json!("prolite");
    assert_eq!(live_row(&doc)["known"], false);
    doc["meters"]["codex"]["five_hour_applicable"] = json!(false);
    assert_eq!(live_row(&doc)["known"], true);

    doc["meters"]["codex"]
        .as_object_mut()
        .unwrap()
        .remove("five_hour_applicable");
    doc["meters"]["codex"]["secondary"] =
        json!({"window_min": 300, "pct": 1, "resets_at_epoch": NOW + 600.0});
    assert_eq!(live_row(&doc)["known"], false);
    doc["meters"]["codex"]["five_hour_applicable"] = json!(true);
    for plan in [json!("prolite"), json!("unknown"), Value::Null] {
        doc["meters"]["codex"]["plan_type"] = plan;
        let row = live_row(&doc);
        assert_eq!(row["reason"], "incomplete_data", "{doc}");
        assert!(row["used_pct"].is_null());
    }
    for plan in ["plus", "pro"] {
        doc["meters"]["codex"]["plan_type"] = json!(plan);
        assert_eq!(live_row(&doc)["known"], true);
    }
    doc["meters"]["codex"]["five_hour_applicable"] = json!("true");
    assert_eq!(live_row(&doc)["known"], false);
}
