//! Chooses who answers a request once its body has arrived.
use super::respond::Call;
use super::workers::serve_verify;
use super::*;

impl LoopbackServer {
    pub(super) fn dispatch(&self, mut conn: Conn, secure: bool, turn: Turn<'_>) {
        let (snap, sessions, worktrees) = (turn.snap, turn.sessions, turn.worktrees);
        let (request_token, root, is_head) = (turn.token, turn.root, turn.is_head);
        let transport = turn.transport;
        let Ok(mut head) = parse_head(&conn.raw) else { return };
        let Some(res) = worktree_routes::request_resource(&head) else { return };
        head.tls_group = conn.stream.group;
        head.secure_cookie |= secure;
        let remote = peer_verify::is_remote_or_forwarded(turn.is_loopback, &head, &conn.raw);
        let verified = match peer_verify::guard(self.toggles.as_ref(), Some(res), &head, &conn.raw, remote, request_token) {
            Ok(verified) => verified,
            Err(mut r) => {
                encode_api_json(&head, &mut r);
                if is_head { r.body.clear(); }
                return write_response(&mut conn.stream, r);
            }
        };
        let estop_store = self.estop_store(sessions);
        if let Some(mut r) = res.estop_response(&head, estop_store, Some(&self.events), Utc::now(),
            || peer_verify::estop_signer(verified.as_ref(), request_token, self.workload_balancer.as_deref(),
                self.toggles.as_ref(), self.live_services.as_ref())) {
            encode_api_json(&head, &mut r);
            if is_head { r.body.clear(); }
            return write_response(&mut conn.stream, r);
        }
        match self.admit(&res, &head) {
            Ok(permit) => conn.slot.1 = permit,
            Err(response) => return write_response(&mut conn.stream, response),
        }
        if let Some(action) = res.local_llm_action() {
            return self.serve_local_llm(conn, action, request_token, is_head);
        }
        if res == Resource::HarnessPrompt {
            return self.serve_harness(conn.stream, &head, sessions, conn.slot, request_token);
        }
        if res == Resource::WebPrompt {
            let Some(slots) = self.prompt_slots(&mut conn.stream, sessions) else { return };
            let host = self.prompt_host(&head, request_token, sessions);
            return self.serve_web_prompt(conn, slots, host, snap, turn.prompt_sessions);
        }
        if res == Resource::WorktreePrune {
            return self.serve_prune(conn, worktrees);
        }
        if res == Resource::Verify {
            return match self.reserve_verify(&head, sessions, worktrees) {
                Ok(reserved) => serve_verify(conn, reserved, turn.verifier, worktrees),
                Err(response) => write_response(&mut conn.stream, response),
            };
        }
        // The login may have ended while the body arrived.
        if let Err(response) = self.owner_caller(&head, &conn.raw, request_token, root, &transport).admit(res) {
            return write_response(&mut conn.stream, response);
        }
        if matches!(res, Resource::ApprovalRespond(_)) {
            return self.serve_owner_reply(conn.stream, conn.slot, conn.raw, request_token, root, transport);
        }
        if res == Resource::SecretsRequest {
            return self.serve_secret_request(conn);
        }
        if let Resource::CustomScriptRun(id) = res {
            let script_id = id.to_owned();
            return self.serve_script_run(conn, script_id);
        }
        if matches!(
            res,
            Resource::Devices | Resource::DeviceScreenshot(_) | Resource::DeviceAction(_)
        ) {
            return self.serve_device_op(conn, is_head);
        }
        if matches!(res, Resource::PreviewScreenshot | Resource::PreviewSnapshot | Resource::PreviewFetch) {
            let op = (res == Resource::PreviewScreenshot, res == Resource::PreviewSnapshot);
            return self.serve_preview_op(conn, op);
        }
        if res == Resource::Peers && peers::backlog_claim::forwarded(&head) {
            let token = request_token.cloned();
            self.serve_backlog_claim(&mut conn.stream, conn.slot, std::mem::take(&mut *conn.raw), token, verified);
            return;
        }
        let peer_poll = matches!(res, Resource::Delegate(id) if id.contains(':'))
            && matches!(head.method, "GET" | "HEAD") && self.token.is_some() && sessions.is_some();
        if peer_poll || (res == Resource::Peers && head.method == "POST" && (head.query.is_none() || peers::local_transfer(&head)))
            || (res == Resource::BacklogLease && self.toggles.as_ref().is_some_and(crate::backlog::forwards)) {
            self.serve_peer_change(&mut conn.stream, conn.slot, std::mem::take(&mut *conn.raw), peer_poll);
            return;
        }
        if res == Resource::Onboarding(crate::http::onboarding::OnboardingRoute::Verify) {
            match onboarding_routes::prepare(
                &head, sessions, snap, self.toggles.as_ref(), self.auto_policy.as_ref(), self.workload_balancer.as_deref(),
                self.live_services.as_ref(), self.resource_telemetry.as_deref(), Utc::now(),
            ) {
                Ok(ready) => self.serve_onboarding_verify(&mut conn.stream, conn.slot, ready),
                Err(response) => write_response(&mut conn.stream, response),
            }
            return;
        }
        if res == Resource::Delegates && head.method == "POST" {
            return match self.place(&head, sessions, snap) {
                Ok(DelegatePlacement::Remote { endpoint, id, input, pending }) => {
                    self.serve_peer_dispatch(&mut conn.stream, conn.slot, peer_dispatch::Job {
                        endpoint, id, input: *input, pending: *pending,
                    }, turn.prompt_sessions, snap, head.fw_run_id.map(str::to_owned));
                }
                Ok(DelegatePlacement::Local(response)) | Err(response) => {
                    self.answer_delegate(&mut conn.stream, response);
                }
            };
        }
        self.respond(&mut conn.stream, &turn, &Call {
            head: &head, res, raw: &conn.raw, verified: verified.as_ref(), estop_store,
        });
    }

    fn place(
        &self, head: &Head<'_>, sessions: Option<&SessionService>, snap: &Snapshot<'_>,
    ) -> Result<DelegatePlacement, Response> {
        match sessions {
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
        }
    }

    fn answer_delegate(&self, stream: &mut crate::tls::HttpStream, response: Response) {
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
        write_response(stream, response);
    }
}
