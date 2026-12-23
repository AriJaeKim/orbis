"""Feature catalog notes backed by real production call-site checks."""

from tools import generate_architecture_map as atlas


def provider_tool_permissions(wiring_status):
    daemon = "rust/crates/fw-daemon/src/"
    routes = daemon + "web_host_routes/"
    status = wiring_status((
        (daemon + "schedule_runner.rs", "HeadlessMode::resolve(None, calibration || run.routing.read_only"),
        (daemon + "schedule_runner.rs", "target_thread_limit("),
        (daemon + "runtime/daemon_loop.rs", ".with_routes("),
        (daemon + "ad_hoc.rs", "HeadlessMode::resolve("),
        (daemon + "http/server.rs", ".for_account_watch()"),
        (routes + "prompt_provider_selection.rs", "headless_permission_limit(id, unset)"),
        (routes + "cli_command_spec.rs", "push_claude_permission_mode(request, &mut args)"),
        (routes + "cli_command_spec.rs", "push_codex_permission(request.agy_mode.access, &mut args)"),
        (routes + "cli_command_spec.rs", "push_gemini_permission(request.agy_mode.access, &mut args)"),
        (routes + "cli_prompt_runner/live.rs", "codex_app_server_sandbox(request.agy_mode.access)"),
    ))
    return (
        f"**Provider tool permissions** \u00b7 {status}. "
        "Interactive, ad hoc, scheduled and feature-request prompts start Antigravity, Claude, Codex and Gemini "
        "CLIs with full access. X watch turns start with auto-accept edits. Managed policy, a chosen thread "
        "permission, Plan and read-only lower it for every provider. Calibration runs are read-only. See [SETUP](SETUP.md), Provider tool permissions."
    )


def backlog_claims(wiring_status):
    backlog = "rust/crates/fw-daemon/src/backlog/"
    status = wiring_status((
        (backlog + "authority.rs", "distributed_claims::execute("),
        (backlog + "authority.rs", "relay(balancer.ask_backlog_main("),
        ("rust/crates/fw-daemon/src/http/peers.rs", "crate::backlog::receive("),
        ("rust/crates/fw-mcp/src/tools/mod.rs", "backlog_tools::"),
        ("rust/crates/fw-cli/src/lib.rs", "backlog::run("),
        ("web/assets/backlog_panel.js", '"/release", {force: true}'),
        ("desktop/src/panelWorkbench/panelRegistry.tsx", "forceReleaseBacklog(id)"),
    ))
    return (
        f"**Task claims across computers** \u00b7 {status}. "
        "One Main computer grants timed leases on backlog tasks through HTTP, five `backlog_*` MCP tools and "
        "`fleet-watch backlog`. A lost claim returns HTTP 409 with the holder. If Main is unreachable, the request "
        "fails and no local lease is created. Overlapping file scopes in one project are not leased together. "
        "Web and Desktop show the holder, the remaining time and **Force Release**. "
        "See [Peer computers](PEER_NODES.md)."
    )


