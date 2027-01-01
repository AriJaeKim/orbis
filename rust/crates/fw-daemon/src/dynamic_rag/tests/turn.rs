use super::*;
use crate::native_harness::ChatMessage;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Probe {
    index_accesses: AtomicUsize,
    modes: StdMutex<Vec<bool>>,
}

impl RagRetriever for Probe {
    fn index_path(&self) -> Option<&std::path::Path> {
        self.index_accesses.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn retrieve(
        &self,
        _: RagEngineKind,
        _: &str,
        _: Option<&str>,
        _: usize,
        metadata_only: bool,
        _: Duration,
    ) -> RagRetrievalOutcome {
        self.modes.lock().unwrap().push(metadata_only);
        // Deliberately ignore the requested mode. The injector must defend its own budget.
        RagRetrievalOutcome::Hits(
            (0..20)
                .map(|i| RagHitItem {
                    source: "symbol_index".into(),
                    kind: "fn".into(),
                    path_or_id: format!(
                        "src/{i}/{}.rs:12-34",
                        "\u{754c}\u{1f980}".repeat(if metadata_only && i == 0 { 1_000 } else { 35 })
                    ),
                    score: 0.99,
                    snippet: format!("fn raw_body_{i}() {{}} {}", "\u{754c}".repeat(2000)),
                })
                .collect(),
        )
    }
}

#[test]
fn no_cue_never_opens_an_index_even_with_project_category_or_prior_turn() {
    let probe = Arc::new(Probe::default());
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(probe.clone()));
    let blank_paths = [String::new(), " \t".to_owned()];
    let prior = [ChatMessage::assistant("previous code in example.rs")];
    for prompt in [
        "Thanks!",
        "Tell me a story",
        "Explain how the tides work",
        "Can we brainstorm some ideas for my birthday party?",
        "Compare tea and coffee",
        "Summarize this conversation",
        "What is 1/2 of 42?",
        "Write a poem about walking across the beach",
        "Translate this to Spanish",
        "Hello \u{1f980}!",
    ] {
        for history in [&[][..], &prior[..]] {
            let input = RagRouteInput {
                project: Some("demo"),
                touched_paths: if history.is_empty() {
                    &[]
                } else {
                    &blank_paths
                },
                category: Some(crate::auto_policy::CATEGORY_CODING_REFACTORING),
                rag_auto_inject_override: Some(true),
                ..RagRouteInput::for_prompt(prompt)
            };
            let result = stage.execute_turn_until(&input, prompt, history, &|| false);
            assert_eq!(result.trace.rag_status, "skipped", "{prompt}");
            assert!(!result.trace.rag_reason.is_empty());
            assert_eq!(result.prompt, prompt);
            assert_eq!(result.trace.injected_bytes, 0);
            assert_eq!(result.decision.max_hits, 0);
        }
    }
    assert_eq!(probe.index_accesses.load(Ordering::Relaxed), 0);
    assert!(probe.modes.lock().unwrap().is_empty());
}

#[test]
fn every_cue_retrieves_and_only_complete_utf8_pointers_fit_on_turn_one() {
    let probe = Arc::new(Probe::default());
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(probe.clone()));
    let prompts = [
        "src/main.rs:42",
        r"src\lib.rs",
        "Cargo.toml",
        "RouterState",
        "parseConfig",
        "route_with_policy",
        "run()",
        "crate::router",
        "E0277",
        "ENOENT",
        "TS2345",
        "HTTP 503",
        "git log",
        "router.dispatch",
        "thread panicked at line 15",
        "https://github.com/example/sample/pull/42",
        "Traceback (most recent call last):",
        "PR #123",
        "BL-456",
        "issue 123",
        "#789",
        "How does this repository work?",
        "Explain the architecture",
        "Debug this",
        "Search for routing",
        "Look up the scheduler",
        "Use RAG",
        "Find callers",
    ];
    for prompt in prompts {
        let result =
            stage.execute_turn_until(&RagRouteInput::for_prompt(prompt), prompt, &[], &|| false);
        assert_eq!(result.trace.rag_status, "ok", "{prompt}");
        assert!(result.decision.metadata_only);
        let suffix = result.prompt.strip_prefix(prompt).unwrap();
        assert_eq!(result.trace.injected_bytes, suffix.len());
        assert!(suffix.len() <= 1_536);
        assert!(suffix.contains("Read exact lines") && suffix.contains(".rs:12-34"));
        assert!(suffix.contains('\u{1f980}') && suffix.ends_with(RAG_TAIL_MARKER_END));
        assert!(suffix.contains('\u{2026}'));
        assert!(!suffix.contains("raw_body"));
        let count = result.trace.retrieval_receipt.injected_count;
        assert!((1..MAX_RAG_HITS_PER_STAGE).contains(&count));
        assert_eq!(count, suffix.matches(".rs:12-34").count());
    }
    assert_eq!(*probe.modes.lock().unwrap(), vec![true; prompts.len()]);
}

#[test]
fn follow_up_and_direct_deep_search_keep_snippets() {
    let probe = Arc::new(Probe::default());
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(probe.clone()));
    let prompt = "Look up parseConfig";
    let input = RagRouteInput::for_prompt(prompt);
    let prior = [ChatMessage::assistant("Which symbol?")];
    for result in [
        stage.execute_turn_until(&input, prompt, &prior, &|| false),
        stage.execute(&input, prompt),
    ] {
        assert!(!result.decision.metadata_only);
        assert!(result.prompt.contains("fn raw_body_0()"));
        assert!(result.trace.injected_bytes > TURN_ONE_MAX_INJECT_BYTES);
        assert!(result.trace.injected_bytes <= MAX_RAG_INJECT_BYTES);
    }
    assert_eq!(*probe.modes.lock().unwrap(), [false, false]);
}
