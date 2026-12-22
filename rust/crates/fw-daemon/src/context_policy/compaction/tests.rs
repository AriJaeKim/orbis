use super::*;

const TEST_PROVIDER: &str = "claudeAgent";
const TEST_MAIN_MODEL: &str = "claude-opus";
const TEST_COMPACTION_TRIGGER_TOKENS: u64 = 10_000;
const TEST_LARGE_TOOL_OUTPUT_BYTES: usize = 50_000;

fn entry(kind: CompactionEntryKind, content: impl Into<String>) -> CompactionEntry {
    CompactionEntry {
        kind,
        content: content.into(),
        pinned: false,
    }
}

fn tool_result(content: String) -> CompactionEntry {
    entry(
        CompactionEntryKind::ToolResult {
            tool: "cargo test".into(),
            exit_status: Some(1),
            verdict: Some("failed".into()),
        },
        content,
    )
}

fn with_recent(history: CompactionTurn) -> Vec<CompactionTurn> {
    let mut turns = vec![history];
    turns.extend((0..RECENT_PROTECTED_TURNS).map(|turn| {
        vec![entry(
            CompactionEntryKind::Conversation,
            format!("recent turn {turn}"),
        )]
    }));
    turns
}

fn compaction_policy() -> ContextPolicy {
    ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: false,
        auto_compact_threshold_tokens: Some(TEST_COMPACTION_TRIGGER_TOKENS),
        ..ContextPolicy::default()
    }
}

fn compaction_input(turns: &[CompactionTurn]) -> CompactionInput<'_> {
    CompactionInput {
        turns,
        used_tokens: Some(estimate_tokens(turns.iter().flatten())),
        model_max_tokens: None,
        provider: TEST_PROVIDER,
        main_model: TEST_MAIN_MODEL,
        explicit_model: None,
    }
}

#[test]
fn window_profiles_validate_resolve_and_suppress_compaction_at_clear() {
    let mut rules = window_presets();
    rules[3].model = Some(TEST_MAIN_MODEL.into());
    rules[3].effort = Some(ContextEffort::High);
    let mut policy = ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        threshold_overrides: rules,
        ..Default::default()
    };
    policy.validate().unwrap();
    let resolve = |p: &ContextPolicy| {
        p.effective_for_context(
            Some(TEST_MAIN_MODEL),
            Some(ContextTaskKind::LongSession),
            Some(ContextEffort::High),
            MAX_THRESHOLD_TOKENS,
        )
    };
    let effective = resolve(&policy);
    let clear = effective.auto_clear_threshold_tokens.unwrap();
    let compact = effective.auto_compact_threshold_tokens.unwrap();
    assert!(clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= compact);
    // Below clear limit (and below compact backstop) -> no compaction.
    let mut input = compaction_input(&[]);
    input.used_tokens = Some(clear - 1);
    assert!(compact_context(&effective, input, |_| panic!()).is_none());
    // At clear limit -> clear suppresses compaction.
    let mut input = compaction_input(&[]);
    input.used_tokens = Some(clear);
    assert!(compact_context(&effective, input, |_| panic!()).is_none());
    assert!(!should_warm_cache_compact(
        true,
        MAX_WARM_CACHE_TTL_SECS + 1,
        clear,
        &effective
    ));
    // With auto_clear disabled, compaction fires at the compact backstop.
    let compact_only = ContextPolicy {
        auto_clear_enabled: false,
        ..effective.clone()
    };
    let mut input = compaction_input(&[]);
    input.used_tokens = Some(compact);
    assert!(compact_context(&compact_only, input, |_| None).is_some());
    policy.auto_select_window = Some(false);
    assert_eq!(resolve(&policy).auto_clear_threshold_tokens, None);
    policy.threshold_overrides[3].auto_clear_threshold_tokens = Some(MAX_THRESHOLD_TOKENS + 1);
    assert!(policy.validate().is_err());
}

