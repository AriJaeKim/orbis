# Orbis Feature Catalog

Generated from repository source and the 16 domain shards under `docs/catalog/domains/`. Some capabilities depend on build flags, configuration or access. See the [Architecture Map](ARCHITECTURE_MAP.md) for dispatch, storage and system topology.

## Executive Feature Summary

| Surface | Count |
| --- | --- |
| Workspace crates | 11 |
| API route families | 76 |
| API paths | 324 |
| API operations (excluding HEAD) | 412 |
| MCP tools | 77 |
| CLI commands | 21 |
| Web tabs | 4 |
| Settings groups | 76 |
| Tauri commands | 79 |
| Desktop views | 8 |
| Desktop panels | 35 |
| Hook modes | 16 |
| Curated loops | 16 |
| Mobile shells and screens | 6 |
| Daemon stores (registered) | 149 |

Workspace · `fw-auth`, `fw-cli`, `fw-contract`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-http-proto`, `fw-mcp`, `fw-meters`, `fw-ml-onnx`, `fw-workspace-hack`

Route families follow the architecture map. Each namespace groups single-segment paths under `(root)`. Braces mark dynamic path segments. Each method and path pair counts once. The tables below group paths by task.

## Feature Reality Scorecard & Open Gaps

These counts describe source wiring. Deployment and runtime behavior require separate checks. Each surface counts once per inventory. Tauri commands need registration and a reachable literal call (including known bridges). Caller-only names indicate drift. API families need dispatch and a client request for each client-facing literal or prefix. A prefix match does not establish use of each action or HTTP method. Mixed coverage is partial. A settings group needs a bound control, which can act locally. Dynamic calls can be missed. Hook modes need shim dispatch, compatible CLI events, matching config consumption, an authenticated handler, a mounted editor and custom creation. Curated loops need a resolved Rust prompt, persisted opt-in, authenticated editing and custom creation, and a scheduler that collects due work and executes prompts. Record-only dispatch cannot qualify. Legacy includes duplicate controls and aliases that may still serve callers.

Found client requests for **274 of 278** distinct literals or dynamic prefixes across the full API. **35 of 35** desktop panels have reachable mounts before behavioral overrides. Uncalled same-`Resource` compatibility aliases (excluded from caller counts): /v1/dashboard → /v1/dashboard/snapshot, /v1/models → /v1/models/catalog. Static checks determine **407** entries. Manifest overrides determine **7** entries.

| Surface | Live & Wired | Built / Unwired | Partially Wired / Drifted | Dead / Legacy | Total |
| --- | --- | --- | --- | --- | --- |
| API route families | 71 | 1 | 4 | 0 | 76 |
| MCP tools | 77 | 0 | 0 | 0 | 77 |
| CLI commands | 21 | 0 | 0 | 0 | 21 |
| Web tabs | 4 | 0 | 0 | 0 | 4 |
| Settings groups | 75 | 0 | 1 | 0 | 76 |
| Tauri commands | 79 | 0 | 0 | 0 | 79 |
| Desktop views | 7 | 1 | 0 | 0 | 8 |
| Desktop panels | 34 | 0 | 1 | 0 | 35 |
| Hook modes | 16 | 0 | 0 | 0 | 16 |
| Curated loops | 16 | 0 | 0 | 0 | 16 |
| Mobile shells and screens | 5 | 1 | 0 | 0 | 6 |
| **Total** | 405 | 3 | 6 | 0 | 414 |

<details><summary>Per-surface status matrix (API families omit the leading slash)</summary>

| Surface | Status | Entries |
| --- | --- | --- |
| API route families | Live & Wired | `v1/adhoc`, `v1/analytics`, `v1/approvals`, `v1/auth`, `v1/auto`, `v1/backlog`, `v1/blackboard`, `v1/coach`, `v1/colab`, `v1/connectors`, `v1/cores`, `v1/custom-scripts`, `v1/cutover`, `v1/dashboard`, `v1/delegates`, `v1/delegation`, `v1/devices`, `v1/diagnostics`, `v1/dispatch`, `v1/events`, `v1/experiments`, `v1/export`, `v1/feature-requests`, `v1/file-policy`, `v1/fleet`, `v1/glasses`, `v1/hook-modules`, `v1/hook-timers`, `v1/hooks`, `v1/hygiene`, `v1/import`, `v1/integrations`, `v1/license`, `v1/local-llm`, `v1/mcp`, `v1/media`, `v1/memory-files`, `v1/merge-train`, `v1/messages`, `v1/models`, `v1/onboarding`, `v1/pack-removals`, `v1/packs`, `v1/pairing`, `v1/peers`, `v1/preview`, `v1/projects`, `v1/prompt`, `v1/prs`, `v1/push`, `v1/rag`, `v1/regression`, `v1/review-process`, `v1/reviews`, `v1/runtime-requests`, `v1/secrets`, `v1/slot-refill`, `v1/standalone`, `v1/sync`, `v1/tailscale`, `v1/team`, `v1/telemetry`, `v1/threads`, `v1/token-efficiency`, `v1/traces`, `v1/turns`, `v1/ui`, `v1/updater`, `v1/wake`, `v1/workspace`, `v1/worktrees` |
| API route families | Built / Unwired | `v1/harness` |
| API route families | Partially Wired / Drifted | `v1/(root)`, `v1/loops`, `v1/providers`, `v1/schedules` |
| MCP tools | Live & Wired | `backlog_claim`, `backlog_claim_next`, `backlog_complete`, `backlog_heartbeat`, `backlog_release`, `blackboard_ack`, `blackboard_post`, `blackboard_read`, `ci_logs`, `ci_rerun`, `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `create_threads`, `delegate_task`, `device_action`, `device_list`, `device_screenshot`, `dispatch_evaluate`, `dispatch_t3`, `environment_link`, `fetch_url`, `html_preview`, `html_render`, `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify`, `link_pull_request`, `mcp_server_update`, `message_ack`, `message_poll`, `message_send`, `orchestrator_capabilities`, `pace_status`, `pr_list`, `preview_open`, `preview_screenshot`, `preview_snapshot`, `preview_status`, `project_memory_delete`, `project_memory_list`, `project_memory_upsert`, `project_rules`, `queue_status`, `rag_document`, `rag_search`, `request_secret`, `roster_status`, `schedule_delete`, `schedule_list`, `schedule_notepad`, `schedule_task`, `task_cancel`, `task_list`, `task_status`, `team_gate`, `theme_set`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send`, `unlink_pull_request`, `unwatch_pull_request`, `usage_history`, `usage_status`, `watch_pull_request`, `worktree_create`, `worktree_list`, `worktree_remove` |
| CLI commands | Live & Wired | `auth`, `backlog`, `colab`, `compact-output`, `completions`, `config`, `demo`, `diagnostics`, `doctor`, `harness`, `hooks`, `license`, `onboard`, `ops`, `pace`, `providers`, `status`, `token-efficiency`, `update`, `version`, `watch` |
| Web tabs | Live & Wired | `chats`, `fleet`, `home`, `work` |
| Settings groups | Live & Wired | `Account Watch`, `App & Connection`, `Auto Mode Policy & Routing Matrix`, `Auto Task Delegation`, `Automation Blueprints`, `Backgrounds & Local Wallpaper`, `Built-in SVG Avatars (Zero External URLs)`, `Check this computer`, `Connect a page to Orbis`, `Connected browsers and phones`, `Context Lifecycle & Clear/Restore`, `Custom Color Pickers`, `Custom Harnesses`, `Customizability Prompt`, `Diagnostics & Reset`, `Drawer Swipes`, `Engine Limits & Refill`, `Experience Presets`, `FW Review Process`, `File Visibility & Access`, `Font Size`, `Guide & Help`, `Hook Timers & Custom Scripts`, `Import & Export`, `Improvement & 24/7 Autopilot Loops`, `Install / Connect Your Own Core`, `Interface Style`, `License & Build`, `Live Background & Wallpaper`, `Live Subsystem JSON Inspector`, `Local Engine Core (Bundled or Custom Daemon)`, `Login & Remote Access`, `MCP Servers`, `Main Console`, `Menu Size`, `Model + Effort Routing`, `Model Drift`, `Model catalog & runtime checks`, `Multi-Project Elastic Pools`, `OSS reuse`, `Opt-In Companion Widget`, `Orbis Display & Nodes`, `Orbis Ring Order`, `Overview Blocks`, `Overview Compute & Provider Cards`, `PR Watch & CI Logs`, `Peer Nodes`, `Per-Provider Granularity`, `Phone Settings`, `Pick a project folder & start`, `Polymath Packs`, `Pro Operator Envelope`, `Pro Routing Rules`, `Prompt Budget`, `Provider & Compute Blocks`, `Providers & Models`, `Quick Jump & Live Commands`, `RAG Engine Type`, `Reply defaults`, `Reset Layout (Per Page)`, `Restart Daemon`, `Safety & Hooks`, `Saved Model Preference`, `Saved Themes`, `Schedule Incidents`, `Subscription Optimization`, `T3 Code`, `Theme Presets`, `Theme Studio`, `Thread Mailbox`, `Turn Events`, `Universal Providers (+ Add Any Provider)`, `User Cores`, `Vibe a Theme`, `Write Scan Waivers` |
| Settings groups | Partially Wired / Drifted | `Quick Connect` |
| Tauri commands | Live & Wired | `activate_license_token`, `check_update_manifest`, `daemon_ack_message`, `daemon_append_thread_message`, `daemon_cancel_delegate`, `daemon_change_peer_config`, `daemon_change_thread`, `daemon_change_thread_context`, `daemon_clear_thread`, `daemon_close_events`, `daemon_create_delegate`, `daemon_create_thread`, `daemon_download_media`, `daemon_evaluate_thread_lifecycle`, `daemon_get_balance`, `daemon_get_delegate`, `daemon_get_fleet_peers`, `daemon_get_peers`, `daemon_get_t3_thread`, `daemon_get_thread`, `daemon_get_thread_bookmark`, `daemon_get_thread_health`, `daemon_get_thread_page`, `daemon_get_thread_profile`, `daemon_get_toggles`, `daemon_harness_prompt`, `daemon_list_custom_providers`, `daemon_list_delegate_directory`, `daemon_list_delegates`, `daemon_list_messages`, `daemon_list_projects`, `daemon_list_t3_threads`, `daemon_list_thread_summaries`, `daemon_list_threads`, `daemon_panel_request`, `daemon_patch_thread_profile`, `daemon_patch_toggles`, `daemon_poll_events`, `daemon_prepare_html_preview`, `daemon_probe_media`, `daemon_put_balance_policy`, `daemon_read_image`, `daemon_read_workspace_file`, `daemon_restore_thread_bookmark`, `daemon_save_custom_provider`, `daemon_save_project`, `daemon_save_thread_bookmark`, `daemon_schedule`, `daemon_send_message`, `daemon_steer_thread`, `daemon_stream_events`, `daemon_upload_attachment`, `daemon_web_prompt`, `export_diagnostics_bundle`, `export_diagnostics_report`, `get_daemon_license_status`, `get_daemon_live_view`, `get_dashboard_snapshot`, `get_license_details`, `get_license_status`, `get_orbis_snapshot`, `get_provider_config`, `get_providers_pacing`, `get_token_economics`, `get_update_status`, `import_license_json`, `open_external_url`, `owner_cancel_secret`, `owner_check_approval`, `owner_list_approvals`, `owner_list_secrets`, `owner_login`, `owner_logout`, `owner_respond_approval`, `owner_submit_secret`, `set_provider_pacing_mode`, `start_local_daemon`, `take_deep_link`, `verify_license_token` |
| Desktop views | Live & Wired | `Fleet`, `Flowchart`, `Orbit`, `Overview`, `Panels`, `Safety`, `Timeline` |
| Desktop views | Built / Unwired | `Schedules` |
| Desktop panels | Live & Wired | `AccountWatch`, `AgentBrainPanel`, `ApprovalInboxPanel`, `ByokByoSubPanel`, `CommercialOpsPanel`, `ConnectorsPanel`, `ContextLifecyclePanel`, `ContextWindowPanel`, `FleetGraphPanel`, `HardwareResourceGatesPanel`, `LicenseDiagnosticsPanel`, `LiveChatComposerPanel`, `OrbitConstellationPanel`, `PreToolSettingsPanel`, `ProRoutingPanel`, `ProSafetyHooksPanel`, `ProjectVisualizerPanel`, `ProviderConnectPanel`, `ProviderPacingAndInstallPanel`, `ProvidersPacingPanel`, `QueueBookmarksPanel`, `RagDirectoryPanel`, `RagVisualizerPanel`, `RefillHookPanel`, `RuleBuilderPanel`, `ScheduledTasksPanel`, `TeamCloudCollaborationPanel`, `ThemeStudioPanel`, `ThreadMailboxPanel`, `TimelinePanel`, `TurnEvents`, `UpdatesPanel`, `VisualizerPanel`, `XrealGlassesHudPanel` |
| Desktop panels | Partially Wired / Drifted | `ProPowerPanel` |
| Hook modes | Live & Wired | `auto_refill`, `child_checkpoint`, `dispatch_gate_hook`, `guard_commands`, `guard_paths`, `guard_protected_branches`, `handoff_snapshot`, `lesson_prompt_inject`, `polymath_research`, `post_build_hygiene`, `prompt_cache_guard`, `rag_inject`, `surgical_read_guard`, `usage_hook`, `usage_statusline`, `write_security_scan` |
| Curated loops | Live & Wired | `competitor_parity`, `daemon_meter_health`, `design_cohesiveness_auditor`, `disk_grants_guard`, `dispatch_queue_tick`, `docs_links_hygiene`, `model-capability-calibration`, `morning_review_digest`, `online_research`, `oss_competitor_harvest`, `oss_privacy_security`, `polymath_investigation`, `rag_quality`, `smart_glasses_perf`, `ui_design_guide`, `worktree_cleanup` |
| Mobile shells and screens | Live & Wired | `ConsoleScreen`, `NowScreen`, `SettingsScreen`, `com.fleetwatch.app`, `iOS WebView shell` |
| Mobile shells and screens | Built / Unwired | `cuw.companion` |

</details>

### Open gaps

The [classifier](../tools/feature_reality.py) checks client requests, command and tool dispatch, control bindings and app mounts. [Hook and loop checks](../tools/catalog_wiring.py) report missing links per item. Review the [manifest](feature_reality_manifest.json) when controls change or a behavioral gap closes. Each override requires a registered route or an exact source excerpt. Remove the override after verifying the fix.

| Surface | Affected entries | Evidence and follow-up |
| --- | --- | --- |
| API route families | `v1/harness` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Confirm the native harness is enabled for prompt execution. |
| API route families | `v1/schedules`, `v1/loops` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Distinguish enrollment, recording and actual execution. |
| Settings groups | `Quick Connect` | [02-init-providers.js](../web/assets/bundles/ux5/02-init-providers.js) · Provider installation requires running the displayed script manually, and per-provider ON/OFF switches (data-fwx-onoff) persist only to browser localStorage. |
| Desktop views | `Schedules` | [daemon_loop.rs](../rust/crates/fw-daemon/src/runtime/daemon_loop.rs) · Requires daemon scheduling to be enabled. The Schedules view shows whether the daemon scheduler is active or disabled. |
| Mobile shells and screens | `cuw.companion` | [MainActivity.java](../android/src/cuw/companion/MainActivity.java) · Standalone link launcher. |
| Desktop panels | `ProPowerPanel` | [oss_reuse.rs](../rust/crates/fw-daemon/src/oss_reuse.rs) · Worktree scans, pruning, updater controls and the air-gap preference are live. air_gap_mode restricts the oss_reuse search directive to local only (oss_reuse.rs) and does not block cloud provider dispatch. Build rollback is a preview. |

### Known scope limits & local-only controls

Source-verified behavioral notes tracked in [feature_reality_manifest.json](feature_reality_manifest.json) for controls whose UI is mounted/bound locally while full daemon wiring or cleanup remains follow-up work.

| Surface | Affected entries | Audit classification | Evidence and scope limit |
| --- | --- | --- | --- |
| Desktop panels | `HardwareResourceGatesPanel` | Partially Wired / Drifted | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Disk, parallel runs, PR caps and Tailscale persist; RAM, CPU and core overrides are unsupported on the daemon. |
| Desktop panels | `ProRoutingPanel` | Partially Wired / Drifted | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · The desktop editor preserves existing Pro rules but cannot edit their fallback chains or offload targets, queue depth or hourly limits. |
| Desktop panels | `AgentBrainPanel` | Partially Wired / Drifted | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · MCP servers, agent files and skill settings save to the daemon; Coach decisions and memory notes stay local. |
| Desktop panels | `ProjectVisualizerPanel` | Partially Wired / Drifted | [panelRegistry.tsx](../desktop/src/panelWorkbench/panelRegistry.tsx) · Shows the newest daemon project and its open threads; the queue stays empty. |
| Settings groups | `Saved Model Preference` | Built / Unwired | [05-default-providers-catalog.js](../web/assets/bundles/dashboard/05-default-providers-catalog.js) · Saves state.defaultModel to browser localStorage only; no composer, router or prompt sender reads it. |
| Settings groups | `Customizability Prompt` | Partially Wired / Drifted | [49-minimized-storage-key.js](../web/assets/bundles/dashboard/49-minimized-storage-key.js) · applyCustomCommand mutates local-only state without daemon API calls. |
| Settings groups | `Provider & Compute Blocks`, `Overview Compute & Provider Cards` | Partially Wired / Drifted | [47-handle-overview-block-toggle-click.js](../web/assets/bundles/dashboard/47-handle-overview-block-toggle-click.js) · Adding or removing a custom provider writes /v1/providers/custom. Its load and status are typed by hand, and row order and visibility stay in this browser. |
| Settings groups | `Install / Connect Your Own Core`, `Local Engine Core (Bundled or Custom Daemon)` | Partially Wired / Drifted | [08-render-pro-env-settings.js](../web/assets/bundles/dashboard/08-render-pro-env-settings.js) · Verifies an endpoint through /v1/health, or a path through the daemon, and labels it verified but not active. The page keeps using its own daemon. |
| Settings groups | `Safety & Hooks` | Partially Wired / Drifted | [index.html](../web/index.html) · Settings Engine hook switches save only to browser localStorage; live daemon guard switches live on the Monitor / Safety tab. |
| Settings groups | `Pro Operator Envelope` | Partially Wired / Drifted | [46-target-btn.js](../web/assets/bundles/dashboard/46-target-btn.js) · RAM/CPU/heavy-jobs, PQ TLS and Disk/Tailscale persist to the daemon, but compute fleet chips and openPrCap save to localStorage only and auto heavy-jobs coerces to 2. |
| MCP tools | `request_secret` | Partially Wired / Drifted | [owner.rs](../rust/crates/fw-auth/src/auth_store/owner.rs) · OS owner confirmation is unavailable in this build. Without a confirmed owner the daemon refuses the request at once with 503 owner_confirmation_unavailable. |
| API route families | `v1/secrets` | Partially Wired / Drifted | [owner.rs](../rust/crates/fw-auth/src/auth_store/owner.rs) · OS owner confirmation is unavailable in this build. Without a confirmed owner a new prompt is refused with 503 owner_confirmation_unavailable, and nobody can list, answer or cancel one. |
| API route families | `v1/auth` | Partially Wired / Drifted | [owner.rs](../rust/crates/fw-auth/src/auth_store/owner.rs) · POST /v1/auth/init needs OS owner confirmation, which is unavailable in this build. GET /v1/auth/status reports this as owner_confirmation_available, and the login card shows the terminal setup steps. The other auth routes work. |
| Tauri commands | `owner_list_approvals`, `owner_respond_approval`, `owner_check_approval`, `owner_list_secrets`, `owner_submit_secret`, `owner_cancel_secret` | Partially Wired / Drifted | [owner.rs](../rust/crates/fw-auth/src/auth_store/owner.rs) · OS owner confirmation is unavailable in this build, so no desktop session can pass the owner gate and these commands are refused. |

## Core Platform & Control Plane

| Capability | API entry points |
| --- | --- |
| Account Watch | `/v1/x-watch` |
| Attachments & transcription | `/v1/attachments`, `/v1/transcribe` |
| Authentication & sessions | `/v1/auth/init`, `/v1/auth/login`, `/v1/auth/logout`, `/v1/auth/reset`, `/v1/auth/status`, `/v1/devices`, `/v1/devices/{id}/action`, `/v1/devices/{id}/screenshot` |
| Browser pairing (origin-bound) | `/v1/pairing/approve`, `/v1/pairing/begin`, `/v1/pairing/device`, `/v1/pairing/disconnect`, `/v1/pairing/sessions` |
| Build hygiene | `/v1/hygiene/config`, `/v1/hygiene/run`, `/v1/hygiene/status` |
| Connectors | `/v1/connectors`, `/v1/connectors/{id}/test` |
| Diagnostics & health | `/v1/diagnostics/binaries`, `/v1/diagnostics/export`, `/v1/doctor`, `/v1/health`, `/v1/ready`, `/v1/status`, `/v1/telemetry/resources` |
| Feature requests & backlog | `/v1/backlog`, `/v1/backlog/bookmarks`, `/v1/backlog/claim-next`, `/v1/backlog/propose`, `/v1/backlog/split-slice`, `/v1/backlog/status-summary`, `/v1/backlog/{id}/claim`, `/v1/backlog/{id}/close`, `/v1/backlog/{id}/complete`, `/v1/backlog/{id}/dismiss`, `/v1/backlog/{id}/heartbeat`, `/v1/backlog/{id}/promote`, `/v1/backlog/{id}/release`, `/v1/feature-requests`, `/v1/feature-requests/{id}` |
| Fleet & dashboard | `/v1/dashboard`, `/v1/dashboard/snapshot`, `/v1/fleet/peers`, `/v1/fleet/threads`, `/v1/live` |
| Import & export | `/v1/export/configs-md`, `/v1/export/info`, `/v1/import/service` |
| Licensing | `/v1/license`, `/v1/license/import` |
| Local thread images | `/v1/media/local`, `/v1/media/probe` |
| Merge train | `/v1/merge-train/build`, `/v1/merge-train/plan` |
| OBP/1 WebSocket | `/v1/sync/stream` |
| PR watch & CI logs | `/v1/prs`, `/v1/prs/links`, `/v1/prs/links/{id}`, `/v1/prs/settings`, `/v1/prs/watch`, `/v1/prs/watch/{id}`, `/v1/prs/{id}/ci-logs`, `/v1/prs/{id}/ci-rerun` |
| Preview | `/v1/preview/fetch`, `/v1/preview/html/prepare`, `/v1/preview/html/validate`, `/v1/preview/open`, `/v1/preview/screenshot`, `/v1/preview/snapshot`, `/v1/preview/status` |
| Private push alerts | `/v1/push/register`, `/v1/push/unregister` |
| Runtime switches & capabilities | `/v1/capabilities`, `/v1/toggles` |
| SSE events | `/v1/events/stream`, `/v1/prompt/trace` |
| Secrets request flow | `/v1/secrets/pending`, `/v1/secrets/request`, `/v1/secrets/{id}/cancel`, `/v1/secrets/{id}/consume`, `/v1/secrets/{id}/submit` |
| Smart glasses HUD | `/v1/glasses/hud` |
| Standalone cutover | `/v1/cutover/readiness`, `/v1/cutover/safe-console-check`, `/v1/standalone/cutover` |
| Tailscale & Serve proxy | `/v1/tailscale/status` |
| Team & cloud collaboration | `/v1/team/invite`, `/v1/team/role`, `/v1/team/roster` |
| UI theme & display | `/v1/ui/theme` |
| Updater & rollback | `/v1/updater/check`, `/v1/updater/remove`, `/v1/updater/restart-cancel`, `/v1/updater/restart-force`, `/v1/updater/restart-when-idle`, `/v1/updater/restore`, `/v1/updater/status` |
| Workspace files & Git | `/v1/workspace/file`, `/v1/workspace/git`, `/v1/workspace/tree` |
| Worktrees | `/v1/worktrees`, `/v1/worktrees/prune`, `/v1/worktrees/{id}`, `/v1/worktrees/{id}/diff` |

**Zero Re-Pairing (Live & Wired).** Mobile exchanges the daemon token for an encrypted, individually revocable device key that expires after 90 idle days. Linked peers renew sessions with Ed25519 signatures. Browsers check saved sessions and report when verification is inconclusive. (#860)

**Authentication & browser pairing** · Live & Wired. Local sessions, origin-bound browser pairing and Tailscale Serve proxy status share the authenticated daemon control plane. The phone app exchanges its pairing token for its own key, which survives restarts and updates until it is disconnected in Settings or unused for 90 days. `fleet-watch auth init` turns on login from the terminal. Browser setup needs an operating-system owner confirmation that this build does not have, so the login card shows the terminal steps instead.

**Secret prompts & desktop owner commands** · Partially Wired / Drifted. OS owner confirmation is unavailable in this build, so nobody can become the confirmed owner who answers a prompt. `POST /v1/secrets/request` and the MCP tool `request_secret` are therefore refused at once: the daemon returns `503 owner_confirmation_unavailable` before it creates a prompt or takes one of the eight waiter slots. The owner gate still refuses the pending, submit and cancel routes and the desktop commands `owner_list_approvals`, `owner_respond_approval`, `owner_check_approval`, `owner_list_secrets`, `owner_submit_secret` and `owner_cancel_secret`.

**Private push alerts** (Live & Wired). Register via POST with `device_id`, `endpoint_url` and `token`. To unregister, POST just `device_id` to the unregister route. Use the operator bearer with a named registration or a device key with its pairing ID or `self`. Mobile users can paste a private HTTPS endpoint under the Push alerts section of System. The daemon sends only a random event ID and severity on ESTOP activation, new high-risk or critical approvals, and critical memory pressure. The owner can set `ORBIS_PUSH_TAILNET_RELAYS` to a JSON array of exact [host, port] pairs at startup. On Android, pair the phone under System with the daemon bearer. The app then registers its UnifiedPush endpoint with that daemon, and removes it when push is turned off.

**Build hygiene** · Live & Wired. [Preview and enable cleanup](WORKTREE_HYGIENE.md) for merged agent checkouts and idle Cargo targets. The daemon checks disk pressure and accepts authenticated post-build sweeps from the optional PostToolUse hook.

**Restart when idle** · Live & Wired. Use Settings > Restart Daemon or `fw-daemon --restart-when-idle [--deadline-s N]`. The daemon refuses new work with 503 `daemon_draining`, waits for running work, then restarts. At the deadline (120 seconds by default) it accepts work again unless the request chose to restart. `GET /v1/updater/status` reports what is still running and the result of the last restart.

**Stable update channel** · Live & Wired. Update notices and signed program-slot selection use one [release-channel policy](../rust/crates/fw-daemon/src/release_channel.rs). Production uses only the stable channel. It rejects drafts, GitHub prereleases, invalid SemVer, SemVer prerelease versions and tags with development markers such as `dev`, `nightly`, `rc`, `beta` or `preview` before ranking or display. Notices are cached per repository and channel in `updater-channel-notices.json`, and a cached notice is shown only while it is still eligible. A dev channel exists in code, but no setting selects it.

**Windows install rollback** · Live & Wired. [install.ps1](../install.ps1) checks the archive for all required binaries before replacing files. If a copy fails, it attempts to restore backups and remove new files in reverse order. It reports rollback failures and stops the install.

**POSIX install rollback** · Live & Wired. On macOS and Linux, [install.sh](../install.sh) stages the release under an exclusive install lock and checks the installed CLI version before committing. On failure it restores previous files and removes new files. If a backup is unavailable, it leaves the affected destination in place and reports the recovery path.

**GET /v1/diagnostics/binaries** · Live & Wired. Run `fleet-watch ops diagnostics-binaries` to inspect the daemon and its three sibling executables over the authenticated local API. Each row reports the path, presence, SHA-256, embedded commit, and clean flag. The daemon row also reports the running commit and whether its path and clean build frame match the installed daemon. Unknown observations are null. `all_match` requires four matching clean commits. Supply `ORBIS_BUILD_COMMIT` and `ORBIS_BUILD_CLEAN=1` for a verified clean build.

**Installation diagnostics** · Live & Wired. [rust_live_doctor.py](../tools/rust_live_doctor.py) masks home paths in JSON unless you pass `--show-local-paths`. The optional `--probe-daemon` check reads the loopback readiness endpoint with one deadline and rejects truncated responses. GET /v1/doctor reports SHA-256 chain verification for emergency stops and operator actions under [audit_chain](ERROR_CODES.md). The separate [cutover smoke test](../tools/rust_live_cutover_smoke.py) requires nonempty `UserPromptSubmit` context from its synthetic usage fixture.

**Release patch verification** · Live & Wired. [Release builds](../tools/release.py) verify the previous manifest before reusing its history. [build_patch](../tools/release_archives.py) refuses a base archive if its signed identity is missing or the archive does not match.

**Local Git reads** · Live & Wired. Workspace context and worktree listings read local Git data through gix. A broken linked checkout does not hide healthy checkouts.

**Fleet peer routing** · Live & Wired. Peer discovery reads Tailscale LocalAPI. The balancer compares two eligible peers using peak EWMA latency, outstanding work and relay cost.

**Native mobile host switching** · Live & Wired. Switch between saved daemon profiles, read cached threads offline and review held prompts before replay. Each host has a separate local history.

With PR watching enabled, call `watch_pull_request` with `url` and `thread_id`. The daemon persists the watch and wakes that thread on check pass or failure, a merge conflict, a new review, merge or closure. Check, conflict and review wakes persist in `pr-wake-events.json`, so a restart delivers each once. A watch with `thread_id` also links the PR to that thread; the link stays listed by `pr_list` after unwatch or merge. `link_pull_request` adds a link without polling; `unlink_pull_request` and the PR Watch panel remove it. Use the returned `id` for `ci_logs`, `ci_rerun` or `unwatch_pull_request`. `ci_rerun` allows one rerun per run and head commit, then drafts a repair. The [PR Watch panel](../web/assets/pr_watch_panel.js) shows polling status and failure logs. Enable or disable polling in Settings → PR Watch & CI Logs. The primary daemon saves `pr_watch.enabled` and applies it immediately.

**Merge train v2** · Live & Wired. `fleet-watch ops merge-train-plan` orders candidate PRs that combine without a conflict. `merge-train-build` combines the plan into one unreferenced commit, checks it for leftover conflict markers and drops the PRs that fail. Bounded parallel checks and bisection isolate failures, including combinations of changes. Run CI separately. PRs that collide only in generated files stay in, and the answer lists the generators to run. Nothing is merged or pushed. Requires PR watching and worktrees.

**Task claims across computers** · Live & Wired. One Main computer grants timed leases on backlog tasks through HTTP, five `backlog_*` MCP tools and `fleet-watch backlog`. A lost claim returns HTTP 409 with the holder. If Main is unreachable, the request fails and no local lease is created. Overlapping file scopes in one project are not leased together. Web and Desktop show the holder, the remaining time and **Force Release**. See [Peer computers](PEER_NODES.md).

**Research proposal review before runnable backlog** · Live & Wired. `POST /v1/backlog/propose` stages incoming proposals with status `proposed` and deduplicates existing entries; proposals stay out of runnable claims and project queues until reviewed via `POST /v1/backlog/{id}/promote` or `POST /v1/backlog/{id}/dismiss` in [backlog intake](../rust/crates/fw-daemon/src/backlog/intake.rs) and the [Backlog panel](../web/assets/backlog_panel.js).

**Backlog cursor pages** · Live & Wired. `GET /v1/backlog` accepts `cursor` or `offset`, not both, and returns `next_cursor` when more items match. The [cursor](../rust/crates/fw-daemon/src/backlog/snapshot.rs) encodes rank, priority and sequence, so the next page starts after the last returned item even if that item was deleted, and SQLite reads index-ordered ranges instead of skipping rows. Offset paging still works, and the web Backlog panel still pages by offset.

**Account Watch** · Live & Wired. Use Settings > Account Watch to add accounts, edit feeds, change polling intervals and edit the triage instructions. The first poll records existing posts. New alerts wait in the saved configuration until the target thread’s inbox accepts the batch. Restarting retries the same batch without fetching those posts again. Auto threads with **Always delegate while on** enabled can send up to 16 posts to a local read-only research worker. The thread saves a receipt with the run ID for Workers. After an interruption, Orbis checks the reserved worker before retrying. When confirmation is required, Orbis holds the posts and retries any missing notification for the original request. Review it, then send a message in the thread to handle the posts inline.

**Network activity** · Live & Wired. The PeerThreads sidebar in desktop and web chat shows linked computers, read-only native history and follow-ups for T3 threads. Open Fleet on the web or Devices & Mesh on desktop to see active T3 threads, daemon prompts and delegates grouped by computer. The daemon reads linked computers once per five seconds at most. Unavailable computers have no count. Service sharing must be enabled on both sides. Web pauses polling when Fleet is inactive or the page is hidden and refreshes on return.

**Desktop window and recovery** · Live & Wired. Closing the [desktop window](../desktop/src-tauri/src/window_shell.rs) hides it when the Windows or macOS tray is ready. On Linux, closing quits. Periodic refresh pauses while hidden and resumes on return. The app offers a daemon recovery card and records the latest redacted panic locally in `desktop-last-panic.txt`.

**Android reconnect** · Live & Wired. The `com.fleetwatch.app` shell rechecks connectivity on VPN and network changes. [MainActivity](../android/fw-app/src/com/fleetwatch/app/MainActivity.java) also probes saved servers after a transport failure on the same network. Certificate and HTTP errors do not trigger that retry.

**Rich media, HTML previews & artifact cards** · Live & Wired. The daemon probes and streams verified local images, audio, video, PDFs and documents through /v1/media/probe and /v1/media/local, prepares sandboxed HTML previews through /v1/preview/html/prepare, and serves workspace text previews up to 128 KiB through /v1/workspace/file. Web chat, Desktop and Expo mobile render image galleries with a lightbox, media players, attachment cards, sandboxed HTML preview cards and workspace artifact cards. Desktop streams media through Tauri’s orbis-media:// protocol with HTTP Range requests.

**Desktop Home cockpit & 1-click quick access** · Live & Wired. [HomeCockpit](../desktop/src/components/home/HomeCockpit.tsx) renders a high-signal desktop Home overview with live host load, PR gate, local LLM and pacing cards plus 1-click navigation into workbench panels and settings while preserving mount state across Home transitions.

**Theme-derived UI styles** · Live & Wired. Both [Desktop](../desktop/src/components/glass-theme/interfaceStyle.ts) and [Web](../web/assets/bundles/dashboard/14-apply-theme-palette-vars.js) derive all four interface styles from the active theme palette so switching UI style preserves the selected theme colors and surface tokens.

**Desktop push event stream** · Live & Wired. Desktop subscribes to daemon events through the `daemon_stream_events` Tauri command and a Tauri `Channel`. A [background worker](../desktop/src-tauri/src/daemon_client/event_channel.rs) holds one loopback SSE connection and pushes event batches, end-of-stream or sanitized errors to the webview. A new stream cancels the previous one, and `daemon_close_events` stops it. After an error or end-of-stream, the app reconnects with backoff from the last applied event ID. `stream_reset`, `lagged` and `resnapshot_required` trigger a fresh thread and delegate snapshot. A hidden window closes the stream unless a reply is still arriving. `daemon_poll_events` remains registered for existing callers.

**Mobile drafts & outbox** · Live & Wired. Expo Mobile saves each thread's unsent draft, including uploaded file IDs, to local SQLite for the current host. Drafts survive restarts and host switches. A draft is removed when it is cleared or queued, or when its host is removed or the host address changes. Queuing a message deletes its draft in the same transaction. If a message cannot be queued, the thread keeps a recovery notice with the original text. Every message is written to SQLite before the first request, and only one prompt and one ordered steer are in flight per thread. Reconnecting starts a new delivery epoch, so a delayed message cannot steer a later turn. See [threadOutbox.ts](../mobile/src/screens/threadOutbox.ts).

Source · [tailscale](../rust/crates/fw-daemon/src/tailscale.rs), [secrets_prompt](../rust/crates/fw-daemon/src/secrets_prompt.rs), [updater](../rust/crates/fw-daemon/src/updater.rs), [sse](../rust/crates/fw-daemon/src/sse.rs), [pr_watch](../rust/crates/fw-daemon/src/pr_watch.rs), [merge_train](../rust/crates/fw-daemon/src/merge_train.rs)

## Multi-Agent Orchestration & Routing

| Capability | API entry points |
| --- | --- |
| 24/7 improvement loops | `/v1/loops/catalog`, `/v1/loops/toggle` |
| Auto-delegation & resource guards | `/v1/auto/classify`, `/v1/auto/policy`, `/v1/delegates`, `/v1/delegates/{id}`, `/v1/delegates/{id}/cancel`, `/v1/delegates/{id}/logs` |
| Coach lessons (L2.5) | `/v1/coach/lessons`, `/v1/coach/lessons/propose`, `/v1/coach/lessons/verify`, `/v1/coach/tick` |
| Collab blackboard | `/v1/blackboard`, `/v1/blackboard/ack` |
| Custom cores | `/v1/cores`, `/v1/cores/template`, `/v1/cores/verify`, `/v1/cores/{id}`, `/v1/cores/{id}/duplicate` |
| Custom harnesses | `/v1/harness/prompt`, `/v1/harnesses` |
| Dispatch evaluation & ledger | `/v1/dispatch/evaluate`, `/v1/dispatch/ledger`, `/v1/dispatch/t3` |
| Experiments | `/v1/experiments`, `/v1/experiments/settings`, `/v1/experiments/{id}`, `/v1/experiments/{id}/record-epoch` |
| Global emergency stop | `/v1/estop` |
| MCP servers | `/v1/mcp`, `/v1/mcp/servers`, `/v1/mcp/servers/{id}` |
| Model drift | `/v1/models/drift`, `/v1/models/drift/catalog`, `/v1/models/drift/catalog/ack`, `/v1/models/drift/config`, `/v1/models/drift/outcome` |
| Multi-provider adapters & models | `/v1/local-llm/config`, `/v1/local-llm/start`, `/v1/local-llm/status`, `/v1/local-llm/stop`, `/v1/models`, `/v1/models/catalog`, `/v1/models/probe`, `/v1/models/refresh`, `/v1/models/registry`, `/v1/models/registry/probe`, `/v1/models/registry/{id}`, `/v1/providers`, `/v1/providers/auth`, `/v1/providers/capabilities`, `/v1/providers/codex-api`, `/v1/providers/custom`, `/v1/providers/custom/{id}`, `/v1/providers/eval`, `/v1/providers/ingest`, `/v1/providers/outcome`, `/v1/providers/script`, `/v1/providers/test` |
| Polymath Packs | `/v1/pack-removals`, `/v1/pack-removals/{id}`, `/v1/packs`, `/v1/packs/{id}`, `/v1/packs/{id}/export`, `/v1/packs/{id}/waivers` |
| Prompt router, steering & queue | `/v1/adhoc`, `/v1/adhoc/{id}`, `/v1/clarify`, `/v1/prompt`, `/v1/prompt/budget`, `/v1/prompt/history`, `/v1/prompt/steer` |
| Schedules | `/v1/schedules`, `/v1/schedules/blueprints`, `/v1/schedules/blueprints/{id}`, `/v1/schedules/blueprints/{id}/instantiate`, `/v1/schedules/incidents`, `/v1/schedules/incidents/{id}`, `/v1/schedules/preview`, `/v1/schedules/{id}`, `/v1/schedules/{id}/notepad`, `/v1/schedules/{id}/run`, `/v1/schedules/{id}/runs/{run}/artifact` |
| Shared skills | `/v1/skills` |
| Slot refill & elastic pools | `/v1/slot-refill/pools` |
| T3 SQLite reads & CLI delivery | `/v1/integrations/t3`, `/v1/integrations/t3/attachments/{id}`, `/v1/integrations/t3/outputs`, `/v1/integrations/t3/quota-source`, `/v1/integrations/t3/threads`, `/v1/integrations/t3/threads/{id}`, `/v1/integrations/t3/threads/{id}/messages/{message_id}`, `/v1/integrations/t3/threads/{id}/send` |
| Thread mailbox | `/v1/messages`, `/v1/messages/dead-targets`, `/v1/messages/dead-targets/clear`, `/v1/messages/deliveries`, `/v1/messages/deliveries/{id}/discard`, `/v1/messages/deliveries/{id}/replay`, `/v1/messages/loop-guard`, `/v1/messages/{id}/ack` |
| Threads & output | `/v1/thread-output`, `/v1/threads`, `/v1/threads/import-handoff`, `/v1/threads/{id}`, `/v1/threads/{id}/archive`, `/v1/threads/{id}/bookmark`, `/v1/threads/{id}/clear`, `/v1/threads/{id}/context`, `/v1/threads/{id}/handoff`, `/v1/threads/{id}/health`, `/v1/threads/{id}/interrupt`, `/v1/threads/{id}/lifecycle/evaluate`, `/v1/threads/{id}/messages`, `/v1/threads/{id}/profile`, `/v1/threads/{id}/restore`, `/v1/threads/{id}/tail` |
| Trace & subagent history | `/v1/traces`, `/v1/traces/policy`, `/v1/traces/{id}` |
| Turn events | `/v1/turns/events`, `/v1/turns/settlement` |
| Wake delivery | `/v1/wake/delivery`, `/v1/wake/inbox`, `/v1/wake/poll`, `/v1/wake/status` |

**Global emergency stop** · Live & Wired. Use the local API bearer to POST an optional JSON `reason` to the ESTOP endpoint. GET reports the pause and DELETE resumes admission. The daemon checks `<state_dir>/ESTOP` before scheduled runs, prompts, dispatch, peer work, delegates, wake polls, verification, CI reruns, provider tests and scripts, local model starts, Colab starts and Coach ticks. The pause also blocks live Clarify prompts, device actions, device and preview screenshots, RAG syncs and rebuilds, provider ingestion and evaluation, and refill advice. MCP `team_gate` holds dispatch while paused. Feature requests, account-watch prompts and mailbox deliveries stay queued. T3 handoff resumes pause. API changes notify SSE subscribers to refresh status. Shared daemons check for changes on each stop check. Due hook timers wait for resume. API pauses also set a sibling marker, `.<state_dir_name>.estop-latch`, so replacing the directory and restarting cannot resume work. Use DELETE to clear both files. A missing state directory or unreadable state keeps admission paused. Running work, delivery feedback and status reads continue.

**Peer computers** · Live & Wired. Open Parallel Work Lanes, then Peer computers. Choose providers and generate a single-use code under Settings > Peer Nodes. Enter the private HTTPS address and code or Orbis login on the sender or use environment_link with a code. Link in both directions for reciprocal work. Encrypted links survive restarts. Auto placement can retry confirmed pre-launch failures. Read-only prompts and delegate schedules support auto placement. GET /v1/peers reports capacity and worker metadata. POST /v1/delegates with target_node set to auto and permission_mode set to read_only can place portable tasks from project-free threads. Full Fleet with mesh preference also supports implicit auto placement. Reciprocal per-peer Schedules opt-in enables fenced schedule and backlog takeover after drain or lease expiry. Choose shared projects on the receiver. Send read-only tasks or view results on its peer card. Mirror a T3 thread to one standby. Cancel before stopping. After release, resume manually or opt in to auto-resume. Forget finished checkpoints or let them expire after 30 days. On disconnect, web and Android try saved peers. Use the banner to switch back. See [peer setup](PEER_NODES.md).

**Peer metadata reconciliation** · Live & Wired. Linked computers that share a project reconcile read-only backlog metadata over signed `POST /v1/peers/reconcile`, an alias of `POST /v1/peers?scope=reconcile`. Service sharing and a shared project are required. When a range is too dense for one sketch, the initiator requests SHA-256 fingerprints of both halves and skips halves that match, within 8,192 rounds. Peers whose endpoint rejects the probe fall back to sketches. Each record is validated by key. The reserved `orbis.toggle.v1` namespace accepts only the signed JUnit merge receipt and mutation/drift canary toggles, with boolean or tombstone values. Toggle winners stay in the metadata replica and never change local policy. See [ranges.rs](../rust/crates/fw-daemon/src/peer_reconcile/ranges.rs).

**Main and backup configuration** · Live & Wired. Choose Main, Backup or Worker for each computer in Peer computers on the web or Fleet settings on desktop. Main shares auto routing rules, safety guardrails, slot refill and provider pacing with linked peers. Credentials, account data and local paths are never included. Followers reject changed, stale or conflicting snapshots. Backup serves its last verified copy while Main is offline. Use POST /v1/peers with `set_role` or `sync_config`. GET /v1/peers reports the revision and sync status. See [Main and backup configuration](PEER_NODES.md).

**Config archive preview** · Live & Wired. POST /v1/export/info with `sections` set to `config_archive` to download a signed copy of the current config snapshot, then POST it to /v1/import/service on the same computer to check it. Older revisions are marked stale and nothing is applied. See [Preview a config archive](PEER_NODES.md).

**Signed peer requests** · Live & Wired. Each computer can hold an Ed25519 key and pin the public keys of linked computers. It signs outgoing peer requests and config sync replies. The `peer_verify_mode` toggle is `observe` (default, logs failures) or `require` (refuses unsigned peer sessions and unsigned remote/forwarded bearer requests with HTTP 403 and a reason). Set up with `fleet-watch ops peer-host`, `peer-pin`, `peer-rotate` and `peer-revoke`. There is no web or desktop screen for it yet. See [Signed peer requests](PEER_NODES.md).

**Computer onboarding** · Live & Wired. Set up a computer to accept read-only project work from a linked Main with `fleet-watch onboard discover`, `plan`, `apply` and `verify`, or the onboarding API. You choose the senders, folders, providers and exact models, review a plan and apply that plan. An unfinished or damaged setup denies linked work. `verify` checks the other computer without starting a run. There is no web or desktop wizard yet. See [Set up a new computer](PEER_NODES.md).

**Computer labels** · Live & Wired. Running now, thread rows and thread headers on web and desktop name the computer that runs the work. Thread and delegate API replies carry the same name in the optional `host_name` field.

**Dynamic multi-project elastic worker pools** · Live & Wired. Set each project's minimum, optional maximum, priority, stretching, preferred computers and refill mode (`always` or `burn_until_on_pace`) under Multi-Project Elastic Pools in web Engine settings or the desktop Refill Hook panel. A busy project borrows idle slots. When another project gets work, budgets change and extra workers finish normally. Projects in `burn_until_on_pace` mode only admit new refill starts on providers in explicit `burn` mode or behind weekly pace (`catch_up`), fail closed on `even`, `step_down`, `hold` or unknown weekly posture, and balance across healthy eligible providers by pace deficit and headroom; empty backlogs pause refill with `empty_backlog_paused`. In dispatch and refill, a `catch_up` provider behind weekly pace is picked before providers without burn priority and can run parallel streams while the host has capacity. Priority stops when the pace gap reaches 0 points and returns at -2 points or lower. A daemon restart, a new weekly window, a hold, a mode change, an operator disable or lost telemetry clears that memory, and any gap below 0 then starts priority again. Request filters and quota caps do not clear it. A slower mode on another alias of the provider keeps its streams serial. Automatic worker routing also skips providers at a saved `hard_cap_pct` or inside a saved `reserve_5h_pct`. Automatic refill allows at most two heavy jobs per computer. Computer limits hold new work at a CPU or RAM percentage. An unknown reading also holds new work when a limit is set. GET /v1/slot-refill/pools reports budgets, stretched slots, limits, `empty_backlog_paused` and placement recommendations for local and linked computers. PATCH /v1/toggles saves `project_pools` and `host_guards` in `engine_settings.slot_refill` and preserves saved `refill_mode` values when omitted by older clients. Automatic refill runs implementation tasks locally with `AutoAcceptEdits`. With Full Fleet, it can send eligible portable reviews, audits and research to linked computers. Peer runs are always read-only. Without saved pools, refill keeps its normal target.

**Delegated child checkpoints & relaunch** · Live & Wired. The opt-in `child_checkpoint` hook writes a redacted checkpoint of at most 2,500 tokens when a delegated Claude or Codex child reaches 100,000 context tokens, and asks it to end with `CONTINUE`. The [daemon](../rust/crates/fw-daemon/src/runner/service/checkpoint.rs) verifies the checkpoint, ends the run as `continued` and starts a fresh child in the same worktree with the original task, at most three times per task. The delegates API reports the chain under `checkpoint`. Relaunches need the hook installed and `delegate_runner` enabled. Scheduled, refill, peer-owned, Antigravity and local model runs are excluded.

**Structured results, provider outages & launch gap** · Live & Wired. `POST /v1/delegates` and `delegate_task` accept an optional `output_schema`. A reply that does not match gets one read-only repair attempt. With `usage_limit_recovery` on, a prompt or delegate that failed on a provider outage before doing any work is retried up to seven times within an hour. A delegate waits at most 15 minutes. `prefix_stagger_ms` (default 0) spaces out delegates that start on the same model. See [Delegate results and recovery](DELEGATES.md).

**Always delegate while on** · Live & Wired. Web and Desktop save `auto_delegation.always_delegate` through /v1/toggles. When enabled, eligible thread prompts launch a worker through the [delegate admission path](../rust/crates/fw-daemon/src/delegate_placement.rs). Off keeps the turn inline. Requires a configured delegate runner. Web and Desktop preserve provider pins. Schedules stay separate.

Delegate targets include Claude, Codex and Gemini (Agy). Qwen4/Colibri, Bonsai, Colab and registered loopback HTTP providers receive bounded text only. Text-only requests never fall back to a CLI. Custom CLIs need a loopback text bridge. Add endpoints under Providers and select a worker in Web delegation settings or Desktop Threads.

**Worker routing (Live & Wired).** Workers stop at 85% session or weekly usage. Blind reviews require `author_provider` and `reviewer_family`. When `claude_ml_context_isolation` is enabled, routing excludes Claude from ML context. Eligible models for ML work include Astra 6.3, Neon and Gemini Helium (`gemini-helium`). Auto delegates check ranked alternatives before launch. The `routing` receipt records the selected provider, model, effort, node, mode, reason and failed candidates.

**Auto classification** · Live & Wired. `POST /v1/auto/classify`, Auto prompts, dispatch and slot refill share [category selection](../rust/crates/fw-daemon/src/auto_policy/classification.rs). Standard daemon builds include GLiClass (`onnx-decision`). To opt in, set `FW_DECISION_MODEL_DIR` to a trusted absolute local directory containing `model.onnx` and `tokenizer.json` and `ORT_DYLIB_PATH` to the absolute local ONNX Runtime 1.24+ library. Restart after changes; the daemon caches the first load result. High-risk prompts bypass inference. Missing or incompatible artifacts, uncertain predictions and builds without `onnx-decision` keep deterministic policy rules and report `backend`, `confidence` and `fallback_reason`. Category suggestions cannot relax confirmation, provider restrictions or Claude ML isolation.

**OSS reuse check** · Live & Wired. Settings > General saves `oss_reuse_check` (default on) through /v1/toggles. Implementation and fix workers receive a pre-build search directive. Workers perform the search, locally only in air-gap mode. The daemon does not download code. Set `oss_reuse_licenses` to a nonempty subset of MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC and Unlicense. The [attribution helper](../rust/crates/fw-daemon/src/oss_reuse.rs) returns THANKS.md and NOTICE metadata for exact matches only.

The [Model Drift panel](../web/assets/model_drift_panel.js) reads health, saves thresholds, records observed turns and probes models. Alert acknowledgments last for the browser tab.

**Automatic burn refill (Live & Wired).** Enable provider burn and set a pre-reset window to admit queued work during that window. Active Catch Up can also admit work outside the window. The planner checks fresh usage, five-hour reserves, the 85% worker ceiling and host capacity before launching. Haiku, Luna, Terra, Carbon and Hydrogen cannot take automatic burn slots. The published plan counts workers admitted on the last tick. Reading the plan does not authorize another launch.

**Auto routing (Live & Wired).** Dispatch and scheduled work check model offers, supported effort and minimum capability before ranking. Catch Up prioritizes eligible providers behind pace. Legacy burn settings apply to successor models. Auto prompts check saved models against discovery and use the effort admitted for that model. Scheduled Console preserves Gemini effort suffixes. Direct Auto keeps a supported requested effort on the first attempt. Unpinned Codex research uses Astra 6.3. The [daemon launch guard](../rust/crates/fw-daemon/src/web_host_routes/cli_prompt_effort.rs) checks explicit, saved and fallback `ultra` and `persistent` efforts before CLI launch and again for the model returned by the app-server. A supported model needs an active Codex pre-reset burn window and fresh five-hour and weekly readings below the configured caps and 85%.

**Never hold (Live & Wired).** Select Never hold per provider in pacing settings (`never_hold` via `POST /v1/providers/pacing-mode` or `provider_pacing` in `POST /v1/toggles`). Never hold (slow) (`never_hold_slow`) starts one worker when host occupancy is zero. Never hold (auto) (`never_hold_auto`) runs one worker over pace or near a host limit, several during burn or under pace. All skip meter pacing holds and step-downs. Explicit holds, meter checks and hard caps remain. Select Auto to return to automatic pacing.

**Shared skills & threat patterns (Live & Wired).** Fleet > Skills manages sharing via /v1/skills. `fw-core::threat_patterns` is the single canonical threat-pattern registry shared across [skills_guard](../rust/crates/fw-core/src/skills_guard.rs) and [fw-hooks](../rust/crates/fw-hooks/src/guards/literal/threats.rs). `PUT /v1/skills` screens custom and enabled installed skills fail-closed before activation, records SHA-256 provenance digests and external trust tiers in the sibling `skills_provenance.json`, and returns redacted findings and verdicts. The desktop and web editors preserve trust tiers. A blocked saved skill is excluded from staging individually. The manifest covers only stageable files. Shell hooks request approval for standalone authentication headers sent outside loopback and block persistence writes to agent instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.cursorrules`, `SKILL.md`) and credential-store exfiltration. When `claude_ml_context_isolation` is enabled, Claude skips skills with ML markers in any staged file.

