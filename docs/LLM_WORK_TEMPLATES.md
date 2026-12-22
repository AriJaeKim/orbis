# LLM Work & Capability Templates

Six normalized templates for model ingestion, delegation, failover handoffs,
change packets, blind reviews and OSS harvests. Each template is one JSON
object. [`schemas/llm_work_templates.json`](schemas/llm_work_templates.json)
is the machine contract (`x-registry` lists the templates, `$defs` holds the
strict schemas). The fenced example under each heading validates against it.

Validate the whole packet with Draft 2020-12, format checks enabled and
duplicate JSON keys rejected. All objects are closed. Consumers must also
verify live evidence, compare fields and count reservations before acting.
The schema cannot authenticate identities or compare arbitrary sibling
values. The tests illustrate these checks using synthetic inputs.

- Pick the schema by the `template` field. `schema_version` is `1`.
- Unknown fields are rejected. Missing evidence is `null` or `unknown`, never a guess.
- SHAs are exact 40-character lowercase hex. Never abbreviate, never use a branch name.
- No secrets, tokens, personal paths or contact details in any packet.

## Template 1: Model Ingestion & Capability Profile

Project the public [model registry](MODEL_REGISTRY.md) row into a work packet.
Use the daemon's validated IDs and exclude private observation samples. The
packet is advisory. Auto Policy still decides admission.

| Field | Rule |
| --- | --- |
| `provider_id`, `model_id`, `family` | Pair the provider and model IDs. Preserve the registry family, including a provider fallback. Apply the daemon's secret and denied-model checks before export. |
| `source`, `discovered_at` | `auto_ingested`, `user_custom` or `builtin`, with UTC discovery time (fractional seconds allowed). |
| `provenance`, `probe_status` | `observed` requires an observation. `inferred_from_family` is pending. `unknown` can also follow a manual edit to a previously observed row. |
| `capabilities` | Positive token limits, four nullable support flags, and nullable `supported_effort_levels` list as shown below. A measured `false` differs from `null`. |
| `efficiency_profile` | Keep every field below. Count the last 0-32 valid samples. With no samples all seven metrics are null. Without worker outcomes, leave the worker success rate, median latency in milliseconds and HTTP 502 count null. Rates range from 0 to 1. Output/input can exceed 1. |
| `billing_class` | Provider billing evidence gives `api`, `subscription` or `local`. Use `null` when unknown. |
| `concurrency_cap` | Copy the provider report's `concurrency.max_concurrent_tasks` (1-1024) or `null` if unavailable. A missing cap blocks dispatch. |

The last two fields come from provider policy outside the registry. A known
billing identity can seed `api_pay_per_token` or `subscription_quota` before
probing. A recommended cost preset is advisory. Never infer charges from the
family or invent a local preset.

The registry can hold advertised capabilities while pending, and manual
edits can leave claims on an `unknown` row. For **unknown provenance**,
mask all seven capabilities, compact threshold and effort to `null` and send
`recommended_roles` as `[]`. Preserve measured history. Zero is valid only
for a known count or measurement. Family inference alone proves no capability.
One observation does not verify every field.

`pinned_by_user` freezes preferences independently of provenance. Automatic
recommendations start at three samples. Roles are `coding`, `review`,
`research` and `fast`. Effort is `minimal`, `low`, `medium`, `high`,
`xhigh` or `null`. Before use, check that the compact threshold fits the
context window when both are known.