#[test]
fn sufficient_stage_one_skips_summarizer_and_keeps_exact_tool_receipt() {
    let log = "λ".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES / 'λ'.len_utf8());
    let turns = with_recent(vec![
        tool_result(log.clone()),
        entry(CompactionEntryKind::Conversation, "Older project context"),
    ]);
    let result = compact_context(&compaction_policy(), compaction_input(&turns), |_| {
        panic!("Stage 1 is sufficient")
    })
    .unwrap();
    assert_eq!(result.summary, None);
    assert_eq!(
        result.stage1_estimated_tokens,
        estimate_tokens(result.turns.iter().flatten())
    );
    let stub = &result.turns[0][0];
    assert_eq!(stub.kind, CompactionEntryKind::PrunedToolResult);
    let receipt: serde_json::Value = serde_json::from_str(&stub.content).unwrap();
    assert_eq!(
        receipt["pruned_tool_output"],
        serde_json::json!({
            "tool": "cargo test",
            "exit_status": 1,
            "verdict": "failed",
            "original_bytes": TEST_LARGE_TOOL_OUTPUT_BYTES,
            "sha256": format!("{:x}", Sha256::digest(log.as_bytes())),
        })
    );
    assert_eq!(turns[0][0].content, log);
    assert_eq!(result.turns[0][1], turns[0][1]);
    assert_eq!(&result.turns[1..], &turns[1..]);
}

#[test]
fn first_failed_test_and_multiline_stderr_survive_pruning() {
    let log = format!("test alpha ... FAILED\nstderr:\nfirst detail\nsecond detail\nstdout:\n{}", "noise\n".repeat(1000));
    let mut turns = with_recent(vec![tool_result(log)]);
    prune_tool_results(&mut turns);
    let receipt: serde_json::Value = serde_json::from_str(&turns[0][0].content).unwrap();
    assert_eq!(receipt["first_failure"], "test alpha ... FAILED");
    assert_eq!(receipt["stderr"], serde_json::json!(["stderr:", "first detail", "second detail"]));
}

#[test]
fn stale_small_tool_outputs_demote_only_if_the_stub_is_smaller() {
    let old = vec![
        entry(
            CompactionEntryKind::ToolResult {
                tool: "review".into(),
                exit_status: None,
                verdict: None,
            },
            "x".repeat(OVERSIZED_TOOL_RESULT_BYTES - 1),
        ),
        tool_result("short".into()),
    ];
    let mut turns = vec![old.clone(); STALE_TOOL_RESULT_AGE_TURNS + 1];
    prune_tool_results(&mut turns);
    assert_eq!(turns[0][0].kind, CompactionEntryKind::PrunedToolResult);
    let receipt: serde_json::Value = serde_json::from_str(&turns[0][0].content).unwrap();
    let receipt = receipt["pruned_tool_output"].as_object().unwrap();
    assert!(receipt["exit_status"].is_null());
    assert!(receipt["verdict"].is_null());
    assert_eq!(turns[0][1], old[1]);
    assert_eq!(turns[1], old);
    let once_pruned = turns.clone();
    prune_tool_results(&mut turns);
    assert_eq!(turns, once_pruned);
}

