use super::*;

#[test]
fn offload_retry_consumes_legacy_target_once() {
    let mut rule = ml_retry_rule(None);
    rule.pro.as_mut().unwrap().offload = Some("Claude-Opus-5-5".into());
    assert!(rule.skip_attempted_model("claude-opus-5-6"));
    assert!(!rule.skip_attempted_model("claude-opus-5-6"));
    assert!(rule.pro.unwrap().offload.is_none());
}

#[test]
fn five_tier_rules_and_legacy_complex_both_validate() {
    let legacy = default_rules();
    validate_rules(&legacy).unwrap();
    let modern = [
        TaskTier::Trivial,
        TaskTier::Light,
        TaskTier::Standard,
        TaskTier::Deep,
        TaskTier::Critical,
    ]
    .map(default_rule);
    validate_rules(&modern).unwrap();
    assert_eq!(
        resolve_rule(&modern, "trivial", &[], false).tier,
        TaskTier::Trivial
    );
    assert_eq!(
        resolve_rule(&modern, "trivial", &[], true).tier,
        TaskTier::Deep
    );
    assert_eq!(
        resolve_rule(&modern, "critical", &[], true).tier,
        TaskTier::Critical
    );
}

#[test]
fn explicit_pins_keep_legacy_hydrogen_and_fable() {
    for (tier, model, provider) in [
        (
            TaskTier::Light,
            "gemini-4-hydrogen",
            ProviderKind::Antigravity,
        ),
        (TaskTier::Standard, "claude-fable-5-2", ProviderKind::Claude),
        (TaskTier::Complex, "claude-fable-5-2", ProviderKind::Claude),
    ] {
        let mut rule = default_rule(tier);
        rule.model = model.into();
        rule.validate().unwrap();
        assert_eq!(rule.pinned_provider(&Value::Null), Some(provider));
    }
}

#[test]
fn mixed_case_legacy_retry_keeps_the_same_providers_sibling() {
    let mut rule = ml_retry_rule(None);
    let pro = rule.pro.as_mut().unwrap();
    pro.primary = "Claude-Opus-5-5".into();
    pro.fallbacks = vec!["CLAUDE-OPUS-5-5".into(), "claude-sonnet-5-6".into()];
    assert!(rule.skip_attempted_model("claude-opus-5-6"));
    assert_eq!(rule.chain().collect::<Vec<_>>(), ["", "claude-sonnet-5-6"]);
}

#[test]
fn skip_attempted_model_reports_only_a_real_removal() {
    let mut rule = ml_retry_rule(None);
    let pro = rule.pro.as_mut().unwrap();
    pro.primary = "claude-opus-5-5".into();
    pro.fallbacks = vec!["gpt-6.2-sol".into()];
    for (id, removed) in [
        ("gemini-helium", false),
        ("", false),
        ("claude-opus-5-6", true), // the successor that ran for the stored legacy ID
        ("claude-opus-5-6", false),
        ("gpt-6.2-sol", true),
    ] {
        assert_eq!(rule.skip_attempted_model(id), removed, "{id}");
    }
    assert!(rule.chain().all(str::is_empty));
    assert!(!default_rule(TaskTier::Light).skip_attempted_model("gpt-6-luna"));
}

#[test]
fn pro_rules_round_trip_without_affecting_tier_selection() {
    let pro = serde_json::json!({
        "id": "code_review", "name": "Review code", "enabled": true,
        "task_match": "review|docs", "primary": "claude-opus-5-5",
        "fallbacks": ["gpt-6-sol", "claude-sonnet-5-5"], "offload": "bonsai",
        "priority": MAX_PRIORITY,
    });
    let mut rules = default_rules();
    rules.push(serde_json::from_value(pro.clone()).unwrap());
    validate_rules(&rules).unwrap();
    assert_eq!(serde_json::to_value(rules.last().unwrap()).unwrap(), pro);
    for high_risk in [false, true] {
        assert_eq!(
            resolve_rule(&rules, "docs", &[], high_risk).tier,
            resolve_rule(&default_rules(), "docs", &[], high_risk).tier
        );
    }
    for (field, value) in [
        ("primary", serde_json::json!("")),
        (
            "task_match",
            serde_json::json!(" ".repeat(MAX_TASK_MATCH_CHARS)),
        ),
        ("priority", serde_json::json!(MAX_PRIORITY + 1)),
        (
            "fallbacks",
            serde_json::json!(vec!["model"; MAX_FALLBACKS + 1]),
        ),
        (
            "offload",
            serde_json::json!("x".repeat(MAX_TARGET_BYTES + 1)),
        ),
        ("id", serde_json::json!("bad/id")),
    ] {
        let mut invalid = pro.clone();
        invalid[field] = value;
        let row = serde_json::from_value(invalid).unwrap();
        assert!(validate_rules_patch(&[row]).is_err(), "{field}");
    }
}

#[test]
fn resolves_light_standard_and_complex_without_upgrading_unmatched_tasks() {
    let rules = default_rules();
    for (prompt, tier, effort) in [
        (
            "Tweak the CSS and add tests",
            TaskTier::Light,
            EffortLevel::Low,
        ),
        ("Run a delta re-check", TaskTier::Light, EffortLevel::Low),
        (
            "Review this implementation",
            TaskTier::Standard,
            EffortLevel::Medium,
        ),
        (
            "Summarize the discussion",
            TaskTier::Standard,
            EffortLevel::Medium,
        ),
        (
            "Update docs for a database migration",
            TaskTier::Complex,
            EffortLevel::High,
        ),
        (
            "Review preseason releaseNotes",
            TaskTier::Standard,
            EffortLevel::Medium,
        ),
    ] {
        let rule = resolve_rule(&rules, prompt, &[], false);
        assert_eq!((rule.tier, rule.effort), (tier, effort), "{prompt}");
    }
    assert_eq!(
        resolve_rule(&rules, "CSS tweak", &["src/auth.rs".into()], false).tier,
        TaskTier::Complex,
    );
    assert_eq!(
        resolve_rule(&rules, "Docs", &[], true).tier,
        TaskTier::Complex,
    );
}

#[test]
fn enabled_custom_rules_apply_and_disabled_rules_are_skipped() {
    let mut rules = default_rules();
    rules.push(AutoRoutingRule {
        id: "copy-edit".into(),
        label: "Copy edit".into(),
        match_keywords: vec!["docs".into()],
        tier: TaskTier::Light,
        model: "gpt-6-luna".into(),
        effort: EffortLevel::Low,
        enabled: true,
        pro: None,
    });
    assert!(validate_rules(&rules).is_ok());
    assert_eq!(resolve_rule(&rules, "DOCS", &[], false).model, "gpt-6-luna");
    rules.last_mut().unwrap().enabled = false;
    assert_eq!(resolve_rule(&rules, "DOCS", &[], false).model, "auto");
    rules[0].enabled = false;
    assert_eq!(
        resolve_rule(&rules, "DOCS", &[], false).tier,
        TaskTier::Standard
    );

    rules[2].enabled = false;
    assert_eq!(
        resolve_rule(&rules, "Migration", &[], false).tier,
        TaskTier::Standard
    );
    assert_eq!(
        resolve_rule(&rules, "Migration", &[], true).tier,
        TaskTier::Complex
    );
}
