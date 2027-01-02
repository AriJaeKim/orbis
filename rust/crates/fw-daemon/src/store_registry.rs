//! Operational paths relative to the daemon state directory, except bootstrap
//! config and operator-managed files. Session and media globs match one leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    CanonicalSqlite,
    CanonicalJson,
    BootstrapOnly,
    /// Operator-managed paths outside the daemon state directory.
    ExternalJson,
    ExternalText,
    /// Temporary directory renames under operator-selected cleanup roots.
    ExternalDirectory,
    /// Content-addressed artifacts staged for the authenticated media reader.
    StagedMedia,
    LockOrLog,
    ProjectionReadOnly,
}

#[derive(Debug)]
pub struct StoreSpec {
    pub id: &'static str,
    pub rel_path: &'static str,
    pub authority: Authority,
    pub owner_module: &'static str,
    /// Removal rationale. Tombstones reserve names but grant no access.
    pub tombstone: Option<&'static str>,
}

macro_rules! store {
    ($id:literal, $path:literal, $authority:ident, $owner:literal, $removed:expr) => {
        StoreSpec {
            id: $id,
            rel_path: $path,
            authority: Authority::$authority,
            owner_module: $owner,
            tombstone: $removed,
        }
    };
}

// Also consumed by tests/test_store_registry.py against the daemon seam inventory.
#[rustfmt::skip]
pub const STORES: &[StoreSpec] = &[
    store!("build_hygiene", "build_hygiene.json", CanonicalJson, "build_hygiene", None),
    store!("build_hygiene_report", "build_hygiene_report.json", CanonicalJson, "build_hygiene", None),
    store!("build_hygiene_lock", "build_hygiene.lock", LockOrLog, "build_hygiene", None),
    store!("target_retirement", "<pool>/<checkout>/<cargo-root>/.orbis-retiring-*", ExternalDirectory, "fw_core::build_hygiene::rust_targets", None),
    store!("worktree_probe", "<pool>/.orbis-probe-*", ExternalDirectory, "fw_core::build_hygiene::worktrees", None),
    store!("estop", "ESTOP", CanonicalJson, "estop", None),
    store!("estop_audit", "estop-audit.jsonl", LockOrLog, "estop", None),
    // Siblings of the state directory, so replacing it cannot drop the pause.
    store!("estop_latch", "<parent>/.<state_dir>.estop-latch", CanonicalJson, "estop", None),
    store!("estop_gen", "<parent>/.<state_dir>.estop-gen", CanonicalJson, "estop", None),
    store!("estop_lock", "<parent>/.<state_dir>.estop-lock", LockOrLog, "estop", None),
    // Acquire the init lock before BEGIN IMMEDIATE. Never wait for a
    // sidecar while holding a SQLite write transaction.
    store!("prompt_turns_lock", "prompt-turns.lock", LockOrLog, "web_host_routes::durable_turn", None),
    store!("prompt_turns", "prompt-turns.sqlite3", CanonicalSqlite, "web_host_routes::durable_turn", None),
    store!("idempotency_receipts_lock", "idempotency-receipts.lock", LockOrLog, "idempotency_receipts", None),
    store!("idempotency_receipts", "idempotency-receipts.sqlite3", CanonicalSqlite, "idempotency_receipts", None),
    store!("pairing", "pairing.json", CanonicalJson, "pairing", None),
    store!("pairing_lock", "pairing.json.lock", LockOrLog, "pairing", None),
    store!("peer_reconciliation", "reconcile.sqlite3", CanonicalSqlite, "http::peer_reconciliation", None),
    store!("peer_identity_host_key", "peer_identity/host_key.json", CanonicalJson, "peer_identity::keys", None),
    store!("peer_identity_host_key_lock", "peer_identity/host_key.json.lock", LockOrLog, "peer_identity::keys", None),
    store!("peer_identity_trust_store", "peer_identity/trust_store.json", CanonicalJson, "peer_identity::trust", None),
    store!("peer_identity_trust_store_lock", "peer_identity/trust_store.json.lock", LockOrLog, "peer_identity::trust", None),
    store!("peer_identity_replay_cache", "peer_identity/replay_cache.json", CanonicalJson, "peer_identity::replay", None),
    store!("peer_identity_replay_cache_lock", "peer_identity/replay_cache.json.lock", LockOrLog, "peer_identity::replay", None),
    // Sealed JSON. Written at every first start, so an old bearer is adopted only once.
    store!("push_registrations", "push_registrations.json", CanonicalJson, "push_notify::registry", None),
    store!("push_registrations_lock", "push_registrations.lock", LockOrLog, "push_notify::registry", None),
    store!("device_credentials", "device-credentials/devices.enc", CanonicalJson, "fw_auth::auth_store::device_credentials", None),
    store!("device_credentials_key", "device-credentials/devices.key", CanonicalJson, "fw_auth::auth_store::device_credentials", None),
    store!("device_credentials_lock", "device-credentials/auth.lock", LockOrLog, "fw_auth::auth_store::device_credentials", None),
    store!("key_vault_master_key", "vault/master.key", CanonicalJson, "fw_auth::key_vault", None),
    store!("key_vault_master_key_lock", "vault/master.key.lock", LockOrLog, "fw_auth::key_vault", None),
    store!("onboarding_policy", "onboarding/policy.json", CanonicalJson, "http::onboarding::policy", None),
    store!("onboarding_lock", "onboarding.lock", LockOrLog, "http::onboarding::apply", None),
    // JSON files remain import sources and rollback exports for v0.9.
    store!("completion_outbox_db", "completion-outbox.sqlite3",
        CanonicalSqlite, "wake_inbox::durable", None),
    store!("execution_receipts", "execution-unknown.sqlite3",
        CanonicalSqlite, "execution_journal", None),
    store!("token_rates", "token-economics-rates.sqlite3",
        CanonicalSqlite, "token_economics::rates", None),
    store!("usage_scan_cache", "usage-scan-cache-v2.sqlite3",
        CanonicalSqlite, "token_economics::ledger_scan_cache", None),
    store!("ledger_scan_cache", "ledger_scan_cache.sqlite3",
        CanonicalSqlite, "token_economics::ledger_scan_cache", None),
    store!("usage_scan_cache_export", "usage-scan-cache-v2.json",
        ProjectionReadOnly, "token_economics::ledger_scan_cache", None),
    store!("usage_scan_cache_lock", "usage-scan-cache-v2.json.lock",
        LockOrLog, "token_economics::ledger_scan_cache", None),
    store!("ledger_scan_cache_export", "ledger_scan_cache.json",
        ProjectionReadOnly, "token_economics::ledger_scan_cache", None),
    store!("ledger_scan_cache_lock", "ledger_scan_cache.json.lock",
        LockOrLog, "token_economics::ledger_scan_cache", None),
    store!("execution_unknown", "execution-unknown-*.json",
        ProjectionReadOnly, "execution_journal", None),
    store!("execution_journal", "execution-journal.json",
        ProjectionReadOnly, "execution_journal", None),
    store!("execution_lock", "execution-journal.lock", LockOrLog, "execution_journal", None),
    store!("pr_watches", "pr_watches.json", CanonicalJson, "pr_watch", None),
    store!("pr_watches_lock", "pr_watches.lock", LockOrLog, "pr_watch", None),
    store!("ci_heal_budget", "ci_heal_budget.json", CanonicalJson, "ci_heal::budget", None),
    store!("ci_heal_budget_lock", "ci_heal_budget.lock", LockOrLog, "ci_heal::budget", None),
    // The PR outbox shares the completion lock and sequence.
    store!("pr_wake_outbox", "pr-wake-outbox.json", CanonicalJson, "wake_inbox::durable", None),
    store!("pr_wake_events", "pr-wake-events.json", CanonicalJson, "wake_inbox::durable", None),
    store!("account_wake_events", "account-wake-events.json", CanonicalJson, "wake_inbox::durable", None),
    store!("completion_lock", "completion-outbox.lock", LockOrLog, "wake_inbox::durable", None),
    store!("completion_outbox", "completion-outbox.json",
        ProjectionReadOnly, "wake_inbox::durable", None),
    store!("thread_messages", "thread-messages.json", CanonicalJson, "wake_inbox::durable", None),
    store!("t3_appointment_intent", "t3-appointment.pending.json", LockOrLog, "http::thread_ownership", None),
    store!("t3_handoff", "t3-handoff-checkpoints.json", CanonicalJson, "t3_handoff", None),
    store!("t3_handoff_lock", "t3-handoff-checkpoints.lock", LockOrLog, "t3_handoff", None),
    store!("t3_handoff_delivery", "t3-handoff-delivery.json", CanonicalJson, "t3_handoff::sidecar", None),
    store!("t3_handoff_cancels", "t3-handoff-cancels.json", CanonicalJson, "t3_handoff::runtime::outbox", None),
    store!("t3_cancel_delivery_lock", "t3-cancel-delivery.lock", LockOrLog, "t3_handoff::runtime::outbox", None),
    store!("t3_handoff_cancel_watermarks", "t3-handoff-cancel-watermarks.json", CanonicalJson, "t3_handoff::watermark", None),
    store!("stuck_turn_watchdog", "stuck-turn-watchdog.json", CanonicalJson, "t3_chat::stuck_turn_watchdog::ledger", None),
    store!("stuck_turn_watchdog_lock", "stuck-turn-watchdog.lock", LockOrLog, "t3_chat::stuck_turn_watchdog::ledger", None),
    store!("t3_thread_links", "t3-thread-links.json", CanonicalJson, "http::thread_ownership", None),
    store!("t3_thread_history", "t3-history-*.json", CanonicalJson, "http::thread_ownership", None),
    store!("t3_thread_images", "t3-images-*.bin", StagedMedia, "http::thread_ownership", None),
    store!("projects", "projects.json", CanonicalJson, "http::projects", None),
    store!("projects_lock", "projects.json.lock", LockOrLog, "http::projects", None),
    store!("project_delete_intent", "projects.json.deleting", LockOrLog, "http::projects", None),
    store!("project_memory", "index/docs.sqlite3", CanonicalSqlite, "project_memory", None),
    store!("provider_outages", "provider-outages.sqlite3", CanonicalSqlite, "provider_outage::store", None),
    store!("backlog", "backlog.sqlite3", CanonicalSqlite, "backlog", None),
    store!("delivery_obligations_lock", "delivery-obligations.lock",
        LockOrLog, "delivery_ledger::schema", None),
    store!("delivery_obligations", "delivery-obligations.sqlite3",
        CanonicalSqlite, "delivery_ledger::schema", None),
    store!("blind_review_receipts", "blind-review-receipts.json", CanonicalJson, "review_process_routes::receipts", None),
    store!("toggles", "toggles.json", CanonicalJson, "toggles::store", None),
    store!("toggles_lock", "toggles.json.lock", LockOrLog, "toggles::store::write_guard", None),
    store!("schedule_submit", "schedule-submit.lock", LockOrLog, "schedules::store", None),
    store!("schedules", "schedules.json", CanonicalJson, "schedules::store", None),
    store!("schedule_state", "schedule-state.sqlite3", CanonicalSqlite, "schedules::state_db", None),
    store!("schedule_blueprints", "schedule-blueprints.json",
        CanonicalJson, "schedules::blueprints", None),
    store!("schedule_blueprints_lock", "schedule-blueprints.lock",
        LockOrLog, "schedules::blueprints", None),
    store!("approval_lock", "approval_inbox.lock", LockOrLog, "approval_inbox", None),
    store!("approval_inbox", "approval_inbox.json", CanonicalJson, "approval_inbox", None),
    store!("steer_queue_lock", "steer_queue.lock", LockOrLog, "web_host_routes::steer_journal", None),
    store!("steer_reservation", "steer/steer-reservation-<hash>.lock", LockOrLog, "web_host_routes::steer_journal", None),
    store!("steer_queue", "steer_queue.json", CanonicalJson, "web_host_routes::steer_journal", None),
    store!("config_sync", "config-sync.json", CanonicalJson, "config_sync", None),
    store!("config_sync_lock", "config-sync.json.lock", LockOrLog, "config_sync", None),
    store!("failover_leases", "failover-leases.json", CanonicalJson, "failover_leases", None),
    store!("failover_leases_lock", "failover-leases.json.lock", LockOrLog, "failover_leases", None),
    store!("catalog_drift_state", "catalog_drift_state.json", CanonicalJson, "model_drift::catalog_store", None),
    store!("catalog_drift_state_lock", "catalog_drift_state.json.lock", LockOrLog, "model_drift::catalog_store", None),
    store!("delegation_placement_claims", "delegation-placement-claims.json", CanonicalJson, "workload_balancer::claims", None),
    store!("restart_intent", "restart-intent.json", LockOrLog, "service::relaunch", None),
    store!("restart_result", "restart-result.json", LockOrLog, "service::relaunch", None),
    store!("supervisor_lock", "supervisor.lock", LockOrLog, "service::supervisor", None),
    store!("active_slot", "active-slot.json", CanonicalJson, "service::slots", None),
    store!("program_slots", "slots/slot-*/*", StagedMedia, "service::slots", None),
    store!("tuf_trust", "tuf-trust.json", CanonicalJson, "ports::tuf_trust", None),
    // Written once, before the first version 2 write replaces a version 1 capability store.
    store!("provider_capabilities_v1_backup", "provider-capabilities.v1.bak", CanonicalJson, "provider_eval::migration", None),
    store!("balance_input", "balance_input.json", ProjectionReadOnly, "balance_input", None),
    store!("local_api", "local-api.json", ProjectionReadOnly, "api", None),
    store!("status", "status.json", ProjectionReadOnly, "runtime::daemon_loop", None),
    store!("daemon_lock", "daemon.lock", LockOrLog, "runtime::daemon_loop", None),
    store!("daemon_log", "daemon.log", LockOrLog, "runtime::daemon_loop", None),
    store!("delegates", "sessions/delegates/*", CanonicalJson, "threads::store", None),
    store!("delegate_structured", "sessions/delegates/*.structured",
        CanonicalJson, "threads::structured_output", None),
    store!("child_checkpoints", "child-checkpoints/*", CanonicalJson, "runner::service::checkpoint", None),
    // Import source only since 0.4.0. Lineage lives in prompt-turns.sqlite3. A file left by an
    // older binary wins over the database row, is imported and then removed.
    store!("restart_runs", "sessions/restart-runs/*", CanonicalJson, "threads::store", None),
    store!("clear_events", "sessions/clear-events/*", CanonicalJson, "threads::store", None),
    store!("context_policy", "sessions/context-policy.json", CanonicalJson, "threads::store", None),
    store!("thread_bookmarks", "sessions/bookmarks/*", CanonicalJson, "threads::bookmark", None),
    store!("thread_profiles", "sessions/profiles/*", CanonicalJson, "threads::profile", None),
    store!("threads", "sessions/threads/*", CanonicalJson, "threads::store", None),
    store!("ceilings", "sessions/permission-ceilings/*", CanonicalJson, "threads::permission_ceiling", None),
    store!("team_collab", "team_collab.json", CanonicalJson, "team_collab", None),
    store!("collab_blackboard", "blackboard.sqlite3", CanonicalSqlite, "collab_blackboard", None),
    store!("rag_engine", "rag-engine.json", CanonicalJson, "modular_choices::store", None),
    store!("rag_binary_compact", "index/binary_compact.sqlite3", CanonicalSqlite, "rag_binary_compact", None),
    store!("loops_config", "loops-config.json", CanonicalJson, "modular_choices::store", None),
    store!("custom_hooks", "custom-hooks.json", CanonicalJson, "web_host_routes::hooks_custom", None),
    store!("pack_removals", "pack-removals.json", CanonicalJson, "packs::removals", None),
    store!("write_scan_waivers", "write_scan.json", CanonicalJson, "web_host_routes::hooks_write_scan", None),
    store!("hook_toggles", "hooks_toggles.json", CanonicalJson, "web_host_routes::hooks_toggle", None),
    store!("skills_provenance", "skills_provenance.json", CanonicalJson, "shared_skills", None),
    store!("agent_rules", "<fw>/SHARED_AGENT_RULES.md", ExternalText, "agent_rules", None),
    store!("agent_rules_lock", "<fw>/agent-rules.lock", LockOrLog, "agent_rules", None),
    store!("x_watch_config", "<fw>/x-watch-config.json", ExternalJson, "x_watch", None),
    store!("x_watch_quarantine", "<fw>/x-watch-quarantine.json", ExternalJson, "x_watch", None),
    store!("x_watch_lock", "<fw>/x-watch-config.json.lock", LockOrLog, "x_watch", None),
    // Created by the first recorded tool call or subagent trace.
    store!("trace_history", "trace-history.sqlite3", CanonicalSqlite, "trace_history::store", None),
    store!("analytics", "analytics.sqlite3", CanonicalSqlite, "analytics_sqlite", None),
    store!("generated_media", "media/*.png", StagedMedia, "storage::local_paths", None),
    store!("backlog_queue", "<fw>/backlog-queue.json", ExternalJson, "backlog::queue", None),
    store!("hook_outputs", "<spill-dir>/<session>/*.txt", ExternalText, "fw_hooks::output_spill", None),
    store!("polymath_research_dedup", "polymath-research-dedup.json", CanonicalJson, "fw_hooks::polymath_research", None),
    store!("polymath_research_dedup_lock", "polymath-research-dedup.lock", LockOrLog, "fw_hooks::polymath_research", None),
    store!("secret_pending", "<secret-spool>/fw-secret-*.pending", ExternalText, "secrets_prompt::spool", None),
    store!("secret_claimed", "<secret-spool>/fw-secret-*.tmp", ExternalText, "secrets_prompt::spool", None),
    store!("hook_config", "<fw>/hooks-config.json", ExternalJson, "web_host_routes::hooks_toggle", None),
    store!("skill_config", "<skill>/config.json", ExternalJson, "web_host_routes::hooks_toggle", None),
    store!("colab_teardown_lock", "<fw>/.colab-run-unverified", ExternalJson, "colab_routes::controller", None),
    store!("warm_budget", "<fw>/<warm-profile>/budget.json", ExternalJson, "colab_clear_lock", None),
    store!("warm_result", "<fw>/<warm-profile>/last-result.json", ExternalJson, "colab_clear_lock", None),
    store!("mcp_provider_configs", "<home>/<provider-mcp-config>", ExternalJson, "mcp_manager::config", None),
    store!("token_cost_ledger", "token-cost-ledger.jsonl", LockOrLog, "token_economics::cost_ledger", None),
    store!("token_cost_ledger_lock", "token-cost-ledger.lock", LockOrLog, "token_economics::cost_ledger", None),
    store!("config", "config.json", BootstrapOnly, "runtime::config", None),
    // T3 Code's database. Orbis never creates or writes it.
    store!("t3_state_db", "<t3>/userdata/statev2.sqlite", ProjectionReadOnly, "t3_state_db", None),
];

pub fn active_stores() -> impl Iterator<Item = &'static StoreSpec> {
    STORES.iter().filter(|s| s.tombstone.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn paths_and_ids_are_unique_even_after_removal() {
        let mut paths = HashSet::new();
        let mut ids = HashSet::new();
        for spec in STORES {
            assert!(paths.insert(spec.rel_path));
            assert!(ids.insert(spec.id));
            assert!(!spec.owner_module.is_empty());
        }
    }

    #[test]
    fn canonical_settings_and_bootstrap_are_distinct() {
        let toggles = active_stores().find(|s| s.id == "toggles").unwrap();
        assert_eq!(toggles.rel_path, crate::toggles::TOGGLES_FILE_NAME);
        assert_eq!(toggles.authority, Authority::CanonicalJson);
        let bootstrap: Vec<_> = active_stores()
            .filter(|s| s.authority == Authority::BootstrapOnly)
            .map(|s| s.rel_path)
            .collect();
        assert_eq!(bootstrap, ["config.json"]);
    }
}
