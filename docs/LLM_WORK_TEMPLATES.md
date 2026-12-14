# LLM Work & Capability Templates

Six normalized templates for model ingestion, delegation, failover handoffs,
change packets, blind reviews and OSS harvests. Each template is one JSON
object. [`schemas/llm_work_templates.json`](schemas/llm_work_templates.json)
is the machine contract (`x-registry` lists the templates, `$defs` holds the
strict schemas). The fenced example under each heading validates against it.

Rules for every template:

- Pick the schema by the `template` field. `schema_version` is `1`.
- Unknown fields are rejected. Missing evidence is `null` or `unknown`, never a guess.
- SHAs are exact 40-character lowercase hex. Never abbreviate, never use a branch name.
- No secrets, tokens, personal paths or contact details in any packet.

## Template 1: Model Ingestion & Capability Profile

Mirrors `ModelRegistry` (`docs/MODEL_REGISTRY.md`) and drift checks. Ingestion
grants no permission to run work; Auto Policy still routes.

| Field | Rule |
| --- | --- |
| `provider`, `model`, `family` | Non-empty strings. |
| `capabilities` | `coding`, `adversarial_review`, `orchestration`, `long_context_synthesis`, `structured_tools`. Each `true`, `false` or `null` (not verified). |
| `concurrency_cap` | Integer >= 1, or `null` when unknown. |
| `billing_class` | `api`, `subscription` or `local`. |
| `recommended_roles` | Unique subset of `coding`, `review`, `research`, `fast`, `orchestration`. |
| `provenance` | `observed` (measured), `pinned` (user-set), `unknown`. Registry `inferred_from_family` maps to `unknown`. |

When `provenance` is `unknown`, `recommended_roles` is empty and every capability is `null`.

```json
{
  "template": "model_ingestion_profile",
  "schema_version": 1,
  "provider": "example-provider",
  "model": "example-model-v1",
  "family": "example",
  "capabilities": {
    "coding": true,
    "adversarial_review": null,
    "orchestration": null,
    "long_context_synthesis": true,
    "structured_tools": true
  },
  "concurrency_cap": 2,
  "billing_class": "api",
  "recommended_roles": ["coding", "research"],
  "provenance": "observed"
}
```

## Template 2: Auto-Delegation Brief

One brief per worker. The worker needs nothing else to start.

| Field | Rule |
| --- | --- |
| `task_id` | `[a-z0-9._-]`, 3-64 chars, starts alphanumeric. |
| `role` | `implementer`, `reviewer`, `researcher`, `verifier`, `orchestrator`. |
| `worktree_path`, `branch`, `base_sha` | Dedicated clean worktree, its branch, exact base SHA. |
| `owned_scope` | Paths the worker may edit (at least one). |
| `invariants` | Rules that must still hold afterwards (at least one). |
| `verification_gates` | Exact commands to run (at least one). |
| `done_criteria` | Observable completion conditions (at least one). |
| `do_not_touch` | Paths and actions that are off limits (may be empty). |
| `output_contract` | `format` (`markdown` or `json`) and `must_include` fields of the final report. |

```json
{
  "template": "auto_delegation_brief",
  "schema_version": 1,
  "task_id": "feat-example-1",
  "role": "implementer",
  "worktree_path": "../wt/feat-example-1",
  "branch": "feat/example-1",
  "base_sha": "0123456789abcdef0123456789abcdef01234567",
  "owned_scope": ["docs/EXAMPLE.md", "tests/test_example.py"],
  "invariants": ["Public API unchanged", "No new dependencies"],
  "verification_gates": ["python -B -X utf8 -m unittest discover -s tests -p \"test_example.py\" -v"],
  "done_criteria": ["Gates pass at the pushed head", "Branch pushed"],
  "do_not_touch": ["rust/", "other workers' branches"],
  "output_contract": {"format": "markdown", "must_include": ["head_sha", "gate_results", "unverified_scope"]}
}
```

## Template 3: Auto-Orchestration & Failover Handoff

Live-state packet for orchestrator swaps (for example Neon to Astra) and
cross-family handoffs. Bounded: at most 10 open PRs, 6 staged branches, 6
workers, 5 next actions, 5 blockers. Rendered form is at most 20 lines: one
`key: value` line per field, list entries joined with `; `, overflow as `+N more`.

| Field | Rule |
| --- | --- |
| `generated_at` | UTC, `YYYY-MM-DDTHH:MM:SSZ`. |
| `active_orchestrator` | `name`, `family`. |
| `failover_reason` | `none`, `quota`, `rate_limit`, `outage`, `cost`, `scheduled_swap`. |
| `quota_and_concurrency_caps` | `quota_remaining_pct` (0-100 or `null`), `max_workers`, `max_open_prs`. |
| `cross_family_review_rule` | One line, at most 160 chars. |
| `open_prs` | `number`, `head_sha`, `state` (`draft`, `ready`, `reviewing`, `blocked`, `approved`). |
| `staged_accepted_branches` | `branch`, `accepted_sha`. |
| `in_flight_workers` | `task_id`, `role`, `model`, `branch`. |
| `next_actions`, `blockers` | Short strings; empty arrays when none. |