**Model discovery (Live & Wired).** Web and Desktop use the provider catalog. Reported capabilities and successful prompt or delegate completions confirm provider-specific models. Only measured samples contribute to performance profiles. A name alone stays pending. Lightweight Antigravity tasks use Helium. Explicit Hydrogen and Fable pins remain available.

Auto classification stays in process. The loopback logprob classifier and decision receipt writer remain unused here to avoid forwarding prompts or creating a second log. Policy-only callers use the full risk and touched-path rules, since the generic heuristic predicts tiers. Dispatch uses `fw_core::routing_receipt::prepare_eligible_menu`. `revalidate_and_decide` handles provider selections, which GLiClass never makes.

Custom core verification checks an HTTP health endpoint, connects to a Unix socket or checks for an executable binary without launching it.

**Windows Colibri Local LLM** · Live & Wired. On Windows, when the Local LLM settings are at their defaults, the [daemon](../rust/crates/fw-daemon/src/local_llm/colibri.rs) uses the installed Colibri profile (`qwen4-35b-a3b-colibri`) instead of llama.cpp. Before reporting it, the daemon checks the manager script, the `colibri-gguf-v1` model link and both GGUF shards. An incomplete installation returns 409 `colibri_unavailable`, and a missing Python returns `python_unavailable`. `QWEN4_BACKEND=llama` forces llama.cpp, and custom settings always use llama.cpp. Start launches the manager in the foreground under the shared model-runtime environment policy. The web Local LLM card shows the Colibri model label, shows `Managed by Colibri` in place of a binary path, disables Start when the status reports `can_start: false`, and offers **Reset to defaults**.

