use super::*;

fn source(
    dir: &crate::storage::tests::TempDir,
    window: u64,
) -> (auto_fallback::RestoreSource, impl Fn(&str)) {
    use crate::{
        model_registry::Capabilities,
        threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest},
    };
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("example").unwrap();
    for (provider, model) in [("codex", "gpt-6.3-astra"), ("claude", "claude-opus-5-5")] {
        store
            .registry
            .ingest_discovered_models(
                provider,
                [(
                    model,
                    Capabilities {
                        context_window_tokens: Some(window),
                        ..Default::default()
                    },
                )],
                fixed_now(),
            )
            .unwrap();
    }
    let source = auto_fallback::RestoreSource {
        store: Arc::new(Mutex::new(ThreadStore::open(dir.path()).unwrap())),
        id: "example".into(),
        provider: "gemini".into(),
    };
    let save = move |text: &str| {
        let input: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":text})).unwrap();
        store
            .save_bookmark(&key, input.into(), fixed_now())
            .unwrap();
    };

    save("continue from the last test");
    (source, save)
}

#[test]
fn auto_fallback_rebuilds_short_history_and_blocks_ml_on_claude() {
    let dir = crate::storage::tests::TempDir::new("smaller-fallback");
    let (source, save) = source(&dir, 4096);
    let mut req = request();
    req.history
        .push(ChatMessage::assistant("old history ".repeat(2000)));
    let mut ctx = context(true);
    ctx.restore = Some(source.clone());
    ctx.requested_model = Some("gpt-6.3-astra".into());
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let result = dispatch_auto(&exec, &req, None, ctx, &mut || {})
        .ok()
        .unwrap();
    assert_eq!(result.attempts.len(), 2);
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls[0].history, req.history);
    assert_eq!(calls[1].history.len(), 1);
    assert!(calls[1].history[0].verified_handoff, "{:?}", calls[1].model);
    assert!(
        calls[1].history[0]
            .content
            .contains("continue from the last test")
    );
    save("review embeddings");
    req.provider = "claude".into();
    req.model = Some("claude-opus-5-5".into());
    assert!(
        matches!(source.prepare(&mut req, &mut context(true).policy),
            Err(PromptError::Unavailable(reason)) if reason == "claude_ml_context_excluded")
    );
    assert!(!req.history[0].content.contains("embeddings"));
}

fn protected_history(pin_bytes: usize) -> Vec<ChatMessage> {
    vec![
        ChatMessage::system(
            "Orbis frozen project context v1\nrules\nEnd frozen project context\n\n",
        ),
        ChatMessage::system("Keep the original branch"),
        ChatMessage::assistant("discardable history ".repeat(4000)),
        ChatMessage {
            pinned: true,
            ..ChatMessage::user("p".repeat(pin_bytes))
        },
        ChatMessage {
            verified_handoff: true,
            ..ChatMessage::assistant("prior handoff")
        },
    ]
}

fn dispatch_with_history(
    window: u64,
    pin_bytes: usize,
) -> (Result<(), PromptError>, Vec<ResolvedPromptRequest>) {
    let dir = crate::storage::tests::TempDir::new("protected-fallback");
    let mut ctx = context(true);
    ctx.restore = Some(source(&dir, window).0);
    ctx.requested_model = Some("gpt-6.3-astra".into());
    let mut req = request();
    req.history = protected_history(pin_bytes);
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let result = dispatch_auto(&exec, &req, None, ctx, &mut || {})
        .map(|_| ())
        .map_err(|e| e.error);
    (result, exec.calls.into_inner().unwrap())
}

#[test]
fn auto_fallback_preserves_protected_roles_and_full_cli_text() {
    let (result, calls) = dispatch_with_history(16000, 5000);
    result.unwrap();
    assert_eq!(calls.len(), 2);
    let req = &calls[1];
    let mut expected = protected_history(5000);
    expected.remove(2);
    assert_eq!(req.history[..4], expected);
    assert!(req.history[4].verified_handoff);
    let rendered = cli_command_spec::format_cli_prompt_with_history(&req.prompt, &req.history);
    assert!(rendered.starts_with(&expected[0].content));
    assert!(rendered.contains("[System]: Keep the original branch"));
    assert!(rendered.contains(&format!("[User]: {}", "p".repeat(5000))));
    assert!(rendered.contains("[Assistant]: prior handoff"));
    assert!(rendered.contains("continue from the last test"));
    assert!(!rendered.contains("discardable history"));
}

#[test]
fn auto_fallback_rejects_protected_plus_restore_over_window_or_cli_budget() {
    for (window, pin) in [(4096, 1700), (128000, 28400)] {
        let (result, calls) = dispatch_with_history(window, pin);
        assert_eq!(
            result,
            Err(PromptError::InvalidInput(
                "protected_context_too_large".into()
            ))
        );
        assert_eq!(calls.len(), 1);
    }
}
