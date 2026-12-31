# Configure agent clients

Use the client's MCP settings to register `fw-mcp` and the client's hook settings to enable supported `fw-hook-shim` modules. Review the active configuration for each client.

See [MCP setup](mcp-read-only.md), [native hooks](hooks.md) and [pinned packs](CONTENT_PINS.md).

## Native client installation

Put the matching `fw-hook-shim` binary on the client PATH. Preview one module
at a time with `fleet-watch hooks install --client claude --dry-run`. Choose
`claude`, `codex` or `antigravity`. Omit `--dry-run` to apply after reviewing
the command. Use `--host-home DIR` for a disposable absolute home and
`--skill-dir DIR` for Fleet Watch data. The installer defaults to `usage_hook`.

| Registration | Values for `--module` |
| --- | --- |
| UserPromptSubmit | usage_hook, lesson_prompt_inject, polymath_research, rag_inject |
| PreToolUse | auto_refill, dispatch_gate_hook, guard_commands, guard_paths, guard_protected_branches, prompt_cache_guard, surgical_read_guard, write_security_scan |
| SessionStart, UserPromptSubmit, PostToolUse | child_checkpoint |
| Stop, PreCompact, PostToolUse, SessionStart | handoff_snapshot |
| Claude statusLine | usage_statusline |

The six guards use `hooks.json` in the skill directory. Configure their
policies before enabling them. Installation preserves unrelated settings,
backs up an existing file beside it and verifies the written bytes. Restore
the printed backup to undo the change. For a newly created file remove the
added entry. Restart the client, review any trust prompt and confirm delivery
with a test event. File verification cannot establish client execution.

## MCP integration smoke

Build `fw-daemon` and `fw-mcp` in the default debug target directory and run
`python -I -B tests/mcp_daemon_smoke.py`. The test creates a temporary home,
Git repository and local provider fixture. PR and CI calls use a local gh fixture. The test runs the
real daemon with daemon_http, daemon_web_host, native_harness, delegate_runner,
daemon_schedules, daemon_worktrees and pr_watch enabled. Enable only the
features you use. Set mcp_manager.mcp_tool for registration management,
workflow_rules.coach.mcp_tools_enabled with an active coach mode for lessons,
and pass --collab-file and --queue-file for local sources. A saved schedule confirms enrollment only. A daemon with
the record-only dispatcher records due events without running prompts.
