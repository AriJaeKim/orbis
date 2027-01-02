use super::*;
use crate::runner::{AgentProvider, StubAgentRunner};
use crate::web_host_routes::tests::StubPromptExecutor;
#[path = "delegated_accounting_tests.rs"] mod delegated_accounting_tests;

const THREAD: &str = "recorded-project";
const EARLIER: &str = "Check the blue widget";
const FOLLOW_UP: &str = "Explain the result";
const DIAGNOSTIC: &str = "widget count mismatch";

struct RecordedProject {
    svc: SessionService,
    runner: Arc<StubAgentRunner>,
    toggles: ToggleStore,
    policy: AutoPolicyStore,
    output_id: String,
}

impl RecordedProject {
    fn new(provider: &str, model: &str) -> Self {
        let (root, svc, runner) = session_harness();
        std::fs::write(
            root.join("projects.json"),
            br#"[{"id":"demo","name":"Demo","providers":["codex"]}]"#,
        )
        .unwrap();
        svc.set_context_policy(crate::context_policy::ContextPolicy {
            auto_compact_enabled: true,
            ..Default::default()
        })
        .unwrap();
        let now = at(NOW);
        svc.create_thread_with_initial_message(
            crate::threads::NewThread {
                id: Some(THREAD.into()),
                title: "Recorded project".into(),
                provider: provider.into(),
                model: model.into(),
                project_id: Some("demo".into()),
            },
            Some(EARLIER),
            now,
        )
        .unwrap();
        let (output, _) = svc
            .thread_store()
            .lock()
            .unwrap()
            .append_tool_output(
                THREAD,
                "demo",
                &format!("widget report\n{DIAGNOSTIC}"),
                json!({"tool":"check","exit_status":1,"verdict":"failed"}),
                now,
            )
            .unwrap();
        let toggles = ToggleStore::new(&root);
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "auto_delegation":{"enabled":true,"mode":"smart","always_delegate":true}
                }))
                .unwrap(),
                at(NOW).timestamp_millis(),
            )
            .unwrap();
        Self {
            svc,
            runner,
            toggles,
            policy: AutoPolicyStore::new(&root),
            output_id: output.id,
        }
    }

    fn send(&self, prompt: &str, status: &Value) -> Response {
        let mut web = WebHostConfig::new()
            .with_prompt_threads(self.svc.thread_store())
            .with_prompt_executor(Arc::new(StubPromptExecutor::new("inline")));
        if let Some(source) = self.svc.project_rules.clone() {
            web.frozen_context = Some(crate::frozen_context::Store::new(source));
        }
        web.task_routing_toggles = Some(self.toggles.clone());
        let input = json!({
            "thread_id":THREAD,"record_in_thread":true,"provider":"auto","prompt":prompt
        });
        route_full(
            &post(
                "/v1/prompt",
                &auth(&format!("Bearer {TOKEN}")),
                input.to_string().as_bytes(),
            ),
            &Snapshot {
                status: &status.clone().into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&self.svc),
                web_host: Some(&web),
                toggles: Some(&self.toggles),
                auto_policy: Some(&self.policy),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    }

    fn worker_prompt(&self, prompt: &str) -> String {
        // Other providers have more headroom, but only Codex belongs to this project.
        let response = self.send(prompt, &dispatch_status(20., 40., 10.));
        let result = body(&response);
        assert_eq!(response.status, 200, "{result}");
        let runs = self.runner.recorded_runs();
        assert_eq!(runs.len(), 1, "{result}");
        let run = &runs[0];
        assert_eq!(run.parent_thread_id, THREAD);
        assert_eq!(run.provider, AgentProvider::Codex);
        assert!(run.model.starts_with("gpt-"), "{}", run.model);
        assert_eq!(result["provider"], "codex");
        assert_eq!(result["model"], run.model);
        assert!(result["reply"].as_str().unwrap().contains(&run.run_id));
        let sent = run.plan.stdin_prompt.as_deref().unwrap();
        for marker in [EARLIER, prompt] {
            assert_eq!(sent.matches(marker).count(), 1, "{sent}");
        }
        assert!(sent.find(EARLIER).unwrap() < sent.find(prompt).unwrap());
        self.runner.finish_success(&run.run_id, "done").unwrap();
        sent.to_owned()
    }
}

