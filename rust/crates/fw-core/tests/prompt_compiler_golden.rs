//! Golden prefix-stability, budget, canonical-determinism, and redaction tests
//! for `fw_core::prompt_compiler`.

use fw_core::cache_warming::divergence::DivergenceReason;
use fw_core::prompt_compiler::packing::{HistoryTurn, PackItem};
use fw_core::prompt_compiler::{
    BandBudgets, BandKind, CompilerProfile, PromptCompiler, PromptCompilerInput,
};
use serde_json::json;
use std::collections::BTreeMap;

fn base_input() -> PromptCompilerInput {
    PromptCompilerInput {
        provider: "anthropic".into(),
        model: "claude-opus-5-6".into(),
        system_core: concat!(
            "Orbis system identity. Follow verified grants and strict safety rules. ",
            "Never exfiltrate secrets or mutate unrelated worktrees. ",
            "Always cite file paths and verification commands accurately."
        )
        .repeat(6),
        tool_schemas: vec![
            json!({
                "name": "tool_search",
                "description": "Search deferred tools by keyword.",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": { "query": { "type": "string" } }
                }
            }),
            json!({
                "name": "tool_call",
                "description": "Invoke a discovered tool through the proxy.",
                "inputSchema": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string" },
                        "arguments": { "type": "object" }
                    }
                }
            }),
        ],
        frozen_project_id: Some("orbis".into()),
        frozen_repo: Some("orbis".into()),
        frozen_rules: "Rule 1: Keep Bands 0-1 byte-frozen.\nRule 2: Verify CORE on exact head.\n"
            .repeat(8),
        frozen_architecture: Some(
            "Workspace crates: fw-core, fw-daemon, fw-hooks, fw-mcp, fw-cli. Daemon serves /v1/*."
                .repeat(4),
        ),
        semi_stable_items: vec![
            PackItem::new("L000001", "Run cargo test with --locked before pushing.", 3.5),
            PackItem::new("L000002", "Keep file_size waivers at zero for new slices.", 2.8),
        ],
        max_semi_stable_items: Some(5),
        history: vec![
            HistoryTurn {
                role: "user".into(),
                content: "Inspect the prompt prefix layout across turns.".repeat(4),
                protected: false,
            },
            HistoryTurn {
                role: "assistant".into(),
                content: "Checked Bands 0-4 and verified frozen prefix invariants.".repeat(4),
                protected: false,
            },
        ],
        history_cut_index: 0,
        retrieved_evidence: Vec::new(),
        max_evidence_items: Some(8),
        user_prompt: "Turn 1: verify git commit isolation.".into(),
        volatile_metadata: BTreeMap::from([
            ("branch".into(), "feat/v080-w0-4".into()),
            ("commit".into(), "1111111111111111111111111111111111111111".into()),
            ("routine".into(), "prefer concise diffs".into()),
        ]),
        volatile_notes: vec!["Observational Memory: initial digest v1".into()],
    }
}

#[test]
fn bands_0_and_1_stay_100_percent_identical_across_git_prefs_and_observation_churn() {
    let compiler = PromptCompiler::for_profile(CompilerProfile::Orchestrator);
    let mut input = base_input();

    let mut compiled_turns = Vec::new();
    let commits = [
        ("feat/w0-4", "aaaa000000000000000000000000000000000001", "prefs v1", "obs v1"),
        ("feat/w0-4", "aaaa000000000000000000000000000000000002", "prefs v1", "obs v1"),
        ("feat/rebased", "bbbb000000000000000000000000000000000003", "prefs v2", "obs v2"),
        ("feat/rebased", "cccc000000000000000000000000000000000004", "prefs v3", "obs v3"),
        ("feat/final", "dddd000000000000000000000000000000000005", "prefs v4", "obs v4"),
        ("feat/final", "eeee000000000000000000000000000000000006", "prefs v5", "obs v5"),
    ];

    for (idx, (branch, commit, pref, obs)) in commits.iter().enumerate() {
        input.volatile_metadata.insert("branch".into(), (*branch).into());
        input.volatile_metadata.insert("commit".into(), (*commit).into());
        input.volatile_metadata.insert("routine".into(), (*pref).into());
        input.volatile_notes = vec![format!("Observational Memory: {obs}")];
        input.user_prompt = format!("Turn {}: run verification step.", idx + 1);
        if idx > 0 {
            input.history.push(HistoryTurn {
                role: "user".into(),
                content: format!("Prior turn {idx} question."),
                protected: false,
            });
            input.history.push(HistoryTurn {
                role: "assistant".into(),
                content: format!("Prior turn {idx} answer."),
                protected: false,
            });
        }
        let compiled = compiler.compile(&input);
        for band in &compiled.bands {
            assert!(
                band.tokens <= band.budget_tokens,
                "turn {} band {:?} exceeded budget: {} > {}",
                idx + 1,
                band.band,
                band.tokens,
                band.budget_tokens
            );
        }
        compiled_turns.push(compiled);
    }

    let b0_ref = &compiled_turns[0].band(BandKind::StaticCore).sha256_hex;
    let b1_ref = &compiled_turns[0].band(BandKind::FrozenContext).sha256_hex;

    for pair in compiled_turns.windows(2) {
        let report = PromptCompiler::compare_turns(&pair[0], &pair[1]);
        assert!(report.band0_unchanged, "Band 0 mutated unexpectedly");
        assert!(report.band1_unchanged, "Band 1 mutated unexpectedly");
        assert!(report.warnings.is_empty(), "unexpected warnings: {:?}", report.warnings);
        assert_eq!(&pair[1].band(BandKind::StaticCore).sha256_hex, b0_ref);
        assert_eq!(&pair[1].band(BandKind::FrozenContext).sha256_hex, b1_ref);
        assert!(
            report.prefix_ratio >= 0.90,
            "consecutive-turn prefix ratio fell below 90%: {:.4} ({}/{})",
            report.prefix_ratio,
            report.prefix_bytes_matched,
            report.previous_bytes
        );
    }
}