```json
{
  "template": "failover_handoff",
  "schema_version": 1,
  "generated_at": "2026-12-13T17:30:00Z",
  "active_orchestrator": {"name": "Astra", "family": "family-b"},
  "failover_reason": "quota",
  "quota_and_concurrency_caps": {"quota_remaining_pct": 12.5, "max_workers": 3, "max_open_prs": 10},
  "cross_family_review_rule": "High-risk changes need a blind review from a different model family.",
  "open_prs": [{"number": 101, "head_sha": "0123456789abcdef0123456789abcdef01234567", "state": "reviewing"}],
  "staged_accepted_branches": [{"branch": "feat/example-1", "accepted_sha": "89abcdef0123456789abcdef0123456789abcdef"}],
  "in_flight_workers": [{"task_id": "feat-example-2", "role": "implementer", "model": "example-model-v1", "branch": "feat/example-2"}],
  "next_actions": ["Open PR for feat/example-1 once the PR count is below the cap"],
  "blockers": []
}
```

## Template 4: Change / PR Packet

Source for the PR body. Render `summary` as the `Human` and `AI` sections, then
these lines at column 0:

```text
Regression: PASS at <exact_full_sha> (<cmd>, <counts>)
Callers checked: <items joined with "; ">
```

| Field | Rule |
| --- | --- |
| `summary` | `human` (what and why, plain language) and `ai` (files, symbols, behavior). |
| `risk_tier` | `routine` or `high_risk`. `high_risk` requires `blind_review_sha` (an ACCEPT from Template 5 at that SHA). |
| `regression` | `status` (`PASS`, `FAIL`, `NOT_RUN`), exact full `sha`, `command`, `counts`. Only `PASS` may be rendered as the line above. |
| `callers_checked` | At least one entry; write `none: <reason>` if there are no callers. |
| `unverified_scope` | What was not run or not proven; empty array only when everything was. |
| `rollback_notes` | How to revert and what state remains. |

```json
{
  "template": "change_packet",
  "schema_version": 1,
  "summary": {
    "human": "Adds the work template spec so agents hand off work in one format.",
    "ai": "Adds docs/LLM_WORK_TEMPLATES.md, docs/schemas/llm_work_templates.json and tests/test_llm_work_templates.py."
  },
  "risk_tier": "routine",
  "regression": {
    "status": "PASS",
    "sha": "0123456789abcdef0123456789abcdef01234567",
    "command": "python -B -X utf8 -m unittest discover -s tests -p \"test_llm_work_templates.py\" -v",
    "counts": "8 passed, 0 failed"
  },
  "callers_checked": ["tests/test_architecture_map.py", "tests/test_feature_catalog.py"],
  "unverified_scope": ["Full test suite"],
  "rollback_notes": "Revert the commit; docs and tests only, no runtime state."
}
```

## Template 5: Blind Adversarial Review Verdict

The reviewer sees the diff and the brief, not the author's reasoning. The
verdict binds to one exact SHA; any new commit voids it.

| Field | Rule |
| --- | --- |
| `verdict` | `ACCEPT` or `REVISE`. |
| `reviewed_sha` | Exact full SHA reviewed. |
| `reviewer` | `model`, `family`. Family must differ from the author's for `high_risk` changes. |
| `findings` | Rows of `severity` (`blocker`, `high`, `medium`, `low`, `nit`), `file_line` (`path:123`), `evidence`. `REVISE` needs at least one. `ACCEPT` allows only `medium`, `low`, `nit`. |
| `verified_safeguards` | Protections the reviewer confirmed. |
| `verification_limits` | What the reviewer could not check. |

```json
{
  "template": "blind_review_verdict",
  "schema_version": 1,
  "verdict": "REVISE",
  "reviewed_sha": "0123456789abcdef0123456789abcdef01234567",
  "reviewer": {"model": "example-model-v1", "family": "example"},
  "findings": [
    {"severity": "high", "file_line": "docs/EXAMPLE.md:12", "evidence": "The documented limit of 5 is 6 in the schema."}
  ],
  "verified_safeguards": ["Unknown fields are rejected"],
  "verification_limits": ["Did not run the Rust test suite"]
}
```

## Template 6: Scheduled Investigation / OSS Harvest Proposal

At most 3 proposals per run. Code reuse is limited to permissive licenses:
`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `CC0-1.0`.
Anything else (copyleft, unknown, no license) is not proposed.

| Field | Rule |
| --- | --- |
| `generated_at` | UTC, `YYYY-MM-DDTHH:MM:SSZ`. |
| `proposals` | 1-3 entries. |
| `proposals[].source_url` | `https://` URL of the project or file. |
| `proposals[].spdx_license` | One of the allowlist above. |
| `proposals[].attribution_required` | Must be `true` for every license except `CC0-1.0`. |
| `proposals[].target_orbis_surface` | Module, doc or endpoint that would change. |
| `proposals[].estimated_roi`, `risk` | `low`, `medium` or `high`. |

```json
{
  "template": "oss_harvest_proposal",
  "schema_version": 1,
  "generated_at": "2026-12-13T06:00:00Z",
  "proposals": [
    {
      "source_url": "https://example.com/project/example-lib",
      "spdx_license": "MIT",
      "attribution_required": true,
      "target_orbis_surface": "tools/example.py",
      "estimated_roi": "medium",
      "risk": "low"
    }
  ]
}
```
