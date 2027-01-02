# Native hooks reference (`fw-hooks` / `fw-hook-shim`)

`fw-hook-shim` (`rust/crates/fw-hooks`) is the native Rust hook executable for Claude Code, Codex, and Antigravity. It runs as a short-lived stdin/stdout JSON process with no Python runtime dependency, sharing one mode registry (`fw_hooks::registry::HOOK_MODES`) with `fleet-watch hooks` and `fw-daemon`.

For step-by-step guard setup and `write_security_scan` waivers, see [Orbis hooks](hooks.md). For legacy `auto_clear` / `auto_restore` Python adapter notes, see [Hook opt-in](HOOKS_AUTOCLEAR.md).

## CLI and daemon management

```sh
fw-hook-shim --version
fleet-watch hooks install --client claude|codex|antigravity [--module NAME] [--skill-dir DIR] [--host-home DIR] [--dry-run]
fleet-watch hooks doctor [--skill-dir DIR] [--host-home DIR] [--t3-providers-dir DIR] [--json]
fleet-watch hooks repair [--dry-run | --apply] [--skill-dir DIR] [--host-home DIR] [--t3-providers-dir DIR] [--json]
```

- `hooks install` defaults to `--module usage_hook`, resolves `fw-hook-shim` from `<skill-dir>/bin`, the sibling CLI directory, or `PATH`, refuses ephemeral `*-wt` or linked-worktree skill directories, and migrates legacy `--config <skill-dir>/hooks.json` guard entries to `hooks-config.json`.
- `hooks doctor` and `GET /v1/hooks/health` inspect host hook files and up to 64 T3 Antigravity provider homes under `~/.t3/userdata/providers/antigravity/` without writing (`hooks doctor` exits `5` on missing targets, ephemeral worktree paths, or unreadable configs).
- `hooks repair` and `POST /v1/hooks/repair` (`{"apply": true}`, local sessions only; empty body or `{}` previews; paired peers receive HTTP `403`) atomically rewrite dead or ephemeral managed paths after creating `<file>.bak-<UTC>` backups, refusing symlinks, duplicate JSON keys, files over 2 MB, or concurrent edits.
- Daemon routes for hook configuration and overlays:
  - `POST /v1/hook-modules/toggle` (`{"hook": "<name>", "enabled": bool}`): updates `<daemon_dir>/hooks_toggles.json` for the six `PreToolUse` guards plus `polymath_research`.
  - `POST /v1/hooks/config` (`{"hook": "<name>", "config": {...}}`): updates module settings in `hooks-config.json` (or `config.json` for skill-state hooks).
  - `POST /v1/hooks/guard-preview`: evaluates built-in deobfuscated shell/branch guard rules without executing a command.
  - `GET` / `PUT /v1/hooks/write-scan`: manages up to 256 SHA-256 line waivers in `write_scan.json`.

## Multi-provider host files and event matrix

| Client (`--client`) | Default host registration file | Override env var | Dispatched events |
| --- | --- | --- | --- |
| `claude` | `~/.claude/settings.json` | `CLAUDE_CONFIG_DIR` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop`, plus single-command `statusLine` |
| `codex` | `~/.codex/hooks.json` | `CODEX_HOME` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop` |
| `antigravity` | `~/.gemini/config/hooks.json` (plus T3 provider homes) | — | `SessionStart`, `PreInvocation` (mapped from `UserPromptSubmit`), `PreToolUse`, `Stop` |

Modes that require `PostToolUse` (`post_build_hygiene`, `child_checkpoint`) or Claude's `statusLine` (`usage_statusline`) cannot be registered on Antigravity. On Antigravity, `handoff_snapshot` registers `Stop`, `PreInvocation`, and `SessionStart` because Antigravity does not dispatch `PreCompact` or `PostToolUse`.

## All 16 `fw-hook-shim` modes

