# Orbis hooks

The native hook executable is `fw-hook-shim`. Install the binary for your platform using the [setup guide](SETUP.md). To check the binary and inspect existing client registrations, run

```sh
fw-hook-shim --version
fleet-watch doctor --json
fleet-watch hooks doctor
fleet-watch hooks repair --dry-run
```

Keep the skill directory at `~/.fleet-watch`. The deployed files are

- `hooks-pack/adapters/` for `antigravity.py`, `claude_code.py`, `codex.py` and `codex_t3.py`
- `feature-lane-runtime/tools/` for `feature_lane.py` and `feature_native_receipt.py`
- `bin/` for `fw-hook-shim` or `fw-hook-shim.exe`

Agent worktrees disappear after cleanup. The installer refuses skill directories inside a `*-wt` folder or linked worktree.

`fleet-watch hooks doctor` reads Claude settings and status line, both Codex command fields, Antigravity groups and nested hooks, and up to 64 T3 homes under `~/.t3/userdata/providers/antigravity/`. It exits 1 for missing targets, ephemeral worktrees, inaccessible or invalid configs and incomplete provider scans. Scripts outside the deployed directories are advisory. Inspection writes nothing.

In Antigravity, the legacy `auto_clear` and `auto_restore` groups register commands for both `SessionStart` and `PreInvocation`. The doctor checks both events.

`fleet-watch hooks repair --dry-run` previews changes. It exits 1 for unreadable files or unresolved problems. Use `--apply` to redirect missing or ephemeral managed script and shim invocations to installed copies. A matching filename alone is insufficient. Repair refuses linked config paths, duplicate JSON keys, files over 2 MB and concurrent edits detected before replacement. It preserves a UTF-8 BOM and unrelated settings. Each replacement is atomic per file. Restore the adjacent `<file>.bak-<UTC stamp>` backup to undo a change. Check `errors` and `backups` for partial results.

The daemon serves `GET /v1/hooks/health` and `POST /v1/hooks/repair`. Only `{"apply": true}` requests writes. An empty body or `{}` previews them. The repair endpoint rejects paired peers with HTTP 403. Browser sessions must pass a same-origin check.

## Configure a guard

Copy the [example config](../examples/hooks/config.example.json) to a private local file. Set the top-level `enabled` flag and enable each guard you intend to register. Each invocation reads one module's settings. For example, this config requests confirmation before publishing a package.

```json
{
  "schema_version": 1,
  "enabled": true,
  "modules": {
    "guard_commands": {
      "enabled": true,
      "rules": [
        {"id": "publish", "pattern": "\\bnpm\\s+publish\\b", "action": "ask"}
      ]
    }
  }
}
```

| Guard | Checks |
| --- | --- |
| `guard_commands` | Searches configured regular expressions in shell commands. Deny rules take precedence over ask rules. Bash and PowerShell rules also apply to Monitor. |
| `prompt_cache_guard` | Advises on active-session rule edits and possible cache expiry. Set `strict` to `true` to deny those edits. |
| `surgical_read_guard` | Suggests an outline or range for large whole-file reads. |
| `write_security_scan` | Looks for common dangerous code in text an agent is about to write. Warns by default. Set `action` to `ask` or `deny` to stop the write. |
| `guard_paths` | Checks configured tool paths against absolute prefixes. |
| `guard_protected_branches` | Inspects literal Git pushes and checkout/commit sequences for configured branches. |

Command patterns use Rust regex syntax. Each rule searches the first and last 16,384 characters. When those windows leave unexamined text, or the cumulative scan exceeds 65,536 characters, the guard asks for confirmation unless it has already found a deny. The built-in Coach owner rule defaults to deny for recognized approval and rejection commands. These are best-effort checks of the submitted text.

The module's `on_error` setting controls the decision for a fully read event that the guard cannot evaluate. Command, branch and path guards ask for confirmation on unreadable or oversized input. An invalid config also asks. For the installed `hooks-config.json` and `hooks-guard-config.json`, the daemon's saved Safety switches override individual guard enable flags. The top-level enable flag still applies.