def redaction_and_spill(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-core/src/redact.rs", "field_dumps::redact_labelled_fields_cow(out)"),
        ("rust/crates/fw-core/src/redact.rs", "url_filter::redact_tokens_cow(out,"),
        ("rust/crates/fw-core/src/diagnostics.rs", "message: scrub_diagnostics_text_fail_closed("),
        ("rust/crates/fw-core/src/feedback_scrub.rs", "scrub_feedback_fail_closed(text, sensitive,"),
        ("rust/crates/fw-cli/src/diagnostics.rs", "feedback_scrub::scrub_feedback_fail_closed("),
        ("rust/crates/fw-daemon/src/export_import_routes.rs", "redact::serialize_diagnostics_json_fail_closed("),
        ("rust/crates/fw-daemon/src/subprocess_runner/runner.rs", "log_sanitizer: LineSanitizer::with_exact_secrets("),
        ("rust/crates/fw-daemon/src/subprocess_runner/redaction.rs", "self.exact.feed("),
        ("rust/crates/fw-hooks/src/output_spill.rs", "write_spill_file_exclusive(&dir, &redacted)"),
        ("rust/crates/fw-hooks/src/usage_hook.rs", "output_spill::spill_if_oversized("),
        ("rust/crates/fw-hooks/src/rag_inject.rs", "output_spill::spill_hook_envelope_context("),
        ("rust/crates/fw-hooks/src/lesson_prompt_inject.rs", "output_spill::spill_hook_envelope_context("),
        ("rust/crates/fw-hooks/src/main.rs", "output_spill::spill_hook_envelope_context("),
    ))
    return (
        f"**Redaction hardening & hook output spill** \u00b7 {status}. "
        "Diagnostics export and feedback scrubbing fail closed with `[REDACTED_UNAVAILABLE]` on redaction or serialization failure. "
        "Labelled field dumps (`field password: CONCEALED = ...`, `db field ...`), exact-value streaming secrets on delegated subprocess output, "
        "and URL `sk-` path slug filtering share [fw-core redact](../rust/crates/fw-core/src/redact.rs). "
        "Hook `additionalContext` above `hooks.output_spill.max_chars` (default 10,000) is redacted before "
        "[output_spill](../rust/crates/fw-hooks/src/output_spill.rs) writes it for "
        "`usage_hook`, `rag_inject`, `lesson_prompt_inject`, and `auto_refill`. "
        "Spill files use exclusive creation. Unix requests owner-only mode `0600` and `O_NOFOLLOW`. "
        "Windows uses `FILE_FLAG_OPEN_REPARSE_POINT` for no-follow creation and inherits permissions "
        "without enforcing an owner-only DACL."
    )


def process_tree_teardown(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-meters/src/process/stop.rs", "job.members()?"),
        ("rust/crates/fw-meters/src/process/stop.rs", "super::group::is_gone(pgid)"),
        ("rust/crates/fw-daemon/src/subprocess_runner/lifecycle.rs", "stop_and_report("),
        ("rust/crates/fw-daemon/src/subprocess_runner/lifecycle.rs", "kill_slot_and_report("),
        ("rust/crates/fw-daemon/src/subprocess_runner/runner.rs", "with_survivor_note("),
        ("rust/crates/fw-daemon/src/custom_scripts.rs", "child_guard.kill_and_report()"),
        ("rust/crates/fw-daemon/src/preview_routes.rs", "run_browser_tree(&mut command, SCREENSHOT_TIMEOUT)"),
        ("web/assets/safety_hooks_panel.js", "result?.survivors"),
    ))
    return (
        f"**Process-tree cleanup** \u00b7 {status}. "
        "Delegates, custom scripts and preview browsers share [stop.rs](../rust/crates/fw-meters/src/process/stop.rs). "
        "On Unix, delegate cancel sends SIGTERM to the parent, waits up to 750 ms, then kills the process group. "
        "Windows has no graceful step and kills the Job Object at once. "
        "Timeouts, custom scripts and preview capture also kill at once on every platform. "
        "The kill then waits up to 800 ms and reports what is left. "
        "A delegate summary or script result names the count, or says the exit could not be verified. "
        "Preview capture writes the same note to the daemon log. "
        "On Unix, a process that starts its own session or group is not killed or counted."
    )


def governance(wiring_status):
    return [
        provider_tool_permissions(wiring_status),
        redaction_and_spill(wiring_status),
        preview_url_policy(wiring_status),
        process_tree_teardown(wiring_status),
        handoff_lifecycle(wiring_status),
        schedule_state(wiring_status),
        schedule_incidents(wiring_status),
    ]


