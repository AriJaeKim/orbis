use super::*;
use crate::storage::tests::temp_root;
use std::fs;

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

const NOW_ISO: &str = "2026-12-06T20:00:00Z";

#[test]
fn codex_api_alias_follows_the_configured_instance_only() {
    for (instance, old_alias) in [("codex_2", Some("codex_api")), ("api-Work", None)] {
        let cfg = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex_api": instance}
        }))
        .unwrap();
        assert_eq!(cfg.codex_api_id("codex_2"), old_alias);
        assert_eq!(cfg.codex_api_id(instance), Some("codex_api"));
        assert_eq!(cfg.codex_api_id("codex"), None);
    }
    let cfg = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex": "codex_2"}
    }))
    .unwrap();
    assert_eq!(cfg.codex_api_id("codex_2"), None);
}

#[test]
fn config_defaults_and_overrides_fail_closed() {
    let cfg = T3QuotaConfig::default();
    assert_eq!(cfg.provider_instance_id("claude"), "claudeAgent");
    assert_eq!(cfg.provider_instance_id("codex"), "codex");
    assert_eq!(cfg.provider_instance_id("codex_api"), "codex_2");
    assert_eq!(cfg.provider_instance_id("gemini"), "antigravity");

    // Partial override keeps built-in defaults for untouched providers.
    let custom = T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {
            "claude": "work-claude",
            "codex": "team-codex"
        }
    }))
    .unwrap();
    assert_eq!(custom.provider_instance_id("claude"), "work-claude");
    assert_eq!(custom.provider_instance_id("codex"), "team-codex");
    assert_eq!(custom.provider_instance_id("gemini"), "antigravity");

    // Supports nested t3_quota_source.provider_instances with top-level precedence.
    let layered = T3QuotaConfig::from_config(&json!({
        "t3_quota_source": {
            "provider_instances": {
                "claude": "from-section",
                "gemini": "from-section-gemini"
            }
        },
        "t3_provider_instance_ids": {
            "claude": "from-top-level"
        }
    }))
    .unwrap();
    assert_eq!(layered.provider_instance_id("claude"), "from-top-level");
    assert_eq!(
        layered.provider_instance_id("gemini"),
        "from-section-gemini"
    );

    // Invalid shapes or values fail closed.
    for bad in [
        json!({"t3_provider_instance_ids": []}),
        json!({"t3_provider_instance_ids": "claudeAgent"}),
        json!({"t3_provider_instance_ids": {"claude": ""}}),
        json!({"t3_provider_instance_ids": {"claude": "   "}}),
        json!({"t3_provider_instance_ids": {"claude": 123}}),
        json!({"t3_provider_instance_ids": {"claude": "bad\nid"}}),
        json!({"t3_provider_instance_ids": {"unknown": "foo"}}),
        json!({"t3_provider_instance_ids": {"claude": "a".repeat(MAX_PROVIDER_INSTANCE_ID_LEN + 1)}}),
        json!({"t3_provider_instance_ids": {"claude": concat!("sk", "-ant-abcdefghijklmnop")}}),
    ] {
        assert!(
            T3QuotaConfig::from_config(&bad).is_err(),
            "expected error for {bad}"
        );
    }

    // Load from skill dir: missing/malformed -> default; invalid key -> error.
    let skill = temp_root("fw-t3-quota-cfg");
    assert_eq!(
        T3QuotaConfig::load(&skill).unwrap(),
        T3QuotaConfig::default()
    );
    fs::write(skill.join(CONFIG_FILE), b"{not json").unwrap();
    assert_eq!(
        T3QuotaConfig::load(&skill).unwrap(),
        T3QuotaConfig::default()
    );
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"t3_provider_instance_ids":{"gemini":"custom-agy"}}"#,
    )
    .unwrap();
    assert_eq!(
        T3QuotaConfig::load(&skill)
            .unwrap()
            .provider_instance_id("gemini"),
        "custom-agy"
    );
    fs::write(
        skill.join(CONFIG_FILE),
        br#"{"t3_provider_instance_ids":{"gemini":""}}"#,
    )
    .unwrap();
    assert!(T3QuotaConfig::load(&skill).is_err());
    let _ = fs::remove_dir_all(&skill);
}