## Register and test

Configure your client's `PreToolUse` command hook to run the shim with the absolute paths to the executable and config. For a Claude Code client, the command for the example above is

```sh
fw-hook-shim --module guard_commands --config "/absolute/path/to/hooks-guard-config.json"
```

The client sends one JSON event on standard input. You can exercise the same command locally before enabling it. Supply this event as stdin

```json
{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"npm publish"}}
```

The response contains `hookSpecificOutput.permissionDecision` set to `ask` and the rule ID `publish` in the reason. Changing the command to `npm test` returns `{}`. Register the path and branch guards the same way with their respective module names.

## Protect context and limit output

Both new guards default to disabled. Register each with `--module NAME --config PATH` for `PreToolUse`. Advisories use `hookSpecificOutput.additionalContext` and leave tool arguments and permissions unchanged.

- `prompt_cache_guard` treats a nonempty `session_id` or a positive context token count as active. It checks direct edits and writes to `GEMINI.md`, `CLAUDE.md`, `AGENTS.md`, `.cursorrules`, `user_global`, `copilot-instructions.md` and `.mcp.json`. It checks `SKILL.md`, `hooks.json` and `mcp_config.json` only under `.agents`, `.gemini`, `.claude`, `.cursor`, `skills` or `hooks` directories. It also recognizes files under `.agents/rules`, `.gemini/rules`, `.claude/rules` and `.cursor/rules`. With an absolute event `cwd`, only paths within that workspace qualify. Otherwise the guard uses the supplied path alone. Shell commands are outside this check. Strict mode requires `on_error` set to `ask` (the default).
- Hosts can also call that module on `UserPromptSubmit`. Supply integer `idle_secs` and `active_context_tokens` (or `context_tokens`) at the top level of either event. The hook suggests compaction when idle time exceeds the cache lifetime and context exceeds 100,000 tokens. Set `modules.prompt_cache_guard.cache_ttl_secs` to `3600` for an active one-hour cache. The default is `300`. A host can override it per event with top-level `cache_ttl_secs` of `300` or `3600`. Missing measurements produce no expiry prediction. The hook keeps no session history.
- `surgical_read_guard` checks `Read`, `read_file` and `view_file` over 400 lines or 24,576 bytes. It skips files it cannot verify and reads with a positive `limit` or a valid positive `EndLine` (`end_line`). If supplied, `StartLine` (`start_line`) must be positive and no greater than the end line. A start line or `offset` alone still triggers advisory guidance. Resolve relative paths with the event's absolute `cwd`.
- `write_security_scan` checks file writes, edits, multi-edits, notebook edits and `apply_patch`. It offers 25 waivable rules. The 24 pattern rules cover shell and code injection, unsafe deserialization, unsafe HTML, disabled TLS checks and weak encryption modes. The `unsafe_install_command` rule checks commands in package scripts, hook settings and skill instructions. The scan can miss problems.
  - It sees only the new text, so a partial edit is checked without the rest of the file, and line numbers count from the start of that text. For a patch, they count added lines per file.
  - Reports name the rule, file and line and never repeat the code. They list at most 5 lines per rule and 20 findings.
  - A write over 256 KiB, an unknown input shape or invalid settings produces a `not scanned` warning. The write goes ahead even when `action` is `deny`, unless `on_error` is `ask`.
  - To accept a finding, add a waiver in Settings → Write Scan Waivers or with `PUT /v1/hooks/write-scan`. Each waiver covers one rule, file, starting line and exact text. For `unsafe_install_command`, paste the entire command including all continuation lines. Other rules use one line. The browser hashes the text locally. API clients must hash the UTF-8 lines joined by `\n` without a final newline, preserving whitespace. The daemon stores up to 256 in `write_scan.json`.
- A warning from a daemon Safety rule is now shown together with the guard's own decision.