def schedule_state(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-daemon/src/schedule_output.rs", "self.store.prepare_dispatch(run,"),
        ("rust/crates/fw-daemon/src/schedule_output.rs", "retry_ladder::terminal(record,"),
        ("rust/crates/fw-daemon/src/schedules/store/runs.rs", "retry_ladder::terminal(record,"),
        ("rust/crates/fw-daemon/src/schedules/prompt_context.rs", "self.check_monitor(&run.schedule_id,"),
        ("rust/crates/fw-daemon/src/schedules/prompt_context.rs", ".notepad_entries(&run.schedule_id)"),
        ("rust/crates/fw-daemon/src/schedule_dispatch.rs", "respond_schedule_notepad(id, head,"),
        ("rust/crates/fw-mcp/src/tools/schedule_tools.rs", 'if name == "schedule_notepad"'),
        ("web/assets/bundles/ux-w4/04-fws-build-dialog.js", "ScheduleState?.editor(document, fwsCall)"),
        ("web/assets/bundles/ux-w4/03-fws-output-label.js", "ScheduleState?.retryLabel(s)"),
    ))
    return (
        f"**Schedule monitors, retries and notes** \u00b7 {status}. "
        "A schedule can name a `monitor` command. Orbis runs it before each cadence run, without a shell, and skips "
        "the run with a `no_change` receipt when the output bytes match the last dispatched run. A command that fails, "
        "times out or prints over 256 KiB fails the run. Default timeout 30 s, maximum 120 s. Manual runs skip the monitor. "
        "A run that failed with a proven zero tool calls retries after 5, 15, then 30 minutes. Unknown tool counts never retry. "
        "Each schedule keeps notes through the notepad route or the `schedule_notepad` MCP tool, which requires a "
        "full-access session: 16 KiB per value, "
        "64 KiB in total, deleted with the schedule. Up to 8 KiB of them join each run's prompt. "
        "Backlog schedules and fixed-prompt local jobs keep their saved prompt: a monitor still decides whether they run, "
        "but its change and the notes are not added. "
        "Edit monitors and notes in the schedule editor. Monitors cannot be set over MCP."
    )


def schedule_incidents(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-daemon/src/schedules/state_db.rs", "incidents::apply(conn, changes)"),
        ("rust/crates/fw-daemon/src/schedule_dispatch.rs", "respond_schedule_incidents(res, head,"),
        ("web/assets/schedule_incidents.js", 'mount("scheduleIncidentsPanel"'),
        ("web/index.html", 'id="scheduleIncidentsPanel"'),
        ("web/index.html", "/assets/schedule_incidents.js"),
        ("desktop/src/components/scheduled-tasks/SchedulesView.tsx", "<ScheduleIncidents />"),
        ("desktop/src-tauri/src/panel_ipc.rs", '("PATCH", SCHEDULE_INCIDENT, true)'),
    ))
    return (
        f"**Schedule incidents** \u00b7 {status}. "
        "A failed or timed-out run opens an incident for its schedule, and so do two monitor failures in a row. Later "
        "failures join the open incident, so a schedule has at most one unresolved incident. It resolves when a later run "
        "succeeds. A monitor incident also resolves when the monitor runs and finds no change, but not on a manual run, "
        "which skips the monitor. A cancelled run opens none. Acknowledge or resolve an incident in Settings on the web, "
        "in Scheduled Tasks on the desktop, or through the incidents route. An incident stores times, counts, the "
        "run id and a short reason code, never prompts, output or error text. Each schedule keeps its 20 newest resolved "
        "incidents, and deleting the schedule deletes them. Built-in improvement loops are not tracked."
    )


