//! Bind authenticated prompt services and route thread operations.

use super::*;

/// Only a signed-in browser session can originate automatic preferences.
/// Private API tokens, legacy UI cookies and worker requests carry no such provenance.
pub(super) fn user_input(head: &Head<'_>, token: Option<&BearerToken>) -> bool {
    head.fw_run_id.is_none() && head.authorization.is_none()
        && token.is_some_and(|t| matches!(t.browser, auth::Browser::Session(_))
            && t.authorizes_cookie(head.cookie))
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

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch(
        &self, input: Value, history: &[crate::native_harness::ChatMessage],
        prompt_fingerprint: Option<&str>, snap: &Snapshot<'_>, toggles: Option<&ToggleStore>,
        policy: Option<&AutoPolicyStore>, now: DateTime<Utc>,
    ) -> Result<(crate::threads::DelegateRun, Option<crate::runner::CompletionEvent>), Response> {
        // Use the same parent, policy, resource, permission and capacity gates as POST.
        let auto = input["target_node"] == "auto";
        let balance = BalanceContext {
            live: self.live, prompt_history: history, prompt_fingerprint,
            authenticated: auto && self.balancer.is_some(), balancer: self.balancer.filter(|_| auto),
            telemetry: self.telemetry, portable: auto.then_some(crate::toggles::FleetCapability::Services),
            ..Default::default()
        };
        let (response, event) = portable::place(&input, self.sessions, snap, toggles, policy, balance, now)?;
        let payload: Value = serde_json::from_slice(&response.body).map_err(|_| error(503, "delegate_receipt_unavailable"))?;
        serde_json::from_value(payload["delegate"].clone()).map(|worker| (worker, event)).map_err(|_| error(503, "delegate_receipt_unavailable"))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    snap: &Snapshot,
    web_host: Option<&WebHostConfig>,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    custom_providers: Option<&CustomProviderStore>,
    rw: Option<&RwOptions>,
    live_services: Option<&crate::live_routes::LiveServices>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc: Option<&AdHocStore>,
    feature_requests: Option<&FeatureRequestStore>,
    now: DateTime<Utc>,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
) -> Option<Response> {
    Some(match res {
        Resource::WebPrompt => {
            let mut web_with_threads = web_host.zip(sessions).map(|(config, sessions)| {
                config
                    .clone()
                    .with_prompt_threads(sessions.thread_store())
                    .with_prompt_wake_inbox(sessions.wake_inbox())
            });
            if let Some(cfg) = web_with_threads.as_mut() {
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
        Resource::TurnEvents => respond_turn_events(head.query, web_host),
        Resource::TurnSettlement => respond_turn_settlement(head.query, web_host),
        Resource::PromptSteer => {
            respond_prompt_steer(head.method, head.query, head.body, web_host, now)
        }
        Resource::ThreadOutput => respond_thread_output(head.query, web_host, sessions),
        _ => return None,
    })
}
