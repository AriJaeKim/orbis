use fw_core::pacing::*;
use serde_json::{Value, json};
fn row(window: &str, pct: f64) -> Value {
    json!({"provider":"sample","account":"Straße","meter":"quota","window":window,
    "window_minutes":60,"reset_at":2800,"observed_at":950,"freshness":"fresh","usage_state":"known","usage_percent":pct,"usage_upper_pct":pct})
}
#[test]
fn casefold_duplicates_required_and_precedence() {
    let a = row("hour", 10.);
    let mut b = a.clone();
    b["account"] = "STRASSE".into();
    let mut missing = row("week", 30.);
    missing["account"] = "other".into();
    let list = json!([a, b, row("day", 99.)]);
    let result = pacing(&list, 1000., 50., Some(&json!([missing])));
    assert_eq!(result.level, "hold");
    assert_eq!(result.meters[0]["reason"], "invalid_or_duplicate_identity");
    assert_eq!(result.meters[1]["reason"], "invalid_or_duplicate_identity");
    assert_eq!(result.meters[3]["reason"], "missing_required_meter");
    assert_eq!(
        pacing(&list, 1000., 50., Some(&json!([a, b]))).reason,
        Some("invalid_required_meters")
    );
    assert_eq!(
        pacing(&json!([a]), 1000., 50., Some(&json!([b]))).level,
        "normal"
    );
    assert_eq!(pacing(&json!([a, null]), 1000., 50., None).level, "unknown");
}
#[test]
fn bounds_freshness_and_sixty_second_grace() {
    let mut r = row("hour", 98.);
    r["reset_at"] = 4660.into();
    let p = |r: &Value| pacing(&json!([r]), 1000., 50., None);
    assert_eq!(p(&r).level, "normal");
    r["reset_at"] = 4661.into();
    assert_eq!(p(&r).level, "unknown");
    for (k, bad) in [
        ("reset_at", json!(1000)),
        ("observed_at", json!(1001)),
        ("observed_at", json!(949)),
        ("window_minutes", json!(0)),
        ("usage_percent", json!(true)),
        ("usage_percent", json!(-1)),
        ("usage_percent", json!(100.1)),
        ("freshness", json!("expired")),
        ("usage_state", json!("unknown")),
    ] {
        let mut r = row("hour", 98.);
        r[k] = bad;
        assert_eq!(p(&r).level, "unknown", "{k}");
    }
    let r = row("hour", 97.);
    let result = p(&r);
    assert_eq!(result.meters[0]["hours_to_reset"].as_f64(), Some(0.5));
    assert_eq!(
        result.meters[0]["allowance_pct_per_hour"].as_f64(),
        Some(4.)
    );
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(pacing(&json!([r]), v, 50., None).level, "unknown");
        assert_eq!(pacing(&json!([r]), 1000., v, None).level, "unknown")
    }
}
#[test]
fn meter_display_matches_python_rounding_and_observation_clock() {
    let inputs = [
        [2.25, 0., 6000., 100., 25.],
        [2.35, 0., 6000., 100., 25.],
        [2.55, 0., 6000., 100., 25.],
        [0., 10., 6070., 100., 100.],
        [0., 10., 6071., 100., 100.],
        [50., 100., 100., 5., 100.],
        [0., 50., 100., 1., 70.],
        [40., 30., 60., 1., 30.],
        [39.9, 30., 60., 1., 30.],
        [50., 30., 60., 1., 50.],
        [50., 30., 60., 1., 29.],
    ];
    let expected = json!([
      {
        "elapsed_pct": 0.0,
        "gap_pts": 2.2,
        "level": "over"
      },
      {
        "elapsed_pct": 0.0,
        "gap_pts": 2.4,
        "level": "over"
      },
      {
        "elapsed_pct": 0.0,
        "gap_pts": 2.5,
        "level": "over"
      },
      {
        "elapsed_pct": 0.0,
        "gap_pts": 0.0,
        "level": "on"
      },
      {
        "elapsed_pct": null,
        "gap_pts": null,
        "level": "unknown"
      },
      {
        "elapsed_pct": null,
        "gap_pts": null,
        "level": "unknown"
      },
      {
        "elapsed_pct": 16.7,
        "gap_pts": -16.7,
        "level": "under"
      },
      {
        "elapsed_pct": 50.0,
        "gap_pts": -10.0,
        "level": "on"
      },
      {
        "elapsed_pct": 50.0,
        "gap_pts": -10.1,
        "level": "under"
      },
      {
        "elapsed_pct": 50.0,
        "gap_pts": 0.0,
        "level": "on"
      },
      {
        "elapsed_pct": null,
        "gap_pts": null,
        "level": "unknown"
      }
    ]);
    for ([u, s, r, m, n], v) in inputs.into_iter().zip(expected.as_array().unwrap()) {
        assert_eq!(serde_json::to_value(meter_pace(u, s, r, m, n)).unwrap(), *v)
    }
    for bad in [f64::NAN, f64::NEG_INFINITY, f64::INFINITY, 100.1, -0.01] {
        assert_eq!(meter_pace(bad, 1., 60., 1., 1.).level, "unknown")
    }
}
#[test]
fn null_five_hour_and_reset_passed_saved_rows() {
    let rows = json!([
      {
        "provider": "anthropic",
        "account": "sample",
        "agent": null,
        "model": null,
        "meter": "claude",
        "window": "five_hour",
        "source_window": "five_hour",
        "window_minutes": 300,
        "reset_at": null,
        "observed_at": 995,
        "received_at": 996,
        "freshness": "fresh",
        "usage_percent": null,
        "usage_state": "unknown",
        "tokens": {
          "input": null,
          "output": null,
          "cached": null,
          "reasoning": null
        },
        "provenance": "claude_statusline",
        "confidence": "unknown"
      },
      {
        "provider": "anthropic",
        "account": "sample",
        "agent": null,
        "model": null,
        "meter": "claude",
        "window": "weekly",
        "source_window": "seven_day",
        "window_minutes": 10080,
        "reset_at": 2000,
        "observed_at": 995,
        "received_at": 996,
        "freshness": "fresh",
        "usage_percent": 22,
        "usage_state": "known",
        "tokens": {
          "input": null,
          "output": null,
          "cached": null,
          "reasoning": null
        },
        "provenance": "claude_statusline",
        "confidence": "source_reported"
      },
      {
        "provider": "openai",
        "account": "local-scope",
        "meter": "codex",
        "window": "five_hour",
        "window_minutes": 300,
        "usage_percent": 4,
        "exposed": true,
        "usage_state": "known",
        "freshness": "unknown",
        "observed_at": 995.0,
        "reset_at": 2000.0
      },
      {
        "provider": "openai",
        "account": "local-scope",
        "meter": "codex",
        "window": "weekly",
        "window_minutes": 10080,
        "usage_percent": null,
        "exposed": false,
        "usage_state": "unknown",
        "freshness": "fresh",
        "observed_at": 995.0,
        "reset_at": null
      }
    ]);
    let result = pacing(&rows, 1000., 50., None);
    assert_eq!(result.level, "unknown");
    assert_eq!(result.meters.len(), 4);
    assert_eq!(result.meters[0]["level"], "unknown");
    assert_eq!(result.meters[1]["level"], "normal");
    assert_eq!(result.meters[2]["level"], "unknown");
}
#[test]
fn spend_uses_longest_first_tie_and_deadline() {
    let mut short = row("short", 0.);
    short["window_minutes"] = 30.into();
    let mut a = row("long", 1.);
    a["usage_upper_pct"] = 5.into();
    let b = row("tie", 80.);
    let mut c = json!({"scope_complete":true,"meters":[short,a,b]});
    let got = spend_gap(&c, 1000., 50., 0.).unwrap();
    assert_eq!(got.gap_pp, 44.5);
    assert_eq!(got.left_pp, 49.5);
    assert_eq!(got.reset_in_s, 1800.);
    assert_eq!(spend_gap(&c, 1000., 50., 1800.).unwrap().gap_pp, 94.);
    assert!(spend_gap(&c, 1000., 50., 3600.).is_none());
    c["meters"][2]["observed_at"] = 0.into();
    assert!(spend_gap(&c, 1000., 50., 0.).is_none());
    c["scope_complete"] = false.into();
    assert!(spend_gap(&c, 1000., 50., 0.).is_none());
}
