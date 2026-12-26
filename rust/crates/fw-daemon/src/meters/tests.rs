    use super::*;
    use crate::storage::tests::temp_root;

    // 2026-12-04T22:00:00Z: Friday 14:00 in Los Angeles.
    const NOW: f64 = 1_796_421_600.0;

    fn la() -> Zone {
        Zone::get("America/Los_Angeles").unwrap()
    }

    fn saved(dir: &Path, meter: &Value) {
        fs::write(dir.join(METER_FILE), meter.to_string()).unwrap();
    }

    #[test]
    fn epochs_accept_seconds_milliseconds_and_iso_text() {
        assert_eq!(epoch(&json!(NOW)), Some(NOW));
        assert_eq!(epoch(&json!(NOW * 1000.0)), Some(NOW));
        assert_eq!(epoch(&json!("1796421600")), Some(NOW));
        assert_eq!(epoch(&json!("2026-12-04T22:00:00Z")), Some(NOW));
        assert_eq!(
            epoch(&json!("2026-12-04T14:00:00.500-08:00")),
            Some(NOW + 0.5)
        );
        // No zone means UTC.
        assert_eq!(epoch(&json!("2026-12-04T22:00:00")), Some(NOW));
        assert_eq!(epoch(&json!("2026-12-04 22:00:00")), Some(NOW));
        for bad in [
            json!(null),
            json!(true),
            json!("soon"),
            json!(""),
            json!([1]),
            json!({}),
        ] {
            assert_eq!(epoch(&bad), None, "{bad}");
        }
    }

    #[test]
    fn claude_meter_reports_both_windows_in_ledger_time() {
        let dir = temp_root("fw-meters-claude");
        saved(
            &dir,
            &json!({"observed_at": NOW - 90.0, "written_at": NOW - 80.0,
                    "observation_provenance": "TranscriptMtimeProxy", "source": "statusline",
                    "cc_version": "9.9.9",
                    "rate_limits": {"five_hour": {"used_percentage": 67.126, "resets_at": NOW + 3600.0},
                                    "seven_day": {"used_percentage": 62, "resets_at": "2026-12-11T22:00:00Z"}}}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(
            m,
            json!({"ok": true, "source": "statusline", "as_of": "2026-12-04T13:58:30-08:00",
                   "age_min": 1.5, "cc_version": "9.9.9", "written_by": "statusline",
                   "shadow_diagnostic": {"shadow_only": true,
                       "observation_age_provenance": "TranscriptMtimeProxy",
                       "observation_age_min": 1.5, "cache_write_age_min": 1.3,
                       "freshness_bound_min": 30.0, "freshness": "within_bound",
                       "would_reject": false},
                   "five_hour": {"pct": 67.13, "resets_at": "2026-12-04T15:00:00-08:00",
                                 "resets_at_epoch": 1_796_425_200_i64},
                   "seven_day": {"pct": 62.0, "resets_at": "2026-12-11T14:00:00-08:00",
                                 "resets_at_epoch": 1_797_026_400_i64}})
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcript_shadow_age_flags_stale_sample_without_using_cache_age() {
        let dir = temp_root("fw-meters-claude-shadow-stale");
        saved(
            &dir,
            &json!({"observed_at": NOW - 45.0 * 60.0, "written_at": NOW - 5.0,
                    "observation_provenance": "TranscriptMtimeProxy",
                    "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["shadow_diagnostic"]["shadow_only"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "TranscriptMtimeProxy"
        );
        assert_eq!(meter["shadow_diagnostic"]["observation_age_min"], 45.0);
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.1);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "stale");
        assert_eq!(meter["shadow_diagnostic"]["would_reject"], true);
        assert_eq!(meter["error"], "stale");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_staleness_uses_raw_age_not_the_rounded_display() {
        let dir = temp_root("fw-meters-claude-shadow-boundary");
        // (bound, age, displayed age, stale?), all in minutes.
        for (max, age, shown, stale) in [
            (30.0, 30.04, 30.0, true),
            (30.0, 30.0, 30.0, false),
            (30.0, 29.96, 30.0, false),
            // Rounding up must not make a fresh sample stale either.
            (29.97, 29.96, 30.0, false),
        ] {
            saved(
                &dir,
                &json!({"observed_at": NOW - age * 60.0, "written_at": NOW,
                        "observation_provenance": "TranscriptMtimeProxy",
                        "rate_limits": {"five_hour": {"used_percentage": 42}}}),
            );
            let meter = claude_meter(&dir, &la(), max, NOW);
            let shadow = &meter["shadow_diagnostic"];
            assert_eq!(shadow["observation_age_min"], shown, "{age}");
            assert_eq!(shadow["would_reject"], stale, "{age}");
            let freshness = if stale { "stale" } else { "within_bound" };
            assert_eq!(shadow["freshness"], freshness, "{age}");
            // The diagnostic agrees with the live meter decision at the boundary.
            assert_eq!(meter["ok"], !stale, "{age}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_receipt_timestamp_keeps_observation_age_unknown() {
        let dir = temp_root("fw-meters-claude-shadow-receipt");
        saved(
            &dir,
            &json!({"observed_at": NOW, "hook_receipt_at": NOW, "written_at": NOW,
                    "observation_provenance": "HookReceiptTime",
                    "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["ok"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "HookReceiptTime"
        );
        assert!(meter["shadow_diagnostic"]["observation_age_min"].is_null());
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.0);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "unknown");
        assert!(meter["shadow_diagnostic"]["would_reject"].is_null());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_cache_uses_explicit_write_fallback_without_panicking() {
        let dir = temp_root("fw-meters-claude-shadow-legacy");
        saved(
            &dir,
            &json!({"written_at": NOW, "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let result = std::panic::catch_unwind(|| claude_meter(&dir, &la(), 30.0, NOW));
        let meter = result.expect("legacy meter is handled without a panic");
        assert_eq!(meter["ok"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "LegacyWriteFallback"
        );
        assert!(meter["shadow_diagnostic"]["observation_age_min"].is_null());
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_evaluation_leaves_existing_meter_decision_unchanged() {
        let dir = temp_root("fw-meters-claude-shadow-noop");
        let doc = json!({"observed_at": NOW, "written_at": NOW,
                         "observation_provenance": "HookReceiptTime",
                         "rate_limits": {"five_hour": {"used_percentage": 42}}});
        let before = doc.clone();
        let diagnostic = claude_shadow_diagnostic(
            &doc,
            Some((NOW, String::new())),
            Some((NOW, String::new())),
            0.0,
            NOW,
        );
        assert_eq!(doc, before, "shadow evaluation only reads the saved sample");
        assert_eq!(diagnostic["shadow_only"], true);
        saved(&dir, &doc);
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["ok"], true);
        assert_eq!(meter["five_hour"]["pct"], 42.0);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "unknown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_meter_problems_are_errors_never_zero_percent() {
        let dir = temp_root("fw-meters-claude-bad");
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["ok"], false);
        assert!(
            m["error"]
                .as_str()
                .unwrap()
                .starts_with("no claude_meter.json yet")
        );
        assert!(m.get("five_hour").is_none() && m.get("seven_day").is_none());

        fs::write(dir.join(METER_FILE), b"{not json").unwrap();
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert!(
            m["error"]
                .as_str()
                .unwrap()
                .starts_with("unreadable claude_meter.json")
        );

        saved(&dir, &json!([1, 2]));
        assert_eq!(
            claude_meter(&dir, &la(), 30.0, NOW)["error"],
            "claude_meter.json is not a JSON object"
        );

        // Percents out of range, missing, or not numbers are no reading at all.
        saved(
            &dir,
            &json!({"observed_at": NOW, "rate_limits": {"five_hour": {"used_percentage": 101},
                    "seven_day": {"used_percentage": true, "resets_at": NOW + 60.0}}}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["ok"], false);
        assert_eq!(m["error"], "no rate_limits in claude_meter.json");
        assert!(m.get("five_hour").is_none() && m.get("seven_day").is_none());

        let limits = json!({"five_hour": {"used_percentage": 0, "resets_at": NOW - 1.0},
                            "seven_day": {"used_percentage": 5, "resets_at": "garbage"}});
        saved(&dir, &json!({"rate_limits": limits}));
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["error"], "no timestamp in claude_meter.json");
        assert!(m.get("as_of").is_none() && m.get("age_min").is_none());
        // A zero percent is a real reading; its passed reset is flagged.
        assert_eq!(m["five_hour"]["pct"], 0.0);
        assert_eq!(m["five_hour"]["reset_passed"], true);
        // An unusable reset keeps the percent but is marked.
        assert_eq!(m["seven_day"], json!({"pct": 5.0}));
        assert_eq!(m["reset_invalid"], true);

        saved(
            &dir,
            &json!({"observed_at": NOW - 1860.0, "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!((&m["ok"], &m["error"]), (&json!(false), &json!("stale")));
        assert_eq!(m["age_min"], 31.0);
        // The same reading is fresh under a longer limit.
        assert_eq!(claude_meter(&dir, &la(), 60.0, NOW)["ok"], true);

        saved(
            &dir,
            &json!({"observed_at": NOW + 301.0, "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["error"], "timestamp in the future in claude_meter.json");
        assert!(m.get("age_min").is_none());
        // Within the skew allowance it still counts.
        saved(
            &dir,
            &json!({"observed_at": NOW + 299.0, "rate_limits": limits}),
        );
        assert_eq!(claude_meter(&dir, &la(), 30.0, NOW)["ok"], true);

        // Falls back to written_at when observed_at is missing.
        saved(
            &dir,
            &json!({"written_at": "2026-12-04T21:59:00Z", "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["as_of"], "2026-12-04T13:59:00-08:00");
        assert_eq!(m["age_min"], 1.0);

        assert_eq!(
            claude_meter(&dir, &la(), f64::NAN, NOW)["error"],
            "invalid clock or maximum meter age"
        );
        assert_eq!(
            claude_meter(&dir, &la(), 30.0, f64::NAN)["error"],
            "invalid clock or maximum meter age"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn limit(minutes: u32, pct: f64, reset: f64) -> Value {
        json!({"windowDurationMins": minutes, "usedPercent": pct, "resetsAt": reset})
    }

    #[test]
    fn codex_keeps_provider_slots_and_names_windows_by_their_length() {
        let five = limit(300, 12.346, NOW + 3600.5);
        let week = limit(10080, 80.0, NOW + 86_400.0);
        let m = codex_meter(
            &Ok(json!({
                "rateLimits": {"primary": five},
                "rateLimitsByLimitId": {"codex": {"primary": week, "secondary": five,
                                                "planType": "pro", "limitId": "codex"}}
            })),
            &la(),
            NOW,
        );
        let five_out = json!({"pct": 12.35, "resets_at": "2026-12-04T15:00:00-08:00",
                              "resets_at_epoch": 1_796_425_200_i64, "window_min": 300});
        let week_out = json!({"pct": 80.0, "resets_at": "2026-12-05T14:00:00-08:00",
                              "resets_at_epoch": 1_796_508_000_i64, "window_min": 10_080});
        assert_eq!(
            m,
            json!({"ok": true, "source": "app-server", "as_of": "2026-12-04T14:00:00-08:00",
                   "primary": week_out, "weekly": week_out, "secondary": five_out,
                   "five_hour": five_out, "advertised_min": [10_080, 300],
                   "plan_type": "pro", "limit_id": "codex", "five_hour_applicable": true})
        );
        let m = codex_meter(&Ok(json!({"rateLimits": {"primary": week}})), &la(), NOW);
        assert_eq!(m["ok"], true);
        assert!(m["five_hour"].is_null());
        assert!(m["five_hour_applicable"].is_null());
        assert_eq!(m["primary"]["window_min"], 10_080);
        assert_eq!(m["advertised_min"], json!([10_080]));
    }

    #[test]
    fn codex_marks_five_hour_inapplicable_only_for_confirmed_weekly_only_pro_snapshot() {
        let week = limit(10080, 24.0, NOW + 86_400.0);
        let confirmed = codex_meter(
            &Ok(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "primary": week,
                        "secondary": null,
                        "planType": "pro",
                        "limitId": "codex"
                    }
                }
            })),
            &la(),
            NOW,
        );
        assert_eq!(confirmed["ok"], true);
        assert_eq!(confirmed["five_hour_applicable"], false);
        assert_eq!(confirmed["plan_type"], "pro");
        assert_eq!(confirmed["advertised_min"], json!([10_080]));
        assert!(confirmed["five_hour"].is_null());

        // Partial snapshot (missing `secondary` key) must leave applicability unknown.
        let partial = codex_meter(
            &Ok(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "primary": week,
                        "planType": "pro",
                        "limitId": "codex"
                    }
                }
            })),
            &la(),
            NOW,
        );
        assert_eq!(partial["ok"], true);
        assert!(partial.get("five_hour_applicable").is_none());

        // Non-weekly-only / unrecognized plan must leave applicability unknown.
        for plan in ["plus", "free", "enterprise_custom"] {
            let other_plan = codex_meter(
                &Ok(json!({
                    "rateLimitsByLimitId": {
                        "codex": {
                            "primary": week,
                            "secondary": null,
                            "planType": plan,
                            "limitId": "codex"
                        }
                    }
                })),
                &la(),
                NOW,
            );
            assert!(
                other_plan.get("five_hour_applicable").is_none(),
                "plan {plan} must not set five_hour_applicable=false"
            );
        }
    }

    #[test]
    fn codex_preserves_unknown_expired_and_nonstandard_windows() {
        let m = codex_meter(&Err(MeterError::Timeout), &la(), NOW);
        assert_eq!(
            m,
            json!({"ok": false, "source": "app-server", "error": "meter poll timed out"})
        );

        let m = codex_meter(
            &Ok(json!({"rateLimits": {
                "primary": limit(300, 140.0, NOW + 60.0),
                "secondary": limit(2880, 0.0, NOW - 60.0)
            }})),
            &la(),
            NOW,
        );
        assert_eq!(m["ok"], true);
        assert!(m.get("primary").is_none());
        assert!(m.get("weekly").is_none());
        assert_eq!(m["secondary"]["pct"], 0.0);
        assert_eq!(m["secondary"]["reset_passed"], true);
        assert_eq!(m["advertised_min"], json!([300, 2880]));

        let m = codex_meter(
            &Ok(json!({"rateLimits": {"primary": {"usedPercent": null}}})),
            &la(),
            NOW,
        );
        assert_eq!(m["ok"], false);
        assert_eq!(m["advertised_min"], json!([null]));
        assert!(m["primary"].is_null());
    }

include!("view_tests.rs");
