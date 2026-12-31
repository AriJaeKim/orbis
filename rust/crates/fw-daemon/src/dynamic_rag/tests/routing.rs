use super::*;
use crate::auto_policy::{
    CATEGORY_CODING_REFACTORING, CATEGORY_GENERAL_CHAT, CATEGORY_RESEARCH_ANALYSIS,
    CATEGORY_WRITING_COMMS,
};

#[test]
fn routes_by_task_need_symbol_doc_hybrid_and_trivial_none() {
    let router = DynamicRagRouter::new(automatic_policy());

    // Code / bug-fix / refactor -> SymbolAst
    let code_paths = vec!["rust/crates/fw-daemon/src/http.rs".to_owned()];
    let d_code = router.route(&RagRouteInput {
        prompt: "Fix bug in route_with_options_and_services callers",
        category: Some(CATEGORY_CODING_REFACTORING),
        touched_paths: &code_paths,
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_code.engine, RagEngineKind::SymbolAst);
    assert_eq!(d_code.token_budget, DESKTOP_TOKEN_BUDGET);
    assert!(d_code.max_inject_bytes <= MAX_RAG_INJECT_BYTES);

    // Specs / UI / prior decisions -> DocThread
    let d_doc = router.route(&RagRouteInput {
        prompt: "What did we decide in the earlier thread about UI layout spec?",
        category: Some(CATEGORY_WRITING_COMMS),
        touched_paths: &[],
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_doc.engine, RagEngineKind::DocThread);

    // Conceptual / fuzzy / research -> Hybrid
    let d_hybrid = router.route(&RagRouteInput {
        prompt: "Explain how the overall architecture compares local and cloud routing",
        category: Some(CATEGORY_RESEARCH_ANALYSIS),
        touched_paths: &[],
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_hybrid.engine, RagEngineKind::Hybrid);

    // Trivial chat -> None (zero extra tokens/latency)
    for trivial in ["hi", "Thanks!", "ok", "lgtm", "hello there"] {
        let d_skip = router.route(&RagRouteInput {
            prompt: trivial,
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_skip.engine, RagEngineKind::None, "prompt={trivial}");
        assert_eq!(d_skip.token_budget, 0);
        assert_eq!(d_skip.max_inject_bytes, 0);
        assert_eq!(d_skip.reason, "trivial_prompt");
    }

    // Exact file already provided -> None
    let d_inline = router.route(&RagRouteInput {
        prompt: "Please format this attached function nicely",
        category: Some(CATEGORY_CODING_REFACTORING),
        touched_paths: &[],
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: true,
    });
    assert_eq!(d_inline.engine, RagEngineKind::None);
    assert_eq!(d_inline.reason, "exact_file_provided");
}

#[test]
fn casual_multi_word_chat_skips_retrieval() {
    let router = DynamicRagRouter::new(automatic_policy());
    for prompt in [
        "Read out the first 5 lines of the declaration of independence but replace every third word with meow",
        "Generate the sound of a cat meowing",
    ] {
        let category = crate::auto_policy::AutoPolicy::default()
            .classify_prompt(prompt, &[])
            .suggested_category;
        assert_eq!(category, CATEGORY_GENERAL_CHAT);
        for category in [None, Some(category.as_str())] {
            let decision = router.route(&RagRouteInput {
                category,
                ..RagRouteInput::for_prompt(prompt)
            });
            assert_eq!(decision.engine, RagEngineKind::None, "{prompt}");
            assert_eq!(decision.reason, "casual_chat_no_repo_cue");
            assert_eq!(decision.max_inject_bytes, 0);
        }
    }
}

#[test]
fn general_chat_with_repo_doc_or_conceptual_cues_retains_retrieval() {
    let router = DynamicRagRouter::new(automatic_policy());
    let paths = ["notes.md".to_owned()];
    for (prompt, project, touched_paths, engine) in [
        ("Tell me about Orbis", None, &[][..], RagEngineKind::Hybrid),
        ("How does Orbis work?", None, &[][..], RagEngineKind::Hybrid),
        ("Fix this", None, &[][..], RagEngineKind::SymbolAst),
        (
            "Find the earlier thread",
            None,
            &[][..],
            RagEngineKind::DocThread,
        ),
        (
            "Explain the architecture",
            None,
            &[][..],
            RagEngineKind::Hybrid,
        ),
        ("Check other files", None, &[][..], RagEngineKind::Hybrid),
        ("Find example_handler", None, &[][..], RagEngineKind::Hybrid),
        (
            "Explain this repository",
            Some("fleet-watch"),
            &[][..],
            RagEngineKind::Hybrid,
        ),
        ("Tell me more", None, &paths[..], RagEngineKind::DocThread),
    ] {
        let decision = router.route(&RagRouteInput {
            project,
            touched_paths,
            category: Some(CATEGORY_GENERAL_CHAT),
            ..RagRouteInput::for_prompt(prompt)
        });
        assert_eq!(decision.engine, engine, "{prompt}");
    }
}

#[test]
fn orbis_recall_with_inline_context_still_retrieves() {
    let router = DynamicRagRouter::new(automatic_policy());
    for (prompt, active) in [("Recall Orbis", true), ("Describe Orbis", false)] {
        let decision = router.route(&RagRouteInput {
            has_inline_file_context: true,
            category: Some(CATEGORY_GENERAL_CHAT),
            ..RagRouteInput::for_prompt(prompt)
        });
        assert_eq!(decision.engine.is_active(), active, "{prompt}");
        assert_eq!(decision.max_inject_bytes > 0, active, "{prompt}");
    }
}

#[test]
fn routes_by_device_tier_desktop_vs_thin_wearable() {
    // Thin/wearable WITHOUT federated peer -> metadata-only, <= 512 tokens
    let cfg_local_thin = RagPolicyConfig {
        device_tier: DeviceTier::ThinWearable,
        federated_peer_available: false,
        ..automatic_policy()
    };
    let router_local_thin = DynamicRagRouter::new(cfg_local_thin);
    let d_meta = router_local_thin.route(&RagRouteInput {
        prompt: "Explain the architecture of the daemon router",
        category: Some(CATEGORY_RESEARCH_ANALYSIS),
        touched_paths: &[],
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_meta.device_tier, DeviceTier::ThinWearable);
    assert!(d_meta.metadata_only);
    assert!(d_meta.token_budget <= THIN_WEARABLE_TOKEN_BUDGET);
    assert_eq!(d_meta.max_hits, THIN_DEVICE_MAX_HITS);
    assert_eq!(d_meta.reason, "thin_device_metadata_only");

    // Thin/wearable WITH federated peer -> Federated RAG, <= 512 tokens
    let cfg_fed = RagPolicyConfig {
        device_tier: DeviceTier::ThinWearable,
        federated_peer_available: true,
        ..automatic_policy()
    };
    let router_fed = DynamicRagRouter::new(cfg_fed);
    let d_fed = router_fed.route(&RagRouteInput {
        prompt: "Explain the architecture of the daemon router",
        category: Some(CATEGORY_RESEARCH_ANALYSIS),
        touched_paths: &[],
        project: None,
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_fed.engine, RagEngineKind::Federated);
    assert_eq!(d_fed.token_budget, THIN_WEARABLE_TOKEN_BUDGET);
    assert!(!d_fed.metadata_only);
    assert_eq!(d_fed.reason, "thin_device_federated");
}

#[test]
fn routes_by_project_override_and_engineer_custom_sources() {
    let mut cfg = automatic_policy();
    cfg.custom_sources.push(CustomRagSource {
        id: "arch-notes".to_owned(),
        label: "Architecture Notes".to_owned(),
        engine: RagEngineKind::DocThread,
        enabled: true,
        collection: Some("architecture".to_owned()),
        endpoint_url: Some("https://example.com/rag/arch".to_owned()),
    });
    cfg.project_overrides.insert(
        "fleet-watch".to_owned(),
        ProjectRagOverride {
            enabled: Some(true),
            forced_engine: Some(RagEngineKind::SymbolAst),
            max_tokens: Some(900),
            max_inject_bytes: Some(3_200),
            device_tier: None,
            custom_source_ids: vec!["arch-notes".to_owned()],
        },
    );
    cfg.project_overrides.insert(
        "silent-proj".to_owned(),
        ProjectRagOverride {
            enabled: Some(false),
            ..ProjectRagOverride::default()
        },
    );
    cfg.validate().expect("valid config");
    let router = DynamicRagRouter::new(cfg);

    // Project override in Engineer mode activates custom sources and forced engine.
    let d_eng = router.route(&RagRouteInput {
        prompt: "Summarize the design tradeoffs across modules",
        category: Some(CATEGORY_RESEARCH_ANALYSIS),
        touched_paths: &[],
        project: Some("fleet-watch"),
        mode: Some("engineer"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_eng.engine, RagEngineKind::SymbolAst);
    assert_eq!(d_eng.token_budget, 900);
    assert_eq!(d_eng.max_inject_bytes, 3_200);
    assert_eq!(d_eng.custom_source_ids, vec!["arch-notes".to_owned()]);

    // Same project in Default mode hides custom sources (auto-selected only).
    let d_def = router.route(&RagRouteInput {
        prompt: "Summarize the design tradeoffs across modules",
        category: Some(CATEGORY_RESEARCH_ANALYSIS),
        touched_paths: &[],
        project: Some("fleet-watch"),
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert!(d_def.custom_source_ids.is_empty());

    // Disabled project skips retrieval cleanly.
    let d_off = router.route(&RagRouteInput {
        prompt: "Fix bug in parser module",
        category: Some(CATEGORY_CODING_REFACTORING),
        touched_paths: &[],
        project: Some("silent-proj"),
        mode: Some("engineer"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_off.engine, RagEngineKind::None);
    assert_eq!(d_off.reason, "rag_auto_inject_disabled");
}

#[test]
fn meta_conversation_and_trivial_prompts_skip_rag_with_or_without_project() {
    let router = DynamicRagRouter::new(automatic_policy());
    let prompts = [
        "Make this convo copy and pastable",
        "copy and paste this",
        "summarize this",
        "summarize this convo",
        "thanks",
        "yes",
        "ok",
        "clean this up",
        "rewrite this",
    ];
    for prompt in prompts {
        let auto_cat = crate::auto_policy::AutoPolicy::default()
            .classify_prompt(prompt, &[])
            .suggested_category;
        for project in [Some("fleet-watch"), None] {
            for category in [None, Some(auto_cat.as_str())] {
                for mode in [Some("default"), Some("vibe"), Some("engineer")] {
                    let decision = router.route(&RagRouteInput {
                        prompt,
                        category,
                        touched_paths: &[],
                        project,
                        mode,
                        device_tier_override: None,
                        rag_auto_inject_override: None,
                        has_inline_file_context: false,
                    });
                    assert_eq!(
                        decision.engine,
                        RagEngineKind::None,
                        "expected skip for prompt={prompt:?} project={project:?} category={category:?} mode={mode:?}, got {:?}",
                        decision
                    );
                    assert_eq!(decision.token_budget, 0);
                    assert_eq!(decision.max_inject_bytes, 0);
                    assert_eq!(decision.max_hits, 0);
                }
            }
        }
    }
}

#[test]
fn explicit_recall_runs_rag_with_real_topic_and_skips_when_topicless() {
    let router = DynamicRagRouter::new(automatic_policy());

    // Explicit recall with a real topic runs RAG both with and without project.
    for project in [Some("fleet-watch"), None] {
        let d_recall = router.route(&RagRouteInput {
            prompt: "recall how auth middleware works",
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_recall.engine, RagEngineKind::Hybrid);
        assert_eq!(d_recall.reason, "task_recall_hybrid");
        assert!(d_recall.max_inject_bytes > 0);
    }

    // Bare recall without any substantive topic skips RAG cleanly.
    for bare in ["recall this", "remember this convo"] {
        for project in [Some("fleet-watch"), None] {
            let d_bare = router.route(&RagRouteInput {
                prompt: bare,
                category: Some(CATEGORY_GENERAL_CHAT),
                touched_paths: &[],
                project,
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            });
            assert_eq!(
                d_bare.engine,
                RagEngineKind::None,
                "expected skip for bare={bare:?} project={project:?}"
            );
        }
    }

    // Real domain queries in a project still run RAG.
    let d_rust = router.route(&RagRouteInput {
        prompt: "rust daemon tailscale",
        category: Some(CATEGORY_GENERAL_CHAT),
        touched_paths: &[],
        project: Some("fleet-watch"),
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_rust.engine, RagEngineKind::SymbolAst);

    let d_orbit = router.route(&RagRouteInput {
        prompt: "orbit visualizer",
        category: Some(CATEGORY_GENERAL_CHAT),
        touched_paths: &[],
        project: Some("fleet-watch"),
        mode: Some("default"),
        device_tier_override: None,
        rag_auto_inject_override: None,
        has_inline_file_context: false,
    });
    assert_eq!(d_orbit.engine, RagEngineKind::Hybrid);
}

#[test]
fn conceptual_queries_with_passive_code_keywords_route_to_hybrid() {
    let router = DynamicRagRouter::new(automatic_policy());
    for prompt in [
        "How does the rust authentication function work?",
        "Explain the python endpoint module architecture",
        "Compare typescript and rust struct layouts across the repo",
    ] {
        let decision = router.route(&RagRouteInput {
            prompt,
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(
            decision.engine,
            RagEngineKind::Hybrid,
            "passive code keyword must not preempt conceptual Hybrid routing for {prompt:?}: {decision:?}"
        );
        assert_eq!(decision.reason, "task_conceptual_hybrid");
    }
}