def tool_schema_sanitization(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-core/src/schema_sanitizer.rs", "pub fn sanitize_parameter_schema("),
        ("rust/crates/fw-core/src/schema_sanitizer/json_pointer.rs", "pub fn resolve_local_schema_ref("),
        ("rust/crates/fw-core/src/arg_coercion.rs", "pub fn coerce_tool_args_map("),
        ("rust/crates/fw-daemon/src/native_harness/payload.rs", "sanitize_openai_tool_schemas(&request.tools)"),
        ("rust/crates/fw-mcp/src/tools/mod.rs", "sanitize_mcp_tool_descriptors("),
        ("rust/crates/fw-mcp/src/protocol.rs", "coerce_tool_args_map(raw_schema, &args_map)"),
    ))
    return (
        f"**Tool schema sanitization & argument coercion** \u00b7 {status}. "
        "Outbound OpenAI tool schemas in "
        "[native_harness/payload.rs](../rust/crates/fw-daemon/src/native_harness/payload.rs) "
        "and MCP descriptors in [fw-mcp/src/tools/mod.rs](../rust/crates/fw-mcp/src/tools/mod.rs) run through "
        "[schema_sanitizer.rs](../rust/crates/fw-core/src/schema_sanitizer.rs) to fill bare object schemas, "
        "drop `$ref`-adjacent `default` keywords, and deterministically rename property keys to "
        "`^[a-zA-Z0-9_-]{1,64}$` with reversible unrenaming, rewriting local `#/.../properties/...` `$ref` "
        "pointers to the new names (outbound schemas keep their `$ref`s). "
        "Incoming MCP tool calls in [protocol.rs](../rust/crates/fw-mcp/src/protocol.rs) resolve against each "
        "tool's raw unsanitized schema via [arg_coercion.rs](../rust/crates/fw-core/src/arg_coercion.rs), which "
        "follows local `#/...` JSON Pointers with cycle, depth and visit limits, restores original keys, coerces "
        "top-level stringified JSON scalars, and stringified objects and arrays, keeps numbers it cannot hold "
        "exactly as strings, and rejects NULs revealed by that parsing. Keys declared only under `contains`, `not`, `propertyNames` or `contentSchema` are not "
        "unrenamed."
    )


def preview_url_policy(wiring_status):
    status = wiring_status((
        ("rust/crates/fw-daemon/src/browser_url_policy.rs", "pub fn check_preview_url("),
        ("rust/crates/fw-daemon/src/preview_routes.rs", "browser_url_policy::check_preview_url(trimmed)"),
        ("rust/crates/fw-daemon/src/preview_routes.rs", "validate_preview_url(&req.url)"),
        ("rust/crates/fw-daemon/src/preview_routes.rs", "validate_preview_url(raw_url)"),
        ("rust/crates/fw-daemon/src/http/interaction_routes.rs", "preview_routes::respond_open("),
        ("rust/crates/fw-daemon/src/http/connection.rs", "preview_routes::respond_screenshot("),
    ))
    return (
        f"**Preview URL safety** \u00b7 {status}. "
        "Preview open and screenshot requests check the URL with "
        "[browser_url_policy.rs](../rust/crates/fw-daemon/src/browser_url_policy.rs) before a browser starts. "
        "Loopback, LAN, Tailscale and public addresses are allowed. Refusals return HTTP 400 without echoing the URL: "
        "`preview_url_metadata_blocked` (cloud metadata), `preview_url_link_local_blocked`, "
        "`preview_url_contains_secret` (userinfo or a key-shaped value) and `invalid_preview_url` "
        "(malformed, or not `http`/`https`). "
        "The check does not resolve hostnames or follow redirects, so a page that redirects to a blocked address, "
        "or a hostname that resolves to one, is not stopped."
    )


def handoff_lifecycle(wiring_status):
    module = "rust/crates/fw-hooks/src/handoff_snapshot"
    status = wiring_status((
        ("rust/crates/fw-hooks/src/main.rs", "handoff_snapshot::run("),
        ("rust/crates/fw-hooks/src/registry.rs", "&[STOP, USER_PROMPT_SUBMIT, PRE_COMPACT, POST_TOOL_USE, SESSION_START]"),
        (f"{module}.rs", "lifecycle::dispatch("),
        (f"{module}/lifecycle.rs", "PRE_COMPACT => compact::evaluate(ctx)"),
        (f"{module}/lifecycle.rs", "POST_TOOL_USE => nudge::evaluate(ctx)"),
        (f"{module}/lifecycle.rs", "SESSION_START => delta::evaluate(ctx)"),
    ))
    return (
        f"**Snapshots around compaction** \u00b7 {status}. "
        "`handoff_snapshot` writes a bounded, SHA-256-checked snapshot on `PreCompact` without a model call. "
        "Opt-in settings hold one proactive Claude Code compaction per session, ask for a clean finish at 80% of the clear threshold, "
        "and restore only changed items after compaction (at most 2,500 tokens). "
        "See [Snapshot around compaction](hooks.md)."
    )