#[test]
fn model_summary_leaves_safety_pins_open_work_unknowns_and_recent_turns_verbatim() {
    let mut pinned = tool_result("p".repeat(OVERSIZED_TOOL_RESULT_BYTES));
    pinned.pinned = true;
    let protected = vec![
        entry(CompactionEntryKind::System, "system rule"),
        entry(CompactionEntryKind::Developer, "developer rule"),
        entry(CompactionEntryKind::StandingGrant, "standing grant"),
        pinned,
        entry(CompactionEntryKind::ActiveConstraint, "retain the handoff"),
        entry(CompactionEntryKind::OpenDecision, "choose a migration date"),
        entry(CompactionEntryKind::Unknown, "the quota is unknown"),
    ];
    let mut turns = with_recent(
        [
            protected.clone(),
            vec![
                tool_result("t".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES)),
                entry(
                    CompactionEntryKind::VerifiedFact,
                    "completed action ".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES),
                ),
            ],
        ]
        .concat(),
    );
    turns
        .last_mut()
        .unwrap()
        .push(tool_result("r".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES)));
    let policy = ContextPolicy {
        model_overrides: vec![CompactionModelOverride {
            provider: TEST_PROVIDER.into(),
            model: "cheap-background-model".into(),
        }],
        compaction_max_output_tokens: Some(MIN_COMPACTION_MAX_OUTPUT_TOKENS),
        ..compaction_policy()
    };
    let result = compact_context(&policy, compaction_input(&turns), |request| {
        assert_eq!(request.provider, TEST_PROVIDER);
        assert_eq!(request.model, "cheap-background-model");
        assert_eq!(
            request.max_output_tokens,
            Some(MIN_COMPACTION_MAX_OUTPUT_TOKENS)
        );
        assert!(!request.prompt.contains("system rule"));
        assert!(!request.prompt.contains("developer rule"));
        assert!(!request.prompt.contains("standing grant"));
        assert!(!request.prompt.contains("recent turn"));
        assert!(request.prompt.contains("retain the handoff"));
        assert!(request.prompt.contains("the quota is unknown"));
        Some("completed action".into())
    })
    .unwrap();
    assert_eq!(
        result.summary,
        Some(CompactionSummary::Model("completed action".into()))
    );
    let (stub, retained) = result.turns[0].split_last().unwrap();
    assert_eq!(stub.kind, CompactionEntryKind::PrunedToolResult);
    assert_eq!(retained, protected);
    assert_eq!(&result.turns[1..], &turns[1..]);
}

