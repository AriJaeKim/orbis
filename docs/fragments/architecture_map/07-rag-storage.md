## RAG & Storage Architecture

Registered daemon stores from `rust/crates/fw-daemon/src/store_registry.rs`.
`state_dir` paths are relative to the daemon state directory. External paths use roots such as
`<parent>`, `<fw>`, `<skill>`, `<spill-dir>`, `<home>`, `<t3>` or a configured cleanup `<pool>`.
Unregistered SQLite stores (`index/symbols.sqlite3`,
`index/vectors/*.vectors.sqlite3`, `lessons/lessons.sqlite3`) and legacy JSON seams remain tracked in
`rust/store-policy/legacy.json`.

| Path (from `store_registry.rs`) | Root scope | Authority | Owner module |
| --- | --- | --- | --- |
| `<fw>/.colab-run-unverified` | external | ExternalJson | `colab_routes::controller` |
| `<fw>/<warm-profile>/budget.json` | external | ExternalJson | `colab_clear_lock` |
| `<fw>/<warm-profile>/last-result.json` | external | ExternalJson | `colab_clear_lock` |
| `<fw>/SHARED_AGENT_RULES.md` | external | ExternalText | `agent_rules` |
| `<fw>/agent-rules.lock` | external | LockOrLog | `agent_rules` |
| `<fw>/backlog-queue.json` | external | ExternalJson | `backlog::queue` |
| `<fw>/hooks-config.json` | external | ExternalJson | `web_host_routes::hooks_toggle` |
| `<fw>/x-watch-config.json` | external | ExternalJson | `x_watch` |
| `<fw>/x-watch-config.json.lock` | external | LockOrLog | `x_watch` |
| `<fw>/x-watch-quarantine.json` | external | ExternalJson | `x_watch` |
| `<home>/<provider-mcp-config>` | external | ExternalJson | `mcp_manager::config` |
| `<parent>/.<state_dir>.estop-gen` | external | CanonicalJson | `estop` |
| `<parent>/.<state_dir>.estop-latch` | external | CanonicalJson | `estop` |
| `<parent>/.<state_dir>.estop-lock` | external | LockOrLog | `estop` |
| `<pool>/.orbis-probe-*` | external | ExternalDirectory | `fw_core::build_hygiene::worktrees` |
| `<pool>/<checkout>/<cargo-root>/.orbis-retiring-*` | external | ExternalDirectory | `fw_core::build_hygiene::rust_targets` |
| `<secret-spool>/fw-secret-*.pending` | external | ExternalText | `secrets_prompt::spool` |
| `<secret-spool>/fw-secret-*.tmp` | external | ExternalText | `secrets_prompt::spool` |
| `<skill>/config.json` | external | ExternalJson | `web_host_routes::hooks_toggle` |
| `<spill-dir>/<session>/*.txt` | external | ExternalText | `fw_hooks::output_spill` |
| `<t3>/userdata/statev2.sqlite` | external | ProjectionReadOnly | `t3_state_db` |
| `ESTOP` | state_dir | CanonicalJson | `estop` |
| `account-wake-events.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `active-slot.json` | state_dir | CanonicalJson | `service::slots` |
| `analytics.sqlite3` | state_dir | CanonicalSqlite | `analytics_sqlite` |
| `approval_inbox.json` | state_dir | CanonicalJson | `approval_inbox` |
| `approval_inbox.lock` | state_dir | LockOrLog | `approval_inbox` |
| `backlog.sqlite3` | state_dir | CanonicalSqlite | `backlog` |
| `balance_input.json` | state_dir | ProjectionReadOnly | `balance_input` |
| `blackboard.sqlite3` | state_dir | CanonicalSqlite | `collab_blackboard` |
| `blind-review-receipts.json` | state_dir | CanonicalJson | `review_process_routes::receipts` |
| `build_hygiene.json` | state_dir | CanonicalJson | `build_hygiene` |
| `build_hygiene.lock` | state_dir | LockOrLog | `build_hygiene` |
| `build_hygiene_report.json` | state_dir | CanonicalJson | `build_hygiene` |
| `catalog_drift_state.json` | state_dir | CanonicalJson | `model_drift::catalog_store` |
| `catalog_drift_state.json.lock` | state_dir | LockOrLog | `model_drift::catalog_store` |
| `child-checkpoints/*` | state_dir | CanonicalJson | `runner::service::checkpoint` |
| `ci_heal_budget.json` | state_dir | CanonicalJson | `ci_heal::budget` |
| `ci_heal_budget.lock` | state_dir | LockOrLog | `ci_heal::budget` |
| `completion-outbox.json` | state_dir | ProjectionReadOnly | `wake_inbox::durable` |
| `completion-outbox.lock` | state_dir | LockOrLog | `wake_inbox::durable` |
| `completion-outbox.sqlite3` | state_dir | CanonicalSqlite | `wake_inbox::durable` |
| `config-sync.json` | state_dir | CanonicalJson | `config_sync` |
| `config-sync.json.lock` | state_dir | LockOrLog | `config_sync` |
| `config.json` | state_dir | BootstrapOnly | `runtime::config` |
| `custom-hooks.json` | state_dir | CanonicalJson | `web_host_routes::hooks_custom` |
| `daemon.lock` | state_dir | LockOrLog | `runtime::daemon_loop` |
| `daemon.log` | state_dir | LockOrLog | `runtime::daemon_loop` |
| `delegation-placement-claims.json` | state_dir | CanonicalJson | `workload_balancer::claims` |
| `delivery-obligations.lock` | state_dir | LockOrLog | `delivery_ledger::schema` |
| `delivery-obligations.sqlite3` | state_dir | CanonicalSqlite | `delivery_ledger::schema` |
| `device-credentials/auth.lock` | state_dir | LockOrLog | `fw_auth::auth_store::device_credentials` |
| `device-credentials/devices.enc` | state_dir | CanonicalJson | `fw_auth::auth_store::device_credentials` |
| `device-credentials/devices.key` | state_dir | CanonicalJson | `fw_auth::auth_store::device_credentials` |
| `estop-audit.jsonl` | state_dir | LockOrLog | `estop` |
| `execution-journal.json` | state_dir | ProjectionReadOnly | `execution_journal` |
| `execution-journal.lock` | state_dir | LockOrLog | `execution_journal` |
| `execution-unknown-*.json` | state_dir | ProjectionReadOnly | `execution_journal` |
| `execution-unknown.sqlite3` | state_dir | CanonicalSqlite | `execution_journal` |
| `failover-leases.json` | state_dir | CanonicalJson | `failover_leases` |
| `failover-leases.json.lock` | state_dir | LockOrLog | `failover_leases` |
| `hooks_toggles.json` | state_dir | CanonicalJson | `web_host_routes::hooks_toggle` |
| `idempotency-receipts.lock` | state_dir | LockOrLog | `idempotency_receipts` |
| `idempotency-receipts.sqlite3` | state_dir | CanonicalSqlite | `idempotency_receipts` |
| `index/binary_compact.sqlite3` | state_dir | CanonicalSqlite | `rag_binary_compact` |
| `index/docs.sqlite3` | state_dir | CanonicalSqlite | `project_memory` |
| `ledger_scan_cache.json` | state_dir | ProjectionReadOnly | `token_economics::ledger_scan_cache` |
| `ledger_scan_cache.json.lock` | state_dir | LockOrLog | `token_economics::ledger_scan_cache` |
| `ledger_scan_cache.sqlite3` | state_dir | CanonicalSqlite | `token_economics::ledger_scan_cache` |
| `local-api.json` | state_dir | ProjectionReadOnly | `api` |
| `loops-config.json` | state_dir | CanonicalJson | `modular_choices::store` |
| `media/*.png` | state_dir | StagedMedia | `storage::local_paths` |
| `onboarding.lock` | state_dir | LockOrLog | `http::onboarding::apply` |
| `onboarding/policy.json` | state_dir | CanonicalJson | `http::onboarding::policy` |
| `pack-removals.json` | state_dir | CanonicalJson | `packs::removals` |
| `pairing.json` | state_dir | CanonicalJson | `pairing` |
| `pairing.json.lock` | state_dir | LockOrLog | `pairing` |
| `peer_identity/host_key.json` | state_dir | CanonicalJson | `peer_identity::keys` |
| `peer_identity/host_key.json.lock` | state_dir | LockOrLog | `peer_identity::keys` |
| `peer_identity/replay_cache.json` | state_dir | CanonicalJson | `peer_identity::replay` |
| `peer_identity/replay_cache.json.lock` | state_dir | LockOrLog | `peer_identity::replay` |
| `peer_identity/trust_store.json` | state_dir | CanonicalJson | `peer_identity::trust` |
| `peer_identity/trust_store.json.lock` | state_dir | LockOrLog | `peer_identity::trust` |
| `polymath-research-dedup.json` | state_dir | CanonicalJson | `fw_hooks::polymath_research` |
| `polymath-research-dedup.lock` | state_dir | LockOrLog | `fw_hooks::polymath_research` |
| `pr-wake-events.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `pr-wake-outbox.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `pr_watches.json` | state_dir | CanonicalJson | `pr_watch` |
| `pr_watches.lock` | state_dir | LockOrLog | `pr_watch` |
| `projects.json` | state_dir | CanonicalJson | `http::projects` |
| `projects.json.deleting` | state_dir | LockOrLog | `http::projects` |
| `projects.json.lock` | state_dir | LockOrLog | `http::projects` |
| `prompt-turns.lock` | state_dir | LockOrLog | `web_host_routes::durable_turn` |
| `prompt-turns.sqlite3` | state_dir | CanonicalSqlite | `web_host_routes::durable_turn` |
| `provider-capabilities.v1.bak` | state_dir | CanonicalJson | `provider_eval::migration` |
| `provider-outages.sqlite3` | state_dir | CanonicalSqlite | `provider_outage::store` |
| `push_registrations.json` | state_dir | CanonicalJson | `push_notify::registry` |
| `push_registrations.lock` | state_dir | LockOrLog | `push_notify::registry` |
| `rag-engine.json` | state_dir | CanonicalJson | `modular_choices::store` |
| `reconcile.sqlite3` | state_dir | CanonicalSqlite | `http::peer_reconciliation` |
| `restart-intent.json` | state_dir | LockOrLog | `service::relaunch` |
| `restart-result.json` | state_dir | LockOrLog | `service::relaunch` |
| `schedule-blueprints.json` | state_dir | CanonicalJson | `schedules::blueprints` |
| `schedule-blueprints.lock` | state_dir | LockOrLog | `schedules::blueprints` |
| `schedule-state.sqlite3` | state_dir | CanonicalSqlite | `schedules::state_db` |
| `schedule-submit.lock` | state_dir | LockOrLog | `schedules::store` |
| `schedules.json` | state_dir | CanonicalJson | `schedules::store` |
| `sessions/bookmarks/*` | state_dir | CanonicalJson | `threads::bookmark` |
| `sessions/clear-events/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/context-policy.json` | state_dir | CanonicalJson | `threads::store` |
| `sessions/delegates/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/delegates/*.structured` | state_dir | CanonicalJson | `threads::structured_output` |
| `sessions/permission-ceilings/*` | state_dir | CanonicalJson | `threads::permission_ceiling` |
| `sessions/profiles/*` | state_dir | CanonicalJson | `threads::profile` |
| `sessions/restart-runs/*` | state_dir | CanonicalJson | `threads::store` |
| `sessions/threads/*` | state_dir | CanonicalJson | `threads::store` |
| `skills_provenance.json` | state_dir | CanonicalJson | `shared_skills` |
| `slots/slot-*/*` | state_dir | StagedMedia | `service::slots` |
| `status.json` | state_dir | ProjectionReadOnly | `runtime::daemon_loop` |
| `steer/steer-reservation-<hash>.lock` | state_dir | LockOrLog | `web_host_routes::steer_journal` |
| `steer_queue.json` | state_dir | CanonicalJson | `web_host_routes::steer_journal` |
| `steer_queue.lock` | state_dir | LockOrLog | `web_host_routes::steer_journal` |
| `stuck-turn-watchdog.json` | state_dir | CanonicalJson | `t3_chat::stuck_turn_watchdog::ledger` |
| `stuck-turn-watchdog.lock` | state_dir | LockOrLog | `t3_chat::stuck_turn_watchdog::ledger` |
| `supervisor.lock` | state_dir | LockOrLog | `service::supervisor` |
| `t3-appointment.pending.json` | state_dir | LockOrLog | `http::thread_ownership` |
| `t3-cancel-delivery.lock` | state_dir | LockOrLog | `t3_handoff::runtime::outbox` |
| `t3-handoff-cancel-watermarks.json` | state_dir | CanonicalJson | `t3_handoff::watermark` |
| `t3-handoff-cancels.json` | state_dir | CanonicalJson | `t3_handoff::runtime::outbox` |
| `t3-handoff-checkpoints.json` | state_dir | CanonicalJson | `t3_handoff` |
| `t3-handoff-checkpoints.lock` | state_dir | LockOrLog | `t3_handoff` |
| `t3-handoff-delivery.json` | state_dir | CanonicalJson | `t3_handoff::sidecar` |
| `t3-history-*.json` | state_dir | CanonicalJson | `http::thread_ownership` |
| `t3-images-*.bin` | state_dir | StagedMedia | `http::thread_ownership` |
| `t3-thread-links.json` | state_dir | CanonicalJson | `http::thread_ownership` |
| `team_collab.json` | state_dir | CanonicalJson | `team_collab` |
| `thread-messages.json` | state_dir | CanonicalJson | `wake_inbox::durable` |
| `toggles.json` | state_dir | CanonicalJson | `toggles::store` |
| `toggles.json.lock` | state_dir | LockOrLog | `toggles::store::write_guard` |
| `token-cost-ledger.jsonl` | state_dir | LockOrLog | `token_economics::cost_ledger` |
| `token-cost-ledger.lock` | state_dir | LockOrLog | `token_economics::cost_ledger` |
| `token-economics-rates.sqlite3` | state_dir | CanonicalSqlite | `token_economics::rates` |
| `trace-history.sqlite3` | state_dir | CanonicalSqlite | `trace_history::store` |
| `tuf-trust.json` | state_dir | CanonicalJson | `ports::tuf_trust` |
| `usage-scan-cache-v2.json` | state_dir | ProjectionReadOnly | `token_economics::ledger_scan_cache` |
| `usage-scan-cache-v2.json.lock` | state_dir | LockOrLog | `token_economics::ledger_scan_cache` |
| `usage-scan-cache-v2.sqlite3` | state_dir | CanonicalSqlite | `token_economics::ledger_scan_cache` |
| `vault/master.key` | state_dir | CanonicalJson | `fw_auth::key_vault` |
| `vault/master.key.lock` | state_dir | LockOrLog | `fw_auth::key_vault` |
| `write_scan.json` | state_dir | CanonicalJson | `web_host_routes::hooks_write_scan` |

1. `rag_indexer/sweep.rs` scans each available repository in its own transaction and registers project collections. `rag_indexer/purge.rs` removes withdrawn data.
   `POST /v1/rag/rebuild` scans sources when symbols are missing or `reindex` is true. Check `GET /v1/rag/sync` for sync progress.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.
5. The shared packet builder in context_packet.rs reserves mandatory rules first. The daemon reads excluded_paths from rag-policy.json before source access.
6. project_memory/routine.rs saves explicit browser preferences at dispatch. Task completion archives them. The project memory API returns audit rows and accepts restore requests.
7. http/peer_export.rs checks the original task before tailnet serialization. Only sanitized learning deltas up to 4 KiB may accompany a peer receipt.
8. http/peers.rs binds workers to a peer session and rechecks the receiver's project allowlist on handoff.
   workload_balancer/linked.rs filters results and limits each summary and log excerpt to 8 KiB.

Tool receipts use the admitted thread's JSONL log. `harness_api/context/receipts.rs` builds a
request-local FTS5 index from one redacted result. It stays out of the shared RAG indexes.
Native prompts and recorded web prompts both use `assemble_thread_messages`.
