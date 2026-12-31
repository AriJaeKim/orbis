use super::tests::{healthy_meters, now, req};
use super::*;
use crate::auto_task_routing::{TaskTier, default_rules, model_choices, validate_rules};
use crate::ports::models::CATALOG;
use serde_json::json;
use std::collections::BTreeSet;

#[test]
fn offload_after_chain_respects_admission() {
    let run =
        |target: Option<&str>, task: &DispatchEvalRequest, status: &Value, providers: &Value| {
            let row = serde_json::from_value(json!({
                "name":"Code","id":"code","enabled":true,"priority":10,
                "task_match":"rust","primary":"claude-opus-5-6","fallbacks":["gpt-6.2-sol"],
                "offload":target
            }))
            .unwrap();
            let rule = crate::auto_task_routing::resolve_rule(&[row], "rust", &[], false);
            evaluate_for_tier(
                task,
                status,
                providers,
                None,
                now(),
                TierSelection {
                    rule: Some(&rule),
                    ..Default::default()
                },
                |_| true,
            )
        };
    let task = req(TaskKind::Implementation, RiskLevel::Medium);
    let capped = healthy_meters(86., 86., 20.);
    let target = Some("gemini-4-neon");
    let empty = json!({});
    let healthy = healthy_meters(20., 20., 20.);
    let legacy = run(None, &task, &healthy, &empty);
    assert_eq!(legacy.model.as_deref(), Some("claude-opus-5-6"));
    assert_eq!(legacy.eligible_fallbacks.len(), 1);
    assert_eq!(legacy.fallback.unwrap().model, "gpt-6.2-sol");
    assert!(!run(None, &task, &capped, &empty).allowed);
    assert_eq!(run(target, &task, &capped, &empty).model.as_deref(), target);
    assert_eq!(
        run(target, &task, &healthy, &empty).eligible_fallbacks[1].model,
        "gemini-4-neon"
    );
    assert!(!run(target, &task, &healthy_meters(86., 86., 86.), &empty).allowed);
    assert!(
        !run(
            target,
            &task,
            &capped,
            &json!({"antigravity":{"enabled":false}})
        )
        .allowed
    );
    assert!(!run(Some("gemini-4-blocked"), &task, &capped, &empty).allowed);
    let mut ml = task.clone();
    ml.touches_ml = Some(true);
    assert!(!run(Some("gemini-4-hydrogen"), &ml, &capped, &empty).allowed);
    let high = req(TaskKind::Implementation, RiskLevel::High);
    assert!(!run(target, &high, &capped, &empty).allowed);
    let mut blind = req(TaskKind::BlindReview, RiskLevel::Medium);
    blind.author_provider = Some(ProviderKind::Antigravity);
    blind.reviewer_family = Some(ProviderKind::Antigravity);
    assert!(!run(target, &blind, &capped, &empty).allowed);
    blind.author_provider = Some(ProviderKind::Claude);
    blind.reviewer_family = Some(ProviderKind::Codex);
    assert_eq!(run(target, &blind, &healthy, &empty).provider, Some(ProviderKind::Codex));
    assert!(!run(target, &blind, &capped, &empty).allowed);
}

#[test]
fn provider_ids_preserve_offered_spelling_and_reject_ambiguous_pins() {
    let mut providers = json!({
        "codex":{"models":["Vendor/Model@v2", "vendor/gemini-4-blocked:latest", "bad id", "../bad"]},
        "claude":{"models":["shared-id"]},
        "antigravity":{"models":["SHARED-ID","claude-sonnet-5-5"]},
    });
    let mut rule = default_rules().remove(1);
    rule.model = "Shared-Id".into();
    assert_eq!(rule.pin(&providers), None);
    let choices = json!(model_choices(&providers));
    assert_eq!(choices["standard"], json!(["auto", "Vendor/Model@v2"]));
    providers["claude"]["enabled"] = json!(false);
    assert_eq!(
        rule.pin(&providers),
        Some((ProviderKind::Antigravity, "SHARED-ID"))
    );
    rule.model = "vendor/model@V2".into();
    let decision = evaluate_for_tier(
        &req(TaskKind::Implementation, RiskLevel::Medium),
        &healthy_meters(5., 60., 10.),
        &providers,
        None,
        now(),
        TierSelection {
            rule: Some(&rule),
            ..Default::default()
        },
        |_| true,
    );
    assert_eq!(decision.provider, Some(ProviderKind::Codex));
    assert_eq!(decision.model.as_deref(), Some("Vendor/Model@v2"));
    assert!(!catalog_allows(
        &providers,
        ProviderKind::Codex,
        "vendor/gemini-4-blocked:latest",
        None
    ));
}

