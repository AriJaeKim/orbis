#[test]
fn missing_or_mismatched_account_fails_closed_without_scraping() {
    let (dir, exe) = binary("fw-gemini-account-fail-closed");
    let missing = parse_usage_json(
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [{
                            "bucketId": "gemini-5h",
                            "window": "5h",
                            "remainingFraction": 0.80,
                            "resetTime": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        })
        .to_string()
        .as_bytes(),
        NOW,
    )
    .unwrap();
    assert_eq!(missing.account, None);

    let mismatched = parse_usage_json(
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "command": {
                "name": "usage",
                "data": {
                    "email": "other@example.com",
                    "groups": [{
                        "displayName": "Gemini",
                        "buckets": [{
                            "bucketId": "gemini-5h",
                            "window": "5h",
                            "remainingFraction": 0.80,
                            "resetTime": "2026-12-04T23:00:00Z"
                        }]
                    }]
                }
            }
        })
        .to_string()
        .as_bytes(),
        NOW,
    )
    .unwrap();
    assert_eq!(mismatched.account.as_deref(), Some("other@example.com"));

    let mut prober = Prober::new(
        Fake::new(GOOD_HELP, vec![Ok(missing), Ok(mismatched)]),
        None,
    );
    for at in [NOW, NOW + CLI_CADENCE_S] {
        let result = prober.collect(Some(&exe), at, Some("alice@example.com"));
        assert_eq!(result, json!({"reason": "account_unverified"}));
        assert!(result.get("ok").is_none());
        assert!(result.get("primary").is_none());
        assert!(result.get("secondary").is_none());
    }
    assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn conflicting_or_unbound_identities_across_quota_sources_fail_closed() {
    let (dir, exe) = binary("fw-gemini-account-conflict");
    let groups_with_fraction = |fraction: f64| {
        json!([{
            "displayName": "Gemini",
            "buckets": [{
                "bucketId": "gemini-5h",
                "window": "5h",
                "remainingFraction": fraction,
                "resetTime": "2026-12-04T23:00:00Z"
            }]
        }])
    };

    // Both quota sources present (`response` selected by parser, `command.data` unselected)
    // with conflicting identities (`bob@example.com` vs `alice@example.com`).
    let conflicting = parse_usage_json(
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "response": {
                "email": "bob@example.com",
                "groups": groups_with_fraction(0.20)
            },
            "command": {
                "name": "usage",
                "data": {
                    "email": "alice@example.com",
                    "groups": groups_with_fraction(0.80)
                }
            }
        })
        .to_string()
        .as_bytes(),
        NOW,
    )
    .unwrap();
    assert_eq!(conflicting.account, None);

    // Selected quota source (`response`) has no identity; unselected `command.data`
    // identity must not verify `response`'s quota.
    let unbound = parse_usage_json(
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "response": {
                "groups": groups_with_fraction(0.20)
            },
            "command": {
                "name": "usage",
                "data": {
                    "email": "alice@example.com",
                    "groups": groups_with_fraction(0.80)
                }
            }
        })
        .to_string()
        .as_bytes(),
        NOW,
    )
    .unwrap();
    assert_eq!(unbound.account, None);

    // Both quota sources agree case-insensitively: verification passes and uses `response`.
    let agreeing = parse_usage_json(
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": {"total_tokens": 0},
            "response": {
                "email": "alice@example.com",
                "groups": groups_with_fraction(0.25)
            },
            "command": {
                "name": "usage",
                "data": {
                    "email": "Alice@Example.COM",
                    "groups": groups_with_fraction(0.90)
                }
            }
        })
        .to_string()
        .as_bytes(),
        NOW,
    )
    .unwrap();
    assert_eq!(agreeing.account.as_deref(), Some("alice@example.com"));

    let mut prober = Prober::new(
        Fake::new(
            GOOD_HELP,
            vec![
                Ok(conflicting.clone()),
                Ok(conflicting),
                Ok(unbound),
                Ok(agreeing),
            ],
        ),
        None,
    );
    // Conflicting identities fail closed regardless of which identity is expected.
    assert_eq!(
        prober.collect(Some(&exe), NOW, Some("alice@example.com")),
        json!({"reason": "account_unverified"})
    );
    assert_eq!(
        prober.collect(Some(&exe), NOW + CLI_CADENCE_S, Some("bob@example.com")),
        json!({"reason": "account_unverified"})
    );
    // Unbound identity on unselected source fails closed.
    assert_eq!(
        prober.collect(
            Some(&exe),
            NOW + 2.0 * CLI_CADENCE_S,
            Some("alice@example.com")
        ),
        json!({"reason": "account_unverified"})
    );
    // Agreeing identities succeed and report the selected `response` quota (75% used).
    let ok = prober.collect(
        Some(&exe),
        NOW + 3.0 * CLI_CADENCE_S,
        Some("alice@example.com"),
    );
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["account_verified"], true);
    assert_eq!(ok["primary"]["pct"], 75.0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn malformed_num_turns_is_retryable_and_does_not_permanently_block() {
    let (dir, exe) = binary("fw-gemini-malformed-retry");
    let malformed_bytes = json!({
        "status": "SUCCESS",
        "num_turns": "0",
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "command": {
            "name": "usage",
            "data": {
                "groups": [{
                    "displayName": "Gemini",
                    "buckets": [{
                        "bucketId": "gemini-5h",
                        "window": "5h",
                        "remainingFraction": 0.70,
                        "resetTime": "2026-12-04T23:00:00Z"
                    }]
                }]
            }
        }
    })
    .to_string()
    .into_bytes();
    let valid_bytes = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "command": {
            "name": "usage",
            "data": {
                "groups": [{
                    "displayName": "Gemini",
                    "buckets": [{
                        "bucketId": "gemini-5h",
                        "window": "5h",
                        "remainingFraction": 0.70,
                        "resetTime": "2026-12-04T23:00:00Z"
                    }]
                }]
            }
        }
    })
    .to_string()
    .into_bytes();
    let non_usage_bytes = json!({
        "status": "SUCCESS",
        "num_turns": 1,
        "conversation_id": "conv-1",
        "usage": {"total_tokens": 12},
        "response": "hello"
    })
    .to_string()
    .into_bytes();

    let malformed_err = parse_usage_json(&malformed_bytes, NOW);
    assert_eq!(malformed_err, Err(MeterError::InvalidData));
    assert_eq!(
        parse_usage_json(&non_usage_bytes, NOW),
        Err(MeterError::NotSlashCommand)
    );
    let valid = parse_usage_json(&valid_bytes, NOW + CLI_CADENCE_S);
    assert!(valid.is_ok());

    let mut prober = Prober::new(Fake::new(GOOD_HELP, vec![malformed_err, valid]), None);
    assert_eq!(prober.collect(Some(&exe), NOW, None), reason("cli_failed"));
    let next = prober.collect(Some(&exe), NOW + CLI_CADENCE_S, None);
    assert_eq!(next["ok"], true);
    assert_eq!(next["primary"]["pct"], 30.0);
    assert_eq!((prober.cli.help_calls, prober.cli.usage_calls), (1, 2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn text_table_response_saves_both_pools_from_one_verified_usage_call() {
    let mut payload = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "response": concat!(
            "Gemini Models\tWeekly Limit Remaining\t81%\t2026-12-10T06:47:42Z\n",
            "Gemini Models\tFive Hour Limit Remaining\t93%\t2026-12-04T23:03:53Z\n"
        ),
        "command": {
            "name": "usage",
            "data": {
                "email": "Alice@Example.com",
                "groups": [{
                    "displayName": "Gemini Models",
                    "buckets": [{
                        "id": "gemini-weekly",
                        "window": "weekly",
                        "remaining_fraction": 0.81,
                        "reset_time": "2026-12-10T06:47:42Z"
                    }, {
                        "id": "gemini-5h",
                        "window": "5h",
                        "remaining_fraction": 0.93,
                        "reset_time": "2026-12-04T23:03:53Z"
                    }]
                }, {
                    "buckets": [{
                        "id": "3p-weekly", "window": "weekly",
                        "remaining_fraction": 0.67, "reset_time": "2026-12-09T22:00:00Z"
                    }, {
                        "id": "3p-5h", "window": "5h",
                        "remaining_fraction": 0.88, "reset_time": "2026-12-04T23:00:00Z"
                    }]
                }]
            }
        }
    });
    let (dir, exe) = binary("fw-gemini-text-table");
    let matching = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
    payload["command"]["data"]["email"] = json!("other@example.com");
    let mismatched = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
    let mut prober = Prober::new(
        Fake::new(GOOD_HELP, vec![Ok(matching), Ok(mismatched)]),
        None,
    );
    let reading = prober.collect(Some(&exe), NOW, Some("alice@example.com"));
    assert_eq!(reading["account_verified"], true);
    assert_eq!(reading["primary"]["pct"], 7.0);
    assert_eq!(reading["secondary"]["pct"], 19.0);
    assert_eq!(prober.cli.usage_calls, 1);
    let saved = status_value(Some(&reading), NOW + 30.0, 30.0);
    let claude = &saved["antigravity_claude"];
    assert_eq!(claude["as_of"], NOW as i64);
    assert_eq!(claude["primary"]["pct"], 12.0);
    assert_eq!(claude["secondary"]["pct"], 33.0);
    assert_eq!(claude["primary"]["resets_at_epoch"], 1_796_425_200_i64);
    assert_eq!(claude["secondary"]["resets_at_epoch"], 1_796_853_600_i64);
    assert_eq!(
        prober.collect(Some(&exe), NOW + CLI_CADENCE_S, Some("alice@example.com")),
        json!({"reason": "account_unverified"})
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claude_only_response_does_not_invent_gemini_windows() {
    let payload = json!({
        "status": "SUCCESS", "num_turns": 0, "usage": {"total_tokens": 0},
        "command": {"name": "usage", "data": {"groups": [{"buckets": [{
            "id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.75,
            "reset_time": "2026-12-09T22:00:00Z"
        }]}]}}
    });
    let report = parse_usage_json(payload.to_string().as_bytes(), NOW).unwrap();
    let result = meter_value(&report, false);
    assert_eq!(result["reason"], "missing_buckets");
    assert!(result.get("secondary").is_none());
    assert_eq!(result["antigravity_claude"]["secondary"]["pct"], 25.0);
    assert_eq!(result["as_of"], result["antigravity_claude"]["as_of"]);
}

#[test]
fn array_valued_response_or_command_data_is_rejected_as_invalid_data() {
    let groups = json!([{
        "displayName": "Gemini",
        "buckets": [{
            "bucketId": "gemini-5h",
            "window": "5h",
            "remainingFraction": 0.25,
            "resetTime": "2026-12-04T23:00:00Z"
        }]
    }]);
    let array_response = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "response": [groups],
        "command": {
            "name": "usage",
            "data": {
                "email": "alice@example.com",
                "groups": groups
            }
        }
    });
    assert_eq!(
        parse_usage_json(array_response.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );

    let array_command_data = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "command": {
            "name": "usage",
            "data": [groups]
        }
    });
    assert_eq!(
        parse_usage_json(array_command_data.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );
}

#[test]
fn array_valued_envelope_or_usage_is_rejected_as_invalid_data() {
    let array_usage = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": [1, 2, 3],
        "command": {
            "name": "usage",
            "data": {}
        }
    });
    assert_eq!(
        parse_usage_json(array_usage.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );

    let array_command = json!({
        "status": "SUCCESS",
        "num_turns": 0,
        "conversation_id": "",
        "usage": {"total_tokens": 0},
        "command": ["usage"]
    });
    assert_eq!(
        parse_usage_json(array_command.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );

    let array_root = json!(["SUCCESS", null, 0, "", [0, 0, 0, 0, 0], ["usage"]]);
    assert_eq!(
        parse_usage_json(array_root.to_string().as_bytes(), NOW),
        Err(MeterError::InvalidData)
    );
}