When a host supplies a `session_id` and an absolute JSONL `transcript_path`, the guards can use up to 128 rows from the last 512 KiB of that file. They ignore an unfinished final line, sidechains and other sessions, stop at compaction in the active session and retain no transcript data.

- On `UserPromptSubmit`, the cache guard reads Claude Code assistant usage or Codex `token_usage_record` rows matching the session (falling back to the thread ID when the session ID is absent). Legacy Codex totals alone cannot trigger a hint. Two distinct consecutive responses from the same model with at least 100,000 input tokens each and zero cache reads trigger a warning. A drop from at least 100,000 cached tokens to zero on another large prompt suggests possible prefix invalidation. These advisories require explicit counts and never block submission.
- With Claude Code history, a large whole-file read gets a more specific reminder if a prior read of the same path succeeded without a requested range and no subsequent direct edit is visible. The previous result may have been truncated. The guard cannot detect external changes. Missing history leaves the ordinary large-read hint in place.

Native Antigravity `read_file`, `write_file` and `edit_file` use `Path` before any aliases. The read guard and non-strict cache guard allow unreadable, oversized or invalid events. Strict cache mode asks on input errors unless it can identify a top-level `UserPromptSubmit` event. Send the event name first so it is available even if stdin is interrupted.

Use `fleet-watch compact-output --stdin --max-tokens 2048` to limit the text returned to a model. The same flag works with wrapped commands. It reserves one token per UTF-8 byte, a conservative upper bound for byte-level BPE. The tighter of the token and byte limits wins. The budget covers the compacted text, excluding JSON encoding, status metadata and the raw log.

For noisy command output, run `fleet-watch compact-output --error-context 2 --max-bytes 8192 -- <command>` or pipe text to `fleet-watch compact-output --stdin`. On truncation, the compactor reserves up to half the available space for complete diagnostic hunks, up to 64 lines. It keeps two surrounding lines on each side by default (choose 0 to 8), merges overlaps and marks each omitted byte range. Very small budgets or oversized diagnostics can still lose errors. An explicit `--lines N` selects only the final N lines after compaction. Use the raw command log for full output.

## Other native entry points

| Module | Arguments |
| --- | --- |
| `usage_hook` | `--skill-dir DIR`, optionally `--compact` |
| `usage_statusline` | `--skill-dir DIR`, optionally `--quiet`, `--wrap` or `--compact` |
| `dispatch_gate_hook`, `auto_refill` | `--skill-dir DIR` |
| `rag_inject`, `lesson_prompt_inject`, `polymath_research`, `handoff_snapshot`, `child_checkpoint` | `--config PATH` or `--skill-dir DIR` |

The [hook configuration schema](../examples/hooks/schema.json) also describes historical modules. The shim has no `auto_clear` or `auto_restore` command. Keep existing client reset and restore adapters until an equivalent is available. `handoff_snapshot` alone writes and verifies a bounded Markdown snapshot on idle `Stop` and on `PreCompact`. Enable the top-level switch and `modules.handoff_snapshot.enabled`, and set `handoff_path` under an existing `roots.references` directory. With `--skill-dir`, the shim reads `hooks-config.json` there. Skips and failures return the event's normal no-op reply, so the exit status cannot authorize a reset.

## Snapshot around compaction

`handoff_snapshot` also handles three context events. Run `fleet-watch hooks install --client NAME --module handoff_snapshot` again to register them on an existing install. Claude Code and Codex dispatch all three. Antigravity has no `PreCompact` or `PostToolUse` registration, so it relies on idle `Stop`.

| Event | Setting under `modules.handoff_snapshot` | Default | Effect |
| --- | --- | --- | --- |
| `PreCompact` | `pre_compact` | `true` | Writes the snapshot (4,096 bytes by default) and checks the stored file's SHA-256. |
| `PreCompact` | `pre_compact_block_once` | `false` | Claude Code only. Exits 2 to hold one automatic compaction per session. |
| `PostToolUse` | `soft_stop_nudge` | `false` | At `nudge_pct` (80) percent of the clear threshold, writes a snapshot and asks the agent to finish its current step. Repeats after `nudge_cooldown_s` (600). |
| `SessionStart` with source `compact` | `delta_restore` | `false` | Adds only the Git, verification and dispatch items that changed since the snapshot. |