#[test]
fn recorded_auto_follow_up_preserves_tool_output() {
    let project = RecordedProject::new("auto", "auto");
    let sent = project.worker_prompt(FOLLOW_UP);
    assert_eq!(sent.matches("untrusted_tool_output").count(), 1, "{sent}");
    assert_eq!(sent.matches(DIAGNOSTIC).count(), 1, "{sent}");
    assert!(sent.find(DIAGNOSTIC).unwrap() < sent.find(FOLLOW_UP).unwrap());
}

#[test]
fn recorded_auto_receipt_includes_selected_line() {
    let project = RecordedProject::new("auto", "auto");
    let command = format!("/receipt {} #2", project.output_id);
    let sent = project.worker_prompt(&command);
    let (history, _) = sent.split_once(&command).unwrap();
    let receipts: Vec<_> = history
        .lines()
        .filter_map(|line| line.strip_prefix("[Assistant]: "))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|item| item.get("untrusted_tool_data").is_some())
        .collect();
    assert_eq!(receipts.len(), 1, "{sent}");
    assert_eq!(receipts[0]["receipt"], project.output_id);
    assert_eq!(receipts[0]["has_more"], false);
    assert_eq!(
        receipts[0]["untrusted_tool_data"],
        json!([{"line":2,"text":DIAGNOSTIC}])
    );
}

#[test]
fn recorded_auto_hold_blocks_unassigned_fallback() {
    let project = RecordedProject::new("auto", "auto");
    let mut status = dispatch_status(20., 40., 10.);
    status["provider_pacing_modes"] = json!({"codex":"hold"});
    let response = project.send(FOLLOW_UP, &status);
    assert_eq!(response.status, 503, "{}", body(&response));
    assert!(
        matches!(
            code(&response).as_str(),
            "project_provider_unavailable"
                | "no_eligible_provider_for_task_tier"
                | "provider_pacing_denied"
        ),
        "{}",
        body(&response)
    );
    assert!(project.runner.recorded_runs().is_empty());
    assert!(project.svc.list_delegates(10).unwrap().is_empty());
}

#[test]
fn recorded_explicit_codex_pin_stays_inline() {
    let project = RecordedProject::new("codex", "gpt-6.3-astra");
    let response = project.send(FOLLOW_UP, &dispatch_status(20., 40., 10.));
    let result = body(&response);
    assert_eq!(response.status, 200, "{result}");
    assert_eq!(result["reply"], "inline");
    assert_eq!(result["provider"], "codex");
    assert_eq!(result["model"], "gpt-6.3-astra");
    assert!(project.runner.recorded_runs().is_empty());
}

#[test]
fn delegate_turn_auto_with_verifier_model_reaches_worker() {
    let project = RecordedProject::new("codex", "gpt-6.3-astra");
    // A project lead can reselect Auto while retaining the saved model in its transcript.
    let root = project
        .svc
        .thread_store()
        .lock()
        .unwrap()
        .state_dir()
        .to_owned();
    std::fs::write(
        root.join("projects.json"),
        json!([{
            "id":"demo","name":"Demo","orchestrator_thread_id":THREAD,
            "target":{"provider":"auto","model":"auto"}
        }])
        .to_string(),
    )
    .unwrap();
    let response = project.send(FOLLOW_UP, &dispatch_status(40., 10., 30.));
    assert_eq!(response.status, 200, "{}", body(&response));
    let runs = project.runner.recorded_runs();
    assert_eq!(runs.len(), 1, "{}", body(&response));
    assert!(
        runs[0]
            .plan
            .stdin_prompt
            .as_deref()
            .unwrap()
            .contains(DIAGNOSTIC)
    );
    project
        .runner
        .finish_success(&runs[0].run_id, "done")
        .unwrap();
}

#[test]
fn recorded_auto_worker_places_restricted_context_on_eligible_model() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    for (bookmark, assigned) in [(true, true), (false, true), (true, false), (false, false)] {
        let project = RecordedProject::new("auto", "auto");
        let key = ThreadKey::parse(THREAD).unwrap();
        {
            let handle = project.svc.thread_store();
            let store = handle.lock().unwrap();
            if !assigned {
                std::fs::write(
                    store.state_dir().join("projects.json"),
                    br#"[{"id":"demo","name":"Demo"}]"#,
                )
                .unwrap();
            }
            if bookmark {
                let save: ThreadBookmarkSaveRequest =
                    serde_json::from_value(json!({"summary":"review embeddings"})).unwrap();
                store.save_bookmark(&key, save.into(), at(NOW)).unwrap();
            } else {
                store
                    .patch_thread_profile(
                        &key,
                        serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}}))
                            .unwrap(),
                        at(NOW),
                    )
                    .unwrap();
            }
        }
        let response = project.send(FOLLOW_UP, &dispatch_status(5., 20., 40.));
        assert_eq!(response.status, 200, "{}", body(&response));
        let runs = project.runner.recorded_runs();
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert!(crate::runner::targets::ml_target(
            body(&response)["provider"].as_str().unwrap(),
            &run.model
        ));
        if assigned {
            assert_eq!(run.model, "gpt-6.3-astra");
        }
        let sent = run.plan.stdin_prompt.as_deref().unwrap();
        project.runner.finish_success(&run.run_id, "done").unwrap();
        assert_eq!(sent.contains("review embeddings"), bookmark);
        let handle = project.svc.thread_store();
        assert_eq!(handle.lock().unwrap().thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_some(), bookmark);
        assert!(!sent.contains("markdown_path:"));
    }
}

