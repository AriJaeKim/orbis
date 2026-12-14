use super::*;
use serde_json::{Value, json};

const REPLAY_FIXTURES: &str = include_str!("replay_fixtures.json");

type ClearReading = fn(&mut ProviderReadings);

fn provider(name: &str, available: bool, quota: u8, ram: u8, cpu: u8) -> ProviderReadings {
    ProviderReadings {
        provider: name.to_owned(),
        available: Reading::Known(available),
        quota_pct: Reading::Known(quota),
        ram_pct: Reading::Known(ram),
        cpu_pct: Reading::Known(cpu),
    }
}

fn healthy(name: &str) -> ProviderReadings {
    provider(name, true, 10, 20, 30)
}

fn input(
    role: CallerRole,
    requested: ProviderReadings,
    candidates: Vec<ProviderReadings>,
) -> EvaluationInput {
    EvaluationInput {
        role,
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
    assert_eq!(readings.quota_pct, Reading::Unknown);
    assert_eq!(readings.ram_pct, Reading::Unknown);
    assert_eq!(readings.cpu_pct, Reading::Unknown);
    assert_ne!(readings.quota_pct, Reading::Known(0));
    let encoded = serde_json::to_value(&readings).unwrap();
    assert_eq!(encoded["quota_pct"], json!("unknown"));
    let zero: Reading<u8> = serde_json::from_value(json!({"known": 0})).unwrap();
    assert_eq!(zero, Reading::Known(0));
    assert!(serde_json::from_value::<Reading<u8>>(json!(null)).is_err());
    assert!(serde_json::from_value::<Reading<u8>>(json!(0)).is_err());
}

#[test]
fn unknown_requested_readings_hold_under_fail_closed() {
    let config = PolicyConfig::default();
    let cases: [(ClearReading, Metric); 4] = [
        (|p| p.available = Reading::Unknown, Metric::Availability),
        (|p| p.quota_pct = Reading::Unknown, Metric::QuotaPct),
        (|p| p.ram_pct = Reading::Unknown, Metric::RamPct),
        (|p| p.cpu_pct = Reading::Unknown, Metric::CpuPct),
    ];
    for (clear, metric) in cases {
        let mut requested = healthy("claude");
        clear(&mut requested);
        let trace = run(
            &config,
            &input(CallerRole::Worker, requested, vec![healthy("codex")]),
        );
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
    zero.quota_pct = Reading::Known(0);
    assert_eq!(
        run(&config, &input(CallerRole::Worker, zero, vec![])).decision,
        Decision::Allow
    );
    let mut unknown = healthy("claude");
    unknown.quota_pct = Reading::Unknown;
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
    requested.quota_pct = Reading::Unknown;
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
    unknown_fallback.cpu_pct = Reading::Unknown;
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
    assert_eq!(
        held.evaluated_rules.last().unwrap().detail,
        "cpu_pct is unknown"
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
    unknown_quota.quota_pct = Reading::Unknown;
    let trace = run(
        &config,
        &input(
            CallerRole::Worker,
            provider("claude", true, 97, 20, 30),
            vec![
                unknown_quota,
                provider("qwen4", false, 0, 20, 30),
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
            ("qwen4", RuleOutcome::Fail),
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
            provider("claude", true, 95, 20, 30),
            vec![provider("codex", true, 99, 20, 30)],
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
    let below = provider("claude", true, DEFAULT_WORKER_QUOTA_CAP_PCT - 1, 20, 30);
    assert_eq!(
        run(&config, &input(CallerRole::Worker, below, vec![])).decision,
        Decision::Allow
    );
    let at = provider("claude", true, DEFAULT_WORKER_QUOTA_CAP_PCT, 20, 30);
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
    let requested = provider("claude", true, 85, 20, 30);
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
    let exhausted = provider("claude", false, 100, 100, 100);
    let unknown: ProviderReadings = serde_json::from_value(json!({"provider": "claude"})).unwrap();
    for requested in [exhausted, unknown] {
        let trace = run(&config, &input(CallerRole::Orchestrator, requested, vec![]));
        assert_eq!(trace.decision, Decision::Allow);
        assert_eq!(trace.rule_id, RuleId::OrchestratorExempt);
        assert_eq!(trace.evaluated_rules.len(), 1);
        assert_eq!(trace.evaluated_rules[0].outcome, RuleOutcome::Pass);
    }
}

#[test]
fn non_exempt_orchestrator_is_paced_like_a_worker() {
    let config = PolicyConfig {
        orchestrator_exempt: false,
        ..PolicyConfig::default()
    };
    let trace = run(
        &config,
        &input(
            CallerRole::Orchestrator,
            provider("claude", true, 99, 20, 30),
            vec![],
        ),
    );
    assert_eq!(
        trace.decision,
        Decision::Hold {
            reason: HoldReason::QuotaCapReached
        }
    );
}

#[test]
fn resource_ceilings_delay_without_fallback() {
    let config = PolicyConfig::default();
    for (ram, cpu, rule) in [(90, 10, RuleId::RamCeiling), (10, 95, RuleId::CpuCeiling)] {
        let trace = run(
            &config,
            &input(
                CallerRole::Worker,
                provider("qwen4", true, 10, ram, cpu),
                vec![],
            ),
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
        &input(
            CallerRole::Worker,
            provider("claude", false, 10, 20, 30),
            vec![],
        ),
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
    assert_eq!(config.orchestrator_exempt, DEFAULT_ORCHESTRATOR_EXEMPT);
    assert_eq!(config.unknown_reading, UnknownReadingPolicy::FailClosed);
}

#[test]
fn unknown_fields_fail_closed() {
    let rejected = [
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
    let over = input(
        CallerRole::Worker,
        provider("claude", true, 101, 20, 30),
        vec![],
    );
    assert_eq!(
        evaluate(&config, &over).unwrap_err(),
        PolicyEvalError::ReadingOutOfRange {
            provider: "claude".to_owned(),
            metric: Metric::QuotaPct,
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
    assert!(cases.len() >= 6, "fixture file lost cases");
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
        assert_eq!(
            serde_json::to_vec(&decoded).unwrap(),
            first,
            "{name}: round trip changed bytes"
        );
    }
}