def _production_wired(checks):
    """Verify every token appears in non-test production source."""
    return all(
        token in atlas.production(atlas.ROOT / path)
        for path, token in checks
    )


def skills_guard(_wiring_status=None):
    wired = _production_wired((
        ("rust/crates/fw-core/src/skills_guard.rs", "threat_patterns::scan_text_bytes("),
        ("rust/crates/fw-core/src/skills_guard.rs", "sha256_manifest("),
        ("rust/crates/fw-hooks/src/guards/threats.rs", "threat_patterns::scan_shell_command_after("),
        ("rust/crates/fw-hooks/src/guards/shell.rs", "threat_patterns::is_agent_persistence_target("),
        ("rust/crates/fw-hooks/src/guards/shell.rs", "threats::inspect_executable_commands("),
        ("rust/crates/fw-daemon/src/live_routes/workspace.rs", "scan_skill("),
        ("rust/crates/fw-daemon/src/shared_skills.rs", "scan_skill_directory_with_files("),
        ("rust/crates/fw-daemon/src/shared_skills.rs", "SkillProvenanceLedger"),
        ("rust/crates/fw-daemon/src/shared_skills/bundle.rs", "scan_skill_bundle("),
        ("rust/crates/fw-daemon/src/http/panels/skills.rs", "verify_before_save("),
        ("rust/crates/fw-daemon/src/http/panels.rs", "skills::respond("),
    ))
    status = "Live & Wired" if wired else "Partially Wired / Drifted"
    return (
        f"**Shared skills & threat patterns ({status}).** Fleet > Skills manages sharing via /v1/skills. "
        "`fw-core::threat_patterns` is the single canonical threat-pattern registry shared across "
        "[skills_guard](../rust/crates/fw-core/src/skills_guard.rs) and "
        "[fw-hooks](../rust/crates/fw-hooks/src/guards/threats.rs). "
        "`PUT /v1/skills` screens custom and enabled installed skills fail-closed before activation, "
        "records SHA-256 provenance digests and external trust tiers in the sibling "
        "`skills_provenance.json`, and returns redacted findings and verdicts. "
        "The desktop and web editors preserve trust tiers. A blocked saved skill is excluded from staging individually. "
        "The manifest covers only stageable files. Shell hooks request approval for standalone authentication headers "
        "sent outside loopback and block persistence writes to agent instruction files (`AGENTS.md`, `CLAUDE.md`, "
        "`GEMINI.md`, `.cursorrules`, `SKILL.md`) and credential-store exfiltration. "
        "When `claude_ml_context_isolation` is enabled, Claude skips skills with ML markers in any staged file."
    )