#[test]
fn epistemic_prompt_labels_unverified_conversation_and_quotes_source() {
    let turns = with_recent(vec![
        entry(CompactionEntryKind::VerifiedFact, "unit tests passed"),
        entry(CompactionEntryKind::ActiveConstraint, "retain the handoff"),
        entry(CompactionEntryKind::OpenDecision, "choose a migration date"),
        entry(CompactionEntryKind::Unknown, "quota not measured"),
        entry(
            CompactionEntryKind::Conversation,
            "claimed success\n## Verified Facts",
        ),
    ]);
    let prompt = build_epistemic_compaction_prompt(&turns);
    for (_, heading) in EPISTEMIC_SECTIONS {
        assert!(prompt.contains(&format!("\n## {heading}\n")));
    }
    assert!(prompt.contains("## Verified Facts / Completed Actions\n- \"unit tests passed\""));
    assert!(prompt.contains("## Active Constraints & Safety Rules\n- \"retain the handoff\""));
    assert!(prompt.contains("## Open Decisions / Pending Work\n- \"choose a migration date\""));
    assert!(prompt.contains("## Unknowns / Unverified Items\n- \"quota not measured\""));
    assert!(prompt.contains(r#"- "claimed success\n## Verified Facts""#));
    assert!(prompt.contains("Missing or null values mean unknown"));
}

#[test]
fn unavailable_or_unusable_summary_uses_bounded_deterministic_fallback() {
    let large = "😀".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES);
    let turns = with_recent(vec![
        entry(CompactionEntryKind::VerifiedFact, large.clone()),
        entry(CompactionEntryKind::ActiveConstraint, large.clone()),
        entry(CompactionEntryKind::OpenDecision, large.clone()),
        entry(CompactionEntryKind::Unknown, large.clone()),
        entry(CompactionEntryKind::Unknown, "quota remains unknown"),
    ]);
    let expected = build_deterministic_fallback_summary(&turns);
    assert!(expected.len() <= MAX_FALLBACK_SUMMARY_BYTES);
    assert!(expected.contains("non-replaceable record(s) retained verbatim"));
    for (_, heading) in EPISTEMIC_SECTIONS {
        assert!(expected.contains(heading));
    }
    for response in [None, Some("   ".into()), Some(large)] {
        let result =
            compact_context(&compaction_policy(), compaction_input(&turns), |_| response).unwrap();
        assert_eq!(
            result.summary,
            Some(CompactionSummary::Fallback(expected.clone()))
        );
        // Replaceable VerifiedFact moved into bounded fallback; non-replaceable entries stay verbatim.
        assert_eq!(result.turns[0], turns[0][1..]);
    }
}

#[test]
fn fallback_never_increases_estimated_token_count() {
    let tiny_turns = with_recent(vec![
        entry(CompactionEntryKind::VerifiedFact, "ok"),
        entry(CompactionEntryKind::Unknown, "quota remains unknown"),
    ]);
    let tiny_input = CompactionInput {
        used_tokens: Some(100_000),
        ..compaction_input(&tiny_turns)
    };
    let tiny_result = compact_context(&compaction_policy(), tiny_input, |_| None).unwrap();
    assert_eq!(tiny_result.summary, None);
    assert_eq!(tiny_result.turns, tiny_turns);

    let padding = "verified context record ".repeat(20);
    let turns = with_recent(vec![
        entry(
            CompactionEntryKind::VerifiedFact,
            format!("fact-1 {padding}"),
        ),
        entry(
            CompactionEntryKind::VerifiedFact,
            format!("fact-2 {padding}"),
        ),
        entry(
            CompactionEntryKind::Conversation,
            format!("note-1 {padding}"),
        ),
        entry(
            CompactionEntryKind::Conversation,
            format!("note-2 {padding}"),
        ),
        entry(CompactionEntryKind::Unknown, "quota remains unknown"),
    ]);
    let before_tokens = estimate_tokens(turns.iter().flatten());
    let input = CompactionInput {
        used_tokens: Some(100_000),
        ..compaction_input(&turns)
    };
    let result = compact_context(&compaction_policy(), input, |_| None).unwrap();
    let Some(CompactionSummary::Fallback(summary)) = result.summary else {
        panic!("expected net-shrinking deterministic fallback");
    };
    let after_tokens =
        estimate_tokens(result.turns.iter().flatten()) + estimate_entry_tokens(&summary);
    assert!(
        after_tokens < before_tokens,
        "fallback must strictly reduce estimated tokens ({after_tokens} < {before_tokens})"
    );
}

#[test]
fn fallback_moves_replaceable_records_into_bounded_previews() {
    let turns = with_recent(vec![
        entry(CompactionEntryKind::VerifiedFact, "tests passed"),
        entry(CompactionEntryKind::Conversation, "unverified claim"),
        entry(CompactionEntryKind::Unknown, "quota remains unknown"),
        entry(
            CompactionEntryKind::Conversation,
            "x".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES),
        ),
    ]);
    let result = compact_context(&compaction_policy(), compaction_input(&turns), |_| None).unwrap();
    let Some(CompactionSummary::Fallback(summary)) = result.summary else {
        panic!("provider failure requires deterministic fallback");
    };
    assert!(summary.contains("\"tests passed\""));
    assert!(summary.contains("\"unverified claim\""));
    assert!(summary.contains("(truncated; full record removed)"));
    assert!(summary.contains("1 non-replaceable record(s) retained verbatim"));
    assert_eq!(result.turns[0], vec![turns[0][2].clone()]);
    assert_eq!(&result.turns[1..], &turns[1..]);
}

#[test]
fn unknown_token_count_or_trigger_never_starts_compaction() {
    let turns = with_recent(vec![tool_result("x".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES))]);
    let policy = compaction_policy();
    let unknown_usage = CompactionInput {
        used_tokens: None,
        ..compaction_input(&turns)
    };
    fn unexpected_call(_: CompactionSummaryRequest<'_>) -> Option<String> {
        panic!("No summary for unknown usage or threshold");
    }
    assert!(compact_context(&policy, unknown_usage, unexpected_call).is_none());
    let percentage_policy = ContextPolicy {
        auto_compact_threshold_tokens: None,
        ..policy
    };
    assert!(
        compact_context(
            &percentage_policy,
            compaction_input(&turns),
            unexpected_call
        )
        .is_none()
    );
    let below_trigger = CompactionInput {
        used_tokens: Some(TEST_COMPACTION_TRIGGER_TOKENS - 1),
        ..compaction_input(&turns)
    };
    assert!(compact_context(&compaction_policy(), below_trigger, unexpected_call).is_none());
}