The last three settings need `state_root`, which holds one small state file per session. The clear threshold is `modules.auto_clear.token_limit`, or the thread's entry in `thread_token_limits`. Token counts come from the event when the host supplies them, otherwise from the newest usage row in the session transcript.

Claude Code also sends an `auto` trigger when it compacts to recover from a context-limit error, and blocking that fails the request. The hook therefore blocks only when the transcript proves headroom. The window comes from the event's `context_window.context_window_size` when supplied, otherwise from `context_window_tokens`. When falling back to `context_window_tokens` above 200,000, the hook checks the sampled transcript row's `message.model`: known 200K models (including plain `claude-opus-4-6` and `claude-sonnet-4-6` without `[1m]`) are capped to 200,000, native 1M models or explicit `[1m]` model IDs may use up to 1,000,000 unless `CLAUDE_CODE_DISABLE_1M_CONTEXT` is enabled (which caps every fallback window to 200,000), and unrecognized models never block. The last measured context (including `output_tokens`) plus everything written after or interleaved inside that response, counted at one token per byte, must fit in 90 percent of the window, with no later API error and no partial EOF line. In every other case compaction proceeds. `PreCompact` prints nothing on success because Claude Code would treat the output as instructions for the summary.

The delta stays within `delta_max_tokens` (at most 2,500, counted at one token per byte) and is injected at most once per recorded snapshot digest. It is skipped when nothing changed, or when another session or a manual handoff has replaced the snapshot file. A manual handoff kept by `manual_handoff` is never overwritten, so no snapshot is written in that case.

## Polymath research

`polymath_research` replaces a scheduled Polymath loop with a check on each prompt. It is opt-in and runs on `UserPromptSubmit`. When a prompt matches enabled Polymath Packs, it adds each pack's name, domain and description as read-only advice. It does no research itself, starts no agent and edits no project files. A pack appears once per session.

Set the top-level switch and `modules.polymath_research.enabled` to `true` in `hooks-config.json`, then register it with `fleet-watch hooks install --module polymath_research --skill-dir DIR`. `hooks.polymath_research` in `daemon/hooks_toggles.json` overrides the module switch, but not the top-level one. An unreadable overlay turns the hook off.

| Setting | Default | Range |
| --- | --- | --- |
| `limit` | `3` | 1 to 16 packs |
| `max_chars` | `2000` | 64 to 20,000 characters |
| top-level `limits.output_bytes` | `4096` | 256 to 32,768 bytes |

The hook reads `daemon/polymath-packs.json` in the skill directory, or `polymath-packs.json` beside `hooks-config.json` if the first file is missing. It skips packs that are disabled, removed, changed since they were pinned or flagged by the content scan, even if the finding was waived. Built-in starter packs count once they are saved. If a file is missing, corrupt, oversized or redirected, the hook adds nothing and the prompt continues.

## Delegated child checkpoints

`child_checkpoint` stops a delegated child from compacting again and again. It is opt-in and runs on `SessionStart`, `UserPromptSubmit` and `PostToolUse` for Claude Code and Codex. The first two only record which session belongs to the child, so a CLI that the child starts itself cannot take over its checkpoint. Set the top-level switch and `modules.child_checkpoint.enabled` to `true` in `hooks-config.json`, then register it with `fleet-watch hooks install --module child_checkpoint --skill-dir DIR`. If you installed it when it ran on `PostToolUse` alone, run that command again.

When the child's context reaches the threshold (100,000 tokens by default), the hook writes a redacted checkpoint of at most 10,000 bytes, about 2,500 tokens. It holds the goal, progress, open items, modified files and branch. The hook then asks the child to end its turn with a `CONTINUE` report.