#[test]
fn catalog_respects_sundowns_and_every_prompt_tier_choice_round_trips() {
    let mut ids = BTreeSet::new();
    let mut status = healthy_meters(50., 50., 50.);
    status["ram_used_pct"] = json!(40);
    for local in ["bonsai", "qwen4"] {
        status["meters"][local] = json!({"online":true, "as_of":now()});
    }
    let choices = json!(model_choices(&Value::Null));
    for tier in TaskTier::ALL {
        let models = choices[tier.id()].as_array().unwrap();
        assert_eq!(models[0], "auto");
        assert!(
            models[1..]
                .windows(2)
                .all(|pair| pair[0].as_str() < pair[1].as_str())
        );
        let expected: BTreeSet<_> = CATALOG
            .iter()
            .filter(|m| {
                m.provider.has_weekly_quota()
                    && (m.tiers.contains(&tier.model_tier())
                        || m.legacy_pins.contains(&tier.model_tier()))
            })
            .map(|m| m.id)
            .collect();
        assert_eq!(json!(expected), json!(&models[1..]));
        for id in expected {
            let mut rules = default_rules();
            rules.iter_mut().find(|r| r.tier == tier).unwrap().model = id.into();
            validate_rules(&rules).unwrap();
            let rule = rules.iter().find(|r| r.tier == tier).unwrap();
            let provider = rule.pinned_provider(&Value::Null).unwrap();
            let decision = evaluate_for_tier(
                &req(TaskKind::Implementation, RiskLevel::Medium),
                &status,
                &Value::Null,
                None,
                now(),
                TierSelection {
                    tier: Some(tier.model_tier()),
                    rule: Some(rule),
                    ..Default::default()
                },
                |kind| kind == provider,
            );
            assert_eq!(decision.model.as_deref(), Some(id), "{decision:?}");
        }
    }
    for model in CATALOG {
        assert!(ids.insert(model.id), "duplicate {}", model.id);
        let providers = json!({(model.provider.as_str()): {"models":[model.id]}});
        for &tier in model.tiers {
            let decision = evaluate_for_tier(
                &req(TaskKind::Implementation, RiskLevel::Medium),
                &status,
                &providers,
                None,
                now(),
                TierSelection {
                    tier: Some(tier),
                    ..Default::default()
                },
                |kind| kind == model.provider,
            );
            if effort_matrix::successor(model.id) != model.id {
                assert!(!decision.allowed, "{decision:?}");
                continue;
            }
            assert_eq!(decision.model.as_deref(), Some(model.id), "{decision:?}");
            let task = match tier {
                ModelTier::Lightweight => TaskTier::Light,
                ModelTier::MidWeight => TaskTier::Standard,
                ModelTier::Flagship => TaskTier::Deep,
            };
            assert_eq!(decision.effort, effort_matrix::target(model.id, task));
        }
    }
    for id in [
        "claude-sonnet-5-6",
        "claude-opus-5-6",
        "gpt-6.2-astra",
        "gpt-6.1-terra",
        "gemini-4-carbon",
        "gemini-4-hydrogen",
        "bonsai-2.5-27b",
    ] {
        assert!(ids.contains(id), "{id}");
    }
}

fn shuffled_catalog(mut seed: u32) -> Value {
    let mut catalog = json!({});
    for provider in ProviderKind::ALL {
        let mut models: Vec<_> = CATALOG
            .iter()
            .filter(|m| m.provider == provider)
            .map(|m| m.id)
            .collect();
        for i in (1..models.len()).rev() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            models.swap(i, (seed as usize) % (i + 1));
        }
        catalog[provider.as_str()] = json!({"enabled":true, "models":models});
    }
    catalog
}

