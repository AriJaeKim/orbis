use super::*;
use serde_json::{Value, json};

const REPLAY_FIXTURES: &str = include_str!("replay_fixtures.json");

type ClearReading = fn(&mut EvaluationInput);

fn provider(name: &str, available: bool, quota: u8) -> ProviderReadings {
    ProviderReadings {
        provider: name.to_owned(),
        available: Reading::Known(available),
        quota_pct: QuotaReading::Known(quota),
    }
}

fn healthy(name: &str) -> ProviderReadings {
    provider(name, true, 10)
}

fn input(
    role: CallerRole,
    requested: ProviderReadings,
    candidates: Vec<ProviderReadings>,
) -> EvaluationInput {
    EvaluationInput {
        role,
        host: HostReadings {
            ram_pct: Reading::Known(20),
            cpu_pct: Reading::Known(30),
        },
        requested,
        candidates,
    }
}

fn run(config: &PolicyConfig, input: &EvaluationInput) -> DecisionTrace {
    evaluate(config, input).expect("valid config and input")
}

#[test]
fn absent_readings_deserialize_as_unknown_never_zero() {
    let readings: ProviderReadings = serde_json::from_value(json!({"provider": "claude"})).unwrap();
    assert_eq!(readings.available, Reading::Unknown);
    assert_eq!(readings.quota_pct, QuotaReading::Unknown);
    let snapshot: EvaluationInput =
        serde_json::from_value(json!({"role":"worker","requested":{"provider":"claude"}})).unwrap();
    let host = snapshot.host;
    assert_eq!(host.ram_pct, Reading::Unknown);
    assert_eq!(host.cpu_pct, Reading::Unknown);
    assert_ne!(readings.quota_pct, QuotaReading::Known(0));
    let encoded = serde_json::to_value(&readings).unwrap();
    assert_eq!(encoded["quota_pct"], json!("unknown"));
    let zero: QuotaReading = serde_json::from_value(json!({"known": 0})).unwrap();
    assert_eq!(zero, QuotaReading::Known(0));
    assert!(serde_json::from_value::<Reading<u8>>(json!(null)).is_err());
    assert!(serde_json::from_value::<Reading<u8>>(json!(0)).is_err());
}

#[test]
fn unknown_requested_readings_hold_under_fail_closed() {
    let config = PolicyConfig::default();
    let cases: [(ClearReading, Metric); 4] = [
        (
            |p| p.requested.available = Reading::Unknown,
            Metric::Availability,
        ),
        (
            |p| p.requested.quota_pct = QuotaReading::Unknown,
            Metric::QuotaPct,
        ),
        (|p| p.host.ram_pct = Reading::Unknown, Metric::RamPct),
        (|p| p.host.cpu_pct = Reading::Unknown, Metric::CpuPct),
    ];
    for (clear, metric) in cases {
        let mut snapshot = input(
            CallerRole::Worker,
            healthy("claude"),
            vec![healthy("codex")],
        );
        clear(&mut snapshot);
        let trace = run(&config, &snapshot);
        assert_eq!(
            trace.decision,
            Decision::Hold {
                reason: HoldReason::UnknownReading { metric }
            },
            "{metric:?}"
        );
        assert_eq!(trace.rule_id, RuleId::UnknownReading);
        let unknown_gate = trace
            .evaluated_rules
            .iter()
            .find(|r| r.outcome == RuleOutcome::Unknown);
        assert!(
            unknown_gate.is_some(),
            "{metric:?} must be recorded as unknown, not passed"
        );
    }
}

#[test]
fn known_zero_quota_is_distinct_from_unknown_quota() {
    let config = PolicyConfig::default();
    let mut zero = healthy("claude");
    zero.quota_pct = QuotaReading::Known(0);
    assert_eq!(
        run(&config, &input(CallerRole::Worker, zero, vec![])).decision,
        Decision::Allow
    );
    let mut unknown = healthy("claude");
    unknown.quota_pct = QuotaReading::Unknown;
    let trace = run(&config, &input(CallerRole::Worker, unknown, vec![]));
    assert_ne!(trace.decision, Decision::Allow);
}