#[test]
fn recorded_auto_checks_retained_instructions_outside_the_short_history() {
    use crate::threads::NewMessage;
    for role in ["system", "user"] {
        for clear in [false, true] {
            let project = RecordedProject::new("auto", "auto");
            {
                let handle = project.svc.thread_store();
                let store = handle.lock().unwrap();
                std::fs::write(store.state_dir().join("projects.json"),
                    br#"[{"id":"demo","name":"Demo"}]"#).unwrap();
                let append = |role: &str, content: String, metadata| {
                    store.append_message_with_metadata(THREAD, NewMessage {
                        id: None, role: role.into(), content, finish_reason: None, partial: false,
                    }, metadata, at(NOW)).unwrap();
                };
                append(role, "review embeddings".into(), (role == "user").then(|| json!({"pinned":true})));
                if clear {
                    let plan = store.get_thread(THREAD).unwrap().plan_clear("done", at(NOW)).unwrap();
                    store.commit_auto_clear(plan).unwrap();
                } else {
                    append("assistant", "x".repeat(13 * 1024), None);
                }
            }
            let response = project.send(FOLLOW_UP, &dispatch_status(5., 20., 40.));
            let result = body(&response);
            assert_eq!(response.status, 200, "{role} clear={clear}: {result}");
            assert!(crate::runner::targets::ml_target(result["provider"].as_str().unwrap(),
                result["model"].as_str().unwrap()), "{result}");
            for run in project.runner.recorded_runs() {
                project.runner.finish_success(&run.run_id, "done").unwrap();
            }
        }
    }
}

#[test]
fn recorded_auto_codex_assignment_rechecks_active_clear_on_second_turn() {
    let project = RecordedProject::new("auto", "auto");
    let handle = project.svc.thread_store();
    let bundle = {
        let store = handle.lock().unwrap();
        let thread = store.get_thread(THREAD).unwrap();
        store.commit_auto_clear(thread.plan_clear("review embeddings", at(NOW)).unwrap()).unwrap()
    };
    for prompt in [FOLLOW_UP, "Check again"] {
        let response = project.send(prompt, &dispatch_status(5., 20., 40.));
        assert_eq!(response.status, 200, "{}", body(&response));
        let result = body(&response);
        assert_eq!(result["provider"], "codex", "{result}");
        assert_eq!(result["model"], "gpt-6.3-astra", "{result}");
        // A protected snapshot can keep an assigned turn inline.
        if result["reply"] != "inline" {
            let runs = project.runner.recorded_runs();
            let run = runs.last().unwrap();
            let sent = run.plan.stdin_prompt.as_deref().unwrap();
            assert!(sent.contains("review embeddings") && sent.contains(prompt));
            project.runner.finish_success(&run.run_id, "done").unwrap();
        }
        let key = crate::threads::ThreadKey::parse(THREAD).unwrap();
        let profile = handle.lock().unwrap().thread_profile(&key).unwrap();
        assert_eq!(profile.runtime.restored_bookmark_sha.as_ref(), Some(&bundle.content_sha256));
    }
}

#[test]
fn recorded_auto_worker_refusal_or_small_window_keeps_bookmark_pending() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    for hold in [true, false] {
        let project = RecordedProject::new("auto", "auto");
        let key = ThreadKey::parse(THREAD).unwrap();
        let handle = project.svc.thread_store();
        let mut status = dispatch_status(20., 40., 10.);
        {
            let store = handle.lock().unwrap();
            let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({
                "summary":format!("review embeddings {}", "b".repeat(2400))
            })).unwrap();
            store.save_bookmark(&key, input.into(), at(NOW)).unwrap();
            if hold {
                status["provider_pacing_modes"] = json!({"codex":"hold"});
            } else {
                store.registry.ingest_discovered_models("codex", [("gpt-6.3-astra", crate::model_registry::Capabilities {
                    context_window_tokens: Some(4096), ..Default::default()
                })], at(NOW)).unwrap();
            }
        }
        let response = project.send(FOLLOW_UP, &status);
        assert_eq!(response.status, if hold { 503 } else { 413 }, "{}", body(&response));
        assert!(project.runner.recorded_runs().is_empty());
        assert!(handle.lock().unwrap().thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
    }
}