#[test]
fn every_tier_burn_and_isolation_combination_is_order_independent() {
    let catalogs: Vec<_> = (0..32).map(shuffled_catalog).collect();
    for rule in default_rules() {
        let (ordinary, burned) = match rule.tier {
            TaskTier::Trivial | TaskTier::Light => ("claude-haiku-5-5", "gemini-4-hydrogen"),
            TaskTier::Standard => ("claude-sonnet-5-6", "gemini-4-carbon"),
            TaskTier::Complex | TaskTier::Deep | TaskTier::Critical => {
                ("claude-opus-5-6", ASTRA_MODEL)
            }
        };
        for burn in [false, true] {
            let mut status = healthy_meters(10., 50., 70.);
            for ml in [false, true] {
                status["model_burn_modes"] = json!({(burned):burn, "gemini-4-neon":ml && burn});
                let mut task = req(TaskKind::Implementation, RiskLevel::Medium);
                task.touches_ml = Some(ml);
                let evaluate = |providers| {
                    evaluate_for_tier(
                        &task,
                        &status,
                        providers,
                        None,
                        now(),
                        TierSelection {
                            tier: Some(rule.tier.model_tier()),
                            rule: Some(&rule),
                            ..Default::default()
                        },
                        |_| true,
                    )
                };
                let baseline = evaluate(&catalogs[0]);
                let expected = match (ml, burn) {
                    (true, _) => ASTRA_MODEL,
                    (false, true) if matches!(rule.tier, TaskTier::Trivial | TaskTier::Light | TaskTier::Standard) => ordinary,
                    (false, true) => burned,
                    (false, false) => ordinary,
                };
                assert_eq!(baseline.model.as_deref(), Some(expected), "{baseline:?}");
                assert_eq!(baseline.effort, Some(rule.effort));
                if ml {
                    assert!(baseline.eligible_fallbacks.iter().all(|f| {
                        crate::runner::targets::ml_target(f.provider.as_str(), &f.model)
                    }));
                }
                for providers in &catalogs[1..] {
                    assert_eq!(evaluate(providers), baseline);
                }
            }
        }
    }
}

#[test]
fn capability_then_burn_then_headroom_then_effort_then_canonical_id() {
    let mut status = healthy_meters(50., 40., 80.);
    status["model_burn_modes"] = json!({"claude-sonnet-5-6":true, "disabled":true});
    let providers = json!({
        "claudeAgent":{"models":["claude-sonnet-5-5","claude-sonnet-5-6"]},
        "codex":{"models":[
            {"id":"disabled","enabled":false}, {"id":"wrong-effort","supported_effort_levels":["high"]},
            "gpt-6.2-sol", {"id":"new-z","tier":"standard","supported_effort_levels":["medium"]},
            {"id":"new-a","tier":"standard","supported_effort_levels":["medium"]},
            "gemini-4-blocked", "bad id"
        ]},
        "antigravity":{"enabled":false, "burn_mode":true}
    });
    let task = req(TaskKind::Implementation, RiskLevel::Medium);
    let evaluate = |policy: &crate::auto_router::AutoRoutePolicy| {
        evaluate_for_tier(
            &task,
            &status,
            &providers,
            None,
            now(),
            TierSelection {
                policy: Some(policy),
                ..Default::default()
            },
            |_| true,
        )
    };
    let mut policy = crate::auto_router::AutoRoutePolicy::default();
    let decision = evaluate(&policy);
    assert_eq!(decision.model.as_deref(), Some("claude-sonnet-5-6"));
    assert_eq!(decision.fallback.unwrap().model, "new-a");
    policy
        .capability_scores
        .insert(("codex".into(), "new-z".into()), 0.95);
    assert_eq!(evaluate(&policy).model.as_deref(), Some("new-z"));
    policy
        .capability_scores
        .insert(("codex".into(), "new-z".into()), 0.1);
    policy
        .capability_scores
        .insert(("claude".into(), "claude-sonnet-5-6".into()), 0.1);
    assert_eq!(evaluate(&policy).model.as_deref(), Some("new-a"));
}