#[test]
fn unknown_with_fallback_route_policy_routes_only_to_eligible_fallback() {
    let config = PolicyConfig {
        unknown_reading: UnknownReadingPolicy::FallbackRoute {
            provider: "codex".to_owned(),
        },
        ..PolicyConfig::default()
    };
    let mut requested = healthy("claude");
    requested.quota_pct = QuotaReading::Unknown;
    let routed = run(
        &config,
        &input(
            CallerRole::Worker,
            requested.clone(),
            vec![healthy("codex")],
        ),
    );
    assert_eq!(
        routed.decision,
        Decision::Route {
            provider: "codex".to_owned()
        }
    );
    assert_eq!(routed.rule_id, RuleId::UnknownReading);

    let mut unknown_fallback = healthy("codex");
    unknown_fallback.quota_pct = QuotaReading::Unknown;
    let held = run(
        &config,
        &input(
            CallerRole::Worker,
            requested.clone(),
            vec![unknown_fallback],
        ),
    );
    assert_eq!(
        held.decision,
        Decision::Hold {
            reason: HoldReason::UnknownReading {
                metric: Metric::QuotaPct
            }
        }
    );
    assert!(
        held.evaluated_rules
            .iter()
            .any(|r| r.provider.as_deref() == Some("codex") && r.detail == "quota_pct is unknown")
    );

    let missing = run(
        &config,
        &input(CallerRole::Worker, requested, vec![healthy("gemini")]),
    );
    assert_eq!(
        missing.evaluated_rules.last().unwrap().detail,
        "fallback provider is not among the candidates"
    );
    assert!(matches!(missing.decision, Decision::Hold { .. }));
}

#[test]
fn quota_cap_routes_to_first_eligible_candidate_in_preference_order() {
    let config = PolicyConfig::default();
    let mut unknown_quota = healthy("gemini");
    unknown_quota.quota_pct = QuotaReading::Unknown;
    let trace = run(
        &config,
        &input(
            CallerRole::Worker,
            provider("claude", true, 97),
            vec![
                unknown_quota,
                provider("other", false, 10),
                healthy("codex"),
                healthy("agy"),
            ],
        ),
    );
    assert_eq!(
        trace.decision,
        Decision::Route {
            provider: "codex".to_owned()
        }
    );
    assert_eq!(trace.rule_id, RuleId::FallbackEligibility);
    let fallbacks: Vec<_> = trace
        .evaluated_rules
        .iter()
        .filter(|r| r.rule_id == RuleId::FallbackEligibility)
        .map(|r| (r.provider.as_deref().unwrap(), r.outcome))
        .collect();
    assert_eq!(
        fallbacks,
        [
            ("gemini", RuleOutcome::Fail),
            ("other", RuleOutcome::Fail),
            ("codex", RuleOutcome::Pass)
        ]
    );
}

#[test]
fn quota_cap_holds_when_no_candidate_is_eligible() {
    let trace = run(
        &PolicyConfig::default(),
        &input(
            CallerRole::Worker,
            provider("claude", true, 95),
            vec![provider("codex", true, 99)],
        ),
    );
    assert_eq!(
        trace.decision,
        Decision::Hold {
            reason: HoldReason::QuotaCapReached
        }
    );
    assert_eq!(trace.rule_id, RuleId::QuotaCap);
}

#[test]
fn quota_cap_boundary_is_inclusive() {
    let config = PolicyConfig::default();
    let below = provider("claude", true, DEFAULT_WORKER_QUOTA_CAP_PCT - 1);
    assert_eq!(
        run(&config, &input(CallerRole::Worker, below, vec![])).decision,
        Decision::Allow
    );
    let at = provider("claude", true, DEFAULT_WORKER_QUOTA_CAP_PCT);
    assert_eq!(
        run(&config, &input(CallerRole::Worker, at, vec![])).decision,
        Decision::Hold {
            reason: HoldReason::QuotaCapReached
        }
    );
}

