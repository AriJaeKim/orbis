#[test]
fn auto_prompt_excludes_claude_for_ml_models_paths_and_vision_retries() {
    let uploads = temp_dir("auto-ml-isolation");
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": true},
        "antigravity": {"enabled": true},
        "bonsai": {"enabled": false}
    });
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    for (prompt, path, image, high) in [
        ("Review MLUsage", "src/auth/oauth_token.rs", false, true),
        ("Format the file", "src/dynamic_rag/index.rs", false, false),
        ("Explain the embeddings", "src/view.rs", true, false),
        ("Describe screenshot", "src/LLMUsage.rs", true, false),
        ("Continue earlier work", "src/view.rs", false, false),
    ] {
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(BTreeMap::from([
                ("claude".into(), Ok("must never run".into())),
                (
                    "codex".into(),
                    Err(PromptError::Backend("cli_failed_exit_1".into())),
                ),
                ("antigravity".into(), Ok("retry succeeded".into())),
            ])),
            calls: Mutex::new(Vec::new()),
            supports_local: false,
            vision_providers: vec!["claude", "codex", "antigravity"],
        });
        let cfg = WebHostConfig::new()
            .with_prompt_executor(exec.clone())
            .with_uploads_dir(&uploads);
        let mut payload = json!({
            "provider": "auto", "model": "claude-opus-5-5",
            "prompt": prompt, "touched_paths": [path]
        });
        if prompt == "Continue earlier work" {
            payload["history"] = json!([{"role": "user", "content": "Review Qwen embeddings"}]);
        }
        if image {
            payload["attachments"] = json!([{
                "name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"
            }]);
        }
        let req = http_post("/v1/prompt", &serde_json::to_vec(&payload).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        let body = parse_json_body(&resp);
        let calls = exec.calls.lock().unwrap();
        assert_eq!(resp.status, 200, "{prompt}: {body} {calls:?}");
        assert_eq!(
            body["auto_classification"]["is_high_risk"], high,
            "{prompt}: {body}"
        );
        assert_eq!(body["reply"], "retry succeeded", "{prompt}: {calls:?}");
        assert_eq!(
            calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            ["codex", "antigravity"]
        );
        assert!(
            calls
                .iter()
                .all(|(_, m)| !m.as_deref().unwrap_or_default().starts_with("claude"))
        );
    }
    let _ = fs::remove_dir_all(uploads);
}