#[test]
fn burn_can_choose_a_sibling_but_never_override_caps_or_an_explicit_pin() {
    let mut state = ToggleState::default();
    state
        .burn_mode_models
        .insert("CLAUDE-SONNET-5-6".into(), true);
    let mut status = healthy_meters(70., 20., 55.);
    overlay_pre_reset_burn_windows(&mut status, &state);
    let providers = json!({"codex":{"burn_mode":true}});
    let task = req(TaskKind::Implementation, RiskLevel::Medium);
    let mut rule = default_rules().remove(1);
    let decide = |status: &Value, rule: &crate::auto_task_routing::AutoRoutingRule| {
        evaluate_for_tier(
            &task,
            status,
            &providers,
            None,
            now(),
            TierSelection {
                rule: Some(rule),
                ..Default::default()
            },
            |_| true,
        )
    };
    assert_eq!(
        decide(&status, &rule).model.as_deref(),
        Some("claude-sonnet-5-6")
    );
    rule.model = "claude-fable-5-2".into();
    assert_eq!(
        decide(&status, &rule).model.as_deref(),
        Some("claude-fable-5-2")
    );
    status["meters"]["claude"]["five_hour"]["pct"] = json!(85.);
    let capped = decide(&status, &rule);
    assert_eq!(capped.provider, Some(ProviderKind::Codex));
    assert!(
        !capped
            .eligible_fallbacks
            .iter()
            .any(|f| f.provider == ProviderKind::Claude)
    );
}

#[test]
fn light_never_promotes_sol_even_under_burn_or_missing_siblings() {
    let mut status = healthy_meters(90., 5., 90.);
    status["model_burn_modes"] = json!({"gpt-6.2-sol":true});
    let task = req(TaskKind::Mechanical, RiskLevel::Low);
    let mut providers = json!({"codex":{"models":["gpt-6.2-sol","gpt-6-luna"]}});
    assert_eq!(
        evaluate_at(&task, &status, &providers, None, now())
            .model
            .as_deref(),
        Some("gpt-6-luna")
    );
    providers["codex"]["models"] = json!(["gpt-6.2-sol", {"id":"gpt-6-luna","enabled":false}]);
    assert!(!evaluate_at(&task, &status, &providers, None, now()).allowed);
}

#[test]
fn mixed_case_builtin_keeps_offered_id_and_canonical_ownership_and_tier() {
    let providers = json!({
        "codex":{"models":[{"id":"GpT-6-LuNa","tier":"flagship"}]},
        "claude":{"models":["GPT-6-LUNA"]},
    });
    let menu = json!(model_choices(&providers));
    assert!(
        menu["light"]
            .as_array()
            .unwrap()
            .contains(&json!("GpT-6-LuNa"))
    );
    assert!(
        !menu["complex"]
            .as_array()
            .unwrap()
            .contains(&json!("GpT-6-LuNa"))
    );
    let mut rule = default_rules().remove(0);
    rule.model = "gpt-6-luna".into();
    assert_eq!(
        rule.pin(&providers),
        Some((ProviderKind::Codex, "GpT-6-LuNa"))
    );
    let d = evaluate_for_tier(
        &req(TaskKind::Mechanical, RiskLevel::Low),
        &healthy_meters(5., 20., 30.),
        &providers,
        None,
        now(),
        TierSelection {
            rule: Some(&rule),
            tier: Some(ModelTier::Lightweight),
            ..Default::default()
        },
        |_| true,
    );
    assert_eq!(d.model.as_deref(), Some("GpT-6-LuNa"));
}

#[test]
fn legacy_burn_overrides_reach_successors_during_tier_selection() {
    for (legacy, current, competitor, risk, enabled) in [
        ("claude-opus-5-5", "claude-opus-5-6", ASTRA_MODEL, RiskLevel::High, true),
        ("claude-sonnet-5-5", "claude-sonnet-5-6", "gpt-6.2-sol", RiskLevel::Medium, false),
    ] {
        let providers = json!({
            "claude":{"models":[current], "burn_mode": !enabled},
            "codex":{"models":[competitor]}, "antigravity":{"enabled":false}
        });
        let decide = |state: &ToggleState| {
            let mut status = healthy_meters(70., 10., 40.);
            overlay_pre_reset_burn_windows(&mut status, state);
            evaluate_for_tier(
                &req(TaskKind::Implementation, risk), &status, &providers, None, now(),
                TierSelection::default(), |_| true,
            ).model.unwrap()
        };
        let mut state = ToggleState::default();
        assert_eq!(decide(&state), if enabled { competitor } else { current });
        state.burn_mode_models.insert(legacy.into(), enabled);
        assert_eq!(decide(&state), if enabled { current } else { competitor });
        if !enabled {
            state.burn_mode_models.insert("claude-fable-5-2".into(), true);
            assert_eq!(decide(&state), competitor);
            state.burn_mode_models.insert(current.into(), true);
            assert_eq!(decide(&state), current);
        }
    }
}