Interactive Codex turns send queued text through `turn/steer`. Only a matching turn acknowledgment removes the message. Unaccepted input stays available for the next turn. Hosts sharing a queue can append while a provider receives input. If a client gets HTTP 503 when confirming receipt, retry the same message IDs.

**Live message steering (Live & Wired).** Web and Desktop offer Steer and Queue while a turn runs, and Ctrl+Enter steers. Both send through `POST /v1/prompt/steer`. `delivered_mode` is `steered` only after the running turn accepts the text. Agents without mid-turn input read it on their next turn, reported as `queued`. ESTOP refuses new steers. `delivery_mode` (`steer` or `interrupt`) on `POST /v1/prompt` is API only. No Orbis app sends it.

**Offline web prompts** · Live & Wired. Pending prompts stay out of conversation history until acknowledged. On reconnect, [flushOfflineQueue](../web/assets/bundles/pass3-orbit-timeline/05-flush-offline-queue.js) checks the thread and route before sending. If either changed, return to the original thread and routing settings to retry.

**Collab blackboard** · Live & Wired. The [MCP tools](../rust/crates/fw-mcp/src/tools/blackboard_tools.rs) call the [HTTP routes](../rust/crates/fw-daemon/src/http/blackboard_routes.rs) backed by the [SQLite WAL store](../rust/crates/fw-daemon/src/collab_blackboard/mod.rs). Use `blackboard_post` or `POST /v1/blackboard` with topic, author, kind, body and optional ttl_ms and idempotency_key. Exact retries return the retained post. A conflicting reuse returns 409. Each insert sends a `blackboard_posted` SSE hint with topic and id. Use `blackboard_read` or `GET /v1/blackboard` with topic and optional limit (1 to 500). Pass next_cursor as cursor (URL-encoded JSON for HTTP) to continue while has_more is true. Use `blackboard_ack` or `POST /v1/blackboard/ack` with topic, reader and cursor to save progress. Pass reader without cursor to resume. The store retains up to 1,000 posts per topic and 10,000 overall. Posts expire after 24 hours by default (30 days maximum). The SimHash loop breaker still applies.

