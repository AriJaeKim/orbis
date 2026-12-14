# Orbis hooks

The native hook executable is `fw-hook-shim`. Install the binary for your platform using the [setup guide](SETUP.md). To check the binary and inspect existing client registrations, run

```sh
fw-hook-shim --version
fleet-watch doctor --json
```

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
| `guard_paths` | Checks configured tool paths against absolute prefixes. |
| `guard_protected_branches` | Inspects literal Git pushes and checkout/commit sequences for configured branches. |

Command patterns use Rust regex syntax. Each rule searches the first and last 16,384 characters. When those windows leave unexamined text, or the cumulative scan exceeds 65,536 characters, the guard asks for confirmation unless it has already found a deny. The built-in Coach owner rule defaults to deny for recognized approval and rejection commands. These are best-effort checks of the submitted text.

The module's `on_error` setting controls the decision for a fully read event that the guard cannot evaluate. An unreadable or oversized input asks for confirmation. An invalid config also asks. For the installed `hooks-config.json` and `hooks-guard-config.json`, the daemon's saved Safety switches override individual guard enable flags. The top-level enable flag still applies.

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

## Other native entry points

| Module | Arguments |
| --- | --- |
| `usage_hook` | `--skill-dir DIR`, optionally `--compact` |
| `usage_statusline` | `--skill-dir DIR`, optionally `--quiet`, `--wrap` or `--compact` |
| `dispatch_gate_hook`, `auto_refill` | `--skill-dir DIR` |
| `rag_inject`, `lesson_prompt_inject`, `handoff_snapshot` | `--config PATH` or `--skill-dir DIR` |

The [hook configuration schema](../examples/hooks/schema.json) also describes historical modules. The shim has no `auto_clear` or `auto_restore` command. Keep existing client reset and restore adapters until an equivalent is available. `handoff_snapshot` alone writes and verifies a bounded Markdown snapshot on idle `Stop`. Enable the top-level switch and `modules.handoff_snapshot.enabled`, and set `handoff_path` under an existing `roots.references` directory. With `--skill-dir`, the shim reads `hooks-config.json` there. The hook returns `{}` even for skips and failures, so its exit status cannot authorize a reset.

## Managed thread context

For daemon-managed sessions, use `GET` and `PUT /v1/context-policy`. Both automatic actions default to off. The threaded harness and recorded web prompts apply this policy independently of client hook registration. The harness uses the matching provider and model registry entry for capacity and a compatible compact recommendation when no manual threshold or window takes precedence. A caller can explicitly signal `task_handoff_complete` for the after-task trigger.

The harness response reports `context_action` as `hold`, `compact`, `compact_skipped` (no smaller summary), or `clear_with_handoff`. Compaction reduces the outgoing prompt. An automatic clear appends a redacted snapshot of the latest completed assistant message to the thread log, verifies it, then publishes the clear audit. The original transcript remains available for display. Subsequent prompts, retrieval and exports respect the verified boundary. If verification fails, the daemon refuses the reduced prompt. The manual clear endpoint still replaces the log.
