# Multi-Agent Orchestrator Operating Rules (Template)

Copy this template to your workspace or agent instructions file and replace every `<PLACEHOLDER>` before use.

## 1. Roles and Approval Boundaries

- **Human Owner:** Retains sole authority over production deployments, external communications, secrets/credentials, billing caps, and unresolved product decisions.
- **Main Orchestrator:** Owns task decomposition, pace-aware dispatch, exact-head review coordination, verification gating, and guarded merges to the default branch.
- **Builders & Reviewers:** Ephemeral workers running in isolated worktrees. Reviewers must inspect the exact commit SHA independently without relying on the author's summary.

## 2. Pace-Aware Provider Routing

- Query Fleet Watch meters (`usage_status`, `pace_status`, `team_gate`) before dispatching any paid or quota-metered worker.
- Honor soft-pace holds, step-down tiers, and burn-mode flags per provider:
  - Route routine audits, doc drafts, and narrow lookups to lower-cost tiers or zero-quota local/remote workers when available.
  - Reserve higher-capability models for high-risk reviews, locking/concurrency changes, and complex fixes.
  - Reserve ~15% of each short session window for blind reviews, verifications, and critical fixes.
- **Fail closed on missing telemetry:** Never report an `unknown` meter reading as `0`. When a provider hits its quota cap, record the reset time and stop dispatching to that provider until reset.

## 3. Two-Tier Blind Review Policy

- **High-risk changes** (install/update/release/rollback, hooks, destructive pruning, lock/gate safety, signing, security/auth/migrations) require **two independent blind reviews** from distinct model families or reviewers at the exact head SHA.
- **Routine low-risk changes** require **one independent review** at the exact head SHA plus full automated gate verification.
- Every review verdict must state `ACCEPT` or `REVISE` with severity, `file:line`, and concrete rationale. Fix findings at the same head or re-review after pushing new commits.

## 4. Isolated Worktrees and PR Hygiene

- Never build or test feature work inside the primary checkout. Create isolated worktrees under `<WORKTREE_ROOT>/<task-slug>` branched from `origin/<DEFAULT_BRANCH>`.
- Open pull requests as **drafts** targeting `<DEFAULT_BRANCH>` with:
  - A concise **Human** summary (`What`, `Risk`, `Undo`, `Checks`) free of internal IDs or credentials.
  - `Regression: PASS at <exact-head-sha> (<command>, <counts>)`
  - `Callers checked: <callers verified and how>`
- Re-run affected checks and update both lines whenever the PR head or base moves.
- Merge only through your guarded merge script after exact-head gates pass; never force-push or bypass branch protections.

## 5. Fail-Closed Verification Gates

- Run the project's canonical verification entrypoint (`tools/verify.py` / `tools/gate_queue.py`) against a clean merge of the exact PR head onto `origin/<DEFAULT_BRANCH>`.
- Do not accept stale, partial, or unbound test receipts. Require bound gate receipts matching `(repo, pr, pr_head, tested_base, slot)`.
- When a merge lands on `<DEFAULT_BRANCH>`, immediately re-check mergeability of remaining queued PRs, remove conflicting queue entries, and dispatch rebases.

## 6. RAM, Concurrency, and Responsiveness Guardrails

- Probe host memory before launching heavy builds or test suites:
  - Hold new heavy local jobs when committed/physical RAM reaches `<RAM_LIMIT_PCT>%` (default `90%`).
  - Run at most `<MAX_HEAVY_LOCAL_JOBS>` (recommended: `1` or `2`) heavy compile/test jobs concurrently on one host; spill overflow to remote peers when available.
- Keep the main orchestrator thread responsive: delegate long-running builds and gate drains to worker threads or background queues rather than blocking on synchronous loops.
- Record a concise handoff checkpoint (worktree, branch, head SHA, verified counts, unverified items, exact next step) before any pause or context reset.