#[test]
fn canonical_determinism_holds_across_shuffled_tool_keys_and_candidate_orders() {
    let compiler = PromptCompiler::for_profile(CompilerProfile::Delegate);
    let mut a = base_input();
    a.tool_schemas = vec![
        json!({"name": "z_tool", "description": "Z", "inputSchema": {"type": "object", "properties": {"b": {"type": "integer"}, "a": {"type": "string"}}}}),
        json!({"name": "a_tool", "description": "A", "inputSchema": {"properties": {"x": {"type": "boolean"}}, "type": "object"}}),
    ];
    a.semi_stable_items = vec![
        PackItem::new("L000009", "Second lesson", 2.0),
        PackItem::new("L000001", "First lesson", 2.0),
    ];

    let mut b = a.clone();
    b.tool_schemas = vec![
        json!({"description": "A", "inputSchema": {"type": "object", "properties": {"x": {"type": "boolean"}}}, "name": "a_tool"}),
        json!({"inputSchema": {"properties": {"a": {"type": "string"}, "b": {"type": "integer"}}, "type": "object"}, "name": "z_tool", "description": "Z"}),
    ];
    b.semi_stable_items.reverse();

    let ca = compiler.compile(&a);
    let cb = compiler.compile(&b);
    assert_eq!(ca.rendered, cb.rendered);
    for kind in BandKind::ALL {
        assert_eq!(ca.band(kind).sha256_hex, cb.band(kind).sha256_hex);
    }
}

#[test]
fn band3_evidence_uses_u_curve_ordering_and_hysteresis_history_eviction() {
    let mut compiler = PromptCompiler::for_profile(CompilerProfile::Local);
    compiler.budgets = BandBudgets {
        static_core: 512,
        frozen_context: 512,
        semi_stable: 256,
        dynamic_evidence: 300,
        volatile_turn: 256,
    };

    let mut input = base_input();
    input.history.clear();
    input.retrieved_evidence = vec![
        PackItem::new("hit-1", "highest-relevance evidence", 10.0),
        PackItem::new("hit-2", "second-highest evidence", 8.0),
        PackItem::new("hit-3", "third-highest evidence", 6.0),
        PackItem::new("hit-4", "fourth-highest evidence", 4.0),
    ];
    let out = compiler.compile(&input);
    let b3 = &out.band(BandKind::DynamicEvidence).text;
    let p1 = b3.find("[hit-1]").expect("hit-1 present");
    let p2 = b3.find("[hit-2]").expect("hit-2 present");
    let p3 = b3.find("[hit-3]").expect("hit-3 present");
    let p4 = b3.find("[hit-4]").expect("hit-4 present");
    // U-curve: hit-1 (head), hit-3, hit-4, hit-2 (tail).
    assert!(p1 < p3 && p3 < p4 && p4 < p2, "expected U-curve order in:\n{b3}");

    // Hysteresis history eviction: protected turns survive while oldest unprotected chunk drops.
    input.retrieved_evidence.clear();
    input.history = (0..12)
        .map(|i| HistoryTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
            content: format!("turn-{i:02} {}", "payload ".repeat(14)),
            protected: i == 0,
        })
        .collect();
    let pruned = compiler.compile(&input);
    let text = &pruned.band(BandKind::DynamicEvidence).text;
    assert!(text.contains("turn-00"), "protected turn-00 must survive");
    assert!(text.contains("turn-11"), "recent turn-11 must survive");
    assert!(!text.contains("turn-01"), "oldest unprotected turns must be evicted");
    assert!(pruned.band(BandKind::DynamicEvidence).tokens <= compiler.budgets.dynamic_evidence);
}

