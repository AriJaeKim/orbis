    use super::*;
    use crate::storage::tests::temp_root;
    use fw_meters::{Provider, Window};
    use serde_json::Map;

    const NOW: f64 = 1_796_421_600.0; // 2026-12-04T22:00:00Z
    const GOOD_HELP: &str = "Usage: agy [options]\n  --output-format <f>\n\nAvailable subcommands:\n  usage  Show quota\n";

    struct Fake {
        help: Result<(bool, String), &'static str>,
        usage: Vec<Result<UsageReport, MeterError>>,
        help_calls: usize,
        usage_calls: usize,
    }

    impl Fake {
        fn new(help: &str, usage: Vec<Result<UsageReport, MeterError>>) -> Self {
            Self {
                help: Ok((true, help.to_owned())),
                usage,
                help_calls: 0,
                usage_calls: 0,
            }
        }
    }

    impl Cli for Fake {
        fn help(&mut self, _: &Path) -> Result<(bool, String), &'static str> {
            self.help_calls += 1;
            self.help.clone()
        }
        fn usage(&mut self, _: &Path, _: f64) -> Result<UsageReport, MeterError> {
            self.usage_calls += 1;
            self.usage.remove(0)
        }
    }

    fn report(meter: Meter, account: Option<&str>) -> UsageReport {
        UsageReport {
            gemini: Some(meter),
            claude: None,
            account: account.map(str::to_owned),
        }
    }

    fn quota(five: Option<(f64, f64)>, week: Option<(f64, f64)>) -> Meter {
        let window = |w: Option<(f64, f64)>| {
            w.map(|(usage_percent, reset_at)| Window {
                usage_percent,
                reset_at,
            })
        };
        Meter {
            provider: Provider::Gemini,
            observed_at: NOW + 3.7,
            limits: MeterLimits::Subscription {
                five_hour: window(five),
                weekly: window(week),
            },
        }
    }

    fn binary(prefix: &str) -> (PathBuf, PathBuf) {
        let dir = temp_root(prefix);
        let exe = dir.join("agy.exe");
        fs::write(&exe, b"binary").unwrap();
        (dir, exe)
    }

    #[test]
    fn a_supported_cli_reports_both_windows() {
        let (dir, exe) = binary("fw-gemini-ok");
        let good = report(
            quota(Some((12.345_6, NOW + 3600.0)), Some((40.0, NOW + 86_400.9))),
            None,
        );
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Ok(good.clone()), Ok(good)]), None);
        let result = prober.collect(Some(&exe), NOW, None);
        assert_eq!(
            result,
            json!({"reason": "ok", "ok": true, "stale": false, "source": "agy_cli",
                   "as_of": 1_796_421_603_i64, "checked_at": 1_796_421_603_i64,
                   "account_verified": false,
                   "primary": {"window_min": 300, "pct": 12.35, "resets_at_epoch": 1_796_425_200_i64},
                   "secondary": {"window_min": 10_080, "pct": 40.0, "resets_at_epoch": 1_796_508_000_i64}})
        );
        // The help check runs once per build, not before every probe.
        prober.collect(Some(&exe), NOW + 600.0, None);
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));

        // status.json keeps the observation time and moves checked_at.
        let shown = status_value(Some(&result), NOW + 30.0, 30.0);
        assert_eq!(shown["as_of"], 1_796_421_603_i64);
        assert_eq!(shown["checked_at"], 1_796_421_630_i64);
        assert_eq!(
            status_value(None, NOW, 30.0),
            json!({"reason": "cli_pending"})
        );
        let failed = json!({"reason": "cli_timeout"});
        assert_eq!(status_value(Some(&failed), NOW, 30.0), failed);

        // The meters entry carries the same windows with ledger-time stamps.
        let zone = Zone::get("America/Los_Angeles").unwrap();
        assert_eq!(
            meter_entry(&result, &zone),
            json!({"ok": true, "source": "agy_cli", "as_of": "2026-12-04T14:00:03-08:00",
                   "primary": {"window_min": 300, "pct": 12.35, "resets_at_epoch": 1_796_425_200_i64,
                               "resets_at": "2026-12-04T15:00:00-08:00"},
                   "secondary": {"window_min": 10_080, "pct": 40.0, "resets_at_epoch": 1_796_508_000_i64,
                                 "resets_at": "2026-12-05T14:00:00-08:00"}})
        );
        assert_eq!(
            meter_entry(&failed, &zone),
            json!({"ok": false, "source": "agy_cli", "error": "cli_timeout"})
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_binary_means_unavailable_and_nothing_is_run() {
        let dir = temp_root("fw-gemini-none");
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![]), None);
        assert_eq!(
            prober.collect(None, NOW, None),
            json!({"reason": "cli_unavailable"})
        );
        assert_eq!(
            prober.collect(Some(&dir.join("absent.exe")), NOW, None),
            json!({"reason": "cli_unavailable"})
        );
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (0, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_is_never_sent_to_a_cli_without_a_dedicated_usage_command() {
        let (dir, exe) = binary("fw-gemini-old");
        for help in [
            "Usage: agy [prompt]\n  --output-format <f>\n",
            "Usage: agy\n  --print-timeout\n  --output-format\n",
            "",
        ] {
            let mut prober = Prober::new(Fake::new(help, vec![]), None);
            for _ in 0..3 {
                assert_eq!(
                    prober.collect(Some(&exe), NOW, None),
                    json!({"reason": "cli_not_slash_command"})
                );
            }
            assert_eq!(
                (prober.cli.help_calls, prober.cli.usage_calls),
                (1, 0),
                "{help}"
            );
        }
        // A failed help request skips the usage probe and is retried.
        let mut fake = Fake::new(GOOD_HELP, vec![]);
        fake.help = Ok((false, GOOD_HELP.to_owned()));
        let mut prober = Prober::new(fake, None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_failed"})
        );
        assert_eq!(prober.cli.usage_calls, 0);
        prober.cli.help = Ok((true, GOOD_HELP.to_owned()));
        prober.cli.usage = vec![Ok(report(quota(Some((1.0, NOW + 60.0)), None), None))];
        assert_eq!(prober.collect(Some(&exe), NOW + 600.0, None)["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_that_is_not_a_usage_result_stops_all_further_probes() {
        let (dir, exe) = binary("fw-gemini-prompt");
        let usage = vec![Err(MeterError::NotSlashCommand)];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        for at in [NOW, NOW + 600.0, NOW + 7200.0] {
            assert_eq!(
                prober.collect(Some(&exe), at, None),
                json!({"reason": "cli_not_slash_command"})
            );
        }
        assert_eq!(prober.cli.usage_calls, 1);
        fs::write(&exe, b"a newer and longer binary").unwrap();
        prober.cli.usage = vec![Ok(report(quota(Some((1.0, NOW + 60.0)), None), None))];
        assert_eq!(prober.collect(Some(&exe), NOW + 7800.0, None)["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_data_and_clock_errors_do_not_reject_a_build() {
        let (dir, exe) = binary("fw-gemini-retry");
        for error in [MeterError::InvalidData, MeterError::InvalidClock] {
            let good = report(quota(Some((1.0, NOW + 60.0)), None), None);
            let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Err(error), Ok(good)]), None);
            assert_eq!(prober.collect(Some(&exe), NOW, None), reason("cli_failed"));
            assert_eq!(
                prober.collect(Some(&exe), NOW + CLI_CADENCE_S, None)["ok"],
                true
            );
            assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_failures_back_off_and_a_success_clears_the_count() {
        let (dir, exe) = binary("fw-gemini-backoff");
        let good = report(quota(None, Some((5.0, NOW + 86_400.0))), None);
        let usage = vec![
            Err(MeterError::Timeout),
            Ok(good.clone()),
            Err(MeterError::Unavailable),
            Err(MeterError::Timeout),
            Ok(good),
        ];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_timeout"})
        );
        // One failure does not back off; the success resets the count.
        assert_eq!(prober.collect(Some(&exe), NOW + 600.0, None)["ok"], true);
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1200.0, None),
            json!({"reason": "cli_failed"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1800.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(prober.cli.usage_calls, 4);
        // Two in a row: no run for the next 30 minutes, the last reason stands.
        assert_eq!(
            prober.collect(Some(&exe), NOW + 2400.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(prober.cli.usage_calls, 4);
        let after = prober.collect(Some(&exe), NOW + 1800.0 + BACKOFF_S, None);
        assert_eq!(after["ok"], true);
        assert!(after.get("primary").is_none());
        assert_eq!(after["secondary"]["pct"], 5.0);
        // A help run that cannot finish counts as a failure too.
        let mut fake = Fake::new(GOOD_HELP, vec![]);
        fake.help = Err("cli_timeout");
        let mut prober = Prober::new(fake, None);
        assert_eq!(
            prober.collect(Some(&exe), NOW, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 1.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!(
            prober.collect(Some(&exe), NOW + 2.0, None),
            json!({"reason": "cli_timeout"})
        );
        assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (2, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_quota_with_no_usable_window_is_missing_not_zero() {
        let (dir, exe) = binary("fw-gemini-empty");
        let usage = vec![
            Ok(report(quota(None, None), None)),
            Ok(report(
                quota(
                    Some((250.0, NOW + 60.0)),
                    Some((f64::NAN, NOW + 60.0)),
                ),
                None,
            )),
            Ok(report(
                Meter {
                    provider: Provider::Gemini,
                    observed_at: NOW,
                    limits: MeterLimits::Unmetered,
                },
                None,
            )),
        ];
        let mut prober = Prober::new(Fake::new(GOOD_HELP, usage), None);
        for at in [NOW, NOW + 600.0, NOW + 1200.0] {
            assert_eq!(
                prober.collect(Some(&exe), at, None),
                json!({"reason": "missing_buckets"})
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rejection_or_backoff_the_python_collector_recorded_is_honoured() {
        let (dir, exe) = binary("fw-gemini-state");
        let id = Identity::of(&exe).unwrap();
        let state_path = dir.join("gemini_cli_state.json");
        let write = |version: u64, entry: Value| {
            let mut entries = Map::new();
            entries.insert(id.key(), entry);
            fs::write(
                &state_path,
                json!({"version": version, "entries": entries}).to_string(),
            )
            .unwrap();
        };
        let entry = |extra: Value| {
            let mut entry = json!({"mtime_ns": id.mtime_ns as u64, "size": id.size});
            for (k, v) in extra.as_object().unwrap() {
                entry[k] = v.clone();
            }
            entry
        };
        let run = |at: f64| {
            let good = report(quota(Some((1.0, NOW + 60.0)), None), None);
            let mut prober = Prober::new(
                Fake::new(GOOD_HELP, vec![Ok(good)]),
                Some(state_path.clone()),
            );
            let result = prober.collect(Some(&exe), at, None);
            (result, prober.cli.help_calls + prober.cli.usage_calls)
        };

        write(2, entry(json!({"rejected": true})));
        assert_eq!(run(NOW), (json!({"reason": "cli_not_slash_command"}), 0));
        // Valid JSON with trailing padding is ignored once it exceeds the read limit.
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&state_path)
            .unwrap()
            .write_all(&vec![b' '; STATE_MAX_BYTES])
            .unwrap();
        assert_eq!(run(NOW).0["ok"], true);
        // An older schema's rejection may be false: the check runs again.
        write(1, entry(json!({"rejected": true})));
        assert_eq!(run(NOW).0["ok"], true);
        // A record for another build of the binary does not apply.
        let mut other = entry(json!({"rejected": true}));
        other["size"] = json!(id.size + 1);
        write(2, other);
        assert_eq!(run(NOW).0["ok"], true);

        write(
            2,
            entry(json!({"backoff_until": NOW + 900.0, "backoff_reason": "cli_failed"})),
        );
        assert_eq!(run(NOW), (json!({"reason": "cli_failed"}), 0));
        // Run out, absurdly far ahead, or with an unknown reason: no hold.
        assert_eq!(run(NOW + 900.0).0["ok"], true);
        assert_eq!(run(NOW - 7200.0).0["ok"], true);
        write(
            2,
            entry(json!({"backoff_until": NOW + 900.0, "backoff_reason": "whatever"})),
        );
        assert_eq!(run(NOW).0["ok"], true);
        // An unreadable state file is no reason to hold back.
        fs::write(&state_path, b"{broken").unwrap();
        assert_eq!(run(NOW).0["ok"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_freshness_uses_the_source_cadence_in_both_status_views() {
        use crate::meters::View;

        let zone = Zone::get("America/Los_Angeles").unwrap();
        for (source, interval, expected) in [
            ("language_server", 30.0, 60.0),
            ("language_server", 120.0, 120.0),
            ("agy_cli", 30.0, 600.0),
            ("agy_cli", 900.0, 600.0),
        ] {
            assert_eq!(cadence(source == "language_server", interval), expected);
            let result = json!({"ok": true, "source": source, "as_of": NOW,
                "primary": {"window_min": 300, "pct": 1.0, "resets_at_epoch": NOW + 3600.0}});
            let mut view = View::default();
            view.record("gemini", NOW, meter_entry(&result, &zone));
            for (age, stale) in [(3.0 * expected, false), (3.0 * expected + 1.0, true)] {
                let now = NOW + age;
                assert_eq!(status_value(Some(&result), now, interval)["stale"], stale);
                assert_eq!(
                    view.render(&["gemini"], &zone, now, interval)["gemini"]["stale"],
                    stale
                );
            }
        }
    }

    #[test]
    fn status_without_a_numeric_observation_is_stale() {
        for result in [
            json!({"ok": true, "stale": false}),
            json!({"ok": true, "as_of": NOW.to_string(), "stale": false}),
            json!({"ok": true, "as_of": null, "stale": false}),
        ] {
            let shown = status_value(Some(&result), NOW, 30.0);
            assert_eq!(shown["stale"], true);
            assert_eq!(shown["as_of"], result["as_of"]);
        }
    }

    #[test]
    fn official_cli_json_matching_expected_account_passes_cleanly() {
        let (dir, exe) = binary("fw-gemini-account-match");
        let raw = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "conversation_id": "",
            "usage": {"total_tokens": 0, "thinking_tokens": 0},
            "account": {"email": "Alice@Example.COM"},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [
                            {
                                "bucketId": "gemini-5h",
                                "window": "5h",
                                "remainingFraction": 0.75,
                                "resetTime": "2026-12-04T23:00:00Z"
                            },
                            {
                                "bucketId": "gemini-weekly",
                                "window": "weekly",
                                "remainingFraction": 0.60,
                                "resetTime": "2026-12-06T22:00:00Z"
                            }
                        ]
                    }]
                }
            }
        });
        let parsed = parse_usage_json(raw.to_string().as_bytes(), NOW).unwrap();
        assert_eq!(parsed.account.as_deref(), Some("Alice@Example.COM"));
        let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![Ok(parsed)]), None);
        let result = prober.collect(Some(&exe), NOW, Some("  alice@example.com  "));
        assert_eq!(result["ok"], true);
        assert_eq!(result["reason"], "ok");
        assert_eq!(result["source"], "agy_cli");
        assert_eq!(result["account_verified"], true);
        assert_eq!(result["primary"]["pct"], 25.0);
        assert_eq!(result["secondary"]["pct"], 40.0);
        let _ = fs::remove_dir_all(&dir);
    }

include!("account_tests.rs");

include!("compliance_tests.rs");