**Tool schema sanitization & argument coercion** · Live & Wired. Outbound OpenAI tool schemas in [native_harness/payload.rs](../rust/crates/fw-daemon/src/native_harness/payload.rs) and MCP descriptors in [fw-mcp/src/tools/mod.rs](../rust/crates/fw-mcp/src/tools/mod.rs) run through [schema_sanitizer.rs](../rust/crates/fw-core/src/schema_sanitizer.rs) to fill bare object schemas, drop `$ref`-adjacent `default` keywords, and deterministically rename property keys to `^[a-zA-Z0-9_-]{1,64}$` with reversible unrenaming, rewriting local `#/.../properties/...` `$ref` pointers to the new names (outbound schemas keep their `$ref`s). Incoming MCP tool calls in [protocol.rs](../rust/crates/fw-mcp/src/protocol.rs) resolve against each tool's raw unsanitized schema via [arg_coercion.rs](../rust/crates/fw-core/src/arg_coercion.rs), which follows local `#/...` JSON Pointers with cycle, depth and visit limits, restores original keys, coerces top-level stringified JSON scalars, and stringified objects and arrays, keeps numbers it cannot hold exactly as strings, and rejects NULs revealed by that parsing. Keys declared only under `contains`, `not`, `propertyNames` or `contentSchema` are not unrenamed.