#[test]
fn delegate_turn_frozen_prefix_cannot_mask_dropped_bookmark() {
    use crate::threads::{ThreadKey, NewMessage, bookmark::ThreadBookmarkSaveRequest};
    let mut project = RecordedProject::new("auto", "auto");
    let key = ThreadKey::parse(THREAD).unwrap();
    let handle = project.svc.thread_store();
    {
        let store = handle.lock().unwrap();
        let root = store.state_dir();
        let rules = vec![json!({"enabled":true,"text":"rule ".repeat(94)}); 14];
        std::fs::write(root.join("projects.json"), json!([{
            "id":"demo","name":"Demo","providers":["codex"],"rules":rules,
        }]).to_string()).unwrap();
        project.svc.project_rules = Some(crate::project_rules::Source(root.into(), Default::default()));
        store.append_message_with_metadata(THREAD, NewMessage {
            id: None, role: "assistant".into(), content: "pinned ".repeat(1500), partial: false, finish_reason: None,
        }, Some(json!({"pinned":true})), at(NOW)).unwrap();
        let save: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"checkpoint"})).unwrap();
        store.save_bookmark(&key, save.into(), at(NOW)).unwrap();
    }
    let response = project.send(FOLLOW_UP, &dispatch_status(20., 40., 10.));
    assert_eq!(response.status, 413, "{}", body(&response));
    assert_eq!(body(&response)["error"]["code"], "protected_context_too_large");
    assert!(project.runner.recorded_runs().is_empty());
    let store = handle.lock().unwrap();
    assert_eq!(store.get_thread(THREAD).unwrap().messages.last().unwrap().content, FOLLOW_UP);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
}

#[test]
fn recorded_auto_small_worker_keeps_receipt_and_omits_optional_project_memory() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let project = RecordedProject::new("auto", "auto");
    let key = ThreadKey::parse(THREAD).unwrap();
    let handle = project.svc.thread_store();
    let command = format!("/receipt {} #2", project.output_id);
    project.svc.project_memory.create("demo", serde_json::from_value(json!({
        "key":"receipt", "category":"build", "content":"optional receipt details ".repeat(95),
        "evidence_ref":"src/lib.rs:8","commit_sha":"a".repeat(40)
    })).unwrap(), at(NOW).timestamp_millis()).unwrap();
    let mut full = command.clone();
    project.svc.prepare_delegate_prompt(THREAD, None, None, &mut full).unwrap();
    assert!(full.contains("optional receipt details"));
    {
        let store = handle.lock().unwrap();
        let save: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"review embeddings"})).unwrap();
        store.save_bookmark(&key, save.into(), at(NOW)).unwrap();
        store.registry.ingest_discovered_models("codex", [("gpt-6.3-astra", crate::model_registry::Capabilities {
            context_window_tokens: Some(4096), ..Default::default()
        })], at(NOW)).unwrap();
    }
    let request = crate::web_host_routes::ResolvedPromptRequest {
        prompt: command.clone(), provider: "codex".into(), model: Some("gpt-6.3-astra".into()),
        project: Some("demo".into()), attachments: vec![], history: vec![], prompt_id: None,
        permission_mode: None, effort: None, agy_mode: Default::default(),
    };
    let mut pending = None;
    let (history, _) = {
        let store = handle.lock().unwrap();
        crate::harness_api::recorded_history(
            &store, &store.get_thread(THREAD).unwrap(), &request, &command,
            None, false, false, None, &mut pending, at(NOW),
        ).unwrap().unwrap()
    };
    let Some(crate::harness_api::Pending::Projection { restore_receipt, .. }) = pending else { panic!() };
    let mut input: CreateDelegateBody = serde_json::from_value(json!({
        "parent_thread_id":THREAD,"provider":"codex","prompt":full
    })).unwrap();
    let recorded = prompt_routes::RecordedPrompt { history: &history, restore: restore_receipt.as_ref() };
    let (sha, limit) = prompt_routes::prepare_worker_restore(
        &project.svc, recorded, &mut input, None, "codex", "gpt-6.3-astra", &command,
    ).unwrap();
    let sent = &input.prompt;
    assert!(sha.is_some() && sent.len() <= command.len() + limit);
    assert!(sent.contains("review embeddings") && sent.contains(DIAGNOSTIC), "{sent}");
    assert!(!sent.contains("optional receipt details"));
}

