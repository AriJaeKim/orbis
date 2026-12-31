use super::*;
use crate::storage::tests::temp_root;
use std::fs;

#[test]
fn limits_only_skips_worker_but_keeps_live_claude_limits() {
    let skill = temp_root("fw-poll-limits");
    let dir = skill.join("daemon");
    fs::create_dir(&dir).unwrap();
    let config_path = skill.join("config.json");
    let now = epoch_now().floor();
    fs::write(
        dir.join("claude_meter.json"),
        json!({
            "observed_at": now, "written_at": now,
            "rate_limits": {
                "five_hour": {"used_percentage": 15, "resets_at": now + 60.0},
                "seven_day": {"used_percentage": 55, "resets_at": now + 900.0}
            }
        })
        .to_string(),
    )
    .unwrap();
    // No external meter probes in this fixture.
    fs::write(&config_path, r#"{"meters":[],"limits_only":true}"#).unwrap();
    let interval = Duration::from_secs(30);
    let mut poll = Poll::new(&dir, interval);
    assert!(poll.scan.is_none());
    let snapshot = poll.snapshot();
    assert_eq!(snapshot["session_pct"], 15.0);
    assert_eq!(snapshot["weekly_pct"], 55.0);
    assert!(snapshot["weekly_left_m"].is_null());
    assert!(snapshot["snapshot_at"].is_string());
    fs::remove_dir_all(skill).unwrap();
}

#[test]
fn gemini_only_snapshot_uses_observation_time_without_claude_error() {
    let skill = temp_root("fw-poll-gemini");
    let dir = skill.join("daemon");
    fs::create_dir(&dir).unwrap();
    fs::write(
        skill.join("config.json"),
        r#"{"meters":[],"limits_only":true}"#,
    )
    .unwrap();
    let mut poll = Poll::new(&dir, Duration::from_secs(30));
    poll.config.meters = vec!["gemini".into()];
    let at = epoch_now().floor() - 5.0;
    poll.meter_view.record(
        "gemini",
        at,
        gemini::meter_entry(
            &json!({
                "ok": true, "as_of": at,
                "primary": {"window_min": 300, "pct": 12, "resets_at_epoch": at + 900.0}
            }),
            &poll.config.zone,
        ),
    );
    let snapshot = poll.snapshot();
    assert_eq!(meters::epoch(&snapshot["snapshot_at"]), Some(at));
    assert!(snapshot.get("error").is_none());
    poll.meter_view
        .record("gemini", at + 1.0, json!({"ok": false}));
    assert!(poll.snapshot()["snapshot_at"].is_null());
    fs::remove_dir_all(skill).unwrap();
}

#[test]
fn missing_claude_usage_keeps_fresh_codex_pre_reset_burn_available() {
    let skill = temp_root("fw-poll-codex-burn");
    let dir = skill.join("daemon");
    fs::create_dir(&dir).unwrap();
    fs::write(skill.join("config.json"), r#"{"meters":[],"limits_only":true}"#).unwrap();
    let mut poll = Poll::new(&dir, Duration::from_secs(30));
    poll.config.meters = vec!["claude".into(), "codex".into()];
    let at = epoch_now().floor() - 5.0;
    let reply = Ok(json!({"rateLimits": {
        "primary": {"windowDurationMins": 300, "usedPercent": 75.0, "resetsAt": at + 900.0},
        "secondary": {"windowDurationMins": 10080, "usedPercent": 40.0, "resetsAt": at + 86_400.0}
    }}));
    poll.meter_view.record("codex", at, meters::codex_meter(&reply, &poll.config.zone, at));
    let mut snapshot = poll.snapshot();
    assert_eq!(snapshot["error"], NO_CLAUDE_USAGE);
    snapshot["provider_pre_reset_burn_windows"] = json!({"codex": 30});
    let now = chrono::Utc::now();
    let burn = |s: &Value| crate::dispatch_eval::pre_reset_burn_status(s, &json!({}), now);
    let report = burn(&snapshot);
    assert!(report["providers"]["claude"]["pre_reset_burn_active"].is_null());
    assert_eq!(report["providers"]["codex"]["pre_reset_burn_active"], true);
    let pace = crate::dispatch_eval::usage::provider_pace(&snapshot, &json!({}), None, "codex", now);
    assert_eq!(pace.reset_burn, Some(true));
    snapshot["error"] = json!("invalid poll snapshot");
    assert!(burn(&snapshot)["providers"]["codex"]["pre_reset_burn_active"].is_null());
    fs::remove_dir_all(skill).unwrap();
}

#[test]
fn ledger_load_ignores_a_supplied_scanner_only_in_limits_mode() {
    let skill = temp_root("fw-poll-ledger-limits");
    let project = skill.join("projects/p1");
    fs::create_dir_all(&project).unwrap();
    let config = Config::default();
    let mut scanner = Scanner::new(skill.join("projects"));
    let at = config.zone.iso(epoch_now() - 10.0);
    fs::write(
        project.join("session.jsonl"),
        format!(
            "{}\n",
            json!({"type": "assistant", "timestamp": at, "requestId": "req",
                    "message": {"id": "msg", "model": "claude-opus-5-5",
                                "usage": {"input_tokens": 100}}})
        ),
    )
    .unwrap();
    let dir = skill.join("daemon");
    fs::create_dir(&dir).unwrap();
    let mut recent = Vec::new();
    let mut cache = HistoryCache::new(skill.clone(), config.zone.clone());
    let normal =
        LedgerScan::load(&mut cache, &dir, &config, Some(&mut scanner), &mut recent).unwrap();
    assert_eq!(normal.events.unwrap().len(), 1);

    let limits = Config::from_value(&json!({"limits_only": true}));
    let fast =
        LedgerScan::load(&mut cache, &dir, &limits, Some(&mut scanner), &mut recent).unwrap();
    assert!(fast.events.is_none());
    fs::remove_dir_all(skill).unwrap();
}

#[test]
fn retains_calibration_through_stale_meter_and_prunes_expired_observations() {
    let end = 1_796_421_600.0;
    let cfg = Config::default();
    let reading = Reading {
        seen: end - 60.0,
        five_hour: Window {
            pct: Some(40.0),
            reset: Some(end),
        },
        seven_day: Window {
            pct: Some(60.0),
            reset: Some(end),
        },
    };
    let mut readings = Vec::new();
    let cutoff = end - pace::WEEK_S;
    retain_observation(
        &mut readings,
        Some(&reading),
        &cfg,
        cutoff,
        end - 1.0,
        cutoff,
    );
    retain_observation(
        &mut readings,
        Some(&reading),
        &cfg,
        cutoff,
        end - 1.0,
        cutoff,
    );
    assert_eq!(readings.len(), 1);
    retain_observation(&mut readings, None, &cfg, cutoff, end + 1800.0, cutoff);
    assert_eq!(readings[0].weekly, Some(60.0));
    retain_observation(&mut readings, None, &cfg, end, end + pace::WEEK_S, end);
    assert!(readings.is_empty());
}

#[test]
fn snapshot_publishes_three_legacy_shaped_meters_without_inventing_values() {
    let dir = temp_root("fw-poll-meters");
    let now = epoch_now().floor();
    fs::write(
        dir.join("claude_meter.json"),
        json!({
            "observed_at": now - 5.0, "written_at": now - 4.0,
            "rate_limits": {"five_hour": {"used_percentage": 0, "resets_at": now + 60.0}}
        })
        .to_string(),
    )
    .unwrap();
    let codex = Worker::spawn("fw-fixture-codex", Duration::from_secs(60), move || {
        Ok(
            json!({"rateLimits": {"primary": {"windowDurationMins": 10080,
                "usedPercent": 75.0, "resetsAt": now + 900.0}}}),
        )
    });
    let gemini = Worker::spawn("fw-fixture-gemini", Duration::from_secs(600), move || {
        json!({"ok": true, "reason": "ok", "source":"agy_cli", "as_of": now - 3.0,
                "primary": {"window_min": 300, "pct": 12.0, "resets_at_epoch": now + 900.0}})
    });
    codex.wait_first(Duration::from_secs(2)).unwrap();
    gemini.wait_first(Duration::from_secs(2)).unwrap();
    let mut poll = Poll {
        dir: dir.clone(),
        config: Config::from_value(&json!({"limits_only": true})),
        interval: 30.0,
        _claude: None,
        codex: Some(codex),
        gemini: Some(gemini),
        scan: None,
        meter_view: View::default(),
        held_resets: HeldResets::default(),
        codex_at: None,
        gemini_at: None,
        gemini_ok: None,
    };
    let s = poll.snapshot();
    assert!(s["weekly_pct"].is_null());
    assert!(s["weekly_left_m"].is_null());
    assert!(s["level"].is_null());
    assert_eq!(s["session_pct"], 0.0);
    assert!(s["session_left_m"].is_null());
    assert!(s["pace_line"].as_str().unwrap().contains("weekly unknown"));
    let rows = &s["meters"];
    assert_eq!(rows.as_object().unwrap().len(), 3);
    assert_eq!(rows["claude"]["five_hour"]["pct"], 0.0);
    assert!(rows["claude"]["seven_day"].is_null());
    assert_eq!(rows["codex"]["primary"]["pct"], 75.0);
    assert_eq!(rows["codex"]["weekly"]["pct"], 75.0);
    assert!(rows["codex"]["secondary"].is_null());
    assert_eq!(s["snapshot_at"], rows["codex"]["as_of"]);
    assert_eq!(rows["gemini"]["primary"]["pct"], 12.0);
    assert!(rows["gemini"]["secondary"].is_null());
    assert_eq!(s["gemini_meter"]["primary"]["pct"], 12.0);
    for (_, row) in rows.as_object().unwrap() {
        assert_eq!(row["stale"], false);
        assert!(row["checked_at"].is_string());
    }

    fs::write(dir.join("claude_meter.json"), "{}").unwrap();
    let next = poll.snapshot();
    assert!(next["session_pct"].is_null());
    assert_eq!(next["session_window"], s["session_window"]);
    assert_eq!(next["meters"]["claude"]["stale"], true);
    assert_eq!(next["meters"]["claude"]["last_ok"]["five_hour"]["pct"], 0.0);
    assert_eq!(next["meters"]["codex"], rows["codex"]);
    assert_eq!(next["meters"]["gemini"], rows["gemini"]);

    // One failed poll keeps both Gemini views; the next one shows the error in both.
    let mut fail_once = || {
        let failing = Worker::spawn(
            "fw-fixture-gemini",
            Duration::from_secs(600),
            || json!({"reason": "cli_timeout"}),
        );
        failing.wait_first(Duration::from_secs(2)).unwrap();
        poll.gemini = Some(failing);
        poll.snapshot()
    };
    let kept = fail_once();
    for view in [&kept["meters"]["gemini"], &kept["gemini_meter"]] {
        assert_eq!(view["ok"], true);
        assert_eq!(view["primary"]["pct"], 12.0);
        assert_eq!(view["last_error"]["error"], "cli_timeout");
    }
    let gone = fail_once();
    assert_eq!(gone["meters"]["gemini"]["error"], "cli_timeout");
    assert_eq!(gone["gemini_meter"], json!({"reason": "cli_timeout"}));
    fs::remove_dir_all(dir).unwrap();
}