#[test]
fn fresh_meters_project_all_three_providers_without_codex_duplicates() {
    let now = at(NOW_ISO);
    let reset_5h = at("2026-12-06T23:50:00Z").timestamp();
    let reset_7d = at("2026-12-11T22:00:00Z").timestamp();
    let status = json!({
        "updated_at": NOW_ISO,
        "interval_s": 30.0,
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "source": "statusline",
                "as_of": "2026-12-06T11:58:00-08:00",
                "checked_at": "2026-12-06T11:59:30-08:00",
                "five_hour": {
                    "pct": 35.0,
                    "resets_at": "2026-12-06T15:50:00-08:00",
                    "resets_at_epoch": reset_5h
                },
                "seven_day": {
                    "pct": 62.25,
                    "resets_at": "2026-12-11T14:00:00-08:00",
                    "resets_at_epoch": reset_7d
                }
            },
            "codex": {
                "ok": true,
                "stale": false,
                "source": "app-server",
                "as_of": "2026-12-06T19:59:00Z",
                "checked_at": "2026-12-06T19:59:00Z",
                "primary": {
                    "pct": 48.5,
                    "window_min": 10080,
                    "resets_at_epoch": reset_7d
                },
                "weekly": {
                    "pct": 48.5,
                    "window_min": 10080,
                    "resets_at_epoch": reset_7d
                },
                "secondary": {
                    "pct": 12.0,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                },
                "five_hour": {
                    "pct": 12.0,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                }
            },
            "gemini": {
                "ok": true,
                "stale": false,
                "source": "agy_cli",
                "as_of": "2026-12-06T19:52:00Z",
                "checked_at": "2026-12-06T19:52:00Z",
                "primary": {
                    "pct": 0.0,
                    "window_min": 300,
                    "resets_at_epoch": reset_5h
                },
                "secondary": {
                    "pct": 19.75,
                    "window_min": 10080,
                    "resets_at_epoch": reset_7d
                }
            }
        }
    });

    let out = project_quota(&status, &T3QuotaConfig::default(), now, None);
    assert_eq!(
        out,
        json!({
            "version": 1,
            "accounts": [
                {
                    "id": "claude",
                    "label": "Claude",
                    "providerInstanceId": "claudeAgent",
                    "windows": [
                        {
                            "id": "five_hour",
                            "kind": "session",
                            "label": "5-hour window",
                            "usedPercent": 35.0,
                            "resetsAt": "2026-12-06T23:50:00Z"
                        },
                        {
                            "id": "seven_day",
                            "kind": "weekly",
                            "label": "7-day window",
                            "usedPercent": 62.25,
                            "resetsAt": "2026-12-11T22:00:00Z"
                        }
                    ]
                },
                {
                    "id": "codex",
                    "label": "Codex",
                    "providerInstanceId": "codex",
                    "windows": [
                        {
                            "id": "five_hour",
                            "kind": "session",
                            "label": "5-hour window",
                            "usedPercent": 12.0,
                            "resetsAt": "2026-12-06T23:50:00Z"
                        },
                        {
                            "id": "weekly",
                            "kind": "weekly",
                            "label": "7-day window",
                            "usedPercent": 48.5,
                            "resetsAt": "2026-12-11T22:00:00Z"
                        }
                    ]
                },
                {
                    "id": "gemini",
                    "label": "Gemini",
                    "providerInstanceId": "antigravity",
                    "windows": [
                        {
                            "id": "primary",
                            "kind": "session",
                            "label": "5-hour window",
                            "usedPercent": 0.0,
                            "resetsAt": "2026-12-06T23:50:00Z"
                        },
                        {
                            "id": "secondary",
                            "kind": "weekly",
                            "label": "7-day window",
                            "usedPercent": 19.75,
                            "resetsAt": "2026-12-11T22:00:00Z"
                        }
                    ]
                }
            ]
        })
    );
}

#[test]
fn codex_monthly_and_custom_window_durations_map_to_monthly_and_other() {
    let now = at(NOW_ISO);
    let reset = at("2027-01-01T00:00:00Z").timestamp();
    let status = json!({
        "updated_at": NOW_ISO,
        "meters": {
            "codex": {
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                "primary": {
                    "pct": 25.0,
                    "window_min": 43200,
                    "resets_at_epoch": reset
                },
                "secondary": {
                    "pct": 10.0,
                    "window_min": 2880,
                    "resets_at_epoch": reset
                }
            }
        }
    });
    let out = project_quota(&status, &T3QuotaConfig::default(), now, None);
    assert_eq!(
        out["accounts"][0]["windows"],
        json!([
            {
                "id": "primary",
                "kind": "monthly",
                "label": "Monthly window",
                "usedPercent": 25.0,
                "resetsAt": "2027-01-01T00:00:00Z"
            },
            {
                "id": "secondary",
                "kind": "other",
                "label": "2880m window",
                "usedPercent": 10.0,
                "resetsAt": "2027-01-01T00:00:00Z"
            }
        ])
    );
}