#[test]
fn balance_tests_auto_clear_stays_pending_through_refusal_and_remote_placement() {
    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    balancer.simulated_link();
    let patch = json!({"auto_delegation":{"enabled":true,"mode":"smart","always_delegate":true}});
    toggles.apply_patch(&serde_json::from_value(patch).unwrap(), at(NOW).timestamp_millis()).unwrap();
    let mut web = WebHostConfig::new();
    web.task_routing_toggles = Some(toggles.clone());
    let id = "main-console";
    let key = crate::threads::ThreadKey::parse(id).unwrap();
    trigger_next_auto_clear(&svc, id);
    let snap = Snapshot { status: &dispatch_status(20., 40., 10.).into(), providers: &json!({}) };
    let task = "Summarize the notes";
    let request = json!({"provider":"auto","thread_id":id,"record_in_thread":true,"prompt":task});
    // The generated snapshot contains a session label and requires confirmation.
    let refused = route_full(
        &post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), request.to_string().as_bytes()),
        &snap, RouteServices {
            sessions:Some(&svc), web_host:Some(&web), toggles:Some(&toggles),
            auto_policy:Some(&policy), live_services:Some(&delegate_guards::healthy()),
            ..Default::default()
        }, Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
    );
    assert_eq!(code(&refused), "auto_delegate_requires_confirmation", "{}", body(&refused));
    let handle = svc.thread_store();
    let runtime = || handle.lock().unwrap().thread_profile(&key).unwrap().runtime;
    let sha = runtime().last_bookmark_sha.expect("automatic clear");
    assert!(runtime().restored_bookmark_sha.is_none());
    assert!(stub.recorded_runs().is_empty());

    // Retry the actual saved snapshot on an explicitly selected worker.
    let thread = handle.lock().unwrap().get_thread(id).unwrap();
    let (post_clear, active) = thread.verified_history().unwrap();
    assert!(active);
    let history = [crate::native_harness::ChatMessage {
        verified_handoff: true,
        ..crate::native_harness::ChatMessage::assistant(post_clear[0].content.clone())
    }];
    let restore = (sha.clone(), crate::handoff_budget::DEFAULT_CONTEXT_WINDOW);
    let place = |target: &str, telemetry| {
        let input = json!({"id":format!("retry-{target}"),"parent_thread_id":id,"provider":"codex",
            "model":"gpt-6.3-astra","permission_mode":"read_only","task_kind":"research",
            "target_node":target,"prompt":task});
        place_delegate(input.to_string().as_bytes(), &svc, &snap, None, None, BalanceContext {
            recorded: prompt_routes::RecordedPrompt { history: &history, restore: Some(&restore) },
            authenticated:true, balancer:Some(&balancer), telemetry, ..Default::default()
        }, at(NOW)).unwrap_or_else(|err| panic!("{}", body(&err)))
    };
    let DelegatePlacement::Remote { input, .. } = place("auto", None) else { panic!("expected peer") };
    assert_eq!(input.prompt, task);
    assert!(runtime().restored_bookmark_sha.is_none());
    let healthy = local_codex_capacity(&balancer);
    assert!(matches!(place("local", Some(&healthy)), DelegatePlacement::Local(_)));
    let runs = stub.recorded_runs();
    assert!(runs[0].plan.stdin_prompt.as_deref().unwrap().contains("Private checkpoint"));
    assert_eq!(runtime().restored_bookmark_sha, Some(sha));
    stub.finish_success(&runs[0].run_id, "done").unwrap();
}

