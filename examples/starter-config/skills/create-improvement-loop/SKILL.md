---
name: create-improvement-loop
description: Create, register, and operate a 24/7 autonomous continuous improvement loop for any Fleet Watch domain (UI design guide, Rust performance, RAG quality, footprint, docs, or feature parity) using native Fleet Watch primitives (fw-daemon /v1/schedules, RAG, local/remote GPU compute, remote-first CORE gates, and stall breakers). Use when asked to set up or automate a recurring improvement loop.
---

# Create a 24/7 Improvement Loop in Fleet Watch

Use this skill to spin up a self-sustaining, measurable, fail-closed 24/7 improvement loop using Fleet Watch's native Rust `fw-daemon`, RAG indexes, zero-quota local/remote compute, and gate/review pipelines.

## 1. Define the Loop Charter (Target, Metric & Guardrails)

Before registering a loop, lock down 5 concrete parameters:

| Parameter | Requirement | Example (UI Design Loop) |
| --- | --- | --- |
| **Domain & Target Artifact** | Exact repo path(s) or spec owned by the loop | `docs/ui-design-guide.md` + local web UI |
| **Objective Metric(s)** | Measurable pass/fail or numeric delta (never vague) | WCAG AA contrast, `node --check` exit 0, `<50ms` palette, 0 regression flags |
| **Cadence & Time-Box** | Cron expression + hard per-tick cap (`<= 4m` for research/audit ticks) | `0 */2 * * *` (every 2h), max 4 min/tick |
| **Risk Tier** | Routine (1 review + CORE) vs High-Risk (two independent blind reviews + human sign-off) | Routine for docs/low-risk UI; High-Risk for auth/hooks/installers |
| **Stop / Budget Caps** | RAM `< 90%`, `<= 10` open PRs/repo, `stall_count >= 2` -> `replan_required` | Skip heavy local jobs if RAM `>= 90%`; pause on repeated identical failure |

## 2. Ground Every Tick in Fleet Watch RAG & Dedup

Never let an improvement loop repeat solved work or drift from current architecture. Each tick MUST query:

1. **Doc RAG:** `python -I -X utf8 tools/doc_index.py query "<topic>" --top-k 5` (includes design guides, ADRs, and specs).
2. **Thread Conversation RAG:** `GET /v1/rag/threads/search?q=<topic>&limit=10` (recalls prior operator decisions, screenshots, and worker summaries across native and enabled thread connectors).
3. **Code/Symbol RAG & Open PRs:** Check `gh pr list --state open` and `symbols.sqlite3` so proposals target live `origin/main` lines.
4. **Research Dedup:** Run `tools/research_dedup.py` against your local research logs before logging or dispatching a new item.

## 3. Select Pace-Aware & Zero-Quota Compute

Follow Fleet Watch's pacing hierarchy so 24/7 loops never burn scarce frontier quota unnecessarily:

1. **Zero-Quota First (Step-Down / Hold / Routine Drafts & Audits):**
   - Local OpenAI-compatible LLM (`http://127.0.0.1:<LOCAL_LLM_PORT>/v1/chat/completions`) when host RAM `< 85%` and a slot is idle.
   - Optional remote GPU worker (`GET /v1/colab/status`, `POST /v1/colab/start` if configured, with fail-closed idle teardown).
2. **Cloud Providers (Complex Synthesis / Blind Review):**
   - Check `/v1/pacing` and your overnight/quota circuit breaker before dispatching delegated cloud workers.
   - Never coerce `unknown` quota to `0%` (`Unknown != 0%`).

## 4. Register as a Native 24/7 Autopilot Loop (`fw-daemon`)

Register the loop directly in `fw-daemon` so it appears in **Fleet -> 24/7 Autopilot Loops** (toggleable and editable in place, separate from ad-hoc operator prompts):

```http
POST /v1/schedules
Content-Type: application/json

{
  "name": "<Loop Name — e.g. Continuous UI Design Improvement Loop>",
  "cron": "0 */2 * * *",
  "enabled": true,
  "project_id": "<YOUR_PROJECT>",
  "provider": "auto",
  "prompt": "<Concise, self-contained tick prompt referencing RAG query, target metric, worktree, verification, and dedup>"
}
```

> **Preview first:** Call `POST /v1/schedules/preview` to verify the next run timestamps before saving. Use `PATCH /v1/schedules/{id}` to pause/edit and `POST /v1/schedules/{id}/run` to trigger an immediate smoke tick.

## 5. Standard Tick Execution Pipeline (End-to-End)

Every loop tick follows this exact fail-closed cycle:

1. **Observe & Measure:** Collect live telemetry (`/v1/live`, `/v1/rag/contents`, `/v1/regression/summary`, or a benchmark/audit script).
2. **Select 1-3 Highest-Payoff Deltas:** Score by *payoff vs effort*; prefer pure-Rust (`#![forbid(unsafe_code)]`, zero unnecessary new deps, named constants — no magic numbers).
3. **Implement in Isolated Worktree:**
   - `git worktree add -b <branch> <WORKTREE_ROOT>/<task> origin/main`
   - Run targeted unit tests + `cargo clippy --all-targets -- -D warnings` (or `node --check` + HTTP `200` smoke for live UI).
4. **Verify via Remote-First, RAM-Scaled CORE Gate:**
   - Open a draft PR with `Human`/`AI` summary, exact-head `Regression: PASS at <sha>`, and `Callers checked: ...`.
   - Queue CORE via `tools/gate_queue.py add <pr> <sha> --slot core` (preferring healthy remote peers scaled by target RAM before loading the primary host).
5. **Merge & Refresh Indexes:**
   - Merge passing routine PRs via your guarded merge script (`<MERGE_SCRIPT> <pr> --dry-run` then live; never `gh pr merge` directly).
   - If docs or design specs changed, immediately run `tools/doc_index.py build` so RAG serves the updated rules on the next tick.
6. **Log & Close:** Append a concise, secret-redacted summary to `<YOUR_WORKSPACE>/collab.md` (`No reply needed`) or the project's `ThreadStore` feed (`project_id`).

## 6. Stall Breaker & Safety Guards

- **Stall detection:** If two consecutive ticks hit the same failure signature (`stall_count >= 2`), stop retrying, log `replan_required` with the exact error receipt, and wait for a new strategy or human input.
- **Privacy & OSS guard:** Never commit real credentials, local personal paths, or synthetic strings that trip `tests/test_oss_privacy_guard.py` (build synthetic test tokens dynamically).
- **Never touch frozen or restricted paths:** Never edit frozen legacy modules, never deploy to production without human sign-off, and never access restricted directories configured in your workspace.
