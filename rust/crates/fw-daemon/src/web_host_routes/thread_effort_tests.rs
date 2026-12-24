use super::*;
use crate::threads::NewThread;

/// Sends one prompt per case and checks the effort that reached the provider.
#[test]
fn prompt_effort_prefers_request_then_thread_then_triage_then_model_default() {
    let root = temp_dir("thread-effort-precedence");
    let store = ThreadStore::open(&root).unwrap();
    let triage = "link-investigation-triage";
    for (id, provider, model) in [
        (triage, "agy", "gemini-helium"),
        ("astra", "codex", "gpt-6.3-astra"),
        ("sonnet", "claude", "claude-sonnet-5-5"),
    ] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Work".into(),
                    provider: provider.into(),
                    model: model.into(),
                    project_id: None,
                },
                fixed_now(),
            )
            .unwrap();
    }
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot { status: &status, providers: &providers };

    let cases = [
        // (thread, provider, model, saved, requested, expected)
        (triage, "agy", "gemini-helium", Some("high"), Some("medium"), Some("medium")),
        (triage, "agy", "gemini-helium", Some("high"), None, Some("high")),
        (triage, "agy", "gemini-helium", None, None, Some("low")),
        // Helium has no such level, so the next default applies.
        (triage, "agy", "gemini-helium", Some("ultra"), None, Some("low")),
        ("astra", "codex", "gpt-6.3-astra", Some("ultra"), None, Some("ultra")),
        ("astra", "codex", "gpt-6.3-astra", Some("ultra"), Some("low"), Some("low")),
        ("astra", "codex", "gpt-6.3-astra", None, None, None),
        // Each thread keeps its own level, and an unsupported one never fails the prompt.
        ("sonnet", "claude", "claude-sonnet-5-5", Some("high"), None, Some("high")),
        ("sonnet", "claude", "claude-sonnet-5-5", Some("persistent"), None, None),
    ];
    for (id, provider, model, saved, requested, expected) in cases {
        store
            .lock()
            .unwrap()
            .patch_thread(id, serde_json::from_value(json!({"effort": saved})).unwrap())
            .unwrap();
        let mut body = json!({
            "thread_id": id, "log_in_thread": true, "provider": provider,
            "model": model, "prompt": "Summarize links"
        });
        if let Some(effort) = requested {
            body["effort"] = json!(effort);
        }
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        let case = format!("{id} saved {saved:?} requested {requested:?}");
        assert_eq!(resp.status, 200, "{case}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.effort.as_deref(), expected, "{case}");
    }

    // With the picker on Auto, the thread's saved model and saved level both apply.
    store
        .lock()
        .unwrap()
        .patch_thread(triage, serde_json::from_value(json!({"effort": "xhigh"})).unwrap())
        .unwrap();
    let body = json!({
        "thread_id": triage, "log_in_thread": true, "provider": "auto", "effort": "auto",
        "prompt": "Summarize links"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.model.as_deref(), Some("gemini-helium"));
    assert_eq!(req.effort.as_deref(), Some("xhigh"));
}
