//! Answers on the request thread: cached status, live state and the shared route table.
use super::*;

/// One parsed request and the facts already checked about its sender.
pub(super) struct Call<'c> {
    pub(super) head: &'c Head<'c>,
    pub(super) res: Resource<'c>,
    pub(super) raw: &'c [u8],
    pub(super) verified: Option<&'c crate::peer_identity::VerifiedPeerRequest>,
    pub(super) estop_store: resource::EstopStore<'c>,
}

impl LoopbackServer {
    pub(super) fn respond(&self, stream: &mut crate::tls::HttpStream, turn: &Turn<'_>, call: &Call<'_>) {
        let &Call { head, res, verified, estop_store, .. } = call;
        if res == Resource::LocalMedia {
            return local_media::serve(self, stream, head);
        }
        if res == Resource::Status && head.method == "GET" && verified.is_none()
            && !crate::demo::is_demo_query(head.query)
            && !crate::demo::is_demo_snapshot(turn.snap.status)
            && let Some(encoded) = turn.encoded
        {
            let fields = self.status_fields(estop_store, head.tls_group);
            return write_wire(stream, head, encoded.response(head, fields));
        }
        if res == Resource::Live {
            return write_wire(stream, head, self.live_response(head, turn.snap));
        }
        let removal = if let (Resource::Worktree(id), "DELETE") = (res, head.method) {
            match self.worktree_activity.remove(id) {
                Ok(permit) => Some(permit),
                Err(response) => {
                    write_response(stream, response);
                    return;
                }
            }
        } else { None };
        let mut response = self.route(turn, call);
        drop(removal);
        if !approval_routes::is_private(res, turn.token) { encode_api_json(head, &mut response); }
        peer_verify::seal_reply(self.toggles.as_ref(), verified, head, &mut response);
        if turn.is_head {
            response.body.clear();
        } else if matches!(head.method, "POST" | "PUT" | "PATCH" | "DELETE")
            && (200..300).contains(&response.status)
            && let Some(live) = self.live_services.as_ref()
        {
            live.invalidate_live_cache();
        }
        write_response(stream, response);
    }

    /// Asks each route family in turn, then the shared table.
    fn route(&self, turn: &Turn<'_>, call: &Call<'_>) -> Response {
        let &Call { head, res, raw, estop_store, .. } = call;
        let owner = || self.owner_caller(head, raw, turn.token, turn.root, &turn.transport);
        if matches!(res, Resource::CodexApiSettings | Resource::ProviderPacingMode | Resource::ProviderAuth) {
            rw_options_response(res, head, self.rw_options.as_ref(), self.toggles.as_ref())
        } else if matches!(
            res,
            Resource::WakeStatus | Resource::WakePoll | Resource::WakeDelivery
        ) {
            respond_wake(res, head, self.wake_router.as_ref())
        } else if is_schedule_resource(res) {
            respond_schedules(res, head, &raw[..head.body_start], Some(&self.schedules), Utc::now())
        } else if is_hook_timer_resource(res) {
            respond_hook_timers(res, head, Some(&self.hook_timers), Utc::now())
        } else if let Some(answered) = self.respond_owner(res, &owner()) {
            answered
        } else if is_secrets_prompt_resource(res) {
            respond_secrets_prompt(
                res,
                head,
                Some(self.secrets_prompt.as_ref()),
                Some(&self.shutdown),
                Utc::now(),
                &|| owner().is_owner(),
                &|| approval_routes::stopped(estop_store),
            )
        } else {
            self.respond_table(turn, call)
        }
    }

    fn respond_table(&self, turn: &Turn<'_>, call: &Call<'_>) -> Response {
        let &Call { head, res, verified, estop_store, .. } = call;
        let host_memory = matches!(res, Resource::DispatchEvaluate | Resource::DispatchT3)
            .then(sample_memory)
            .flatten();
        respond_preflighted(
            res,
            estop_store,
            head,
            self.rw_options.as_ref(),
            turn.snap,
            turn.sessions,
            turn.worktrees,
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
            turn.token,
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
            self.workload_balancer.as_deref(), verified,
            Some(&self.events),
        )
    }
}