The daemon verifies the checkpoint of a child it started, ends that run as `continued`, and starts a fresh child in the same worktree with the original task and the checkpoint. The parent thread is told once the fresh child exists, and gets that child's result separately. In a delegate batch, the `continued` run counts as finished, so the fresh child's result arrives outside the batch.

A task may use three fresh children. The `checkpoint` field on `GET /v1/delegates/{id}` shows `relaunch_count`, `continued_from`, `relaunched_as` and, when a chain stops early, `terminal_reason`:

| `terminal_reason` | Meaning |
| --- | --- |
| `checkpoint_missing`, `checkpoint_corrupt`, `checkpoint_unreadable` | The child reported `CONTINUE` without a usable checkpoint. The run is `failed`. |
| `checkpoint_relaunch_cap_reached` | Three fresh children already ran. The run is `blocked`. |
| `checkpoint_relaunch_at_capacity` | Every runner slot or concurrency limit stayed busy for two minutes. The run is `blocked`. |
| `relaunch_quota_held` | Provider pacing hold, the 85% worker quota cap, or an unreadable quota meter held relaunch for two minutes. The run is `blocked`. |
| `survivors_present` | Child processes remained running (or exit could not be verified) after teardown, so no successor started. The run is `blocked`. |
| `checkpoint_relaunch_failed` | The fresh child was refused (for example by managed policy, a missing parent ceiling, or an oversized prompt). A lowered parent permission ceiling instead clamps the fresh child's permission mode monotonically across hops. The run is `blocked`. |
| `checkpoint_relaunch_interrupted` | The daemon stopped, or the finished run changed, before the fresh child started. The run is `blocked`. |

A `blocked` run with a usable checkpoint keeps it, and `latest_checkpoint_path` says where it is, so you can resume by hand. The daemon keeps 64 checkpoints and removes the oldest ones beyond that. In every other case it deletes the file when the run ends and clears `latest_checkpoint_path`. After a handover, the text is already in the fresh child's prompt.

Cancelling a run during its handover ends the chain. The request is recorded and accepted, and the run ends `cancelled`.

The daemon reads the hook setting each time it starts a child, so a change applies to the next child without a restart. A missing or `null` `threshold_tokens` means 100,000, and an invalid one turns the feature off. `delegate_runner.child_checkpoint_tokens` is read at startup and wins over the hook setting.

Daemon checkpoint tracking defaults to off unless `modules.child_checkpoint.enabled` is turned on in `hooks-config.json` (with top-level `enabled: true`) or `delegate_runner.child_checkpoint_tokens` is set in `config.json` (10,000 to 1,000,000, or `0` to keep relaunches off even when the hook is enabled). Other delegated children, recognized by a `%` in the thread ID or a `thread:subagent:` prefix, use `modules.child_checkpoint.threshold_tokens`. They get a checkpoint under `child-checkpoints` in the skill directory, and their own parent decides what to do with it. Scheduled, refill, peer-owned, Antigravity and local model runs do not take part.

## Managed thread context

For daemon-managed sessions, use `GET` and `PUT /v1/context-policy`. Both automatic actions default to off. The threaded harness and recorded web prompts apply this policy independently of client hook registration. The harness uses the matching provider and model registry entry for capacity and a compatible compact recommendation when no manual threshold or window takes precedence. A caller can explicitly signal `task_handoff_complete` for the after-task trigger.

The harness response reports `context_action` as `hold`, `compact`, `compact_skipped` (no smaller summary), or `clear_with_handoff`. Compaction reduces the outgoing prompt. An automatic clear appends a redacted snapshot of the latest completed assistant message to the thread log, verifies it, then publishes the clear audit. The original transcript remains available for display. Subsequent prompts, retrieval and exports respect the verified boundary. If verification fails, the daemon refuses the reduced prompt. The manual clear endpoint still replaces the log.