#[test]
fn background_loops_use_the_lower_quota_cap() {
    let config = PolicyConfig::default();
    let requested = provider("claude", true, 85);
    let worker = run(
        &config,
        &input(CallerRole::Worker, requested.clone(), vec![]),
    );
    assert_eq!(worker.decision, Decision::Allow);
    let background = run(
        &config,
        &input(CallerRole::BackgroundLoop, requested, vec![]),
    );
    assert_eq!(
        background.decision,
        Decision::Hold {
            reason: HoldReason::QuotaCapReached
        }
    );
}

#[test]
fn orchestrator_is_never_held_by_pacing() {
    let config = PolicyConfig::default();
    let unknown: ProviderReadings = serde_json::from_value(json!({"provider": "claude"})).unwrap();
    for requested in [
        provider("claude", true, 125),
        provider("claude", false, 125),
        unknown,
    ] {
        let mut snapshot = input(
            CallerRole::Orchestrator,
            requested,
            vec![healthy("."), healthy("claude"), provider("agy", false, 130)],
        );
        for ram in [Reading::Known(100), Reading::Unknown, Reading::Known(101)] {
            snapshot.host = HostReadings {
                ram_pct: ram,
                cpu_pct: Reading::Known(100),
            };
            let trace = run(&config, &snapshot);
            assert_eq!(trace.decision, Decision::Allow);
            assert_eq!(trace.rule_id, RuleId::OrchestratorExempt);
            assert_eq!(trace.evaluated_rules[0].outcome, RuleOutcome::Bypass);
            if snapshot.requested.available == Reading::Known(false) {
                assert!(trace.summary.contains("no available fallback"));
            }
            trace.validate().unwrap();
        }
    }
}

#[test]
fn offline_orchestrator_uses_first_valid_available_alternative_only() {
    let mut unknown = healthy("agy");
    unknown.available = Reading::Unknown;
    let mut snapshot = input(
        CallerRole::Orchestrator,
        provider("claude", false, 120),
        vec![
            healthy(".."),
            healthy("claude"),
            unknown,
            provider("codex", true, 125),
            healthy("gemini"),
        ],
    );
    snapshot.host = HostReadings::default();
    let config = PolicyConfig::default();
    let trace = run(&config, &snapshot);
    assert_eq!(
        trace.decision,
        Decision::Route {
            provider: "codex".into()
        }
    );
    assert_eq!(trace.rule_id, RuleId::OrchestratorAvailabilityRoute);
    for available in [Reading::Known(true), Reading::Unknown] {
        snapshot.requested.available = available;
        assert_eq!(run(&config, &snapshot).decision, Decision::Allow);
    }
}

#[test]
fn resource_ceilings_delay_even_with_an_eligible_fallback() {
    let config = PolicyConfig::default();
    for (ram, cpu, rule) in [(90, 10, RuleId::RamCeiling), (10, 95, RuleId::CpuCeiling)] {
        let mut snapshot = input(
            CallerRole::Worker,
            provider("claude", false, 125),
            vec![healthy("codex")],
        );
        snapshot.host = HostReadings {
            ram_pct: Reading::Known(ram),
            cpu_pct: Reading::Known(cpu),
        };
        let trace = run(&config, &snapshot);
        assert!(
            !trace
                .evaluated_rules
                .iter()
                .any(|r| r.rule_id == RuleId::FallbackEligibility)
        );
        assert!(
            trace
                .evaluated_rules
                .iter()
                .any(|r| r.rule_id == rule && r.provider.is_none())
        );
        assert_eq!(
            trace.decision,
            Decision::Delay {
                retry_after_secs: DEFAULT_RESOURCE_RETRY_AFTER_SECS
            }
        );
        assert_eq!(trace.rule_id, rule);
    }
}

