# Fleet Watch Online Research Log

## Run: 2026-11-29

### 1. Deferred MCP Tool Discovery & Progressive Disclosure
- **Focus:** Multi-agent orchestration & wake/handoff token efficiency (1, 4)
- **Effort:** M
- **Actionable next step:** Audit `tools/list` token counts across FW's `collab` and `fw` MCP servers; group rarely used admin/history tools behind a compact discovery or lazy-load surface and measure before/after live wake tokens.

### 2. External Artifact Handles ("Evidence Envelopes") for Heavy Wake & Tool Payloads
- **Focus:** Wake/handoff token efficiency (1)
- **Effort:** S
- **Actionable next step:** Enforce a byte/line cap on `collab_read`, `verify.py` summaries, and wake digest blocks; spill anything above the cap to a scratch receipt file and return `{summary, counts, receipt_path}`.

### 3. Windows Lock Hardening Against TOCTOU & Symlink/Junction Attacks (CVE-2025-68146) + Explicit DACLs
- **Focus:** Windows daemon/hook reliability & atomic file locking (3)
- **Effort:** S
- **Actionable next step:** Audit FW's lock helpers to ensure they pin patched `filelock` (or use `LockFileEx` with `O_CREAT|O_EXCL` / no-follow checks), reject symlink/junction lock targets, and store locks in a dedicated user-only directory.

## Run: 2026-12-03 (01:04 PST — Overnight)

### 1. `llama-server` Host-RAM Prefix Checkpointing (`--cache-ram`) & Windows WDDM Shared-VRAM Spill Guard
- **Date:** 2026-12-03
- **Focus:** `[Local LLM / Pacing]`
- **Effort:** S
- **Actionable next step:** Benchmark `--cache-ram 2048` alongside `-fa on -ctk q8_0 -ctv q8_0` on `bonsai_warm_server.py`, and add a lightweight WDDM shared-VRAM spill check to `bonsai_status` / pre-dispatch admission.

### Orchestrator Handoff (Overnight — Ready to Scope for Neon)
1. **Warm Bonsai `--cache-ram` + WDDM Shared-VRAM Spill Guard:** Should not be parsed as a numbered research item.

## Run 2026-12-03 06:04 PST (Overnight)
<!-- entry-id: fleet-watch-online-research-2026-12-03-0604-pst -->

### 1. Make required Codex hook failures block tool execution

- **Focus** `[Harness / Quota Watch]` · **Effort** `S`
- **Action** For the Codex 0.173.0 registration preview, check whether Fleet Watch's existing mandatory synchronous `PreToolUse` guards can emit `onFailure: block`. Scope the setting to those guards and check CLI and T3 registration separately. In an isolated harness, use an inert tool and simulate a missing helper, timeout, unusable hook output, and a working check.
- **Measure** Require zero tool executions across the three failed checks and one successful execution with the working check.

### 2. Keep an interrupted Antigravity quota probe from refreshing the meter

- **Focus** `[Harness / Quota Watch]` · **Effort** `S`
- **Action** Replay `finished_reason` values `print_timeout`, `interrupted`, and `error` against the existing `gemini_meter.py` JSON parser. Treat a probe carrying one of those reasons as incomplete even if its payload has quota groups. Route it through the existing fallback or stale path and honor the current backoff.
- **Measure** In an offline replay with three incomplete fixtures and two successful controls, require zero fresh meter updates from incomplete results.

### 3. Surface Claude login expiry in the existing readiness check

- **Focus** `[FW]` · **Effort** `S`
- **Action** Read Claude Code's optional `loginExpiresAt` from Fleet Watch's existing `claude auth status --json` result. Show an advisory when the expected expiry falls within the next scheduled unattended window. Keep the reported sign-in status authoritative and show unknown for absent or malformed expiry values.

### Orchestrator Handoff

1. **Antigravity meter replay (`S`).** Not a numbered `###` entry.

## Run 2026-12-03 07:04 PST (Overnight)
<!-- entry-id: fleet-watch-online-research-2026-12-03-0704-pst -->

### 1. Mark capped Bonsai results incomplete

- **Focus** `Local LLM / Pacing` · **Effort** `S`
- **Action** In `bonsai_mcp_server.py`, use the existing `finish_reason` when reporting completion to structured-result consumers. For `length`, preserve the partial text and usage for inspection and mark the result incomplete even when the text parses as JSON. Leave retry decisions with the caller under existing pacing.

### 2. Preserve Claude error subtypes in worker telemetry

- **Focus** `Harness / Quota Watch` · **Effort** `S`
- **Action** In `usage_agent_events.py`, make terminal-event classification honor Claude’s explicit result subtype alongside `is_error`, using the strict Feature Lane receipt as the reference. Preserve the error subtype and any reported usage when an error payload has exit code zero or inconsistent flags. Treat missing subtype as unknown when success cannot be established.

## Run 2026-12-03 16:04 PST
<!-- entry-id: fleet-watch-online-research-2026-12-03-1604-pst -->

### 1. Cap Antigravity probe output before buffering

- **Focus** `[Harness / Quota Watch]` | **Effort** `M`
- **Action** Apply the Antigravity meter’s existing 4 MiB stdout ceiling while reading the subprocess, and cap retained stderr separately. Drain both pipes concurrently. On overflow, use the existing tree teardown and return a distinct failure without refreshing the quota sample.

### 2. Discard Codex quota samples that straddle an account switch

- **Focus** `[Harness / Quota Watch]` | **Effort** `S`
- **Action** Replay account changes between the meter’s `account/read` and `account/rateLimits/read` calls. Reject observations after an intervening auth-change notification. Test whether one final `account/read` with `refreshToken:false` is needed for same-mode switches, comparing any returned identity only in memory.

### 3. Update Fleet Watch document search rows incrementally

- **Focus** `[FW]` | **Effort** `M`
- **Action** Pilot deleting and inserting only the affected `doc_index` FTS5 rows inside the existing chunk transaction. Cover root replacement as well as file changes. Keep a full rebuild for initial repair or schema migration. Today a changed file can trigger a rebuild of every FTS row.

### 4. Isolate cache effects in Bonsai regression trials

- **Focus** `[Local LLM / Pacing]` | **Effort** `S`
- **Action** In one admitted 16K Bonsai benchmark, replay fixed-seed, temperature-zero review fixtures serially with request-level `cache_prompt:false` and with ordinary warm reuse on a controlled slot. Keep both trials on the same build, template, and context. Compare verdicts and parsed fields as well as generated text.