```json
{
  "template": "model_ingestion_profile",
  "schema_version": 1,
  "provider_id": "example-provider",
  "model_id": "example-model-v1",
  "family": "example",
  "source": "auto_ingested",
  "discovered_at": "2026-12-13T14:00:00.125Z",
  "provenance": "observed",
  "probe_status": "observed",
  "capabilities": {
    "context_window_tokens": null,
    "max_output_tokens": 8192,
    "supports_tools": true,
    "supports_vision": null,
    "supports_reasoning_effort": true,
    "supports_prompt_cache": null,
    "supported_effort_levels": ["low", "medium"]
  },
  "efficiency_profile": {
    "cache_hit_rate": null,
    "output_to_input_ratio": 0.25,
    "ttft_ms_p50": null,
    "first_pass_accept_rate": 1,
    "worker_success_rate": null,
    "worker_latency_ms_p50": null,
    "worker_502_count": null,
    "sample_count": 3,
    "recommended_compact_threshold_tokens": null,
    "recommended_reasoning_effort": "low",
    "recommended_roles": ["review", "coding", "research"],
    "recommended_cost_ratio_preset": "api_pay_per_token",
    "pinned_by_user": false
  },
  "concurrency_cap": 2,
  "billing_class": "api"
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

Record the primary's remaining quota and health at `generated_at` (UTC),
the `previous_slot` and the resulting `active_orchestrator`. Evaluate these
rows in order. The `failover_reason` names the condition holding the slot.

| Primary evidence in `quota_and_concurrency_caps` | Reason | Result |
| --- | --- | --- |
| Known `quota_remaining_pct` <= 10% | `quota` | Use fallback even if healthy. |
| Sustained `Degraded` or `Throttled` drift | `sustained_drift` | Use fallback even with unknown quota. |
| `Healthy` and known quota >= 50% while on fallback | `recovery` | Return to primary. |
| Otherwise | `none` | Keep the previous slot. |

Set `sustained_drift` only on confirmation from the health monitor over its
configured window. A single bad sample cannot trigger it. Missing quota is
`null`, missing health is `Unknown`. Neither authorizes recovery. Hold new
work if the selected provider lacks fresh admission evidence.

Before dispatch, count `in_flight_workers` by `provider_id` across all
models. Require one unique hard cap per provider. A new task must fit
both `max_concurrent_tasks` and `max_workers` after accounting for live
reservations. Reject duplicate IDs, missing limits and over-cap snapshots.
Check `open_prs` against `max_open_prs`. Never truncate the source packet.

`cross_family_review_rule` requires blind review and excludes **every**
family that directed the work. Preserve each PR's `directing_families`
across swaps. If family A directed a change, B may review it. When B
directs a new change, invert the assignment. If both directed it, use a
third family or hold. Resolve canonical lowercase families from trusted
identities and reject aliases, unknown identities and author self-review.
`reviewer_family` may be null until review starts.

Include up to 10 PRs, 6 `staged_accepted_branches`, 6 workers, 5
`next_actions` and 5 `blockers`. Render one line per field (at most 20),
joining list items with a semicolon and a space.

```json
{
  "template": "failover_handoff",
  "schema_version": 1,
  "generated_at": "2026-12-13T17:30:00Z",
  "previous_slot": "primary",
  "active_orchestrator": {"name": "Secondary", "family": "family-b", "slot": "fallback"},
  "failover_reason": "quota",
  "quota_and_concurrency_caps": {
    "quota_remaining_pct": 10,
    "health": "Healthy",
    "sustained_drift": false,
    "max_workers": 3,
    "max_open_prs": 10,
    "providers": [{"provider_id": "example-provider", "max_concurrent_tasks": 1}]
  },
  "cross_family_review_rule": "blind_exclude_all_directing_families",
  "open_prs": [{
    "number": 101, "head_sha": "0123456789abcdef0123456789abcdef01234567",
    "state": "reviewing", "directing_families": ["family-a"], "reviewer_family": "family-b"
  }],
  "staged_accepted_branches": [{"branch": "feat/example-1", "accepted_sha": "89abcdef0123456789abcdef0123456789abcdef"}],
  "in_flight_workers": [{
    "task_id": "feat-example-2", "role": "implementer", "model": "example-model-v1",
    "provider_id": "example-provider", "branch": "feat/example-2"
  }],
  "next_actions": ["Wait for the provider slot before starting another worker"],
  "blockers": []
}
```

## Template 4: Change / PR Packet

Render `summary` as Human (what and why) and AI (files, symbols and
behavior). For a passing run, emit exactly one of each line below at
column 0, outside Markdown lists, quotes and fences. The first matching
lines matter to `neon_merge.py` and its regression guard. Reject duplicate
labels and embedded line breaks. Use the full 40-hex head even where the
parser tolerates a shorter prefix.

```text
Regression: PASS at <exact_full_sha> (<cmd>, <counts>)
Callers checked: <items joined with "; ">
```

- `regression` binds the command and counts to the tested `sha`. Re-read
  the PR head before publication. Only `PASS` at that head produces the
  evidence line. `FAIL` and `NOT_RUN` keep the packet blocked.
- `callers_checked` names affected callers of changed exports, routes and
  storage keys. Use `none (<reason>)` if there are none.
- `risk_tier` is `routine` or `high_risk`. For high risk, require
  `blind_review_sha` equal to the tested and current head and
  `blind_review_families` listing at least two distinct independent
  families. Enforce any named reviewer requirements as well. Verify an
  authenticated Template 5 ACCEPT for each family at that SHA, excluding
  the author and all directing families. An outstanding REVISE blocks
  sign-off. A new commit invalidates the evidence. Routine packets omit
  these two fields. Ordinary review policy still applies.
- Include `unverified_scope` for skips and limits, plus `rollback_notes`
  describing how to revert. A packet alone never authorizes a merge.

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
    "command": "python -B -X utf8 -m unittest discover -s tests -p \"test_example.py\" -v",
    "counts": "8 passed, 0 failed"
  },
  "callers_checked": ["tests/test_architecture_map.py", "tests/test_feature_catalog.py"],
  "unverified_scope": ["Full test suite"],
  "rollback_notes": "Revert the docs and tests commit. Runtime state is unchanged."
}
```

## Template 5: Blind Adversarial Review Verdict

Set `blind` to true only after independently reviewing the diff and brief
without seeing other verdicts or the author's rationale. Record the
`reviewer` model and canonical family. Verify independence under Template 3
and bind the `verdict` to the exact `reviewed_sha`.

- Record `findings` with a repo-relative `file_line` (positive line
  number), concrete evidence and severity. `REVISE` needs at least one.
- `blocker`, `high`, `P0` or `P1` always block ACCEPT. Only `medium`,
  `low`, `nit`, `P2` or `P3` may remain on ACCEPT.
- List `verified_safeguards` (at least one on ACCEPT) and
  `verification_limits`. Disclose skipped checks.

```json
{
  "template": "blind_review_verdict",
  "schema_version": 1,
  "verdict": "REVISE",
  "blind": true,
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

Submit 1-3 distinct `proposals` per run with a UTC `generated_at`.
Use a public HTTPS `source_url` pointing to the project or file, without
credentials, query or fragment. Verify the license of the actual files
at the proposed revision before reuse. Record one exact `spdx_license`
from this policy allowlist.

| SPDX identifier | `attribution_required` |
| --- | --- |
| `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC` | true |
| `CC0-1.0` | true or false |

Exclude unknown, absent, composite and copyleft licenses. Preserve required
notices. Describe the `target_orbis_surface` and rate `estimated_roi` and
`risk` as `low`, `medium` or `high`. Proposals confer no permission to
fetch, install or import code.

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