**Shared skills (Live & Wired).** Fleet > Skills manages sharing via /v1/skills. When `claude_ml_context_isolation` is enabled, Claude skips skills with ML markers in any staged file.

**T3 delivery and mailbox** — Live & Wired. The bridge reads SQLite projections in read-only mode. Orbis tries T3's MCP `send` first. If T3 refuses a full-access thread because of runtime restrictions, Auto and Queue fall back to `t3 thread send`. Steer and uncertain sends never fall back. An open question blocks Auto, Steer, idle threads, and CLI fallback with `409 t3_interaction_required`; Queue over MCP still delivers while a live run is waiting. Orbis checks before spawning the CLI and again before writing to stdin. The receipt's `delivered_mode` repeats what T3 reported: steered, queued or started. Restricted transfers return HTTP 403. Check T3 runtime permissions before retrying the same takeover. An uncertain send stays in the delivery journal. POST /v1/messages queues T3 delivery independently of admission. The daemon sends queued envelopes in batches of eight, rechecks restricted recipients and records each delivery in `delivery-obligations.sqlite3`. A failed send is tried up to six times. An uncertain send is repeated only by the operator. Urgent messages notify verified native threads and delegates without copying the body into a wake.

**T3 approvals and questions** — Partially wired. `GET /v1/approvals` adds the requests T3 is waiting on for a signed-in browser whose owner was confirmed on this computer. `POST /v1/approvals/{id}/respond` and `/check` are the only reply routes. No operating-system confirmation and no T3 session issuer ship yet, so nobody can become a confirmed owner in this build; replies are refused first by the owner gate (`403 owner_enrollment_required` or `403 owner_session_required`), and `503 t3_rpc_unavailable` is only reachable after a confirmed owner session exists while the bridge is unavailable. Answer in T3.

