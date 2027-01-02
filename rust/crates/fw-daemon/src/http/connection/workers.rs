//! Requests answered by a worker thread that owns the connection.
use super::*;

/// The admission slots one web prompt holds until its worker ends.
pub(super) type PromptSlots = (ActiveSlotGuard, Option<crate::storage::FileLock>);

fn take_stream(slot: &std::sync::Mutex<Option<crate::tls::HttpStream>>) -> Option<crate::tls::HttpStream> {
    crate::concurrency::lock_unpoisoned(slot).take()
}

/// A verification job with the permit and reservation that keep its worktree in place.
pub(super) type ReservedVerify = (
    VerifyJob,
    crate::worktree_activity::Permit,
    crate::workspace_lease::WorkspaceReservationGuard<'static>,
);

impl LoopbackServer {
    pub(super) fn serve_local_llm(
        &self, conn: Conn, action: crate::local_llm::Action, request_token: Option<&BearerToken>, is_head: bool,
    ) {
        let Conn { mut stream, slot: conn_slot, raw, _trace } = conn;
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
    }

    /// Takes the slots a web prompt needs, or answers why it cannot start.
    pub(super) fn prompt_slots(
        &self, stream: &mut crate::tls::HttpStream, sessions: Option<&SessionService>,
    ) -> Option<PromptSlots> {
        let limit = match server::web_prompt_limit(self.toggles.as_ref()) {
            Ok(limit) => limit,
            Err(code) => {
                write_response(stream, error(503, code));
                return None;
            }
        };
        let Some(slot) = try_acquire_slot(&self.active_web_prompts, limit) else {
            write_response(stream, error(429, "prompt_busy"));
            return None;
        };
        let shared_slot = if let Some(sessions) = sessions {
            let store = sessions.thread_store();
            let Ok(guard) = store.lock() else {
                write_response(stream, error(503, "threads_unavailable"));
                return None;
            };
            match guard.try_lock_console_slot(limit) {
                Ok(Some(lock)) => Some(lock),
                Ok(None) => {
                    write_response(stream, error(429, "prompt_busy"));
                    return None;
                }
                Err(_) => {
                    write_response(stream, error(503, "threads_unavailable"));
                    return None;
                }
            }
        } else {
            None
        };
        Some((slot, shared_slot))
    }

    /// The web host a prompt worker uses, limited to what this caller may do.
    pub(super) fn prompt_host(
        &self, head: &Head<'_>, request_token: Option<&BearerToken>, sessions: Option<&SessionService>,
    ) -> WebHostConfig {
        let mut web_host_owned = self.web_host.clone();
        web_host_owned.interactive_browser = prompt_routes::interactive_browser(head, request_token);
        web_host_owned.authenticated_user = prompt_routes::user_input(head, request_token);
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
        web_host_owned
    }

    pub(super) fn serve_web_prompt(
        &self, conn: Conn, slots: PromptSlots, mut web_host_owned: WebHostConfig, snap: &Snapshot<'_>,
        prompt_sessions: Option<Arc<SessionService>>,
    ) {
        let Conn { stream, slot: conn_slot, raw, _trace } = conn;
        let (slot, shared_slot) = slots;
        let status_owned = Arc::clone(snap.status);
        let providers_owned = snap.providers.clone();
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
                if let Some(mut stream) = take_stream(&early) {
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
            if let Some(mut stream) = take_stream(&socket) {
                write_response(&mut stream, response);
            }
        }).is_err() {
            // Guard drops if spawn failed.
        }
    }

    pub(super) fn serve_prune(&self, conn: Conn, worktrees: Option<&WorktreeService>) {
        let Conn { mut stream, slot: conn_slot, raw, _trace } = conn;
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
    }

    pub(super) fn reserve_verify(
        &self, head: &Head<'_>, sessions: Option<&SessionService>, worktrees: Option<&WorktreeService>,
    ) -> Result<ReservedVerify, Response> {
        if self.token.is_none() {
            return Err(error(503, "endpoint_auth_required"));
        }
        let job = verify_job(head, sessions, worktrees)?;
        let permit = self.worktree_activity.verify(&job.worktree_id)?;
        let reservation = worktrees
            .expect("verified worktree service")
            .reserve_verification(&job.worktree_id)
            .map_err(map_worktree_error)?;
        Ok((job, permit, reservation))
    }

    pub(super) fn serve_secret_request(&self, conn: Conn) {
        // `_conn_slot` is released here: a request that waits for a person has its own limit.
        let Conn { mut stream, slot: _conn_slot, raw, _trace } = conn;
        let Some(slot) =
            try_acquire_slot(&self.active_secret_waits, MAX_CONCURRENT_SECRET_WAITS)
        else {
            write_response(&mut stream, error(429, "secret_wait_busy"));
            return;
        };
        let store_owned = Arc::clone(&self.secrets_prompt);
        let shutdown_owned = Arc::clone(&self.shutdown);
        let raw_owned = raw;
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
    }

    pub(super) fn serve_script_run(&self, conn: Conn, script_id: String) {
        let Conn { mut stream, slot: conn_slot, raw, _trace } = conn;
        let Some(slot) = try_acquire_slot(
            &self.active_script_runs,
            crate::custom_scripts::MAX_CONCURRENT_SCRIPT_RUNS,
        ) else {
            write_response(&mut stream, error(429, "script_concurrency_limit"));
            return;
        };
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
    }

    pub(super) fn serve_device_op(&self, conn: Conn, is_head: bool) {
        let Conn { mut stream, slot: conn_slot, raw, _trace } = conn;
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
    }

    /// `op` is `(screenshot, snapshot)`; neither means fetch.
    pub(super) fn serve_preview_op(&self, conn: Conn, op: (bool, bool)) {
        let Conn { mut stream, slot: conn_slot, raw, _trace } = conn;
        let Some(slot) = try_acquire_slot(&self.active_preview_ops, MAX_CONCURRENT_PREVIEW_OPS) else {
            write_response(&mut stream, error(429, "preview_busy"));
            return;
        };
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
    }
}

pub(super) fn serve_verify(
    conn: Conn, reserved: ReservedVerify, verifier: Option<Arc<dyn VerifyBackend>>,
    worktrees: Option<&WorktreeService>,
) {
    let Conn { mut stream, slot: conn_slot, raw: _raw, _trace } = conn;
    let (job, permit, reservation) = reserved;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn take_stream_recovers_from_poisoned_socket_mutex() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let accepted = listener.accept().unwrap().0;
        let slot = std::sync::Mutex::new(Some(crate::tls::HttpStream::from(accepted)));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = crate::concurrency::lock_unpoisoned(&slot);
            panic!("poison early prompt socket");
        }));
        assert!(slot.is_poisoned());
        let mut stream = take_stream(&slot).expect("stream recovered after poison");
        assert!(take_stream(&slot).is_none());
        write_response(&mut stream, json_response(200, &json!({"ok": true})));
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
    }
}