| Mode (`--module`) | Shim target flag | Config source | Registered events | Clients |
| --- | --- | --- | --- | --- |
| `guard_protected_branches` | `--config PATH` | `GuardOverlay` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `guard_paths` | `--config PATH` | `GuardOverlay` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `guard_commands` | `--config PATH` | `GuardOverlay` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `prompt_cache_guard` | `--config PATH` | `GuardOverlay` | `PreToolUse`, `UserPromptSubmit` (`PreInvocation` on `antigravity`) | `claude`, `codex`, `antigravity` |
| `surgical_read_guard` | `--config PATH` | `GuardOverlay` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `write_security_scan` | `--config PATH` | `GuardOverlay` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `usage_hook` | `--skill-dir DIR` (`[--compact]`) | `SkillState` | `UserPromptSubmit` (`PreInvocation`), `SessionStart`, `PostToolUse` (where supported) | `claude`, `codex`, `antigravity` |
| `usage_statusline` | `--skill-dir DIR` (`[--quiet] [--wrap] [--compact]`) | `SkillState` | `statusLine` | `claude` |
| `dispatch_gate_hook` | `--skill-dir DIR` | `SkillState` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `auto_refill` | `--skill-dir DIR` | `SkillState` | `PreToolUse` | `claude`, `codex`, `antigravity` |
| `post_build_hygiene` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` | `PostToolUse` | `claude`, `codex` |
| `rag_inject` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` | `UserPromptSubmit` (`PreInvocation`) | `claude`, `codex`, `antigravity` |
| `lesson_prompt_inject` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` | `UserPromptSubmit` (`PreInvocation`) | `claude`, `codex`, `antigravity` |
| `polymath_research` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` + overlay | `UserPromptSubmit` (`PreInvocation`) | `claude`, `codex`, `antigravity` |
| `handoff_snapshot` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` | `Stop`, `UserPromptSubmit` (`PreInvocation`), `PreCompact`, `PostToolUse`, `SessionStart` | `claude`, `codex`, `antigravity` (`Stop`, `PreInvocation`, `SessionStart`) |
| `child_checkpoint` | `--skill-dir DIR` (or `--config PATH`) | `OptIn` | `SessionStart`, `UserPromptSubmit`, `PostToolUse` | `claude`, `codex` |

### Configuration and overlay precedence

- **`GuardOverlay` (6 modes):** read `hooks-config.json` (preferred by the daemon) or `hooks-guard-config.json` (see [`examples/hooks/config.example.json`](../examples/hooks/config.example.json)). Top-level `enabled` must be `true`. `<daemon_dir>/hooks_toggles.json` overrides `modules.<name>.enabled` when using either canonical filename; standalone custom config filenames use their own module switches.
- **`OptIn` (6 modes):** read `<skill-dir>/hooks-config.json` (or explicit `--config PATH`) and require both top-level `enabled: true` and `modules.<name>.enabled: true`. `polymath_research` also honors `hooks.polymath_research` in `daemon/hooks_toggles.json` (failing closed to off if the overlay is unreadable).
- **`SkillState` (4 modes):** enabled by host registration alone; read live snapshots (`balance_input.json`, `team_gate.json`, `slot_refill.json`) and optional settings from `<skill-dir>/config.json`.

## Lifecycle hooks (`Stop`, `PreCompact`, `PostToolUse`, `SessionStart`)

### `handoff_snapshot`

Writes an atomic, zero-LLM Markdown checkpoint (`1,024`–`65,536` bytes, default `4,096`) under `roots.references` and handles compaction/recovery events:

- **`Stop` (idle top-level turns):** records UTC timestamp, provider, session/thread, `cwd`, optional `.git` branch/HEAD (`workspace_state`), optional latest `tools/verify.py` receipt (`verification_receipts_dir`), optional active rows from `dispatch-ledger.json` (`dispatch_ledger_path`), and a bounded assistant message excerpt (`excerpt_chars`, default `1,500`). Respects `manual_handoff`: `preserve` (default, never overwrites files lacking `<!-- fleet-watch:handoff-snapshot v1 -->`) or `replace_stale` (overwrites manual files older than the turn start recorded on `UserPromptSubmit` / `PreInvocation`).
- **`PreCompact` (`pre_compact`, default `true`):** writes the snapshot before context compaction and verifies the stored SHA-256. With `pre_compact_block_once: true` (Claude Code only, default `false`), exits `2` with empty stdout once per session to hold an automatic compaction only when the transcript proves total tokens fit within 90% of the verified model window (`200,000` default cap, or up to `1,000,000` for native 1M / `[1m]` models when `CLAUDE_CODE_DISABLE_1M_CONTEXT` is unset) with no trailing API error.
- **`PostToolUse` (`soft_stop_nudge`, default `false`):** when session tokens reach `nudge_pct` (default `80%`) of `modules.auto_clear.token_limit` (or `thread_token_limits`), writes a snapshot and injects a soft-stop reminder (cooldown `nudge_cooldown_s`, default `600` s).
- **`SessionStart` (`source: "compact"`, `delta_restore`, default `false`):** injects only Git, verification, and dispatch items changed since the recorded snapshot digest, capped at `delta_max_tokens` (`<= 2,500` tokens at 1 token/byte).

`fw-hook-shim` does not implement `auto_clear` or `auto_restore`. Daemon-managed harness and web threads evaluate automatic compaction and clear-with-handoff via `GET`/`PUT /v1/context-policy` and `POST /v1/threads/{id}/lifecycle/evaluate`.

### `child_checkpoint` and `post_build_hygiene`

- **`child_checkpoint` (`SessionStart`, `UserPromptSubmit`, `PostToolUse` on `claude` and `codex`):** records the owning session on `SessionStart` / `UserPromptSubmit` so nested CLIs cannot hijack the checkpoint. On `PostToolUse` at `threshold_tokens` (default `100,000`, overridden by `delegate_runner.child_checkpoint_tokens`), writes a redacted `<= 10,000`-byte checkpoint and asks the child to finish with `CONTINUE`; `fw-daemon` verifies the file and relaunches up to three fresh children in the same worktree.
- **`post_build_hygiene` (`PostToolUse` on `claude` and `codex`):** detects `cargo build|test|check|clippy|run` and `tauri build` shell calls and triggers an asynchronous `POST /v1/hygiene/run` sweep over `daemon/local-api.json` (60 s cooldown, 300 ms total deadline; build output is untouched on timeout or offline daemon).

### Prompt advisories and output spill

`usage_hook`, `rag_inject` (with per-session SHA-256 query deduplication), `lesson_prompt_inject`, `polymath_research`, and `auto_refill` inject read-only `hookSpecificOutput.additionalContext`. Payloads exceeding `hooks.output_spill.max_chars` (default `10,000`) are secret-redacted via `fw_core::redact` and written to an exclusive no-follow spill file (`0600` / `O_NOFOLLOW` on Unix; `FILE_FLAG_OPEN_REPARSE_POINT` on Windows), leaving a compact pointer preview in context.

## Watchdog deadlines and exit codes

`fw-hook-shim` arms a one-shot deadline (`CreateTimerQueueTimer` on Windows, dedicated watchdog thread on Unix) before reading stdin or acquiring locks:

| Mode family | Watchdog budget | Timeout / error behavior | Exit codes |
| --- | --- | --- | --- |
| Enforcing `PreToolUse` guards (`guard_*`, strict `prompt_cache_guard`, `write_security_scan` with `on_error: "ask"`, `dispatch_gate_hook`) | `2,000 ms` | Fails closed on deadline expiry; asks or denies on unreadable/oversized input | `0` with `permissionDecision` (`allow`, `ask`, `deny`); `2` on watchdog expiry or invalid CLI flags |
| Non-strict `prompt_cache_guard`, `surgical_read_guard`, warn-only `write_security_scan` | `2,000 ms` | Fails open on timeout or unreadable input | `0` (`{}` or `additionalContext` advisory) |
| Partitioned `UserPromptSubmit` advisories (`rag_inject` + `lesson_prompt_inject` `500 ms` + `usage_hook` = `2,000 ms` shared; `polymath_research` `500 ms`) | `500–1,000 ms` | Exits cleanly with empty output on timeout, missing files, or disabled switches | `0` |
| `handoff_snapshot` | Per-operation bounded I/O | Never exits `2` on CLI or runtime errors so Claude Code cannot mistake an error for a `PreCompact` block | `0` on normal run/skip; `1` on invalid CLI arguments; `2` only when `pre_compact_block_once` intentionally holds compaction |