**Bookmark restore** — Live & Wired. With automatic restore enabled, the next recorded prompt uses the verified bookmark once and saves its digest with the user turn. An existing clear snapshot can supply the same summary. Auto routing can replace older conversation with a verified summary. It preserves system instructions, pinned turns and handoffs, and stops if required context exceeds the model or CLI budget. T3 checkpoints carry up to 4 KiB of portable summary with the full bookmark digest and generation. After launch, the receiving node retries pending profile writes on reopen and during recovery without relaunching. The profile retains inherited ML restrictions even without a bookmark.

Native chat polls send the active thread ETag and skip transcript parsing and rendering on HTTP 304. The web client displays the last transcript for up to 16 recently viewed T3 threads while refreshing from the daemon. This cache lives only in page memory.

The [research pre-filter](../tools/research_dedup.py) rechecks `[WATCH]` duplicates on a changed tag (`--observed-tag` or `--observed-release`), an unusable date or seven elapsed days. The [Tier-0 starter](../examples/starter-config/schedules.example.json) is a paused daily Colab check on synthetic cases. See [setup and activation](../examples/starter-config/README.md) for `POST /v1/schedules` and the required native harness.

**Schedule step-down ladder & restart persistence** · Live & Wired. Scheduled Auto runs, unpinned models, fast cloud work and escalations apply the provider step-down ladder in [schedule_admission.rs](../rust/crates/fw-daemon/src/schedule_admission.rs) and [schedule_compute.rs](../rust/crates/fw-daemon/src/schedule_compute.rs) without dropping below capability floors. [step_down_store.rs](../rust/crates/fw-daemon/src/slot_refill_pacing/step_down_store.rs) persists ladder bands under a cross-process lock across restarts while skipping idle disabled locks.

Built-in harness adapters · `ClaudeCode`, `CodexCli`, `GeminiCli`, `Antigravity`, `Freehand`, `OpenCode`, `Pi`

Starter packs · `music`, `math`, `science`, `racing`, `video_games`

Source · [http/delegate_guards](../rust/crates/fw-daemon/src/http/delegate_guards.rs), [queued_run_order](../rust/crates/fw-daemon/src/queued_run_order.rs), [auto_router](../rust/crates/fw-daemon/src/auto_router.rs), [cores](../rust/crates/fw-daemon/src/cores.rs), [t3_chat](../rust/crates/fw-daemon/src/t3_chat.rs), [schedule_runner](../rust/crates/fw-daemon/src/schedule_runner.rs)

## Token Economics, Meters & Pacing

| Capability | API entry points |
| --- | --- |
| Authenticated peer computers | `/v1/onboarding/apply`, `/v1/onboarding/discover`, `/v1/onboarding/plan`, `/v1/onboarding/verify`, `/v1/peers`, `/v1/peers/estop`, `/v1/peers/identity`, `/v1/peers/identity/host`, `/v1/peers/identity/pin`, `/v1/peers/identity/revoke`, `/v1/peers/identity/rotate`, `/v1/peers/pairing-code` |
| Colab pacing | `/v1/colab/pacing` |
| Colab runtime pool, leases & aggregate CU | `/v1/colab/clear-lock`, `/v1/colab/probe`, `/v1/colab/settings`, `/v1/colab/start`, `/v1/colab/status`, `/v1/colab/stop` |
| Delegation balance policy | `/v1/delegation/balance`, `/v1/delegation/balance/policy` |
| Local-first analytics | `/v1/analytics/digest/weekly`, `/v1/analytics/export`, `/v1/analytics/fleet-scorecard` |
| Pacing modes | `/v1/pacing`, `/v1/providers/pacing-mode` |
| Provider token efficiency | `/v1/token-efficiency/apply`, `/v1/token-efficiency/rollback`, `/v1/token-efficiency/status` |
| Usage meters & token economics | `/v1/token-economics` |