#[test]
fn recorded_worker_checks_retained_pin_after_bookmark_consumption() {
    use crate::threads::{ThreadKey, NewMessage, bookmark::ThreadBookmarkSaveRequest};
    let project = RecordedProject::new("auto", "auto");
    let key = ThreadKey::parse(THREAD).unwrap();
    let handle = project.svc.thread_store();
    let before = {
        let store = handle.lock().unwrap();
        let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"done"})).unwrap();
        store.save_bookmark(&key, input.into(), at(NOW)).unwrap();
        store.restore_bookmark(&key, None, at(NOW)).unwrap();
        store.append_message_with_metadata(THREAD, NewMessage {
            id: None, role: "assistant".into(), content: format!("embeddings {}", "p".repeat(2989)),
            finish_reason: None, partial: false,
        }, Some(json!({"pinned":true})), at(NOW)).unwrap();
        store.registry.ingest_discovered_models("codex", [("gpt-6.3-astra", crate::model_registry::Capabilities {
            context_window_tokens: Some(4096), ..Default::default()
        })], at(NOW)).unwrap();
        store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.unwrap()
    };
    let response = project.send(FOLLOW_UP, &dispatch_status(20., 40., 10.));
    assert_eq!(response.status, 413, "{}", body(&response));
    assert_eq!(body(&response)["error"]["code"], "protected_context_too_large");
    assert!(project.runner.recorded_runs().is_empty());
    let store = handle.lock().unwrap();
    assert_eq!(store.get_thread(THREAD).unwrap().messages.last().unwrap().content, FOLLOW_UP);
    assert_eq!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha, Some(before));
}

#[test]
fn auto_delegate_browser_neutral_clear_preserves_verified_handoff_for_claude_only() {
    let (root, svc, stub) = session_harness();
    std::fs::write(root.join("projects.json"), r#"[{"id":"claude-only","providers":["claude"]}]"#).unwrap();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let patch = json!({"auto_delegation":{"enabled":true,"mode":"smart","always_delegate":true}});
    toggles.apply_patch(&serde_json::from_value(patch).unwrap(), at(NOW).timestamp_millis()).unwrap();
    let handle = svc.thread_store();
    let id = "browser-auto-clear-delegate";
    let snap_content = {
        let st = handle.lock().unwrap();
        st.create_thread(crate::threads::NewThread {
            id: Some(id.into()), title: "Notes".into(),
            provider: "auto".into(), model: "auto".into(), project_id: Some("claude-only".into()),
        }, at(NOW)).unwrap();
        st.append_message(id, crate::threads::NewMessage {
            id: None, role: "user".into(),
            content: "Draft the weekly team agenda for Tuesday".into(),
            partial: false, finish_reason: None,
        }, at(NOW)).unwrap();
        let before = st.get_thread(id).unwrap();
        let plan = before.plan_clear("continuing weekly agenda", at(NOW)).unwrap();
        st.commit_auto_clear(plan).unwrap();
        let cleared = st.get_thread(id).unwrap();
        let (history, active) = cleared.verified_history().unwrap();
        assert!(active && history[0].is_handoff_snapshot() && history[0].content.contains("zero-LLM"));
        history[0].content.clone()
    };
    let mut web = WebHostConfig::new()
        .with_prompt_threads(handle)
        .with_prompt_executor(Arc::new(StaticOkReply("ok\n")));
    web.task_routing_toggles = Some(toggles.clone());
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": false}, "codex_2": {"enabled": false},
        "antigravity": {"enabled": false}, "gemini": {"enabled": false},
        "qwen4": {"enabled": false}, "bonsai": {"enabled": false},
        "ollama": {"enabled": false}, "colab": {"enabled": false}
    });
    let status = dispatch_status(10., 95., 95.);
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let send = |prompt: &str, delegate_mode: Option<&str>, history: Value| {
        let mut payload = json!({
            "provider": "auto", "thread_id": id, "log_in_thread": true,
            "touched_paths": ["docs/notes.md"], "prompt": prompt, "history": history
        });
        if let Some(mode) = delegate_mode {
            payload["delegate_mode"] = json!(mode);
        }
        route_full(
            &post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), payload.to_string().as_bytes()),
            &snap, RouteServices {
                sessions: Some(&svc), web_host: Some(&web), toggles: Some(&toggles),
                auto_policy: Some(&policy), live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            }, Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
        )
    };
    let initial_history = json!([
        {"role": "user", "content": "Draft the weekly team agenda for Tuesday"},
        {"role": "assistant", "content": snap_content}
    ]);
    // 1. Verified neutral snapshot passes ML gate into delegate_turn -> 409 confirmation.
    let resp = send("Summarize the weekly agenda notes", None, initial_history.clone());
    assert_eq!(resp.status, 409, "{}", body(&resp));
    assert_eq!(code(&resp), "auto_delegate_requires_confirmation", "{}", body(&resp));
    // 2. Confirmed inline retry (delegate_mode: "off") with unchanged browser history succeeds (200)
    //    even though the 409 left the pending user prompt persisted in the thread, and persists "ok\n".
    let retry = send("Summarize the weekly agenda notes", Some("off"), initial_history);
    assert_eq!(retry.status, 200, "{}", body(&retry));
    // 3. Subsequent turn with trimmed browser reply ("ok" vs persisted "ok\n") still preserves provenance.
    let ws_resp = send("Add Tuesday action items", Some("off"), json!([
        {"role": "assistant", "content": snap_content},
        {"role": "user", "content": "Summarize the weekly agenda notes"},
        {"role": "assistant", "content": "ok"}
    ]));
    assert_eq!(ws_resp.status, 200, "{}", body(&ws_resp));
    let ml_resp = send("Next note", Some("off"), json!([
        {"role": "assistant", "content": snap_content},
        {"role": "user", "content": "Summarize the weekly agenda notes"},
        {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "Add Tuesday action items"},
        {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "Fine-tune Qwen LoRA weights in Colab"}
    ]));
    assert_eq!(ml_resp.status, 200, "{}", body(&ml_resp));
    assert_eq!(body(&ml_resp)["model"], "claude-opus-5-6");
    assert!(stub.recorded_runs().is_empty());
}

