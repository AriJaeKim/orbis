# Fleet Watch `fw-hooks` (`fw-hook-shim`)

The native `fw-hook-shim` binary runs Fleet Watch hooks and the Claude Code statusline. See the [hook reference](../../../docs/hooks.md) for the full list of modes and configuration options.

## Hook deadlines

The shim blocks a stalled enforcement or dispatch check after two seconds with
exit code 2 and a diagnostic on stderr. Surgical read advice times out silently.
The prompt cache guard blocks on timeout only for a strict `PreToolUse` event.
The write scanner allows timeouts by default. Setting `on_error` to `ask` or
requiring Bloom checks makes a timeout block the tool call.
The prompt advisories run as separate processes, so usage, Coach and RAG split a
two-second budget even when the host invokes them serially. Usage gets one second,
Coach and RAG get 500 ms each. The opt-in Polymath hook adds up to 500 ms. Each limit includes configuration, input, lock waits and
network work. A timed-out advisory exits successfully without waiting for results.
Host process launch and scheduling overhead are outside these limits.

## Example arguments

- `--module guard_commands --config PATH`
- `--module guard_paths --config PATH`
- `--module guard_protected_branches --config PATH`
- `--module usage_hook --skill-dir DIR [--compact]`
- `--module usage_statusline --skill-dir DIR [--quiet] [--wrap]`
- `--module dispatch_gate_hook --skill-dir DIR`
- `--module auto_refill --skill-dir DIR`
- `--module rag_inject [--config PATH] [--skill-dir DIR]`
- `--module polymath_research [--config PATH] [--skill-dir DIR]`
- `--module handoff_snapshot [--config PATH] [--skill-dir DIR]` ([compaction events](../../../docs/hooks.md#snapshot-around-compaction))
- `--version`

## `fw-core` boundary

`src/core_compat/` mirrors the `fw-core` Section 2 contract (`json`, `pacing`, `storage`). Auto-refill uses the planner in `../fw-core`.

## Auto-refill advisory

Register `fw-hook-shim --module auto_refill --skill-dir DIR` as a `PreToolUse` command hook in the dispatcher's session. It is off unless `<skill>/config.json` contains `"slot_refill": {"enabled": true}`. The other keys use `SlotRefillPolicy` and its defaults in `fw-core`. The hook reads only the configuration when disabled.

The scheduler supplies `<skill>/daemon/slot_refill.json` as one atomically replaced JSON object with an integer Unix timestamp in seconds (`observed_at`), a `SlotSnapshot` object (`snapshot`), and an array of `RefillCandidate` objects (`candidates`). Publish the timestamp of the observation and omit unknown or stale pool counts, host counts, and provider gates. Represent unknown RAM as `null`. The hook ignores future observations and any older than 60 seconds.

Task IDs, pool names, and remote host names must be public labels of 1–64 ASCII characters. Start each label with a letter or digit and use only letters, digits, dots, underscores, and hyphens. The advisory omits assignments with invalid labels or recognized credential patterns. It lists up to eight assignments, preserving the exact labels. The hook sends no permission decision and performs no dispatch or reservation.

## Intentional cutover / parity notes

- `usage_hook`: when `daemon/hook_seen.lock` remains held past the 350 ms lock budget, the hook still computes any context read-only and skips updating `hook_seen.json` so the lock holder's cursor stays intact.
- `dispatch_gate_hook`: commercial-neutral by default (no built-in personal team pools); pools must be explicitly configured under `dispatch_gate.pools` in `<skill>/config.json`.
- `dispatch_gate_hook`: deny responses write the PreToolUse JSON envelope with **no** trailing newline; allow writes empty stdout.
- `usage_statusline --wrap`: pumps child stdin and stdout concurrently to prevent pipe deadlocks and resolves Git Bash -> noninteractive PowerShell on Windows (`/bin/sh` on Unix).

## Compact context injection (`src/inject.rs`)

`usage_hook` context passes through three layers, configured in `<skill>/config.json` under `hook_compact`:

| Key | Default | Effect |
| --- | --- | --- |
| `enabled` | `false` (`--compact` forces `true`) | Compact each line: collapse whitespace, shorten repeated prose (`PHRASES`); numbers, times, commands and HOLD/STOP instructions are kept verbatim. Compact JSON envelope. |
| `dedup` | `true` when enabled | Per-session line hashes (in that session's `daemon/hook_seen.json` entry, under the existing lock): within `dedup_ttl_s` an already-injected line is dropped, so unchanged state injects nothing and changed state injects only the new lines. |
| `dedup_ttl_s` | `3600` (`WARN_EVERY_S`), max `KEEP_S` | Unchanged lines may repeat after this long (a standing daemon-down warning still repeats hourly). |
| `max_bytes` | `10000` off / `2048` on, range `64..=10000` | Always-on cap on the injected text in UTF-8 bytes, cut on a character boundary and marked `…`. |

Fail-open: a missing, malformed or out-of-range `hook_compact` value takes its default; with compaction off and output under the cap, output is byte-identical to `usage_hook.py`. A panic in the hook injects nothing and exits 0, as `usage_hook.py` (`except BaseException: pass`). Guards keep their fail-closed contract.