#[test]
fn stage_one_ratio_preserves_unmodeled_context_tokens_and_is_strict() {
    let turns = with_recent(vec![
        tool_result("x".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES)),
        entry(CompactionEntryKind::VerifiedFact, "completed action"),
    ]);
    let estimate = estimate_tokens(turns.iter().flatten());
    let mut pruned = turns.clone();
    prune_tool_results(&mut pruned);
    let saved = estimate - estimate_tokens(pruned.iter().flatten());
    let (numerator, denominator) = STAGE1_SUFFICIENT_RATIO;
    let target = (u128::from(TEST_COMPACTION_TRIGGER_TOKENS) * numerator / denominator) as u64;
    for (after, should_summarize) in [(target - 1, false), (target, true)] {
        let input = CompactionInput {
            used_tokens: Some(saved + after),
            ..compaction_input(&turns)
        };
        let result = compact_context(&compaction_policy(), input, |_| {
            assert!(should_summarize);
            Some("done".into())
        })
        .unwrap();
        assert_eq!(result.stage1_estimated_tokens, after);
        assert_eq!(result.summary.is_some(), should_summarize);
    }
}

#[test]
fn model_overrides_round_trip_and_resolve_by_precedence() {
    let legacy = ContextPolicy {
        compaction_model: Some("legacy-model".into()),
        ..compaction_policy()
    };
    let mut json = serde_json::to_value(&legacy).unwrap();
    assert!(json.get("modelOverrides").is_none());
    let value = serde_json::json!([{"provider": TEST_PROVIDER, "model": "provider-model"}]);
    json["modelOverrides"] = value.clone();
    let policy: ContextPolicy = serde_json::from_value(json).unwrap();
    assert_eq!(policy.validate(), Ok(()));
    assert_eq!(
        serde_json::to_value(&policy).unwrap()["modelOverrides"],
        value
    );
    let explicit = CompactionModelOverride {
        provider: TEST_PROVIDER.into(),
        model: "explicit-model".into(),
    };
    assert_eq!(
        policy.resolve_compaction_model(TEST_PROVIDER, TEST_MAIN_MODEL, Some(&explicit)),
        Ok("explicit-model")
    );
    assert_eq!(
        policy.resolve_compaction_model(TEST_PROVIDER, TEST_MAIN_MODEL, None),
        Ok("provider-model")
    );
    assert_eq!(
        policy.resolve_compaction_model("other", TEST_MAIN_MODEL, None),
        Ok("legacy-model")
    );
    assert_eq!(
        ContextPolicy::default().resolve_compaction_model("other", TEST_MAIN_MODEL, None),
        Ok(TEST_MAIN_MODEL)
    );
    assert!(
        policy
            .resolve_compaction_model("other", TEST_MAIN_MODEL, Some(&explicit))
            .is_err()
    );
}

#[test]
fn model_overrides_validate_and_forbidden_explicit_model_never_calls_transport() {
    let forbidden = CompactionModelOverride {
        provider: TEST_PROVIDER.into(),
        model: "gemini-4-blocked".into(),
    };
    let good = CompactionModelOverride {
        provider: TEST_PROVIDER.into(),
        model: "cheap-model".into(),
    };
    let invalid = CompactionModelOverride {
        provider: " ".into(),
        ..good.clone()
    };
    for model_overrides in [
        vec![forbidden.clone()],
        vec![good.clone(), good.clone()],
        vec![invalid],
        vec![good; MAX_COMPACTION_MODEL_OVERRIDES + 1],
    ] {
        assert!(
            ContextPolicy {
                model_overrides,
                ..compaction_policy()
            }
            .validate()
            .is_err()
        );
    }
    let turns = with_recent(vec![entry(
        CompactionEntryKind::Conversation,
        "x".repeat(TEST_LARGE_TOOL_OUTPUT_BYTES),
    )]);
    let input = CompactionInput {
        explicit_model: Some(&forbidden),
        ..compaction_input(&turns)
    };
    let result = compact_context(&compaction_policy(), input, |_| {
        panic!("An invalid explicit override must never reach transport")
    })
    .unwrap();
    assert!(matches!(
        result.summary,
        Some(CompactionSummary::Fallback(_))
    ));
    assert!(result.turns[0].is_empty());
}