struct StaticOkReply(&'static str);
impl crate::web_host_routes::PromptExecutor for StaticOkReply {
    fn execute(&self, req: &crate::web_host_routes::ResolvedPromptRequest)
        -> Result<crate::web_host_routes::PromptExecutionOutput, crate::web_host_routes::PromptError>
    {
        Ok(crate::web_host_routes::PromptExecutionOutput {
            reply: self.0.into(), provider: req.provider.clone(),
            model: req.model.clone().unwrap_or_default(), latency_ms: Some(1),
        })
    }
}

#[test]
fn explicit_claude_rejects_truncated_browser_snapshot_with_tail_ml_marker() {
    let (_root, svc, stub) = session_harness();
    let handle = svc.thread_store();
    let id = "explicit-claude-truncated-tail-snap";
    let truncated_1400 = {
        let st = handle.lock().unwrap();
        st.create_thread(crate::threads::NewThread {
            id: Some(id.into()), title: "Notes".into(),
            provider: "auto".into(), model: "auto".into(), project_id: None,
        }, at(NOW)).unwrap();
        let padding = "neutral release note ".repeat(65); // ~1365 chars + header > 1400 UTF-16
        let assistant_text = format!("{padding}Fine-tune Qwen LoRA weights in Colab");
        st.append_message(id, crate::threads::NewMessage {
            id: None, role: "assistant".into(), content: assistant_text.clone(),
            partial: false, finish_reason: None,
        }, at(NOW)).unwrap();
        let before = st.get_thread(id).unwrap();
        let plan = before.plan_clear(&assistant_text, at(NOW)).unwrap();
        st.commit_auto_clear(plan).unwrap();
        let cleared = st.get_thread(id).unwrap();
        let (history, active) = cleared.verified_history().unwrap();
        assert!(active && history[0].is_handoff_snapshot());
        let full = history[0].content.trim();
        let prefix: String = full.chars().take(1400).collect();
        assert_eq!(prefix.encode_utf16().count(), 1400);
        assert!(!crate::dispatch_eval::ml_isolation::handoff_has_ml(&prefix, true));
        assert!(crate::dispatch_eval::ml_isolation::handoff_has_ml(full, true));
        prefix
    };
    let web = WebHostConfig::new()
        .with_prompt_threads(handle)
        .with_prompt_executor(Arc::new(StaticOkReply("ok")));
    let providers = json!({"claude": {"enabled": true}});
    let status = dispatch_status(10., 10., 10.);
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let resp = route_full(
        &post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), json!({
            "provider": "claude", "thread_id": id, "log_in_thread": true,
            "prompt": "Continue",
            "history": [{"role": "assistant", "content": truncated_1400}]
        }).to_string().as_bytes()),
        &snap, RouteServices { sessions: Some(&svc), web_host: Some(&web), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
    );
    assert_eq!(resp.status, 409, "{}", body(&resp));
    assert_eq!(code(&resp), "claude_ml_context_excluded", "{}", body(&resp));
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn ml_tainted_cleared_snapshot_drains_pre_clear_turns_for_eligible_provider() {
    struct CaptureExec(std::sync::Mutex<Vec<crate::web_host_routes::ResolvedPromptRequest>>);
    impl crate::web_host_routes::PromptExecutor for CaptureExec {
        fn execute(&self, req: &crate::web_host_routes::ResolvedPromptRequest)
            -> Result<crate::web_host_routes::PromptExecutionOutput, crate::web_host_routes::PromptError>
        {
            self.0.lock().unwrap().push(req.clone());
            Ok(crate::web_host_routes::PromptExecutionOutput {
                reply: "ok".into(), provider: req.provider.clone(),
                model: req.model.clone().unwrap_or_default(), latency_ms: Some(1),
            })
        }
    }
    let (_root, svc, _stub) = session_harness();
    let handle = svc.thread_store();
    let id = "ml-clear-drain-pre-clear";
    let snap_content = {
        let st = handle.lock().unwrap();
        st.create_thread(crate::threads::NewThread {
            id: Some(id.into()), title: "Notes".into(),
            provider: "auto".into(), model: "auto".into(), project_id: None,
        }, at(NOW)).unwrap();
        st.append_message(id, crate::threads::NewMessage {
            id: None, role: "user".into(), content: "PRE-CLEAR SECRET TURN".into(),
            partial: false, finish_reason: None,
        }, at(NOW)).unwrap();
        let plan = st.get_thread(id).unwrap().plan_clear("Fine-tune Qwen LoRA weights in Colab", at(NOW)).unwrap();
        st.commit_auto_clear(plan).unwrap();
        st.get_thread(id).unwrap().verified_history().unwrap().0[0].content.clone()
    };
    let exec = Arc::new(CaptureExec(std::sync::Mutex::new(Vec::new())));
    let web = WebHostConfig::new().with_prompt_threads(handle).with_prompt_executor(exec.clone());
    let providers = json!({"claude": {"enabled": true}, "codex": {"enabled": true}});
    let status = dispatch_status(10., 10., 10.);
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let resp = route_full(
        &post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), json!({
            "provider": "auto", "thread_id": id, "log_in_thread": true, "prompt": "Continue",
            "history": [
                {"role": "user", "content": "PRE-CLEAR SECRET TURN"},
                {"role": "assistant", "content": snap_content}
            ]
        }).to_string().as_bytes()),
        &snap, RouteServices { sessions: Some(&svc), web_host: Some(&web), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
    );
    assert_eq!(resp.status, 200, "{}", body(&resp));
    let recorded = exec.0.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_ne!(recorded[0].provider, "claude");
    assert_eq!(recorded[0].history.len(), 1);
    assert!(!recorded[0].history[0].content.contains("PRE-CLEAR SECRET TURN"));
}

