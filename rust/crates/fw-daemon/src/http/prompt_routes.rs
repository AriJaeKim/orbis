//! Bind authenticated prompt services and route thread operations.

use super::{preflighted_dispatch::DispatchContext, *};

/// Browser sends include the local legacy UI. A worker can never inherit a pin.
pub(super) fn interactive_browser(head: &Head<'_>, token: Option<&BearerToken>) -> bool {
    head.fw_run_id.is_none() && token.is_some_and(|t| t.authorizes_cookie(head.cookie))
}

/// Only a signed-in browser session can originate automatic preferences.
/// Private API tokens, legacy UI cookies and worker requests carry no such provenance.
pub(super) fn user_input(head: &Head<'_>, token: Option<&BearerToken>) -> bool {
    head.fw_run_id.is_none() && head.authorization.is_none()
        && token.is_some_and(|t| matches!(t.browser, auth::Browser::Session(_))
            && t.authorizes_cookie(head.cookie))
}

#[test]
fn recorded_ml_pin_requires_browser_cookie_without_worker_identity() {
    use crate::web_host_routes::tests::StubPromptExecutor;
    use sha2::{Digest, Sha256};
    let mut token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let cookie = token.legacy_browser_cookie();
    let cookie_header = format!("Cookie: {}={cookie}\r\n", token.session_cookie());
    for (provider, model) in [("codex", "gpt-6.2-sol"), ("agy", "gemini-4-carbon")] {
        let root = crate::storage::tests::TempDir::new("browser-ml");
        let store = crate::threads::ThreadStore::open(root.path()).unwrap();
        store.create_thread(crate::threads::NewThread {
            id: Some("chat".into()), title: "Test".into(), provider: provider.into(),
            model: model.into(), project_id: None,
        }, Utc::now()).unwrap();
        let svc = SessionService::without_runner(store);
        let web = WebHostConfig::new().with_prompt_executor(
            std::sync::Arc::new(StubPromptExecutor::new("ok")));
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({
            "codex":{"enabled":true}, "antigravity":{"enabled":true}
        }) };
        let body = json!({"thread_id":"chat","record_in_thread":true,"provider":provider,
            "model":model,"prompt":"Review Qwen embeddings"}).to_string();
        for (headers, browser) in [
            ("Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n".to_owned(), false),
            (format!("{cookie_header}X-FW-Run-Id: worker\r\n"), false),
            (cookie_header.clone(), true),
        ] {
            let raw = format!("POST /v1/prompt HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
            let head = parse_head(raw.as_bytes()).unwrap();
            assert_eq!(interactive_browser(&head, Some(&token)), browser);
            let services = RouteServices {
                web_host: Some(&web), sessions: Some(&svc), ..RouteServices::default()
            };
            let response = respond(DispatchContext {
                res: Resource::WebPrompt, estop_store: services.estop_store(None), head: &head,
                rw: None, snap: &snap, token: Some(&token), t3_quota: &T3QuotaConfig::default(),
                token_economics: None, colab_budget_paths: None,
                now: Utc::now(), verified_peer: None, services,
            }).unwrap();
            let value: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(response.status, if browser { 200 } else { 409 }, "{value}");
            if !browser {
                assert_eq!(value["error"]["code"], "ml_provider_excluded");
            }
        }
        token.browser = auth::Browser::Session(Sha256::digest(cookie.as_bytes()).into());
    }
}

pub(crate) struct PromptDelegation<'a> {
    pub sessions: &'a SessionService,
    pub balancer: Option<&'a crate::workload_balancer::WorkloadBalancer>,
    pub telemetry: Option<&'a crate::resource_telemetry::ResourceTelemetry>,
    pub live: Option<&'a crate::live_routes::LiveServices>,
}