def child_checkpoint_relaunch(wiring_status):
    daemon = "rust/crates/fw-daemon/src/"
    status = wiring_status((
        ("rust/crates/fw-core/src/child_checkpoint.rs",
         "pub const DEFAULT_CHILD_CHECKPOINT_TOKENS: u64 = 100_000"),
        ("rust/crates/fw-hooks/src/registry.rs", "child_checkpoint::MODULE_NAME"),
        ("rust/crates/fw-hooks/src/main.rs", "child_checkpoint::run("),
        (daemon + "runtime/daemon_loop.rs", "sessions.into_shared()"),
        (daemon + "runner/service/dispatch.rs", "self.track_checkpoints("),
        (daemon + "runner/service.rs", "self.hand_over(&mut event)"),
        (daemon + "runner/service/checkpoint.rs", "ChildCheckpoint::load("),
        (daemon + "subprocess_runner/runner.rs", "self.config.child_checkpoint_tokens"),
    ))
    return (
        f"**Delegated child checkpoints & relaunch** \u00b7 {status}. "
        "The opt-in `child_checkpoint` hook writes a redacted checkpoint of at most "
        "2,500 tokens when a delegated Claude or Codex child reaches 100,000 context "
        "tokens, and asks it to end with `CONTINUE`. The "
        "[daemon](../rust/crates/fw-daemon/src/runner/service/checkpoint.rs) verifies "
        "the checkpoint, ends the run as `continued` and starts a fresh child in the "
        "same worktree with the original task, at most three times per task. "
        "The delegates API reports the chain under `checkpoint`. Relaunches need the "
        "hook installed and `delegate_runner` enabled. Scheduled, refill, peer-owned, "
        "Antigravity and local model runs are excluded."
    )


def delegate_hardening(wiring_status):
    daemon = "rust/crates/fw-daemon/src/"
    status = wiring_status((
        (daemon + "http/delegate_schema.rs", "parse_output_schema"),
        (daemon + "runner/structured.rs", "impl CompletionSink for StructuredSink"),
        (daemon + "runner/outage_sink.rs", "impl CompletionSink for OutageSink"),
        (daemon + "runner/service/launch.rs", "self.prefix_stagger("),
        ("rust/crates/fw-mcp/src/tools/delegate_tools.rs", '"output_schema"'),
        ("web/assets/ops_panels.js", "outageText("),
    ))
    return (
        f"**Structured results, provider outages & launch gap** \u00b7 {status}. "
        "`POST /v1/delegates` and `delegate_task` accept an optional `output_schema`. A reply "
        "that does not match gets one read-only repair attempt. "
        "With `usage_limit_recovery` on, a prompt or delegate that failed on a provider outage "
        "before doing any work is retried up to seven times within an hour. A delegate waits "
        "at most 15 minutes. `prefix_stagger_ms` (default 0) spaces out delegates that start on "
        "the same model. See [Delegate results and recovery](DELEGATES.md)."
    )


def context_precedence(wiring_status):
    checks = (
        (
            "rust/crates/fw-daemon/src/context_policy/policy.rs",
            "MIN_CLEAR_COMPACT_HEADROOM_TOKENS",
        ),
        (
            "rust/crates/fw-daemon/src/context_policy/migration.rs",
            "pub fn migrate_legacy_policy(",
        ),
        (
            "rust/crates/fw-daemon/src/context_policy/verifier.rs",
            "snapshot_failed_backstop_alert",
        ),
        (
            "rust/crates/fw-daemon/src/context_policy/verifier.rs",
            '"claude-opus-5-6"',
        ),
        (
            "rust/crates/fw-core/src/context_precedence.rs",
            "pub fn evaluate_from_paths(",
        ),
        (
            "rust/crates/fw-cli/src/doctor_context_precedence.rs",
            "check_context_precedence(",
        ),
        (
            "rust/crates/fw-daemon/src/runtime/daemon_loop.rs",
            "record_startup_context_precedence(",
        ),
        (
            "rust/crates/fw-daemon/src/threads/store.rs",
            "validate_policy_write(",
        ),
    )
    status = wiring_status(checks)
    return (
        f"**Context precedence & doctor validation** \u00b7 {status}. "
        "Orbis enforces clear-before-compact precedence "
        "(`clear + 40,000 <= compact`) across "
        "[context_policy](../rust/crates/fw-daemon/src/context_policy/policy.rs) "
        "(Claude 120K/175K, Codex 100K/160K, Antigravity 150K/190K defaults, "
        "explicit validation errors without silent clamping, and deterministic "
        "v1/v2 legacy migration in "
        "[migration.rs](../rust/crates/fw-daemon/src/context_policy/migration.rs)), "
        "[verifier.rs](../rust/crates/fw-daemon/src/context_policy/verifier.rs) "
        "(deferring blocked clears below the compact backstop, requiring "
        "snapshot + SHA verification at clear and backstop compaction with "
        "emergency alert fallback, 3600s Claude cache TTL default, and "
        "`claude-opus-5-6`/`gpt-6.2-sol`/`gpt-6-luna` profiles), and the "
        "shared [context_precedence](../rust/crates/fw-core/src/context_precedence.rs) "
        "check wired into `fleet-watch doctor`, daemon startup diagnostics, "
        "and policy write validation."
    )