#[test]
fn unavailable_provider_holds_without_fallback() {
    let trace = run(
        &PolicyConfig::default(),
        &input(CallerRole::Worker, provider("claude", false, 10), vec![]),
    );
    assert_eq!(
        trace.decision,
        Decision::Hold {
            reason: HoldReason::ProviderUnavailable
        }
    );
}

#[test]
fn partial_config_uses_named_defaults() {
    let config: PolicyConfig = serde_json::from_value(json!({"ram_ceiling_pct": 75})).unwrap();
    assert_eq!(config.ram_ceiling_pct, 75);
    assert_eq!(config.worker_quota_cap_pct, DEFAULT_WORKER_QUOTA_CAP_PCT);
    assert_eq!(
        config.background_quota_cap_pct,
        DEFAULT_BACKGROUND_QUOTA_CAP_PCT
    );
    assert_eq!(config.schema_version, POLICY_EVAL_SCHEMA_VERSION);
    assert_eq!(config.unknown_reading, UnknownReadingPolicy::FailClosed);
}

#[test]
fn unknown_fields_fail_closed() {
    let rejected = [
        json!({"orchestrator_exempt": false}),
        json!({"worker_quota_cap": 50}),
        json!({"unknown_reading": {"fallback_route": {"provider": "codex", "force": true}}}),
        json!({"unknown_reading": "allow"}),
    ];
    for value in rejected {
        let error = serde_json::from_value::<PolicyConfig>(value.clone())
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown"), "{value}: {error}");
    }
    let input_extra = json!({"role": "worker", "requested": {"provider": "claude"}, "ttl": 5});
    assert!(serde_json::from_value::<EvaluationInput>(input_extra).is_err());
    let reading_extra =
        json!({"role": "worker", "requested": {"provider": "claude", "gpu_pct": {"known": 5}}});
    assert!(serde_json::from_value::<EvaluationInput>(reading_extra).is_err());
    let decision_extra = json!({"delay": {"retry_after_secs": 5, "jitter": 1}});
    assert!(serde_json::from_value::<Decision>(decision_extra).is_err());
    assert!(serde_json::from_value::<CallerRole>(json!("admin")).is_err());
}

#[test]
fn invalid_config_and_input_are_rejected() {
    let base = input(CallerRole::Worker, healthy("claude"), vec![]);
    let config_errors = [
        (
            PolicyConfig {
                ram_ceiling_pct: 0,
                ..PolicyConfig::default()
            },
            PolicyEvalError::ThresholdOutOfRange {
                field: "ram_ceiling_pct",
                value: 0,
            },
        ),
        (
            PolicyConfig {
                cpu_ceiling_pct: 101,
                ..PolicyConfig::default()
            },
            PolicyEvalError::ThresholdOutOfRange {
                field: "cpu_ceiling_pct",
                value: 101,
            },
        ),
        (
            PolicyConfig {
                background_quota_cap_pct: 96,
                ..PolicyConfig::default()
            },
            PolicyEvalError::BackgroundCapAboveWorkerCap {
                background: 96,
                worker: 95,
            },
        ),
        (
            PolicyConfig {
                resource_retry_after_secs: 0,
                ..PolicyConfig::default()
            },
            PolicyEvalError::RetryAfterOutOfRange { value: 0 },
        ),
        (
            PolicyConfig {
                unknown_reading: UnknownReadingPolicy::FallbackRoute {
                    provider: "Bad Id".to_owned(),
                },
                ..PolicyConfig::default()
            },
            PolicyEvalError::InvalidProviderId {
                provider: "Bad Id".to_owned(),
            },
        ),
    ];
    for (config, expected) in config_errors {
        assert_eq!(evaluate(&config, &base).unwrap_err(), expected);
    }
    let config = PolicyConfig::default();
    let mut over = base.clone();
    over.host.ram_pct = Reading::Known(101);
    assert_eq!(
        evaluate(&config, &over).unwrap_err(),
        PolicyEvalError::ReadingOutOfRange {
            metric: Metric::RamPct,
            value: 101
        }
    );
    let duplicate = input(
        CallerRole::Worker,
        healthy("claude"),
        vec![healthy("claude")],
    );
    assert_eq!(
        evaluate(&config, &duplicate).unwrap_err(),
        PolicyEvalError::DuplicateProvider {
            provider: "claude".to_owned()
        }
    );
    let crowd = input(
        CallerRole::Worker,
        healthy("claude"),
        (0..=MAX_CANDIDATES)
            .map(|i| healthy(&format!("p{i}")))
            .collect(),
    );
    assert_eq!(
        evaluate(&config, &crowd).unwrap_err(),
        PolicyEvalError::TooManyCandidates {
            count: MAX_CANDIDATES + 1
        }
    );
}