#[test]
fn catch_up_precedes_capability_ranking_but_respects_the_minimum() {
    let status = usage::catch_up_burn_tests::snapshot(now(), 45.);
    let providers = json!({
        "claude":{"models":["claude-sonnet-5-6"]},
        "codex":{"models":["gpt-6.2-sol"]}
    });
    let mut policy = crate::auto_router::AutoRoutePolicy::default();
    policy.capability_scores.insert(("codex".into(), "gpt-6.2-sol".into()), 0.95);
    for (score, expected) in [(0.50, ProviderKind::Claude), (0.10, ProviderKind::Codex)] {
        policy.capability_scores.insert(("claude".into(), "claude-sonnet-5-6".into()), score);
        let decision = evaluate_for_tier(
            &req(TaskKind::Implementation, RiskLevel::Medium), &status, &providers, None, now(),
            TierSelection { policy: Some(&policy), ..Default::default() }, |_| true,
        );
        assert_eq!(decision.provider, Some(expected));
    }
}

#[test]
fn burn_overlay_excludes_lightweight_models_even_if_explicitly_enabled() {
    let mut state = ToggleState::default();
    for model in ["claude-haiku-4-5", "gpt-6-luna", "gpt-6-TERRA", "gemini-carbon", "gemini-hydrogen"] {
        state.burn_mode_models.insert(model.into(), true);
        assert!(!burn_model_allowed(model));
    }
    state.burn_mode_models.insert("gpt-6.2-sol".into(), true);
    let mut status = json!({});
    overlay_pre_reset_burn_windows(&mut status, &state);
    assert_eq!(status["model_burn_modes"], json!({"gpt-6.2-sol":true}));
}

#[test]
fn initial_model_selection_filters_by_required_inputs_tools_and_context() {
    let status = healthy_meters(20., 20., 20.);
    let providers = json!({
        "claude": {"models": [
            {
                "id": "claude-sonnet-5-6",
                "capabilities": {"supportsTools": false, "supportsVision": false, "contextWindow": 32000}
            }
        ]},
        "codex": {"models": [
            {
                "id": "gpt-6.2-sol",
                "capabilities": {"supportsTools": true, "supportsVision": true, "contextWindow": 200000}
            }
        ]},
        "antigravity": {"enabled": false}
    });
    let task = req(TaskKind::Implementation, RiskLevel::Medium);
    let select = |requirements: crate::auto_router::ModelRequirements| {
        let policy = crate::auto_router::AutoRoutePolicy {
            requirements,
            ..Default::default()
        };
        evaluate_for_tier(
            &task,
            &status,
            &providers,
            None,
            now(),
            TierSelection {
                policy: Some(&policy),
                ..Default::default()
            },
            |_| true,
        )
    };
    assert_eq!(
        select(crate::auto_router::ModelRequirements {
            requires_tools: true,
            ..Default::default()
        })
        .provider,
        Some(ProviderKind::Codex)
    );
    assert_eq!(
        select(crate::auto_router::ModelRequirements {
            requires_vision: true,
            ..Default::default()
        })
        .provider,
        Some(ProviderKind::Codex)
    );
    assert_eq!(
        select(crate::auto_router::ModelRequirements {
            min_context_tokens: Some(128_000),
            ..Default::default()
        })
        .provider,
        Some(ProviderKind::Codex)
    );
    assert!(!select(crate::auto_router::ModelRequirements {
        min_context_tokens: Some(500_000),
        ..Default::default()
    })
    .allowed);

    // Discovery catalog metadata also filters initial choices when inline caps are absent.
    let selector = Selector {
        task: TaskKind::Implementation,
        tier: ModelTier::MidWeight,
        pin: None,
        effort: EffortLevel::Medium,
        policy: Some(&crate::auto_router::AutoRoutePolicy {
            requirements: crate::auto_router::ModelRequirements {
                requires_vision: true,
                ..Default::default()
            },
            ..Default::default()
        }),
        ml: false,
        status: &status,
        providers: &json!({}),
    };
    let mut claude_catalog = effort_matrix::fixture_catalog(ProviderKind::Claude).unwrap();
    for m in &mut claude_catalog.models {
        m.capabilities.supports_vision = Some(false);
    }
    assert!(selector.select(ProviderKind::Claude, None, Some(&claude_catalog), None, None).is_none());
}
