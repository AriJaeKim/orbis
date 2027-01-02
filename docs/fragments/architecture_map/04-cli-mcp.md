## CLI & MCP Surface

| Binary | Under rust/crates | Commands or options |
| --- | --- | --- |
| fleet-watch | fw-cli/src/main.rs → lib.rs | `completions`, `config`, `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `demo`, `doctor`, `token-efficiency`, `hooks`, `harness`, `ops`, `colab`, `backlog`, `onboard`, `compact-output` |
| fw-daemon | fw-daemon/src/main.rs | `--apply-slot`, `--apply-update`, `--background-run`, `--bundle`, `--config`, `--deadline-s`, `--demo`, `--doctor`, `--install-dir`, `--install-service`, `--json`, `--no-task`, `--port`, `--recover-update`, `--relaunch-after`, `--reset-update-rollbacks`, `--restart-when-idle`, `--run`, `--shared-state`, `--skill-dir`, `--staging`, `--start`, `--state-dir`, `--status`, `--stop`, `--supervise`, `--version`, `--web`, `--web-index` |
| fw-mcp | fw-mcp/src/main.rs | `--agent`, `--collab-file`, `--compact-default`, `--defer-tools`, `--eager-tools`, `--help`, `--keep-delivery-receipts`, `--keep-empty-metadata`, `--max-line-bytes`, `--max-output-bytes`, `--max-tool-text-bytes`, `--omit-empty-metadata`, `--queue-file`, `--server-name`, `--skill-dir`, `--sources-config`, `--tool-profile`, `--version` |
| fw-hook-shim | fw-hooks/src/main.rs → registry.rs | clients: `claude`, `codex`, `antigravity`; `--module`: `guard_protected_branches`, `guard_paths`, `guard_commands`, `prompt_cache_guard`, `surgical_read_guard`, `write_security_scan`, `usage_hook`, `usage_statusline`, `dispatch_gate_hook`, `auto_refill`, `post_build_hygiene`, `rag_inject`, `lesson_prompt_inject`, `polymath_research`, `handoff_snapshot`, `child_checkpoint` |
| fw-golden | fw-daemon/src/bin/fw-golden.rs | `golden::main` |
| fw-golden-worker | fw-daemon/src/bin/fw-golden-worker.rs | `golden::worker_main` |

| Module under fw-mcp/src/tools | Tools (some configuration-dependent) |
| --- | --- |
| backlog_tools.rs | `backlog_claim`, `backlog_claim_next`, `backlog_complete`, `backlog_heartbeat`, `backlog_release` |
| blackboard_tools.rs | `blackboard_ack`, `blackboard_post`, `blackboard_read` |
| collab_tools.rs | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| delegate_tools.rs | `delegate_task`, `project_rules`, `task_cancel`, `task_list`, `task_status` |
| device_tools.rs | `device_action`, `device_list`, `device_screenshot` |
| dispatch_evaluate.rs | `dispatch_evaluate` |
| dispatch_t3.rs | `dispatch_t3` |
| environment_link.rs | `environment_link` |
| html_render_tools.rs | `html_preview`, `html_render` |
| lesson_tools.rs | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| mcp_manager_tools.rs | `mcp_server_update` |
| message_tools.rs | `message_ack`, `message_poll`, `message_send` |
| orchestrator_tools.rs | `orchestrator_capabilities` |
| pace_status.rs | `pace_status` |
| pr_tools.rs | `ci_logs`, `ci_rerun`, `link_pull_request`, `pr_list`, `unlink_pull_request`, `unwatch_pull_request`, `watch_pull_request` |
| preview_tools.rs | `fetch_url`, `preview_open`, `preview_screenshot`, `preview_snapshot`, `preview_status` |
| project_memory.rs | `project_memory_delete`, `project_memory_list`, `project_memory_upsert` |
| queue_status.rs | `queue_status` |
| rag_document.rs | `rag_document` |
| rag_search.rs | `rag_search` |
| schedule_tools.rs | `schedule_delete`, `schedule_list`, `schedule_notepad`, `schedule_task` |
| secret_tools.rs | `request_secret` |
| team_gate.rs | `team_gate` |
| theme_tools.rs | `theme_set` |
| thread_tools.rs | `create_threads`, `thread_bookmark`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_restore`, `thread_send`, `thread_steer` |
| usage_history.rs | `usage_history` |
| usage_status.rs | `usage_status` |
| worktree_tools.rs | `worktree_create`, `worktree_diff`, `worktree_list`, `worktree_remove` |