#[test]
fn snapshot_fixtures_replay_byte_identically() {
    let cases: Vec<Value> = serde_json::from_str(REPLAY_FIXTURES).unwrap();
    assert!(cases.len() >= 9, "fixture file lost cases");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let config: PolicyConfig = serde_json::from_value(case["config"].clone()).unwrap();
        let input: EvaluationInput = serde_json::from_value(case["input"].clone()).unwrap();
        let expected_bytes = serde_json::to_vec(&case["expected"]).unwrap();
        let first = serde_json::to_vec(&run(&config, &input)).unwrap();
        let second = serde_json::to_vec(&run(&config, &input)).unwrap();
        assert_eq!(first, second, "{name}: replay is not deterministic");
        assert_eq!(
            String::from_utf8_lossy(&first),
            String::from_utf8_lossy(&expected_bytes),
            "{name}: trace drifted from fixture"
        );
        let decoded: DecisionTrace = serde_json::from_slice(&first).unwrap();
        decoded.validate().unwrap();
        assert_eq!(
            serde_json::to_vec(&run(&decoded.config, &decoded.observed_readings)).unwrap(),
            first,
            "{name}: standalone replay changed bytes"
        );
        assert_eq!(
            serde_json::to_vec(&decoded).unwrap(),
            first,
            "{name}: round trip changed bytes"
        );
    }
}

#[test]
fn unmetered_is_explicit_for_requested_and_fallback_providers() {
    let config = PolicyConfig::default();
    for name in ["qwen4", "bonsai", "local"] {
        let local: ProviderReadings = serde_json::from_value(json!({
            "provider": name, "available": {"known": true}, "quota_pct": "unmetered"
        }))
        .unwrap();
        let direct = run(&config, &input(CallerRole::Worker, local.clone(), vec![]));
        assert_eq!(direct.decision, Decision::Allow);
        let fallback = run(
            &config,
            &input(
                CallerRole::BackgroundLoop,
                provider("claude", true, 125),
                vec![provider("codex", true, 101), local],
            ),
        );
        assert_eq!(
            fallback.decision,
            Decision::Route {
                provider: name.into()
            }
        );
        for trace in [direct, fallback] {
            assert!(
                trace
                    .evaluated_rules
                    .iter()
                    .any(|r| r.rule_id == RuleId::QuotaCap
                        && r.provider.as_deref() == Some(name)
                        && r.outcome == RuleOutcome::Bypass)
            );
        }
    }
}

#[test]
fn overage_is_a_quota_failure_but_caps_cannot_exceed_100() {
    let snapshot = input(CallerRole::Worker, provider("claude", true, 255), vec![]);
    let mut config = PolicyConfig {
        worker_quota_cap_pct: 100,
        ..Default::default()
    };
    assert_eq!(
        run(&config, &snapshot).decision,
        Decision::Hold {
            reason: HoldReason::QuotaCapReached
        }
    );
    config.worker_quota_cap_pct = 101;
    assert!(matches!(
        evaluate(&config, &snapshot),
        Err(PolicyEvalError::ThresholdOutOfRange { .. })
    ));
}