impl PromptDelegation<'_> {
    pub(crate) fn at_pr_limit(
        &self,
        policy: &crate::auto_policy::AutoPolicy,
        state: &crate::toggles::ToggleState,
        now: DateTime<Utc>,
    ) -> bool {
        let policy_cap = policy.resource_guards.max_open_prs_per_repo;
        let cap = state.engine_settings.as_ref()
            .and_then(|settings| settings.limits.max_open_prs)
            .map_or(policy_cap, |limit| policy_cap.min(limit.get()));
        self.live.and_then(|live| delegate_guards::open_count(live, now))
            .is_some_and(|count| count >= cap)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "scheduled output and durable turns pass each launch input separately"
    )]
    pub(crate) fn launch(
        &self, input: Value, history: &[crate::native_harness::ChatMessage],
        prompt_restore: Option<&(String, u64)>,
        prompt_fingerprint: Option<&str>, snap: &Snapshot<'_>, toggles: Option<&ToggleStore>,
        policy: Option<&AutoPolicyStore>, review: Option<crate::auto_policy::RecordReview<'_>>,
        now: DateTime<Utc>,
    ) -> Result<(crate::threads::DelegateRun, Option<crate::runner::CompletionEvent>), Response> {
        // Use the same parent, policy, resource, permission and capacity gates as POST.
        let auto = input["target_node"] == "auto";
        let balance = BalanceContext {
            live: self.live, prompt_fingerprint, review,
            recorded: RecordedPrompt { history, restore: prompt_restore },
            authenticated: auto && self.balancer.is_some(), balancer: self.balancer.filter(|_| auto),
            telemetry: self.telemetry, portable: auto.then_some(crate::toggles::FleetCapability::Services),
            ..Default::default()
        };
        let (response, event) = portable::place(&input, self.sessions, snap, toggles, policy, balance, now)?;
        let mut payload: Value = serde_json::from_slice(&response.body).map_err(|_| error(503, "delegate_receipt_unavailable"))?;
        // The computer label belongs to the reply, not to the saved run.
        if let Some(run) = payload["delegate"].as_object_mut() { run.remove("host_name"); }
        serde_json::from_value(payload["delegate"].take()).map(|worker| (worker, event)).map_err(|_| error(503, "delegate_receipt_unavailable"))
    }
}

pub(super) fn respond(ctx: DispatchContext<'_>) -> Option<Response> {
    let DispatchContext { res, head, rw, snap, token, now, services, .. } = ctx;
    let RouteServices {
        resource_telemetry: telemetry, workload_balancer: balancer, sessions, auto_policy, ad_hoc,
        web_host, feature_requests, live_services, custom_providers, provider_eval, ..
    } = services;
    Some(match res {
        Resource::WebPrompt => {
            let mut web_with_threads = web_host.zip(sessions).map(|(config, sessions)| {
                config
                    .clone()
                    .with_prompt_threads(sessions.thread_store())
                    .with_prompt_wake_inbox(sessions.wake_inbox())
            });
            if let Some(cfg) = web_with_threads.as_mut() {
                cfg.interactive_browser = interactive_browser(head, token);
                cfg.authenticated_user = user_input(head, token);
            }
            if token.is_some_and(|t| t.authorizes(head.authorization))
                && let (Some(config), Some(store)) = (web_host, custom_providers)
            {
                web_with_threads
                    .get_or_insert_with(|| config.clone())
                    .harness_dir = Some(store.state_dir().to_owned());
            }
            if let Some(config) = web_host {
                web_with_threads
                    .get_or_insert_with(|| config.clone())
                    .core_dir = rw
                    .map(|r| r.daemon_dir.clone())
                    .or_else(|| live_services.and_then(|s| s.daemon_dir.clone()))
                    .or_else(|| config.core_dir.clone());
            }
            respond_with_delegation(
                head.query,
                head.body,
                snap,
                web_with_threads.as_ref().or(web_host),
                auto_policy,
                provider_eval,
                ad_hoc,
                feature_requests,
                now,
                sessions.filter(|_| head.fw_run_id.is_none()).map(|sessions| PromptDelegation {
                    sessions, live: live_services, balancer: balancer.filter(|_| token.is_some()), telemetry,
                }),
            )
        }
        Resource::ThreadInterrupt(id) => {
            if validate_id(id).is_err() {
                return Some(error(400, "invalid_id"));
            }
            if head.query.is_some_and(|q| !q.is_empty()) {
                return Some(error(400, "unknown_query_parameter"));
            }
            // Empty bodies and {} keep the original thread-scoped API for
            // clients that explicitly stop whatever is active in this thread.
            let expected = if head.body.is_empty() {
                None
            } else {
                match parse_json_body_with_limit::<Value>(head.body, MAX_SCHEDULE_RUN_BODY_BYTES) {
                    Ok(Value::Object(fields)) if fields.is_empty() => None,
                    Ok(Value::Object(fields)) if fields.len() == 1 => {
                        let Some(prompt) = fields.get("expected_prompt_id").and_then(Value::as_str)
                            .filter(|id| crate::web_host_routes::is_valid_thread_output_id(id))
                        else {
                            return Some(error(400, "invalid_request"));
                        };
                        Some(prompt.to_owned())
                    }
                    Ok(_) => return Some(error(400, "invalid_request")),
                    Err(response) => return Some(response),
                }
            };
            match web_host {
                Some(config) => config.interrupt_thread_prompt(id, expected.as_deref()),
                None => error(503, "prompt_executor_unavailable"),
            }
        }
        Resource::PromptHistory => respond_prompt_history(head.query, web_host),
        Resource::PromptTrace => respond_prompt_trace(head.query, web_host),
        Resource::PromptBudget => respond_prompt_budget(head.query, web_host, sessions),
        Resource::TurnEvents => respond_turn_events(head.query, web_host),
        Resource::TurnSettlement => respond_turn_settlement(head.query, web_host),
        Resource::PromptSteer => {
            respond_prompt_steer(head.method, head.query, head.body, web_host, now)
        }
        Resource::ThreadOutput => respond_thread_output(head.query, web_host, sessions),
        _ => return None,
    })
}

