//! Connection lifecycle and request dispatch.
use super::*;
mod admission;

impl LoopbackServer {
    pub(super) fn serve_request<'a>(
        &self,
        request: dispatch_pool::Request,
        serving: impl Into<dispatch_pool::Serving<'a>>,
        sessions: Option<&SessionService>,
        prompt_sessions: Option<Arc<SessionService>>,
        worktrees: Option<&WorktreeService>,
        verifier: Option<Arc<dyn VerifyBackend>>,
    ) {
        let serving = serving.into();
        let snap = &serving.snap;
        let dispatch_pool::Request {
            mut stream, peer, secure, raw, mut conn_slot,
        } = request;
        let root = self.rw_options.as_ref().map(|rw| rw.daemon_dir.as_path())
            .or(self.web_host.core_dir.as_deref());
        let source = peer.ip().to_string();
        let peer_ip = source.clone();
        let transport = transport::VerifiedTransport::socket(peer, self.listener.local_addr().ok(), secure);
        use fw_core::trace_context::{Hop, Span, TraceContext};
        // Any request may carry a password or a secret, so its bytes are wiped when it ends.
        let mut raw = Zeroizing::new(raw);
        let _trace = Span::start(Hop::Daemon, TraceContext::from_headers(&raw));
        #[cfg(test)]
        self.dispatch_test.request_spans.fetch_add(1, Ordering::Relaxed);
        let mut parsed = parse_head(&raw);
        if let Ok(head) = &mut parsed {
            head.secure_cookie |= secure;
            stream.response_headers = api_sunset::headers_for(head.path);
        }
        if let Ok(head) = &parsed && self.web_host.demo_mode && !demo_read(head) {
            reject_from_head(&mut stream, &error(403, "demo_read_only"));
            return;
        }
        if let Ok(head) = &parsed {
            let seconds = Utc::now().timestamp().max(0) as u64;
            stream.response_headers.extend(pairing_routes::cors_headers(root, head, &raw, &source, seconds));
        }
        if let Ok(head) = &parsed && pairing_routes::is_route(head) {
            let length = match pairing_routes::preflight(head) {
                Ok(n) => n,
                Err(response) => {
                    reject_from_head(&mut stream, &response);
                    return;
                }
            };
            let start = head.body_start;
            let until = Instant::now() + body_read_deadline(length);
            if read_request_body(&mut stream, &mut raw, start, length, until).is_ok() {
                let caller = pairing_routes::Caller {
                    root, source: &source, now: Utc::now().timestamp().max(0) as u64,
                    tls: secure, token: self.token.as_ref(), cookie_ui: self.web_host.has_web_ui(),
                };
                let resp = peer_verify::respond_pairing(self.toggles.as_ref(), &raw, peer.ip().is_loopback(), &caller);
                write_response(&mut stream, resp);
            }
            return;
        }
        if let Ok(head) = &parsed && auth::is_route(head.path) {
            let length = match auth::preflight(head) {
                Ok(n) => n,
                Err(response) => {
                    reject_from_head(&mut stream, &response);
                    return;
                }
            };
            let start = head.body_start;
            let until = Instant::now() + body_read_deadline(length);
            if read_request_body(&mut stream, &mut raw, start, length, until).is_ok() {
                let source = match peer_source::resolve(&raw, &source, self.live_services.as_ref()) {
                    Ok(source) => source,
                    Err(response) => {
                        write_response(&mut stream, response);
                        return;
                    }
                };
                let seconds = Utc::now().timestamp().max(0) as u64;
                let local = auth::Local { transport: &transport, gate: Some(&self.owner_gate) };
                let response = auth::respond(
                    &raw, root, &source, seconds, &local, self.environment, self.token.as_ref(),
                );
                write_response(&mut stream, response);
            }
            return;
        }
        let source = match parsed.as_ref() {
            Ok(head) if auth::peer_id(head).is_some() => {
                match peer_source::from_headers(&raw[..head.body_start], &source, self.live_services.as_ref()) {
                    Ok(source) => source,
                    Err(response) => {
                        reject_from_head(&mut stream, &response);
                        return;
                    }
                }
            }
            _ => source,
        };
        let seconds = Utc::now().timestamp().max(0) as u64;
        let paired = match parsed.as_ref() {
            Ok(head) => match pairing_routes::scope(self.token.as_ref(), root, head, &raw, &peer_ip, seconds) {
                Ok(paired) => paired,
                Err(response) => {
                    reject_from_head(&mut stream, &response);
                    return;
                }
            },
            Err(_) => None,
        };
        let scoped = paired.or_else(|| self.token.as_ref().and_then(|token| {
            auth::scoped(token, root, parsed.as_ref().ok()?, &raw, &source, seconds)
        }));
        let request_token = scoped.as_ref().or(self.token.as_ref());
        let (need_body, body_start, is_head) = match parsed {
            Ok(head) => match preflight_head(
                &head,
                request_token,
                self.harness.is_some(),
                self.web_host.uploads_dir.is_some(),
                self.web_host.has_web_ui(),
                self.web_host.ui_dir.is_some(),
            ) {
                Ok(res) => {
                    let remote = peer_verify::is_remote_or_forwarded(peer.ip().is_loopback(), &head, &raw);
                    if peer_verify::refuses_stream(self.toggles.as_ref(), res, &head, &raw, remote, request_token, &mut stream) { return; }
                    if let Err(response) = self.owner_caller(&head, &raw, request_token, root, &transport).admit(res) {
                        return reject_from_head(&mut stream, &response);
                    }
                    if res == Resource::HarnessPrompt
                        && (self.harness.is_none() || self.token.is_none())
                    {
                        let response = if self.harness.is_none() {
                            error(503, "harness_disabled")
                        } else {
                            error(503, "harness_requires_auth")
                        };
                        reject_from_head(&mut stream, &response);
                        return;
                    }
                    let stream_session = || {
                        let caller = scoped.as_ref()?;
                        crate::auth_store::StreamSession::for_caller(root?, caller.environment, &caller.browser)
                    };
                    if res == Resource::SyncStream {
                        return self.start_sync(stream, conn_slot, &head, &raw, snap, peer, stream_session());
                    }
                    if res == Resource::EventsStream && head.method == "GET" {
                        let last_event_id = match crate::sse::stream_cursor(head.last_event_id, head.query) {
                            Ok(cursor) => cursor,
                            Err(code) => {
                                reject_from_head(&mut stream, &error(400, code));
                                return;
                            }
                        };
                        match self.events.subscribe(last_event_id) {
                            Ok(mut subscription) => {
                                subscription.session = stream_session();
                                // The routes that list these requests need a bearer, so their
                                // references are never sent by a server without one.
                                subscription.open_requests =
                                    self.token.is_some().then(|| self.open_request_feed());
                                let config = self.sse_config;
                                let shutdown = Arc::clone(&self.shutdown);
                                dispatch_sse(stream, move |stream| {
                                    std::thread::Builder::new().name("fw-sse-client".into()).spawn(move || {
                                        let _conn_slot = conn_slot;
                                        crate::sse::serve_sse_stream(stream, subscription, config, Some(&shutdown));
                                    })
                                });
                            }
                            Err(err) => {
                                let code = match err {
                                    crate::sse::SubscribeError::TooManySubscribers => {
                                        "too_many_subscribers"
                                    }
                                    crate::sse::SubscribeError::BusClosed => "event_stream_closed",
                                };
                                reject_from_head(&mut stream, &error(503, code));
                            }
                        }
                        return;
                    }
                    if res == Resource::PromptTrace && head.method == "GET" {
                        let wants_sse = head
                            .accept
                            .as_deref()
                            .is_some_and(|a| a.to_ascii_lowercase().contains("text/event-stream"));
                        match parse_prompt_trace_query(head.query) {
                            Ok(parsed) if parsed.stream || wants_sse => {
                                if let Some(slot) =
                                    try_acquire_slot(&self.active_trace_sse, MAX_CONCURRENT_TRACE_SSE)
                                {
                                    let session = stream_session();
                                    let prompt_id = parsed.id.to_owned();
                                    let after = parsed.after;
                                    let store = Arc::clone(&self.web_host.prompt_trace_store);
                                    let shutdown = Arc::clone(&self.shutdown);
                                    let resume = head.last_event_id.map(str::to_owned);
                                    dispatch_sse(stream, move |stream| {
                                        std::thread::Builder::new().name("fw-prompt-trace-sse".into()).spawn(move || {
                                            let _conn_slot = conn_slot;
                                            let _slot = slot;
                                            store.serve_sse(stream, &prompt_id, after, resume, session, Some(&shutdown));
                                        })
                                    });
                                } else {
                                    reject_from_head(&mut stream, &error(503, "too_many_subscribers"));
                                }
                                return;
                            }
                            Ok(_) => {}
                            Err(code) => {
                                reject_from_head(&mut stream, &error(400, code));
                                return;
                            }
                        }
                    }
                    let need = if method_carries_body(head.method) {
                        head.content_length.map(|n| n as usize)
                    } else { None };
                    (need, head.body_start, head.method == "HEAD")
                }
                Err(rejection) => {
                    let mut response = preflight::browser_rejection(
                        rejection, &head, request_token, self.web_host.has_web_ui(),
                    );
                    if head.method == "HEAD" {
                        response.body.clear();
                    }
                    reject_from_head(&mut stream, &response);
                    return;
                }
            },
            Err(response) => {
                reject_from_head(&mut stream, &response);
                return;
            }
        };
        if let Some(content_len) = need_body {
            let body_until = Instant::now() + body_read_deadline(content_len);
            if read_request_body(&mut stream, &mut raw, body_start, content_len, body_until)
                .is_err()
            {
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            if raw.len().saturating_sub(body_start) != content_len {
                write_response(&mut stream, error(400, "malformed_request"));
                return;
            }
        }
        if let Ok(mut head) = parse_head(&raw)
            && let Some(res) = worktree_routes::request_resource(&head)
        {
            head.tls_group = stream.group;
            head.secure_cookie |= secure;
            let remote = peer_verify::is_remote_or_forwarded(peer.ip().is_loopback(), &head, &raw);
            let verified = match peer_verify::guard(self.toggles.as_ref(), Some(res), &head, &raw, remote, request_token) {
                Ok(verified) => verified,
                Err(mut r) => {
                    encode_api_json(&head, &mut r);
                    if is_head { r.body.clear(); }
                    return write_response(&mut stream, r);
                }
            };
            let estop_store = self.estop_store(sessions);
            if let Some(mut r) = res.estop_response(&head, estop_store, Some(&self.events), Utc::now(),
                || peer_verify::estop_signer(verified.as_ref(), request_token, self.workload_balancer.as_deref(),
                    self.toggles.as_ref(), self.live_services.as_ref())) {
                encode_api_json(&head, &mut r);
                if is_head { r.body.clear(); }
                return write_response(&mut stream, r);
            }
            match self.admit(&res, &head) {
                Ok(permit) => conn_slot.1 = permit,
                Err(response) => return write_response(&mut stream, response),
            }
            if let Some(action) = res.local_llm_action() {
                let unavailable = |code| {
                    let mut response = error(503, code);
                    if is_head {
                        response.body.clear();
                    }
                    response
                };
                let Some(slot) = try_acquire_slot(&self.active_local_llm, 1) else {
                    write_response(&mut stream, unavailable("local_llm_busy"));
                    return;
                };
                let Ok(mut reply) = stream.try_clone() else {
                    write_response(&mut stream, unavailable("local_llm_unavailable"));
                    return;
                };
                let web_host = self.web_host.clone();
                let live = self.live_services.clone();
                let token = request_token.cloned();
                if spawn_response_worker("fw-local-llm", move || {
                    let _conn_slot = conn_slot;
                    let _slot = slot;
                    let mut response = match parse_head(&raw) {
                        Ok(head) => respond_local_llm(
                            action, &head, Some(&web_host), live.as_ref(), token.as_ref(),
                        ),
                        Err(response) => response,
                    };
                    if is_head {
                        response.body.clear();
                    } else if action != crate::local_llm::Action::Status
                        && (200..300).contains(&response.status)
                        && let Some(live) = live
                    {
                        live.invalidate_live_cache();
                    }
                    write_response(&mut reply, response);
                }).is_err() {
                    write_response(&mut stream, unavailable("local_llm_unavailable"));
                }
                return;
            }
            if res == Resource::HarnessPrompt {
                self.serve_harness(stream, &head, sessions, conn_slot, request_token);
                return;
            }
            if res == Resource::WebPrompt {
                let limit = match server::web_prompt_limit(self.toggles.as_ref()) {
                    Ok(limit) => limit,
                    Err(code) => {
                        write_response(&mut stream, error(503, code));
                        return;
                    }
                };
                let Some(slot) = try_acquire_slot(&self.active_web_prompts, limit) else {
                    write_response(&mut stream, error(429, "prompt_busy"));
                    return;
                };
                let shared_slot = if let Some(sessions) = sessions {
                    let store = sessions.thread_store();
                    let Ok(guard) = store.lock() else {
                        write_response(&mut stream, error(503, "threads_unavailable"));
                        return;
                    };
                    match guard.try_lock_console_slot(limit) {
                        Ok(Some(lock)) => Some(lock),
                        Ok(None) => {
                            write_response(&mut stream, error(429, "prompt_busy"));
                            return;
                        }
                        Err(_) => {
                            write_response(&mut stream, error(503, "threads_unavailable"));
                            return;
                        }
                    }
                } else {
                    None
                };
                let status_owned = snap.status.clone();
                let providers_owned = snap.providers.clone();
                let mut web_host_owned = self.web_host.clone();
                web_host_owned.interactive_browser = prompt_routes::interactive_browser(&head, request_token);
                web_host_owned.authenticated_user = prompt_routes::user_input(&head, request_token);
                web_host_owned.core_dir = self.modular_choices.as_ref().map(|s|s.state_dir().to_owned());
                if request_token.is_some_and(|t| t.authorizes(head.authorization)) {
                    web_host_owned.harness_dir = self.custom_providers.as_ref()
                        .map(|store| store.state_dir().to_owned());
                }
                if let Some(sessions) = sessions {
                    web_host_owned = web_host_owned
                        .with_prompt_threads(sessions.thread_store())
                        .with_prompt_wake_inbox(sessions.wake_inbox());
                }
                let prompt_live = self.live_services.clone();
                let balancer = self.workload_balancer.clone().filter(|_| self.token.is_some());
                let telemetry = self.resource_telemetry.clone();
                let auto_policy_owned = self.auto_policy.clone();
                let provider_eval_owned = self.provider_eval.clone();
                let ad_hoc_owned = self.ad_hoc.clone();
                let feature_requests_owned = self.feature_requests.clone();
                let raw_owned = raw;
                let gate = self.rw_options.as_ref().map(|rw| rw.restart.gate().clone());
                if spawn_response_worker("fw-web-prompt", move || {
                    if let Some(gate) = &gate { crate::runtime::interrupt::install(gate); }
                    let _conn_slot = conn_slot;
                    let _slot = slot;
                    let _shared_slot = shared_slot;
                    // Retain admission slots after handing the socket back early.
                    let socket = Arc::new(std::sync::Mutex::new(Some(stream)));
                    let early = socket.clone();
                    web_host_owned.accept_prompt = Some(Arc::new(move |response| {
                        if let Some(mut stream) = early.lock().unwrap().take() {
                            write_response(&mut stream, response);
                        }
                    }));
                    let response = match parse_head(&raw_owned) {
                        Ok(parsed_head) => {
                            let worker_snap = Snapshot {
                                status: &status_owned,
                                providers: &providers_owned,
                            };
                            respond_with_delegation(
                                parsed_head.query,
                                parsed_head.body,
                                &worker_snap,
                                Some(&web_host_owned),
                                auto_policy_owned.as_ref(),
                                provider_eval_owned.as_ref(),
                                ad_hoc_owned.as_ref(),
                                feature_requests_owned.as_deref(),
                                Utc::now(),
                                prompt_sessions.as_deref().filter(|_| parsed_head.fw_run_id.is_none())
                                    .map(|sessions| PromptDelegation {
                                        sessions, live: prompt_live.as_ref(), balancer: balancer.as_deref(),
                                        telemetry: telemetry.as_deref(),
                                    }),
                            )
                        }
                        Err(err_resp) => err_resp,
                    };
                    if let Some(mut stream) = socket.lock().unwrap().take() {
                        write_response(&mut stream, response);
                    }
                }).is_err() {
                    // Guard drops if spawn failed.
                }
                return;
            }
            if res == Resource::WorktreePrune {
                let Some(slot) = try_acquire_slot(&self.active_prunes, 1) else {
                    write_response(&mut stream, error(503, "prune_at_capacity"));
                    return;
                };
                let svc = worktrees.cloned();
                let token = self.token.clone();
                dispatch_prune(stream, move |mut reply| {
                    spawn_response_worker("fw-prune", move || {
                        let (_conn_slot, _slot) = (conn_slot, slot);
                        let response = match parse_head(&raw) {
                            Ok(head) => respond_worktree(
                                Resource::WorktreePrune, &head, svc.as_ref(), token.as_ref(), false,
                            ),
                            Err(response) => response,
                        };
                        write_response(&mut reply, response);
                    })
                });
                return;
            }
            if res == Resource::Verify {
                if self.token.is_none() {
                    write_response(&mut stream, error(503, "endpoint_auth_required"));
                    return;
                }
                let job = verify_job(&head, sessions, worktrees).and_then(|job| {
                    let permit = self.worktree_activity.verify(&job.worktree_id)?;
                    let reservation = worktrees
                        .expect("verified worktree service")
                        .reserve_verification(&job.worktree_id)
                        .map_err(map_worktree_error)?;
                    Ok((job, permit, reservation))
                });
                match job {
                    Err(response) => write_response(&mut stream, response),
                    Ok((job, permit, reservation)) => {
                        if let Some(verifier) = verifier {
                            // A failed spawn drops the closure, releasing all permits.
                            let _ = spawn_response_worker("fw-verify", move || {
                                let _conn_slot = conn_slot;
                                let _permit = permit;
                                let _reservation = reservation;
                                let response = verify_response(job, verifier.as_ref());
                                write_response(&mut stream, response);
                            });
                        } else {
                            let _permit = permit;
                            let _reservation = reservation;
                            let service = worktrees.expect("verified worktree service");
                            let response = verify_response(job, service);
                            write_response(&mut stream, response);
                        }
                    }
                }
                return;
            }
            // The login may have ended while the body arrived.
            if let Err(response) = self.owner_caller(&head, &raw, request_token, root, &transport).admit(res) {
                return write_response(&mut stream, response);
            }
            if matches!(res, Resource::ApprovalRespond(_)) {
                return self.serve_owner_reply(stream, conn_slot, raw, request_token, root, transport);
            }
            if res == Resource::SecretsRequest {
                let Some(slot) =
                    try_acquire_slot(&self.active_secret_waits, MAX_CONCURRENT_SECRET_WAITS)
                else {
                    write_response(&mut stream, error(429, "secret_wait_busy"));
                    return;
                };
                let store_owned = Arc::clone(&self.secrets_prompt);
                let shutdown_owned = Arc::clone(&self.shutdown);
                let raw_owned = raw;
                // `conn_slot` is released here: a request that waits for a person has its own limit.
                if spawn_response_worker("fw-secret-request", move || {
                    let _slot = slot;
                    let response = match parse_head(&raw_owned) {
                        Ok(parsed_head) => respond_secrets_prompt(
                            Resource::SecretsRequest, &parsed_head, Some(&store_owned), Some(&shutdown_owned),
                            Utc::now(), &|| false, &|| false,
                        ),
                        Err(err_resp) => err_resp,
                    };
                    write_response(&mut stream, response);
                }).is_err() {
                    // Guard drops if spawn failed.
                }
                return;
            }
            if let Resource::CustomScriptRun(id) = res {
                let Some(slot) = try_acquire_slot(
                    &self.active_script_runs,
                    crate::custom_scripts::MAX_CONCURRENT_SCRIPT_RUNS,
                ) else {
                    write_response(&mut stream, error(429, "script_concurrency_limit"));
                    return;
                };
                let script_id = id.to_owned();
                let store_owned = self.custom_scripts.clone();
                let raw_owned = raw;
                if spawn_response_worker("fw-custom-script-run", move || {
                    let _conn_slot = conn_slot;
                    let _slot = slot;
                    let response = match parse_head(&raw_owned) {
                        Ok(parsed_head) => respond_script_run(
                            &parsed_head,
                            &script_id,
                            store_owned.as_ref(),
                            Utc::now(),
                        ),
                        Err(err_resp) => err_resp,
                    };
                    write_response(&mut stream, response);
                }).is_err() {
                    // Guard drops if spawn failed.
                }
                return;
            }
            if matches!(
                res,
                Resource::Devices | Resource::DeviceScreenshot(_) | Resource::DeviceAction(_)
            ) {
                let Some(slot) =
                    try_acquire_slot(&self.active_device_ops, MAX_CONCURRENT_DEVICE_OPS)
                else {
                    write_response(&mut stream, error(429, "device_busy"));
                    return;
                };
                let web_host_owned = self.web_host.clone();
                let daemon_dir_owned = self
                    .rw_options
                    .as_ref()
                    .map(|r| r.daemon_dir.clone())
                    .or_else(|| self.live_services.as_ref().and_then(|s| s.daemon_dir.clone()));
                let raw_owned = raw;
                if spawn_response_worker("fw-device-op", move || {
                    let _conn_slot = conn_slot;
                    let _slot = slot;
                    let mut response = match parse_head(&raw_owned) {
                        Ok(parsed_head) => match resource(parsed_head.path) {
                            Some(Resource::Devices) => {
                                crate::device_routes::respond_list(parsed_head.query)
                            }
                            Some(Resource::DeviceScreenshot(id)) => {
                                crate::device_routes::respond_screenshot(
                                    id,
                                    parsed_head.query,
                                    parsed_head.body,
                                    Some(&web_host_owned),
                                    daemon_dir_owned.as_deref(),
                                    Utc::now(),
                                )
                            }
                            Some(Resource::DeviceAction(id)) => {
                                crate::device_routes::respond_action(
                                    id,
                                    parsed_head.query,
                                    parsed_head.body,
                                )
                            }
                            _ => error(404, "not_found"),
                        },
                        Err(err_resp) => err_resp,
                    };
                    if is_head {
                        response.body.clear();
                    }
                    write_response(&mut stream, response);
                }).is_err() {
                    // Guards drop if spawn failed.
                }
                return;
            }
            if matches!(res, Resource::PreviewScreenshot | Resource::PreviewSnapshot | Resource::PreviewFetch) {
                let Some(slot) = try_acquire_slot(&self.active_preview_ops, MAX_CONCURRENT_PREVIEW_OPS) else {
                    write_response(&mut stream, error(429, "preview_busy"));
                    return;
                };
                let op = (res == Resource::PreviewScreenshot, res == Resource::PreviewSnapshot);
                let (preview_store, web_host_owned, raw_owned) = (self.preview_sessions.clone(), self.web_host.clone(), raw);
                let daemon_dir_owned = self.rw_options.as_ref().map(|r| r.daemon_dir.clone())
                    .or_else(|| self.live_services.as_ref().and_then(|s| s.daemon_dir.clone()));
                let _ = spawn_response_worker("fw-preview-op", move || {
                    let (_conn_slot, _slot) = (conn_slot, slot);
                    let response = match parse_head(&raw_owned) {
                        Ok(h) if op.0 => crate::preview_routes::respond_screenshot(
                            h.query, h.body, &preview_store, Some(&web_host_owned), daemon_dir_owned.as_deref(), Utc::now(),
                        ),
                        Ok(h) if op.1 => crate::preview_routes::respond_snapshot(h.query, h.body, &preview_store),
                        Ok(h) => crate::preview_routes::respond_fetch(h.query, h.body),
                        Err(err_resp) => err_resp,
                    };
                    write_response(&mut stream, response);
                });
                return;
            }
            if res == Resource::Peers && peers::backlog_claim::forwarded(&head) {
                let token = request_token.cloned();
                self.serve_backlog_claim(&mut stream, conn_slot, std::mem::take(&mut *raw), token, verified);
                return;
            }
            let peer_poll = matches!(res, Resource::Delegate(id) if id.contains(':'))
                && matches!(head.method, "GET" | "HEAD") && self.token.is_some() && sessions.is_some();
            if peer_poll || (res == Resource::Peers && head.method == "POST" && (head.query.is_none() || peers::local_transfer(&head)))
                || (res == Resource::BacklogLease && self.toggles.as_ref().is_some_and(crate::backlog::forwards)) {
                self.serve_peer_change(&mut stream, conn_slot, std::mem::take(&mut *raw), peer_poll);
                return;
            }
            if res == Resource::Onboarding(crate::http::onboarding::OnboardingRoute::Verify) {
                match onboarding_routes::prepare(
                    &head, sessions, snap, self.toggles.as_ref(), self.auto_policy.as_ref(), self.workload_balancer.as_deref(),
                    self.live_services.as_ref(), self.resource_telemetry.as_deref(), Utc::now(),
                ) {
                    Ok(ready) => self.serve_onboarding_verify(&mut stream, conn_slot, ready),
                    Err(response) => write_response(&mut stream, response),
                }
                return;
            }
            if res == Resource::Delegates && head.method == "POST" {
                let response = match sessions {
                    Some(svc) => place_delegate(
                        head.body, svc, snap, self.toggles.as_ref(), self.auto_policy.as_ref(),
                        BalanceContext {
                            balancer: self.workload_balancer.as_deref(),
                            live: self.live_services.as_ref(),
                            telemetry: self.resource_telemetry.as_deref(),
                            authenticated: self.token.is_some(),
                            caller_run_id: head.fw_run_id,
                            ..Default::default()
                        },
                        Utc::now(),
                    ),
                    None => Err(error(503, "sessions_unavailable")),
                };
                match response {
                    Ok(DelegatePlacement::Remote { endpoint, id, input, pending }) => {
                        self.serve_peer_dispatch(&mut stream, conn_slot, peer_dispatch::Job {
                            endpoint, id, input: *input, pending: *pending,
                        }, prompt_sessions, snap, head.fw_run_id.map(str::to_owned));
                    }
                    Ok(DelegatePlacement::Local(response)) | Err(response) => {
                        crate::delegate_events::publish_created(
                            &self.events,
                            self.web_host.prompt_trace_store.history(),
                            &response,
                        );
                        if (200..300).contains(&response.status)
                            && let Some(live) = self.live_services.as_ref()
                        {
                            live.invalidate_live_cache();
                        }
                        write_response(&mut stream, response);
                    }
                }
                return;
            }
            if res == Resource::LocalMedia {
                return local_media::serve(self, &mut stream, &head);
            }
            if res == Resource::Status && head.method == "GET" && verified.is_none()
                && !crate::demo::is_demo_query(head.query)
                && !crate::demo::is_demo_snapshot(snap.status)
                && let Some(encoded) = serving.encoded
            {
                let fields = self.status_fields(estop_store, head.tls_group);
                return write_wire(&mut stream, &head, encoded.response(&head, fields));
            }
            if res == Resource::Live {
                return write_wire(&mut stream, &head, self.live_response(&head, snap));
            }
            let removal = if let (Resource::Worktree(id), "DELETE") = (res, head.method) {
                match self.worktree_activity.remove(id) {
                    Ok(permit) => Some(permit),
                    Err(response) => {
                        write_response(&mut stream, response);
                        return;
                    }
                }
            } else { None };
            let mut response = if matches!(res, Resource::CodexApiSettings | Resource::ProviderPacingMode | Resource::ProviderAuth) {
                rw_options_response(res, &head, self.rw_options.as_ref(), self.toggles.as_ref())
            } else if matches!(
                res,
                Resource::WakeStatus | Resource::WakePoll | Resource::WakeDelivery
            ) {
                respond_wake(res, &head, self.wake_router.as_ref())
            } else if is_schedule_resource(res) {
                respond_schedules(res, &head, &raw[..head.body_start], Some(&self.schedules), Utc::now())
            } else if is_hook_timer_resource(res) {
                respond_hook_timers(res, &head, Some(&self.hook_timers), Utc::now())
            } else if let Some(answered) = self.respond_owner(res, &self.owner_caller(&head, &raw, request_token, root, &transport)) {
                answered
            } else if is_secrets_prompt_resource(res) {
                respond_secrets_prompt(
                    res,
                    &head,
                    Some(self.secrets_prompt.as_ref()),
                    Some(&self.shutdown),
                    Utc::now(),
                    &|| self.owner_caller(&head, &raw, request_token, root, &transport).is_owner(),
                    &|| approval_routes::stopped(estop_store),
                )
            } else {
                let host_memory = matches!(res, Resource::DispatchEvaluate | Resource::DispatchT3)
                    .then(sample_memory)
                    .flatten();
                respond_preflighted(
                    res,
                    estop_store,
                    &head,
                    self.rw_options.as_ref(),
                    snap,
                    sessions,
                    worktrees,
                    self.harness.as_ref(),
                    self.colab.as_ref(),
                    self.toggles.as_ref(),
                    self.modular_choices.as_ref(),
                    self.rag_policy.as_ref(),
                    self.auto_policy.as_ref(),
                    self.ad_hoc.as_ref(),
                    self.custom_scripts.as_ref(),
                    Some(&self.web_host),
                    self.feature_requests.as_deref(),
                    self.feature_request_dispatcher.as_deref(),
                    self.design_docs.as_ref(),
                    None,
                    self.workspace_roots.as_ref(),
                    self.live_services.as_ref(),
                    None,
                    None,
                    request_token,
                    &self.t3_quota,
                    Some(self.token_economics.as_ref()),
                    self.colab_budget_paths.as_deref(),
                    self.license.as_ref(),
                    self.coach_lessons_path.as_deref(),
                    Some(&self.schedules),
                    self.custom_providers.as_ref(),
                    self.provider_eval.as_ref(),
                    self.provider_ingest_transport.as_deref(),
                    self.provider_secret_lookup.as_deref(),
                    self.repo_updater.as_ref(),
                    self.dispatch_ledger.as_ref(),
                    Some(&self.preview_sessions),
                    self.environment,
                    Utc::now(),
                    host_memory,
                    self.resource_telemetry.as_deref(),
                    self.workload_balancer.as_deref(), verified.as_ref(),
                    Some(&self.events),
                )
            };
            drop(removal);
            if !approval_routes::is_private(res, request_token) { encode_api_json(&head, &mut response); }
            peer_verify::seal_reply(self.toggles.as_ref(), verified.as_ref(), &head, &mut response);
            if is_head {
                response.body.clear();
            } else if matches!(head.method, "POST" | "PUT" | "PATCH" | "DELETE")
                && (200..300).contains(&response.status)
                && let Some(live) = self.live_services.as_ref()
            {
                live.invalidate_live_cache();
            }
            write_response(&mut stream, response);
        }
    }
}