#[test]
fn auto_project_selection_respects_worker_cap_for_members_and_leads() {
    let (root, svc, _stub) = session_harness();
    std::fs::write(root.join("projects.json"), concat!(
        r#"[{"id":"codex-only","providers":["codex"],"orchestrator_thread_id":"lead-capped","target":{"provider":"codex"}},"#,
        r#"{"id":"claude-legacy","providers":["claude"]}]"#,
    )).unwrap();
    let handle = svc.thread_store();
    {
        let st = handle.lock().unwrap();
        for (tid, prov, proj) in [
            ("member-capped", "agy", "codex-only"),
            ("lead-capped", "codex", "codex-only"),
            ("legacy-claude", "auto", "claude-legacy"),
        ] {
            st.create_thread(crate::threads::NewThread {
                id: Some(tid.into()), title: "Capped".into(),
                provider: prov.into(), model: "auto".into(), project_id: Some(proj.into()),
            }, at(NOW)).unwrap();
        }
    }
    let web = WebHostConfig::new()
        .with_prompt_threads(handle)
        .with_prompt_executor(Arc::new(StaticOkReply("ok")));
    let providers = json!({"codex": {"enabled": true}, "gemini": {"enabled": true}, "claude": {"enabled": true}});
    let send = |tid: &str, status: &Value| route_full(
        &post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), json!({
            "provider": "auto", "thread_id": tid, "log_in_thread": true, "prompt": "Continue"
        }).to_string().as_bytes()),
        &Snapshot { status: &status.clone().into(), providers: &providers },
        RouteServices { sessions: Some(&svc), web_host: Some(&web), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), at(NOW),
    );
    let capped = dispatch_status(10., 90., 10.);
    for tid in ["member-capped", "lead-capped"] {
        assert_eq!(send(tid, &capped).status, 503, "{tid} at 90%");
        assert_eq!(send(tid, &json!({})).status, 503, "{tid} missing meters");
        assert_eq!(send(tid, &json!({"demo": true})).status, 503, "{tid} demo meters");
    }
    assert_eq!(send("legacy-claude", &json!({"session_pct": 90, "weekly_pct": 30})).status, 503);
}