#[derive(Clone, Copy, Default)]
pub(super) struct RecordedPrompt<'a> {
    pub(super) history: &'a [crate::native_harness::ChatMessage],
    pub(super) restore: Option<&'a (String, u64)>,
}

/// Called only by the local worker transport that includes recorded history.
/// Remote, replay and isolated text packets never reach this point.
pub(super) fn prepare_worker_restore<'a>(
    svc: &SessionService, recorded: RecordedPrompt<'a>, input: &mut CreateDelegateBody,
    isolation: Option<&crate::runner::WorktreeIsolation>, provider: &str, model: &str, task: &str,
) -> Result<(Option<&'a str>, usize), Response> {
    let limit = crate::context_packet::Audience::Delegate.bytes();
    if recorded.restore.is_none() && !recorded.history.iter().any(|m| m.protected()) {
        return Ok((None, limit));
    }
    let handle = svc.thread_store();
    let store = handle.lock().map_err(|_| error(503, "threads_unavailable"))?;
    let catalog = store.registry.list().map_err(|_| error(503, "registry_unavailable"))?;
    let window = match recorded.restore {
        Some((_, window)) => *window,
        None => store.thread_context_policy(&input.parent_thread_id)
            .map_err(|_| error(503, "context_policy_unavailable"))?
            .effective_window_tokens(crate::handoff_budget::DEFAULT_CONTEXT_WINDOW)
            .unwrap_or(crate::handoff_budget::DEFAULT_CONTEXT_WINDOW),
    };
    let capacity = catalog.iter()
        .find(|m| m.provider_id == crate::model_registry::catalog_provider(provider) && m.model_id == model)
        .and_then(|m| m.capabilities.context_window_tokens)
        .map_or(window, |maximum| maximum.min(window));
    drop(store);
    let limit = limit.min(crate::handoff_budget::restore_budget(capacity, task, 0, 0));
    if input.prompt.len() > task.len() + limit {
        let required: Vec<_> = recorded.history.iter().filter(|m| m.protected()).cloned().collect();
        input.prompt = task.to_owned();
        svc.packet_with_history(
            &input.parent_thread_id, isolation, input.worktree.as_deref(),
            &mut input.prompt, None, &required, limit,
        ).map_err(map_service_error)?;
    }
    Ok((recorded.restore.map(|(sha, _)| sha.as_str()), limit))
}

pub(crate) fn confirm_restore(
    handle: &std::sync::Mutex<crate::threads::ThreadStore>, parent: &str, sha: &str, now: DateTime<Utc>,
) {
    // Admission succeeded. A stale digest or failed write must leave the
    // bookmark pending, never turn a successful launch into a retry.
    let committed = handle.lock().is_ok_and(|store| {
        crate::threads::ThreadKey::parse(parent).is_ok_and(|key| {
            store.restore_bookmark(&key, Some(sha), now).is_ok()
        })
    });
    if !committed {
        eprintln!("restore receipt unavailable");
    }
}

fn respond_prompt_budget(
    query: Option<&str>,
    web_host: Option<&WebHostConfig>,
    sessions: Option<&SessionService>,
) -> Response {
    let thread_id = match query.filter(|q| !q.is_empty()) {
        None => None,
        Some(query) => match query.split_once('=') {
            Some(("thread_id", id)) if !id.contains('&') && validate_id(id).is_ok() => Some(id),
            Some(("thread_id", _)) => return error(400, "invalid_query_parameter"),
            _ => return error(400, "unknown_query_parameter"),
        },
    };
    let thread = match thread_id {
        None => None,
        Some(id) => {
            let Some(sessions) = sessions else { return error(503, "threads_unavailable") };
            let store = sessions.thread_store();
            let found = store.lock().unwrap_or_else(|e| e.into_inner()).get_thread(id);
            match found {
                Ok(thread) => Some(thread),
                Err(crate::threads::StoreError::NotFound(_)) => return error(404, "not_found"),
                Err(_) => return error(503, "threads_unavailable"),
            }
        }
    };
    let store = web_host.and_then(|config| config.frozen_context.as_ref());
    json_response(200, &crate::prompt_budget_report::budget(store, thread.as_ref()))
}
