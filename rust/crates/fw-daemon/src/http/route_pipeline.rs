//! Run preflight, dispatch the request and finalize the response.

use super::*;

pub(super) fn route_full(
    raw: &[u8],
    snap: &Snapshot,
    services: RouteServices<'_>,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    let head = match parse_head(raw) {
        Ok(h) => h,
        Err(r) => return r,
    };
    if crate::demo::is_demo_snapshot(snap.status) && !demo_read(&head) {
        return error(403, "demo_read_only");
    }
    let root = services.rag_policy.map(RagPolicyStore::state_dir)
        .or_else(|| services.web_host?.core_dir.as_deref());
    let seconds = now.timestamp().max(0) as u64;
    let environment = services.environment;
    let source = match peer_source::request(&head, raw, "loopback", services.live_services) {
        Ok(source) => source,
        Err(response) => return response,
    };
    if auth::is_route(head.path) {
        return auth::respond(
            raw,
            root,
            if head.path == AUTH_INIT { "unverified" } else { &source },
            seconds,
            &auth::Local { transport: &transport::VerifiedTransport::unverified(), gate: None },
            environment,
            token,
        );
    }
    if pairing_routes::is_route(&head) {
        let cookie_ui = services.web_host.is_some_and(WebHostConfig::has_web_ui);
        let caller = pairing_routes::Caller { root, source: &source, now: seconds, tls: false, token, cookie_ui };
        return peer_verify::respond_pairing(services.toggles, raw, source == "loopback", &caller);
    }
    let env_token = token.filter(|t| t.environment != environment).map(|t| BearerToken {
        environment,
        ..t.clone()
    });
    let token = env_token.as_ref().or(token);
    // Built from the environment-corrected token, so a paired scope carries the same environment.
    let paired = match pairing_routes::scope(token, root, &head, raw, &source, seconds) {
        Ok(paired) => paired,
        Err(response) => return response,
    };
    let scoped = paired.or_else(|| token.and_then(|t| auth::scoped(t, root, &head, raw, &source, seconds)));
    let token = scoped.as_ref().or(token);
    let web_host_uploads = services
        .web_host
        .and_then(|cfg| cfg.uploads_dir.as_ref())
        .is_some();
    let web_host_cookie_auth = services.web_host.is_some_and(WebHostConfig::has_web_ui);
    let web_host_spa_fallback = services
        .web_host
        .and_then(|cfg| cfg.ui_dir.as_ref())
        .is_some();
    let remote_or_forwarded = peer_verify::is_remote_or_forwarded(source == "loopback", &head, raw);
    let mut verified = None;
    #[cfg(test)]
    let (owner_side, ungated) = (services.owner, services.ungated_secrets && resource(head.path).is_some_and(is_secrets_prompt_resource));
    #[cfg(not(test))]
    let (owner_side, ungated) = (None::<(&transport::VerifiedTransport, &crate::t3_pending::T3Pending)>, false);
    let unverified = transport::VerifiedTransport::unverified();
    let caller = approval_routes::Caller {
        head: &head, head_bytes: &raw[..head.body_start], token, auth_root: root, environment,
        transport: owner_side.map_or(&unverified, |(transport, _)| transport),
        cookie_ui: web_host_cookie_auth, now_s: &|| seconds,
    };
    let owner_services = approval_routes::Services {
        state_dir: panels::state_dir(None, services.live_services, services.modular_choices, services.rag_policy),
        live: services.live_services, pending: owner_side.map(|(_, pending)| pending), halted: &|| false,
    };
    let mut response = match preflight_head(
        &head,
        token,
        services.harness.is_some(),
        web_host_uploads,
        web_host_cookie_auth,
        web_host_spa_fallback,
    ) {
        Ok(res) => {
            let estop_store = services.estop_store(None);
            if method_carries_body(head.method)
                && let Some(n) = head.content_length
                && head.body.len() as u64 != n
            {
                error(400, "malformed_request")
            } else if let (false, Err(refused)) = (ungated, caller.admit(res)) {
                refused
            } else if let Err(response) =
                peer_verify::guard(services.toggles, Some(res), &head, raw, remote_or_forwarded, token)
                    .map(|peer| verified = peer)
            {
                response
            } else if let (false, Some(response)) = (ungated, res.estop_response(
                &head,
                estop_store,
                None,
                now,
                || peer_verify::estop_signer(verified.as_ref(), token, services.workload_balancer,
                    services.toggles, services.live_services),
            )) {
                response
            } else if matches!(
                res,
                Resource::WakeStatus | Resource::WakePoll | Resource::WakeDelivery
            ) {
                respond_wake(res, &head, services.wake_router)
            } else if is_schedule_resource(res) {
                respond_schedules(res, &head, &raw[..head.body_start], services.schedules, now)
            } else if is_hook_timer_resource(res) {
                respond_hook_timers(res, &head, services.hook_timers, now)
            } else if is_secrets_prompt_resource(res) {
                respond_secrets_prompt(
                    res, &head, services.secrets_prompt, None, now,
                    &|| ungated || caller.is_owner(), &|| !ungated && approval_routes::stopped(estop_store),
                )
            } else if let Some(answered) = approval_routes::dispatch(res, &caller, &owner_services) {
                answered
            } else {
                respond_preflighted(
                    res,
                    estop_store,
                    &head,
                    None,
                    snap,
                    services.sessions,
                    services.worktrees,
                    services.harness,
                    services.colab,
                    services.toggles,
                    services.modular_choices,
                    services.rag_policy,
                    services.auto_policy,
                    services.ad_hoc,
                    services.custom_scripts,
                    services.web_host,
                    services.feature_requests,
                    services.feature_request_dispatcher,
                    services.design_docs,
                    services.clarify_backend,
                    services.workspace_roots,
                    services.live_services,
                    services.tailscale_probe,
                    services.standalone_cutover_paths,
                    token,
                    t3_quota,
                    None,
                    None,
                    None,
                    services.coach_lessons_path,
                    services.schedules,
                    services.custom_providers,
                    services.provider_eval,
                    services.provider_ingest_transport.map(|t| t.as_ref()),
                    services.provider_secret_lookup.map(|s| s.as_ref()),
                    services.repo_updater,
                    services.dispatch_ledger,
                    services.preview_sessions,
                    services.environment,
                    now,
                    services.host_memory,
                    services.resource_telemetry,
                    services.workload_balancer,
                    verified.as_ref(),
                    services.event_bus,
                )
            }
        }
        Err(r) => preflight::browser_rejection(r, &head, token, web_host_cookie_auth),
    };
    if !resource(head.path).is_some_and(|res| approval_routes::is_private(res, token)) {
        encode_api_json(&head, &mut response);
    }
    peer_verify::seal_reply(services.toggles, verified.as_ref(), &head, &mut response);
    api_sunset::annotate(&mut response, head.path);
    // HEAD never carries a body, errors included; Content-Length still describes GET.
    if head.method == "HEAD" {
        response.body.clear();
    } else if matches!(head.method, "POST" | "PUT" | "PATCH" | "DELETE")
        && (200..300).contains(&response.status)
        && let Some(live) = services.live_services
    {
        live.invalidate_live_cache();
    }
    response
}