**Burn Time Goals (Live & Wired).** Set a provider or model goal in the dashboard. Dispatch and slot refill use `by_deadline` to target a deadline or `to_on_pace` to catch up to the usage pace. (#857)

**Token Efficiency (Live & Wired).** On the Monitor / Safety tab under Safety & Hooks, [Token Efficiency](../web/assets/token_efficiency.js) previews and applies editable Claude and Codex limits. Gemini and rtk are inspection only. [fleet-watch token-efficiency](../rust/crates/fw-cli/src/token_efficiency.rs) uses the same daemon routes. Run `apply --dry-run --provider codex` to preview defaults. Rollback requires one provider and restores the entire selected file from `~/.fleet-watch/backups/token-efficiency/`, or undoes creation of an unchanged file. Each restore saves the previous state. Orbis keeps the latest 20 backups per provider and destination. Claude launches default to `MAX_MCP_OUTPUT_TOKENS=12000` unless overridden.

Web Settings includes **Subscription Optimization**.

**Token economics** · Live & Wired. The desktop reads usage totals from the daemon cache. The totals distinguish priced usage from unpriced tokens and report cache savings when rates are available.

**Local-first analytics scorecard** · Live & Wired. A bounded writer stores watched PR outcomes, CI transitions, review receipts and host samples in local SQLite. DailyUsage, ModelCall and review verdicts have no live producer. Live samples cover only the local host, so Jain fairness stays unknown until two hosts report. Missing peer-idle telemetry leaves guard_breach_asymmetry_pct unknown. Watched PRs alone cannot measure cost, rework or flakes. With a daemon bearer, `fleet-watch ops analytics-scorecard` reads the fleet totals, `analytics-export` returns CSV or JSON and `analytics-weekly` renders a Markdown digest from timestamped facts and hourly samples in JST. Missing data stays unknown. A full writer queue can drop observations.

**Per-call prompt-tier pricing** · Live & Wired. For models whose price depends on prompt size, [usage pricing](../rust/crates/fw-core/src/usage_pricing.rs) prices each call at its own tier. A Token Economics bucket can carry a per-call `calls` split. The daemon uses the split only when its call count and token totals match the bucket. It then prices each call before summing cost, category costs, speed premium, cache savings and cache-write premium. A split that does not match is ignored and the bucket stays unpriced. A total covering several calls, or an unknown number of calls, above the lowest tier threshold has no single tier. Orbis keeps a provider-reported cost for such a total and otherwise leaves it unpriced. It never estimates a split, speed premium or savings.

**Colab pacing & runtime leases** · Live & Wired. `GET /v1/colab/pacing` and the Colab runtime routes coordinate lease pacing, probe checks and lock recovery across Colab compute units. See [Colab offload](COLAB_OFFLOAD.md).

Provider pacing modes accepted by Desktop and the daemon write route · `auto`, `normal`, `catch_up`, `slow`, `burn`, `hold`, `never_hold`, `never_hold_slow`, `never_hold_auto`

Source · [http/rw_options](../rust/crates/fw-daemon/src/http/rw_options.rs), [meters](../rust/crates/fw-daemon/src/meters.rs), [token_economics](../rust/crates/fw-daemon/src/token_economics.rs), [balance_input](../rust/crates/fw-daemon/src/balance_input.rs), [analytics_routes](../rust/crates/fw-daemon/src/analytics_routes.rs), [analytics_sqlite](../rust/crates/fw-daemon/src/analytics_sqlite.rs), [colab_pacing](../rust/crates/fw-daemon/src/colab_pacing.rs)

## RAG, Knowledge & Memory

| Capability | API entry points |
| --- | --- |
| Context policy | `/v1/context-policy` |
| Incremental sync | `/v1/rag/sync`, `/v1/rag/sync/config` |
| Memory files | `/v1/memory-files`, `/v1/memory-files/{id}` |
| Projects | `/v1/projects`, `/v1/projects/{id}`, `/v1/projects/{id}/design-doc`, `/v1/projects/{id}/rules`, `/v1/projects/{project_id}/memory`, `/v1/projects/{project_id}/memory/{id}` |
| Retrieval & collections | `/v1/rag/collections`, `/v1/rag/contents`, `/v1/rag/document`, `/v1/rag/engine`, `/v1/rag/policy`, `/v1/rag/probe`, `/v1/rag/query`, `/v1/rag/rebuild`, `/v1/rag/telemetry` |
| Thread search | `/v1/rag/threads/search` |

**Search pruned tool output** · Live & Wired. With auto-compaction enabled, use `/receipt <message_id> <phrase>` or `/receipt <message_id> #12` in the same project thread. Native and recorded web prompts receive up to eight redacted lines as quoted data. Lookup expires 24 hours after the output was recorded and stops at clear or deletion. [Input and limits](tool-receipts.md).

SQLite FTS5 supports lexical lookup.

Hybrid RRF combines ranked results with compact int8 vector search.

**Hybrid retrieval** — Live & Wired. Conversations and the code index run concurrently. Timed-out workers signal cancellation. Repeated searches reuse verified conversation snippets and read-only SQLite queries until the underlying data changes. Each prompt applies the current visibility policy.

**RAG hybrid evaluation** · Live & Wired. The offline 50-query suite exercises the same hybrid retriever as prompt search. It checks ranking quality and latency. Run `cargo test --manifest-path rust/Cargo.toml -p fw-daemon --lib eval_50_tests` to repeat it.

Each project has a pinned **Orchestrator** thread. Project Prompter and Chat share its history on web, mobile and desktop.

The project page exposes **Project Rules**.

In **Project Memory**, search, create, edit, pin or delete entries and attach evidence and a commit SHA. Edits check the last read revision and keep the draft on conflict.

**Context packets and routine memory (Live & Wired).** Authenticated browser prompts can save explicit formatting preferences. Project memory search includes archived task preferences. Supplemental limits are 22 KiB for orchestration, 16 KiB for delegates and 8 KiB for local text workers. Peer dispatch excludes local grounding.

**Thread context controls** · Live & Wired. Web and Desktop use POST /v1/threads/{id}/context. Clear & Restore saves the most recent completed reply as a verified handoff and starts a fresh context with it. Clear Context asks for confirmation and starts without a handoff. The transcript stays visible. T3 starts a fresh provider turn and waits for your next instruction.

**Context precedence & doctor validation** · Live & Wired. Orbis enforces clear-before-compact precedence (`clear + 40,000 <= compact`) across [context_policy](../rust/crates/fw-daemon/src/context_policy/policy.rs) (Claude 120K/175K, Codex 100K/160K, Antigravity 150K/190K defaults, explicit validation errors without silent clamping, and deterministic v1/v2 legacy migration in [migration.rs](../rust/crates/fw-daemon/src/context_policy/migration.rs)), [verifier.rs](../rust/crates/fw-daemon/src/context_policy/verifier.rs) (deferring blocked clears below the compact backstop, requiring snapshot + SHA verification at clear and backstop compaction with emergency alert fallback, 3600s Claude cache TTL default, and `claude-opus-5-6`/`gpt-6.2-sol`/`gpt-6-luna` profiles), and the shared [context_precedence](../rust/crates/fw-core/src/context_precedence.rs) check wired into `fleet-watch doctor`, daemon startup diagnostics, and policy write validation.

**Global Agent Rules editor** · Live & Wired. The [Global Agent Rules](../web/assets/agent_rules_editor.js) panel edits `~/.fleet-watch/SHARED_AGENT_RULES.md` through `GET` and `PUT /v1/agent-rules`, with a diff, harness table, Reload and Revert. Saves send the loaded SHA-256 and report a file changed on disk, empty rules or rules over 256 KiB. An HTTP 401 on load or save keeps unsaved edits and says so. After sign-in, the panel asks you to save again if edits are pending, or reloads if the earlier load failed.

Source · [rag_indexer](../rust/crates/fw-daemon/src/rag_indexer.rs), [rag_sqlite](../rust/crates/fw-daemon/src/rag_sqlite.rs), [rag_vector_provider](../rust/crates/fw-daemon/src/rag_vector_provider.rs), [dynamic_rag](../rust/crates/fw-daemon/src/dynamic_rag.rs), [thread_rag](../rust/crates/fw-daemon/src/thread_rag.rs)

## Governance, Safety & Review

| Capability | API entry points |
| --- | --- |
| Agent rules | `/v1/agent-rules` |
| Approval inbox | `/v1/approvals`, `/v1/approvals/{id}/check`, `/v1/approvals/{id}/decide`, `/v1/approvals/{id}/respond` |
| File visibility policy | `/v1/file-policy`, `/v1/file-policy/check`, `/v1/file-policy/session` |
| Grants | `/v1/grants` |
| Hooks, timers & scripts | `/v1/custom-scripts`, `/v1/custom-scripts/config`, `/v1/custom-scripts/{id}`, `/v1/custom-scripts/{id}/run`, `/v1/hook-modules/toggle`, `/v1/hook-timers`, `/v1/hook-timers/{id}`, `/v1/hook-timers/{id}/logs`, `/v1/hook-timers/{id}/run`, `/v1/hooks/config`, `/v1/hooks/custom`, `/v1/hooks/guard-preview`, `/v1/hooks/guard-rules`, `/v1/hooks/health`, `/v1/hooks/pretool-rules`, `/v1/hooks/repair`, `/v1/hooks/safety`, `/v1/hooks/write-scan` |
| Review process | `/v1/review-process`, `/v1/review-process/commit`, `/v1/review-process/profiles`, `/v1/review-process/profiles/{id}`, `/v1/review-process/receipts/{id}`, `/v1/review-process/reveal`, `/v1/reviews`, `/v1/reviews/{id}` |
| Runtime requests | `/v1/runtime-requests`, `/v1/runtime-requests/{id}/cancel`, `/v1/runtime-requests/{id}/consume` |
| Verification gates & regression | `/v1/regression/summary`, `/v1/verify` |

**Provider tool permissions** · Live & Wired. Interactive, ad hoc, scheduled and feature-request prompts start Antigravity, Claude, Codex and Gemini CLIs with full access. X watch turns start with auto-accept edits. Managed policy, a chosen thread permission, Plan and read-only lower it for every provider. Calibration runs are read-only. See [SETUP](SETUP.md), Provider tool permissions.

**Redaction hardening & hook output spill** · Live & Wired. Diagnostics export and feedback scrubbing fail closed with `[REDACTED_UNAVAILABLE]` on redaction or serialization failure. Labelled field dumps (`field password: CONCEALED = ...`, `db field ...`), exact-value streaming secrets on delegated subprocess output, and URL `sk-` path slug filtering share [fw-core redact](../rust/crates/fw-core/src/redact.rs). Hook `additionalContext` above `hooks.output_spill.max_chars` (default 10,000) is redacted before [output_spill](../rust/crates/fw-hooks/src/output_spill.rs) writes it for `usage_hook`, `rag_inject`, `lesson_prompt_inject`, `polymath_research`, and `auto_refill`. Spill files use exclusive creation. Unix requests owner-only mode `0600` and `O_NOFOLLOW`. Windows uses `FILE_FLAG_OPEN_REPARSE_POINT` for no-follow creation and inherits permissions without enforcing an owner-only DACL.

**Deobfuscated command guards** · Live & Wired. `guard_commands`, `guard_protected_branches`, and `POST /v1/hooks/guard-preview` use bounded shell parsing. Commands and preview also check destructive operations and sensitive paths. Credential reads and writes to startup files, Git hooks or agent instructions require approval. See [hardline](../rust/crates/fw-hooks/src/guards/hardline.rs), [windows_hardline](../rust/crates/fw-hooks/src/guards/windows_hardline.rs), [fetch_exec](../rust/crates/fw-hooks/src/guards/fetch_exec.rs), [fetch_subst](../rust/crates/fw-hooks/src/guards/fetch_subst.rs), [guard_preview](../rust/crates/fw-daemon/src/web_host_routes/guard_preview.rs). Checks cover fail-closed parser budget overflow, ANSI-C and quote/escape/`$IFS` deobfuscation, conservative inert heredoc masking, invisible/variation-selector/bidi Unicode controls, per-statement PowerShell `-WhatIf` validation and Windows destructive commands, and remote fetch-and-execute chains (`curl|sh`, `sh <(curl ...)`, `irm|iex`).

**Preview URL safety** · Live & Wired. Preview open and screenshot requests check URLs with [browser_url_policy.rs](../rust/crates/fw-daemon/src/browser_url_policy.rs) (`parse_preview_url`) before a browser starts (allowing loopback, LAN, Tailscale and public addresses while refusing cloud metadata, link-local, secret-bearing, and malformed URLs). Public extraction routes (`POST /v1/preview/snapshot` and `POST /v1/preview/fetch`) enforce `parse_public_url`, post-DNS IP pinning, redirect validation, and an in-daemon loopback HTTP/CONNECT filtering proxy for headless Chromium snapshots. Refusals return HTTP 400 without echoing the URL: `preview_url_metadata_blocked`, `preview_url_link_local_blocked`, `preview_url_private_blocked`, `preview_url_contains_secret`, and `invalid_preview_url`.

**Process-tree cleanup** · Live & Wired. Delegates, custom scripts and preview browsers share [stop.rs](../rust/crates/fw-meters/src/process/stop.rs). On Unix, delegate cancel sends SIGTERM to the parent, waits up to 750 ms, then kills the process group. Windows has no graceful step and kills the Job Object at once. Timeouts, custom scripts and preview capture also kill at once on every platform. The kill then waits up to 800 ms and reports what is left. A delegate summary or script result names the count, or says the exit could not be verified. Preview capture writes the same note to the daemon log. On Unix, a process that starts its own session or group is not killed or counted.

**Snapshots around compaction** · Live & Wired. `handoff_snapshot` writes a bounded, SHA-256-checked snapshot on `PreCompact` without a model call. Opt-in settings hold one proactive Claude Code compaction per session, ask for a clean finish at 80% of the clear threshold, and restore only changed items after compaction (at most 2,500 tokens). See [Snapshot around compaction](hooks.md).

**Schedule monitors, retries and notes** · Live & Wired. A schedule can name a `monitor` command. Orbis runs it before each cadence run, without a shell, and skips the run with a `no_change` receipt when the output bytes match the last dispatched run. A command that fails, times out or prints over 256 KiB fails the run. Default timeout 30 s, maximum 120 s. Manual runs skip the monitor. A run that failed with a proven zero tool calls retries after 5, 15, then 30 minutes. Unknown tool counts never retry. Each schedule keeps notes through the notepad route or the `schedule_notepad` MCP tool, which requires a full-access session: 16 KiB per value, 64 KiB in total, deleted with the schedule. Up to 8 KiB of them join each run's prompt. Backlog schedules and fixed-prompt local jobs keep their saved prompt: a monitor still decides whether they run, but its change and the notes are not added. Edit monitors and notes in the schedule editor. Monitors cannot be set over MCP.

**Schedule incidents** · Live & Wired. A failed or timed-out run opens an incident for its schedule, and so do two monitor failures in a row. Later failures join the open incident, so a schedule has at most one unresolved incident. It resolves when a later run succeeds. A monitor incident also resolves when the monitor runs and finds no change, but not on a manual run, which skips the monitor. A cancelled run opens none. Acknowledge or resolve an incident in Settings on the web, in Scheduled Tasks on the desktop, or through the incidents route. An incident stores times, counts, the run id and a short reason code, never prompts, output or error text. Each schedule keeps its 20 newest resolved incidents, and deleting the schedule deletes them. Built-in improvement loops are not tracked.

OSS and privacy gates · `test_oss_metadata`, `test_oss_privacy_guard`

Source · [file_policy](../rust/crates/fw-daemon/src/file_policy.rs), [grants](../rust/crates/fw-daemon/src/grants.rs), [hook_timers](../rust/crates/fw-daemon/src/hook_timers.rs), [review_process](../rust/crates/fw-daemon/src/review_process.rs), [regression](../rust/crates/fw-daemon/src/regression.rs)

### Test suites

| Suite | Discovery |
| --- | --- |
| Python | `tests/**/test_*.py` |
| Web | `tests/*.test.*` |
| Android web settings | `tests/fw_android/*.test.js` |
| Rust integration | `rust/crates/*/tests/*.rs` |
| Desktop | `desktop/src/**/*.test.*` |
| Mobile | `mobile/tests/*.test.*` |
| Android Java | `android/*/test/**/*Test.java` |
| Android JS | `android/*/test/*.test.js` |

Discovery patterns cover standalone test suites; inline Rust tests run under `cargo test`.

## Client Surfaces

### Web tabs & Settings groups

Home, Chats, Work, Fleet and Usage share navigation with Desktop. Settings opens from the header. Legacy links to Project and Monitor open Work and Usage. Constellation opens Orbit under Fleet.

Tab IDs · `home`, `chats`, `work`, `fleet`

| Catalog category | Settings labels |
| --- | --- |
| Appearance & layout | `Interface Style`, `Theme Presets`, `Font Size`, `Menu Size`, `Backgrounds & Local Wallpaper`, `Built-in SVG Avatars (Zero External URLs)`, `Theme Studio`, `Vibe a Theme`, `Custom Color Pickers`, `Saved Themes`, `Live Background & Wallpaper`, `Orbis Display & Nodes`, `Orbis Ring Order`, `Reset Layout (Per Page)`, `Drawer Swipes` |
| Automation & governance | `File Visibility & Access`, `FW Review Process`, `Auto Task Delegation`, `Improvement & 24/7 Autopilot Loops`, `Safety & Hooks`, `Hook Timers & Custom Scripts`, `Auto Mode Policy & Routing Matrix` |
| Connections & operations | `App & Connection`, `Phone Settings`, `T3 Code`, `Pro Operator Envelope`, `Live Subsystem JSON Inspector`, `Diagnostics & Reset`, `License & Build`, `Connect a page to Orbis`, `Connected browsers and phones`, `Quick Connect`, `Import & Export` |
| General & experience | `Peer Nodes`, `Multi-Project Elastic Pools`, `OSS reuse`, `Experience Presets`, `Reply defaults`, `Restart Daemon`, `Login & Remote Access`, `Overview Blocks`, `Quick Jump & Live Commands`, `Opt-In Companion Widget`, `MCP Servers`, `Main Console`, `PR Watch & CI Logs`, `Prompt Budget`, `Automation Blueprints`, `Schedule Incidents`, `Account Watch`, `Write Scan Waivers`, `Turn Events`, `Context Lifecycle & Clear/Restore`, `Thread Mailbox`, `Customizability Prompt`, `Guide & Help`, `Pick a project folder & start` |
| Providers & routing | `Subscription Optimization`, `Providers & Models`, `Custom Harnesses`, `Polymath Packs`, `Model Drift`, `Saved Model Preference`, `Universal Providers (+ Add Any Provider)`, `Overview Compute & Provider Cards`, `Provider & Compute Blocks`, `RAG Engine Type`, `Local Engine Core (Bundled or Custom Daemon)`, `Install / Connect Your Own Core`, `User Cores`, `Model + Effort Routing`, `Check this computer`, `Model catalog & runtime checks`, `Engine Limits & Refill`, `Pro Routing Rules`, `Per-Provider Granularity` |

### Desktop Tauri views, panels & components

Navigation · `Now`, `Chat`, `Work`, `System`

The desktop view inventory counts legacy views separately from navigation destinations.

Tauri IPC · 79 registered `#[tauri::command]` handlers (see [Architecture Map](ARCHITECTURE_MAP.md)).

Panels are `*Panel` components plus direct `WORKBENCH_PANELS` entries (`TurnEvents`, `AccountWatch`). Paths are relative to `desktop/src`.

| Folder | TSX components |
| --- | --- |
| . | `App`, `BacklogLease`, `Banners`, `CollapsibleCard`, `DelegatePicker`, `FleetGraphPanel`, `HostBadge`, `KeepAlive`, `LicenseDiagnosticsPanel`, `ModeSwitcher`, `NavTabs`, `OnboardingModal`, `ProviderConfigEditor`, `ProvidersPacingPanel`, `QueueBookmarksPanel`, `RichText`, `SettingsPrimitives`, `ThreadActionScope`, `ThreadDensityToggle`, `ThreadsToggleButton`, `ThreadsWorkspace`, `ThreadsWorkspaceRows`, `UpdatesPanel`, `chatViewport`, `lazyPanels`, `routeRegistry` |
| app | `BottomNav`, `ChatHost`, `Overview`, `ProjectThreads`, `ShellDialogs`, `ShellHeader`, `SubagentHost`, `UsageView`, `WorkView`, `envelopeCards`, `meterCards`, `providerCards`, `statusBadges` |
| components | `ArtifactCard`, `ChatMessageContent`, `CommandPalette`, `CoreGateWaterfall`, `DaemonControls`, `DaemonRecoveryCard`, `FleetMeshSharingCard`, `FleetThreads`, `HtmlPreviewCard`, `LinkHost`, `LinkViewer`, `MasterDetailPane`, `MediaLightbox`, `MediaPlayers`, `MemoryPressureBanner`, `PanelErrorBoundary`, `PeerConfigSyncCard`, `PeerSecurityCard`, `PeerThreads`, `RagCorpusStrip`, `ReplyDisclosure`, `SourceLines`, `StateViews`, `SubagentInspectorDrawer`, `T3ThreadTranscript`, `TraceInspectorCard`, `TranscriptImages`, `TufteMicroCharts`, `streamSettings` |
| components/add-provider | `AddProviderModal` |
| components/agent-brain | `AgentBrainPanel` |
| components/approval-inbox | `ApprovalInboxPanel`, `InteractionCard` |
| components/auto-task-routing | `AutoTaskRoutingSettings` |
| components/burn-mode-models | `BurnModeModelsCard` |
| components/cloud-hud | `TeamCloudCollaborationPanel`, `XrealGlassesHudPanel` |
| components/colab-controls | `ColabControlsCard` |
| components/commercial-ops | `ByokByoSubPanel`, `CommercialOpsPanel`, `HealthProbeAndSupportCard`, `Layer3MeterReceiptsCard` |
| components/connectors | `ConnectorsPanel` |
| components/context-lifecycle | `BookmarkActionsSection`, `ContextLifecyclePanel`, `ContextLifecycleSections`, `ThreadContextActions` |
| components/dashboard-grid | `DraggableDashboardGrid`, `ShippedFeedCard` |
| components/dynamic-rag | `DynamicRagSettingsCard` |
| components/fleet-telemetry-bar | `FleetTelemetryBar` |
| components/glass-theme | `InterfaceStylePicker` |
| components/home | `HomeCockpit` |
| components/layout-canvas | `ChildElements`, `DesktopLayoutCanvas`, `LayoutGrid`, `LayoutTileCard`, `LayoutToolbar`, `ModulePicker`, `SavedLayoutPreview`, `TileEditBar`, `TileResizeHandles` |
| components/license | `LicenseCard` |
| components/live-chat | `ChatComposer`, `ChatTarget`, `LiveChatAttachments`, `LiveChatComposerPanel`, `LiveChatDensityFrame`, `MessageItem` |
| components/miro-flowchart | `MiroFlowchartCanvas` |
| components/onboarding | `CohortFeedbackModal`, `ProviderConnectCard`, `ReadinessCards` |
| components/operator-controls | `ContextWindowPanel`, `HardwareResourceGatesPanel`, `ProSafetyHooksPanel` |
| components/orbis-flowchart | `OrbisFlowchartView` |
| components/orbit | `LiveOrbitMap`, `OrbitAndFleetGuideModal`, `OrbitConstellationPanel` |
| components/orchestrator-page | `CopyEntryButton`, `DelegateActivityRow`, `OrchestratorPage`, `PromptInput`, `SideChatsStrip`, `ThreadRouteFields` |
| components/peer-onboarding | `AccessStep`, `PeerReadinessList`, `ProviderChoices`, `QuickConnectHandoff`, `ReviewStep`, `RoleHealthStep`, `SetUpComputerCard`, `SetupWizard`, `VerifyHandoff`, `setupParts` |
| components/pretool-settings | `PreToolSettingsPanel` |
| components/pro-power | `AirGapAndRollbackCard`, `DaemonUpdaterCard`, `ProPowerPanel`, `QuietHoursAutonomyCard`, `StorageSweeperCard`, `TokenEfficiencyAndResetsCard` |
| components/pro-routing | `ModelPickers`, `ProRoutingPanel` |
| components/project-create | `NewProjectModal` |
| components/project-visualizer | `ProjectVisualizerPanel` |
| components/provider-connect | `ProviderConnectPanel`, `ProviderDefaults`, `ProviderStatusPill`, `renderAdvancedPanel` |
| components/provider-pacing | `ProviderPacingAndInstallPanel` |
| components/rag-directory | `RagDirectoryPanel`, `RagDirectoryRows` |
| components/rag-trace | `RagTraceCard` |
| components/rag-visualizer | `RagVisualizerPanel` |
| components/refill-hook | `BurnMinStreamsField`, `ProjectPoolsSection`, `RefillHookPanel` |
| components/rule-builder | `RuleBuilderPanel`, `RuleBuilderPreviews` |
| components/safety-guardrails | `SafetyGuardrailsCard` |
| components/scheduled-tasks | `AutomationBlueprints`, `ImprovementLoops`, `ScheduleForm`, `ScheduleIncidents`, `ScheduledTasksPanel`, `SchedulerStatus`, `SchedulesView` |
| components/settings-shell | `LocalEstop`, `WideSettingsShell` |
| components/tailscale-qr | `TailscalePairingCard`, `TailscaleQrCard` |
| components/theme-studio | `CompanionWidget`, `ThemeStudioPanel` |
| components/thread-mailbox | `MailboxComposerSection`, `ThreadMailboxPanel` |
| components/timeline | `AgentWorkSwimlanes`, `MaximizeUsageControl`, `PrioritizationMvpBoard`, `TimelinePanel` |
| components/token-economics | `TokenEconomicsCard` |
| components/visualizer | `MultiVisualizerDeck`, `VisualizerPanel` |
| panelWorkbench | `AccountWatch`, `HostSummary`, `LiveFeed`, `PanelWorkbench`, `TurnEvents`, `panelRegistry` |
| settings | `FleetSettingsView`, `ProvidersSettingsSection`, `SafetySettingsView` |

### Android APK, iOS WebView shell & Expo Mobile

| Shell | Package or screens | Entry point |
| --- | --- | --- |
| Android APK | `cuw.companion` | `android/build_apk.py` |
| Android APK | `com.fleetwatch.app` | `android/fw-app/build_fw_apk.py` |
| iOS WebView shell | SwiftUI with WKWebView | `ios/FleetWatchApp/Sources/FleetWatchApp.swift` |
| Mobile Expo | `ConsoleScreen`, `NowScreen`, `SettingsScreen` | `mobile/src/App.tsx` |

### `fleet-watch` commands

`completions`, `config`, `version`, `status`, `pace`, `watch`, `providers`, `license`, `update`, `diagnostics`, `auth`, `demo`, `doctor`, `token-efficiency`, `hooks`, `harness`, `ops`, `colab`, `backlog`, `onboard`, `compact-output`

### `fw-mcp` tools by capability

Configuration-gated capabilities: collab tools and roster_status require --collab-file; lesson tools require coach config (plus --agent for lesson_propose and lesson_verify); PR and CI tools require pr_watch; mcp_server_update and team_gate honor daemon switches.

| Capability | Tool names |
| --- | --- |
| Backlog | `backlog_claim`, `backlog_claim_next`, `backlog_complete`, `backlog_heartbeat`, `backlog_release` |
| Blackboard | `blackboard_ack`, `blackboard_post`, `blackboard_read` |
| Collab | `collab_fetch`, `collab_headers`, `collab_post`, `collab_read`, `collab_status`, `roster_status` |
| Delegate | `delegate_task`, `project_rules`, `task_cancel`, `task_list`, `task_status` |
| Device | `device_action`, `device_list`, `device_screenshot` |
| Dispatch Evaluate | `dispatch_evaluate` |
| Dispatch T3 | `dispatch_t3` |
| Environment Link | `environment_link` |
| Html Render | `html_preview`, `html_render` |
| Lesson | `lesson_get`, `lesson_list`, `lesson_match`, `lesson_propose`, `lesson_search`, `lesson_status`, `lesson_verify` |
| Mcp Manager | `mcp_server_update` |
| Message | `message_ack`, `message_poll`, `message_send` |
| Orchestrator | `orchestrator_capabilities` |
| Pace Status | `pace_status` |
| Pr | `ci_logs`, `ci_rerun`, `link_pull_request`, `pr_list`, `unlink_pull_request`, `unwatch_pull_request`, `watch_pull_request` |
| Preview | `fetch_url`, `preview_open`, `preview_screenshot`, `preview_snapshot`, `preview_status` |
| Project Memory | `project_memory_delete`, `project_memory_list`, `project_memory_upsert` |
| Queue Status | `queue_status` |
| Rag Document | `rag_document` |
| Rag Search | `rag_search` |
| Schedule | `schedule_delete`, `schedule_list`, `schedule_notepad`, `schedule_task` |
| Secret | `request_secret` |
| Team Gate | `team_gate` |
| Theme | `theme_set` |
| Thread | `create_threads`, `thread_interrupt`, `thread_launch`, `thread_list`, `thread_organize`, `thread_read`, `thread_send` |
| Usage History | `usage_history` |
| Usage Status | `usage_status` |
| Worktree | `worktree_create`, `worktree_list`, `worktree_remove` |

## How Continuous Updates Work

Edit the owning domain shard under `docs/catalog/domains/` (or add an override under
`docs/catalog/overrides/`), then recompile from the repository root.

```sh
python -I -B -X utf8 tools/generate_feature_catalog.py
python -I -B -X utf8 tools/generate_feature_catalog.py --check
```

Python test discovery checks the committed bytes and validates all 16 domain shards.
Update the shared scanners when declaration formats change. New route topics appear under
Other API surfaces until assigned to a domain shard.

For a daily scheduler, use `--out <registered-root>/docs/FEATURE_CATALOG.md` and verify that
path with `--check --out`. The next enabled RAG sync indexes changed Markdown.