#[test]
fn unknown_policy_precedes_ordinary_routing_even_when_offline() {
    let closed = PolicyConfig::default();
    let fallback = PolicyConfig {
        unknown_reading: UnknownReadingPolicy::FallbackRoute {
            provider: "codex".into(),
        },
        ..Default::default()
    };
    for metric in [Metric::QuotaPct, Metric::RamPct, Metric::CpuPct] {
        let mut snapshot = input(
            CallerRole::Worker,
            provider("claude", false, 100),
            vec![healthy("gemini"), healthy("codex")],
        );
        match metric {
            Metric::QuotaPct => snapshot.requested.quota_pct = QuotaReading::Unknown,
            Metric::RamPct => snapshot.host.ram_pct = Reading::Unknown,
            Metric::CpuPct => snapshot.host.cpu_pct = Reading::Unknown,
            Metric::Availability => unreachable!(),
        }
        assert_eq!(
            run(&closed, &snapshot).decision,
            Decision::Hold {
                reason: HoldReason::UnknownReading { metric }
            }
        );
        let route = run(&fallback, &snapshot);
        assert_eq!(
            route.decision,
            Decision::Route {
                provider: "codex".into()
            }
        );
        assert_eq!(route.rule_id, RuleId::UnknownReading);
        snapshot.candidates.pop();
        assert!(matches!(
            run(&fallback, &snapshot).decision,
            Decision::Hold { .. }
        ));
    }
}

#[test]
fn unknown_fallback_cannot_bypass_a_known_host_ceiling() {
    let mut snapshot = input(
        CallerRole::Worker,
        healthy("claude"),
        vec![healthy("codex")],
    );
    snapshot.host.ram_pct = Reading::Unknown;
    snapshot.host.cpu_pct = Reading::Known(100);
    let config = PolicyConfig {
        unknown_reading: UnknownReadingPolicy::FallbackRoute {
            provider: "codex".into(),
        },
        ..Default::default()
    };
    assert!(matches!(
        run(&config, &snapshot).decision,
        Decision::Delay { .. }
    ));
}

#[test]
fn provider_ids_follow_registry_grammar() {
    let config = PolicyConfig::default();
    for bad in [
        "",
        ".",
        "..",
        "_abc",
        "-abc",
        "abc.def",
        "UP",
        "x\n",
        &"x".repeat(65),
    ] {
        for snapshot in [
            input(CallerRole::Worker, healthy(bad), vec![]),
            input(CallerRole::Worker, healthy("claude"), vec![healthy(bad)]),
        ] {
            assert_eq!(
                evaluate(&config, &snapshot).unwrap_err(),
                PolicyEvalError::InvalidProviderId {
                    provider: bad.into()
                }
            );
        }
    }
    for good in ["0", "a_1-b", &"x".repeat(64)] {
        assert_eq!(
            run(&config, &input(CallerRole::Worker, healthy(good), vec![])).decision,
            Decision::Allow
        );
    }
}

#[test]
fn versions_are_checked_on_load_and_on_typed_values() {
    let version = POLICY_EVAL_SCHEMA_VERSION + 1;
    assert!(serde_json::from_value::<PolicyConfig>(json!({"schema_version":version})).is_err());
    let mut trace = run(
        &PolicyConfig::default(),
        &input(CallerRole::Worker, healthy("claude"), vec![]),
    );
    let err = PolicyEvalError::UnsupportedSchemaVersion { version };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        json!({"unsupported_schema_version":{"version":version}})
    );
    trace.config.schema_version = version;
    assert_eq!(trace.validate(), Err(err.clone()));
    assert!(
        serde_json::from_value::<DecisionTrace>(serde_json::to_value(&trace).unwrap()).is_err()
    );
    trace.config.schema_version = POLICY_EVAL_SCHEMA_VERSION;
    trace.schema_version = version;
    assert_eq!(trace.validate(), Err(err));
    assert!(
        serde_json::from_value::<DecisionTrace>(serde_json::to_value(&trace).unwrap()).is_err()
    );
}