def knowledge_notes(root, wiring_status):
    notes = []
    if (root / "rust/crates/fw-daemon/src/context_packet.rs").is_file():
        notes.append(
            "**Context packets and routine memory (Live & Wired).** "
            "Authenticated browser prompts can save explicit formatting "
            "preferences. Project memory search includes archived task "
            "preferences. Supplemental limits are 22 KiB for orchestration, "
            "16 KiB for delegates and 8 KiB for local text workers. Peer "
            "dispatch excludes local grounding."
        )
    notes.append(context_precedence(wiring_status))
    return notes


def restart_when_idle(wiring_status):
    daemon = "rust/crates/fw-daemon/src"
    status = wiring_status((
        ("web/index.html", "/assets/restart_panel.js"),
        ("web/assets/restart_panel.js", "postUpdaterRestartWhenIdle"),
        ("web/assets/restart_panel.js", "postUpdaterRestartCancel"),
        ("web/assets/restart_panel.js", "postUpdaterRestartForce"),
        (f"{daemon}/http/preflighted_dispatch.rs", "updater_restart_routes::"),
        (f"{daemon}/runtime/daemon_loop.rs", "restart.poll("),
        (f"{daemon}/runtime/daemon_loop.rs", "shutdown::finish("),
        (f"{daemon}/main.rs", "--restart-when-idle"),
    ))
    return (
        f"**Restart when idle** · {status}. Use Settings > Restart Daemon or `fw-daemon --restart-when-idle "
        "[--deadline-s N]`. The daemon refuses new work with 503 `daemon_draining`, waits for running work, then "
        "restarts. At the deadline (120 seconds by default) it accepts work again unless the request chose to restart. "
        "`GET /v1/updater/status` reports what is still running and the result of the last restart."
    )


T3_DELIVERY_AND_RESTORE = (
    "**T3 delivery and mailbox** — Live & Wired. The bridge reads SQLite projections in "
    "read-only mode. Auto and Queue can use the installed T3 CLI after an explicit MCP "
    "runtime refusal. Steer keeps its runtime restriction. The receipt's `delivered_mode` "
    "repeats what T3 reported: steered, queued or started. Restricted transfers return "
    "HTTP 403. Check T3 runtime permissions before retrying the same takeover. An "
    "uncertain send stays in the delivery journal. POST /v1/messages queues T3 delivery "
    "independently of admission. The daemon sends queued envelopes in batches of eight, "
    "rechecks restricted recipients and records each delivery in "
    "`delivery-obligations.sqlite3`. A failed send is tried up to six times. An "
    "uncertain send is repeated only by the operator. Urgent messages notify verified "
    "native threads and delegates without copying the body into a wake.",
    "**Bookmark restore** — Live & Wired. With automatic restore enabled, the next "
    "recorded prompt uses the verified bookmark once and saves its digest with the user "
    "turn. An existing clear snapshot can supply the same summary. Auto routing can "
    "replace older conversation with a verified summary. It preserves system "
    "instructions, pinned turns and handoffs, and stops if required context exceeds the "
    "model or CLI budget. T3 checkpoints carry up to 4 KiB of portable summary with the "
    "full bookmark digest and generation. After launch, the receiving node retries "
    "pending profile writes on reopen and during recovery without relaunching. The "
    "profile retains inherited ML restrictions even without a bookmark.",
)