#[test]
fn band_0_or_1_mutation_emits_cache_break_warning_and_redacts_secrets() {
    let compiler = PromptCompiler::for_profile(CompilerProfile::Orchestrator);
    let mut input = base_input();
    // Build synthetic credential token at runtime so tracked test source contains no raw prefix.
    let synthetic_token = format!("{}{}", "sk-ant-", "api03-syntheticvalue1234567890abcdef");
    input
        .frozen_rules
        .push_str(&format!("\nSecret token {synthetic_token}"));
    let t1 = compiler.compile(&input);
    assert!(
        !t1.rendered.contains(&synthetic_token),
        "secret must be redacted before rendering"
    );

    let mut mutated = input.clone();
    mutated.frozen_rules.push_str("\nRule 3: unexpected mid-session edit");
    let t2 = compiler.compile(&mutated);
    let report = PromptCompiler::compare_turns(&t1, &t2);
    assert!(report.band0_unchanged);
    assert!(!report.band1_unchanged);
    assert_eq!(report.divergence.divergence_reason, DivergenceReason::ContentChanged);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.band == BandKind::FrozenContext && w.reason == "frozen_context_mutated")
    );
}

#[test]
fn knapsack_exact_fit_does_not_drop_items_under_small_budgets_and_snapshot_avoids_double_count() {
    use fw_core::prompt_compiler::canonical::ContentClass;
    use fw_core::prompt_compiler::packing::{EmitOrder, pack_items};

    // An item costing 17 tokens must never be dropped under a 20-token budget.
    let mut item = PackItem::new("item-17", "exact fit candidate", 5.0);
    item.tokens = Some(17);
    let packed = pack_items(&[item], 20, None, ContentClass::Prose, EmitOrder::StableKeyAsc);
    assert_eq!(packed.items.len(), 1);
    assert_eq!(packed.used_tokens, 17);
    assert_eq!(packed.dropped_count, 0);

    // Large quantized budget (> 256) with residual exact fill still packs an item that fits.
    let mut big_a = PackItem::new("a", "first", 10.0);
    big_a.tokens = Some(260);
    let mut big_b = PackItem::new("b", "second", 4.0);
    big_b.tokens = Some(40);
    let packed_large = pack_items(
        &[big_a, big_b],
        300,
        None,
        ContentClass::Prose,
        EmitOrder::StableKeyAsc,
    );
    assert_eq!(packed_large.items.len(), 2);
    assert_eq!(packed_large.used_tokens, 300);

    // PromptSnapshot splits System and Tools without double-counting Band 0 tokens.
    let compiler = PromptCompiler::for_profile(CompilerProfile::Orchestrator);
    let compiled = compiler.compile(&base_input());
    assert_eq!(compiled.snapshot.pieces().len(), 6);
    assert_eq!(
        compiled.bands.iter().map(|b| b.tokens).sum::<u32>(),
        compiled.total_tokens
    );
}

#[test]
fn hysteresis_eviction_keeps_oldest_turn_pinned_across_multiple_turns() {
    use fw_core::prompt_compiler::packing::{
        prune_history_hysteresis, prune_history_hysteresis_from,
    };

    let make_turn = |i: usize| HistoryTurn {
        role: if i.is_multiple_of(2) { "user" } else { "assistant" }.into(),
        content: format!("turn-{i:02} {}", "payload ".repeat(10)),
        protected: false,
    };

    // Budget 240 tokens, high=85% (204), low=60% (144) -> chunk=60 tokens (~3 turns of ~20 tok).
    let mut history: Vec<HistoryTurn> = (0..10).map(make_turn).collect();
    let mut stateless_oldest = Vec::new();
    let mut stateful_oldest = Vec::new();
    let mut watermark = 0usize;

    for next_idx in 10..20 {
        history.push(make_turn(next_idx));

        // 1) Stateless fixed-chunk eviction: oldest kept turn stays pinned for multiple turns.
        let s = prune_history_hysteresis(&history, 240, 85, 60, 2);
        assert!(s.total_tokens <= 240);
        stateless_oldest.push(s.turns[0].content[..7].to_owned());

        // 2) Stateful watermark-carried eviction: oldest kept turn stays pinned until high watermark.
        let w = prune_history_hysteresis_from(&history, watermark, 240, 85, 60, 2);
        assert!(w.total_tokens <= 240);
        watermark = w.cut_index;
        stateful_oldest.push(w.turns[0].content[..7].to_owned());
    }

    // Count how many consecutive turn transitions preserved the EXACT same oldest kept turn.
    let stateless_pinned = stateless_oldest.windows(2).filter(|w| w[0] == w[1]).count();
    let stateful_pinned = stateful_oldest.windows(2).filter(|w| w[0] == w[1]).count();
    assert!(
        stateless_pinned >= 4,
        "stateless chunked hysteresis must keep oldest turn pinned across multiple turns: {stateless_oldest:?}"
    );
    assert!(
        stateful_pinned >= 4,
        "stateful watermark hysteresis must keep oldest turn pinned across multiple turns: {stateful_oldest:?}"
    );
    assert!(
        stateless_oldest.last() != stateless_oldest.first(),
        "eviction must still advance chunks as history grows: {stateless_oldest:?}"
    );
}