#[test]
fn omits_stale_unknown_demo_expired_and_invalid_windows_never_coercing_to_zero() {
    let now = at(NOW_ISO);
    let future_reset = at("2026-12-06T23:50:00Z").timestamp();
    let past_reset = at("2026-12-06T19:59:59Z").timestamp();

    // Top-level demo snapshot -> empty accounts.
    let demo_status = json!({
        "demo": true,
        "updated_at": NOW_ISO,
        "meters": {
            "claude": {
                "live": true,
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                "five_hour": {"pct": 10.0, "resets_at_epoch": future_reset}
            }
        }
    });
    assert_eq!(
        project_quota(&demo_status, &T3QuotaConfig::default(), now, None),
        json!({"version": 1, "accounts": []})
    );

    // Stale heartbeat container -> empty accounts even if nested meter claims stale: false.
    let stale_container = json!({
        "updated_at": "2026-12-06T19:50:00Z",
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                "five_hour": {"pct": 10.0, "resets_at_epoch": future_reset}
            }
        }
    });
    assert_eq!(
        project_quota(&stale_container, &T3QuotaConfig::default(), now, None),
        json!({"version": 1, "accounts": []})
    );

    // Mixed per-provider & per-window invalid cases: only genuine live 0% survives.
    let mixed = json!({
        "updated_at": NOW_ISO,
        "meters": {
            "claude": {
                "live": true,
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                "as_of": NOW_ISO,
                // Genuine live 0% with valid future reset -> MUST be included.
                "five_hour": {"used_pct": 0.0, "resets_at": "2026-12-06T23:50:00Z"},
                // Expired reset_passed -> MUST be omitted.
                "seven_day": {"pct": 55.0, "resets_at_epoch": future_reset, "reset_passed": true}
            },
            "codex": {
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                // Missing reset, out-of-range pct, null pct, past reset -> 0 valid windows -> account omitted.
                "five_hour": {"pct": 101.0, "resets_at_epoch": future_reset},
                "weekly": {"pct": null, "resets_at_epoch": future_reset},
                "primary": {"pct": 20.0, "window_min": 2880, "resets_at_epoch": past_reset},
                "secondary": {"pct": 15.0, "window_min": 1440}
            },
            "gemini": {
                "live": false,
                "ok": true,
                "stale": false,
                "checked_at": NOW_ISO,
                "primary": {"pct": 10.0, "window_min": 300, "resets_at_epoch": future_reset}
            }
        }
    });
    let out = project_quota(&mixed, &T3QuotaConfig::default(), now, None);
    assert_eq!(
        out,
        json!({
            "version": 1,
            "accounts": [
                {
                    "id": "claude",
                    "label": "Claude",
                    "providerInstanceId": "claudeAgent",
                    "windows": [
                        {
                            "id": "five_hour",
                            "kind": "session",
                            "label": "5-hour window",
                            "usedPercent": 0.0,
                            "resetsAt": "2026-12-06T23:50:00Z"
                        }
                    ]
                }
            ]
        })
    );

    // Stale, failed (with last_ok), undated, and future-skewed entries are all omitted.
    let bad_entries = json!({
        "updated_at": NOW_ISO,
        "meters": {
            "claude": {
                "ok": false,
                "stale": true,
                "checked_at": NOW_ISO,
                "error": "stale",
                "last_ok": {
                    "ok": true,
                    "checked_at": NOW_ISO,
                    "five_hour": {"pct": 22.0, "resets_at_epoch": future_reset}
                }
            },
            "codex": {
                "ok": true,
                "stale": false,
                // No checked_at or as_of -> undated -> omitted.
                "five_hour": {"pct": 33.0, "resets_at_epoch": future_reset}
            },
            "gemini": {
                "ok": true,
                "stale": false,
                // Future timestamp beyond skew tolerance -> omitted.
                "checked_at": "2026-12-06T20:01:00Z",
                "primary": {"pct": 44.0, "window_min": 300, "resets_at_epoch": future_reset}
            }
        }
    });
    assert_eq!(
        project_quota(&bad_entries, &T3QuotaConfig::default(), now, None),
        json!({"version": 1, "accounts": []})
    );
}
