"""Evidence for local and remote work admission in the feature catalog."""


def notes(wiring_status):
    estop_status = wiring_status((
        ("web/index.html", "assets/estop_banner.js"),
        ("web/assets/bundles/dashboard/01-copy-feedback-duration-ms.js", r"const panelRoute = /^\/v1\/(?:capabilities|estop|hooks\/write-scan|status)$/"),
        ("rust/crates/fw-mcp/src/tools/team_gate.rs", "estop_active("),
        ("web/assets/estop_banner.js", "handleSseEvent"),
        ("rust/crates/fw-daemon/src/http/connection.rs", "res.estop_response("),
        ("rust/crates/fw-daemon/src/http/route_pipeline.rs", "res.estop_response("),
        ("rust/crates/fw-daemon/src/http/resource.rs", "estop::audit::mutate("),
        ("rust/crates/fw-daemon/src/http/resource.rs", "estop::notify("),
        ("rust/crates/fw-daemon/src/estop.rs", "estop_changed"),
        ("rust/crates/fw-daemon/src/http/resource.rs", "Self::DeviceAction(_) | Self::DeviceScreenshot(_) | Self::PreviewScreenshot"),
        ("rust/crates/fw-daemon/src/http/resource.rs", "store.live_clarify"),
        ("rust/crates/fw-daemon/src/rag_indexer.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/rag_rebuild.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/provider_eval.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/provider_ingest/ingest.rs", "crate::estop::active"),
        ("rust/crates/fw-hooks/src/auto_refill.rs", "dispatch_gate_hook::estop_active("),
        ("rust/crates/fw-hooks/src/dispatch_gate_hook.rs", "if estop_active(skill)"),
        ("rust/crates/fw-daemon/src/http/peers.rs", "svc.check_estop()"),
        ("rust/crates/fw-daemon/src/http/server.rs", "sessions.check_estop()"),
        ("rust/crates/fw-daemon/src/x_watch/drain.rs", "Self::estopped("),
        ("rust/crates/fw-daemon/src/colab_keepwarm.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/runtime/coach.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/schedule_output.rs", "self.estopped()"),
        ("rust/crates/fw-daemon/src/runner/service/dispatch.rs", "self.check_estop()?"),
        ("rust/crates/fw-daemon/src/wake_inbox/delivery_adapter.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/runtime/daemon_loop.rs", "crate::estop::poll("),
        ("rust/crates/fw-daemon/src/hook_timers/store.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/settings_handle.rs", "crate::estop::active"),
        ("rust/crates/fw-daemon/src/t3_handoff/runtime.rs", "crate::estop::active"),
    ))
    yield (
        f"**Global emergency stop** \u00b7 {estop_status}. Use the local API bearer to POST an optional JSON "
        "`reason` to the ESTOP endpoint. GET reports the pause and DELETE resumes admission. "
        "The daemon checks `<state_dir>/ESTOP` before scheduled runs, prompts, dispatch, peer work, "
        "delegates, wake polls, verification, CI reruns, provider tests and scripts, local model starts, "
        "Colab starts and Coach ticks. The pause also blocks live Clarify prompts, device actions, "
        "device and preview screenshots, RAG syncs and rebuilds, provider ingestion and evaluation, "
        "and refill advice. MCP `team_gate` holds dispatch while paused. Feature requests, account-watch prompts and mailbox deliveries "
        "stay queued. T3 handoff resumes pause. API changes notify SSE subscribers to refresh status. "
        "Shared daemons check for changes on each stop check. Due hook timers wait for resume. "
        "API pauses also set a sibling marker, `.<state_dir_name>.estop-latch`, so replacing the directory "
        "and restarting cannot resume work. Use DELETE to clear both files. "
        "A missing state directory or unreadable state keeps admission paused. Running work, delivery "
        "feedback and status reads continue."
    )
    peer_status = wiring_status((
        ("web/index.html", "/assets/peer_nodes.js"),
        ("web/assets/peer_failover.js", "await healthy(target)"),
        ("rust/crates/fw-daemon/src/runtime/shutdown.rs", "server.announce_shutdown()"),
        ("rust/crates/fw-daemon/src/runtime/daemon_loop.rs", "b.drain_lease()"),
        ("rust/crates/fw-daemon/src/schedule_output.rs", 'reserve_launch("schedules"'),
        ("rust/crates/fw-daemon/src/backlog/slot_refill_dispatch.rs", 'reserve_launch("backlog"'),
        ("android/fw-app/src/com/fleetwatch/app/MainActivity.java", "history.firstHealthy("),
        *(("web/assets/peer_nodes.js", f"V1_ROUTES.{route}")
          for route in ("postPeers", "postDelegates", "getDelegates", "postPeersPairingCode")),
        ("rust/crates/fw-daemon/src/http/peers.rs", "shared_projects("),
        ("rust/crates/fw-daemon/src/http/peers.rs", "t3_handoff::receive("),
        ("rust/crates/fw-daemon/src/t3_handoff/runtime.rs", "transfer::launch("),
        ("web/assets/peer_nodes.js", "Resume in T3 here"),
        ("rust/crates/fw-daemon/src/workload_balancer/linked.rs", "tailnet_dispatch::result("),
        ("rust/crates/fw-daemon/src/workload_balancer.rs", "PeerCache::restore("),
        ("rust/crates/fw-daemon/src/workload_balancer/linked/persistence.rs", "peer_links::save("),
        ("rust/crates/fw-daemon/src/http/stream_io.rs", "job.dispatch("),
        ("rust/crates/fw-daemon/src/http/peer_dispatch.rs", "Attempt::RejectedUnavailable("),
        ("rust/crates/fw-daemon/src/schedule_dispatch.rs", "portable::place("),
        ("rust/crates/fw-daemon/src/http/prompt_routes.rs", "portable::place("),
        ("rust/crates/fw-daemon/src/http/auth.rs", "auth_store::redeem_pairing("),
        ("rust/crates/fw-mcp/src/tools/mod.rs", "environment_link::handle_call("),
        ("rust/crates/fw-daemon/src/http/preflighted_dispatch.rs", "peers::respond("),
        ("rust/crates/fw-daemon/src/delegate_placement.rs", "filtered_snapshot("),
        ("rust/crates/fw-daemon/src/http/session_routes/delegate_pages.rs", "extend_delegates("),
    ))
    yield (
        f"**Peer computers** \u00b7 {peer_status}. Open Parallel Work Lanes, then Peer computers. "
        "Choose providers and generate a single-use code under Settings > Peer Nodes. Enter the private HTTPS address and code or Orbis login "
        "on the sender or use environment_link with a code. Link in both directions for reciprocal work. Encrypted links survive restarts. "
        "Auto placement can retry confirmed pre-launch failures. Read-only prompts and delegate schedules support auto placement. "
        "GET /v1/peers reports capacity and worker metadata. POST /v1/delegates with target_node "
        "set to auto and permission_mode set to read_only can place portable tasks from project-free threads. "
        "Full Fleet with mesh preference also supports implicit auto placement. "
        "Reciprocal per-peer Schedules opt-in enables fenced schedule and backlog takeover after drain or lease expiry. "
        "Choose shared projects on the receiver. Send read-only tasks or view results on its peer card. "
        "Mirror a T3 thread to one standby. Cancel before stopping. After release, resume manually or opt in to auto-resume. Forget finished checkpoints or let them expire after 30 days. "
        "On disconnect, web and Android try saved peers. Use the banner to switch back. See [peer setup](PEER_NODES.md)."
    )
    config_status = wiring_status((
        ("web/index.html", "data-config-sync"),
        ("web/assets/peer_nodes.js", "set_role"),
        ("web/assets/peer_nodes.js", "sync_config"),
        ("desktop/src/settings/FleetSettingsView.tsx", "PeerConfigSyncCard"),
        ("desktop/src-tauri/src/daemon_client.rs", "change_peer_config"),
        ("rust/crates/fw-daemon/src/http/peers.rs", "config_sync"),
        ("rust/crates/fw-daemon/src/http/auth.rs", "config_sync"),
        ("rust/crates/fw-daemon/src/runtime/daemon_loop.rs", "config_sync"),
        ("rust/crates/fw-daemon/src/toggles/store.rs", "mod config_sync"),
    ))
    yield (
        f"**Main and backup configuration** \u00b7 {config_status}. Choose Main, Backup or Worker for each computer in "
        "Peer computers on the web or Fleet settings on desktop. Main shares auto routing rules, safety guardrails, slot refill "
        "and provider pacing with linked peers. Credentials, account data and local paths are never included. Followers reject "
        "changed, stale or conflicting snapshots. Backup serves its last verified copy while Main is offline. "
        "Use POST /v1/peers with `set_role` or `sync_config`. GET /v1/peers reports the revision and sync status. "
        "See [Main and backup configuration](PEER_NODES.md)."
    )
    signing_status = wiring_status((
        ("rust/crates/fw-daemon/src/http/route_pipeline.rs", "peer_verify::guard("),
        ("rust/crates/fw-daemon/src/http/connection.rs", "peer_verify::guard("),
        ("rust/crates/fw-daemon/src/http/preflighted_dispatch.rs", "peer_identity_routes::respond("),
        ("rust/crates/fw-daemon/src/tailnet_dispatch.rs", "headers::sign("),
        ("rust/crates/fw-daemon/src/tailnet_dispatch.rs", "config::verify_reply("),
        ("rust/crates/fw-daemon/src/http/peer_verify.rs", "config::sign_reply("),
        ("rust/crates/fw-cli/src/ops.rs", '"/v1/peers/identity/pin"'),
    ))
    yield (
        f"**Signed peer requests** \u00b7 {signing_status}. Each computer can hold an Ed25519 key and pin the public keys of "
        "linked computers. It signs outgoing peer requests and config sync replies. The `peer_verify_mode` toggle is `observe` "
        "(default, logs failures) or `require` (refuses unsigned peer sessions and unsigned remote/forwarded bearer requests "
        "with HTTP 403 and a reason). Set up with "
        "`fleet-watch ops peer-host`, `peer-pin`, `peer-rotate` and `peer-revoke`. There is no web or desktop screen for it yet. See [Signed peer requests](PEER_NODES.md)."
    )
    host_status = wiring_status((
        ("web/index.html", "/assets/host_labels.js"),
        ("web/assets/bundles/console-polish/09-render-main-console-live-feed.js", "window.fwHost?.node(it)"),
        ("desktop/src/ThreadsWorkspaceRows.tsx", "<HostBadge"),
        ("desktop/src/components/SubagentInspectorDrawer.tsx", "<HostBadge"),
        ("rust/crates/fw-daemon/src/http/session_routes.rs", "host_label::"),
        ("rust/crates/fw-daemon/src/workload_balancer/linked.rs", "host_name"),
    ))
    yield (
        f"**Computer labels** \u00b7 {host_status}. Running now, thread rows and thread headers on web and desktop name the "
        "computer that runs the work. Thread and delegate API replies carry the same name in the optional `host_name` field."
    )
    pool_status = wiring_status((
        ("web/index.html", "/assets/project_pools.js"),
        ("web/assets/project_pools.js", 'request("getSlotRefillPools")'),
        ("desktop/src/panelWorkbench/poolFeeds.ts", "V1_CLIENT.getSlotRefillPools("),
        ("rust/crates/fw-daemon/src/slot_refill_pools.rs", "allocate_elastic_budgets("),
        ("rust/crates/fw-daemon/src/slot_refill_live.rs", 'Err("project_budget")'),
        ("rust/crates/fw-daemon/src/http/dispatch_evaluate.rs", "plan.project_budget"),
    ))
    yield (
        f"**Dynamic multi-project elastic worker pools** \u00b7 {pool_status}."
        " Set each project's minimum, optional maximum, priority, stretching,"
        " preferred computers and refill mode (`always` or"
        " `burn_until_on_pace`) under Multi-Project Elastic Pools in web"
        " Engine settings or the desktop Refill Hook panel. A busy project"
        " borrows idle slots. When another project gets work, budgets change"
        " and extra workers finish normally. Projects in"
        " `burn_until_on_pace` mode only admit new refill starts on providers"
        " in explicit `burn` mode or behind weekly pace (`catch_up`), fail"
        " closed on `even`, `step_down`, `hold` or unknown weekly posture,"
        " and balance across healthy eligible providers by pace deficit and"
        " headroom; empty backlogs pause refill with `empty_backlog_paused`."
        " Computer limits hold new work at a CPU or RAM percentage. An"
        " unknown reading also holds new work when a limit is set. GET"
        " /v1/slot-refill/pools reports budgets, stretched slots, limits,"
        " `empty_backlog_paused` and placement recommendations for local and"
        " linked computers. PATCH /v1/toggles saves `project_pools` and"
        " `host_guards` in `engine_settings.slot_refill` and preserves saved"
        " `refill_mode` values when omitted by older clients. Automatic"
        " refill starts work on the local computer only. Dispatch evaluation"
        " can place work on linked computers. Without saved pools, refill"
        " keeps its normal target."
    )
