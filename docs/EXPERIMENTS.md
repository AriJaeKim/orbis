# Eval-gated experiments

Use the private API bearer for every request. Browser cookies alone cannot authorize access. Both the global switch and individual experiments default to disabled. Phase 1 accepts externally measured results. It never runs `eval_command`, starts a paid job, or changes live retrieval or prompt settings.

| Method and path | Effect |
| --- | --- |
| `GET /v1/experiments` | List settings, experiments and revisions. |
| `GET` or `PUT /v1/experiments/settings` | Read or change the global switch with `enabled` and `expected_revision`. |
| `POST /v1/experiments` | Create a definition with a unique `id`. Omitted fields take defaults. |
| `GET` or `PUT /v1/experiments/{id}` | Read a definition or update supplied fields with `expected_revision`. |
| `DELETE /v1/experiments/{id}?expected_revision=N` | Remove a custom experiment or reset the pilot, clearing its history and restoring its original ID. |
| `POST /v1/experiments/{id}/record-epoch` | Record one measured candidate against the current baseline with `expected_revision`. |

Use the revision returned by the relevant GET. Settings have their own revision. Item revisions may skip numbers so a stale write cannot affect a recreated ID. On HTTP 409, refresh the item and check the reason before resubmitting. The daemon locks and atomically replaces `experiments.json` in its state directory. An unreadable or unsupported schema returns HTTP 503 and blocks writes.

## Configure an experiment

Edit the seeded `thread-rag-ranking` pilot or create a custom experiment. IDs accept lowercase ASCII letters, digits, underscores and hyphens. The original pilot ID stays reserved after a rename. The available domains are `thread_rag`, `prompt_policy` and `custom`.

```json
{
  "id": "ranking-study",
  "name": "Ranking study",
  "domain": "custom",
  "enabled": true,
  "max_epochs": 10,
  "budget_cap_usd": 1,
  "min_heldout_delta": 0.02,
  "eval_suite": "my-ranking-suite",
  "heldout_cases": ["case-c"],
  "candidate_params": {"weight": 1}
}
```

Supply a suite, command or both as metadata. An empty string clears either field. Explicit held-out IDs take priority over `search_split_ratio`. With no explicit IDs, the daemon deterministically partitions the first complete case set using that ratio (default 0.7 for search). Each split needs at least one case. The first accepted epoch pins the domain, suite, command, ratio, both case sets and source for comparability. Create a separate experiment to change the evaluation protocol while retaining history.

Set `heldout_case_floor` to `{"case_id": "case-c", "min_score": 0.5}` to protect one held-out case. A candidate that scores below the minimum on that case is discarded even if both means improve. The case must be in the held-out set. To clear the floor, send `{"case_id": "", "min_score": 0}`; both fields are required. The floor cannot change once history exists.

## Submit an epoch

Enable the global switch, then replace the example revision with the current item revision. This example uses an explicit test fixture. Use `eval_run` for externally measured results and keep fixtures in a separate definition.

```json
{
  "expected_revision": 1,
  "source": "dry_run_fixture",
  "cost_usd": 0.05,
  "candidate_params": {"weight": 2},
  "baseline_case_scores": {"case-a": 0.4, "case-b": 0.6, "case-c": 0.5},
  "candidate_case_scores": {"case-a": 0.6, "case-b": 0.6, "case-c": 0.55}
}
```

Case IDs alone do not show that the cases themselves stayed the same. Send `eval_inputs_sha256`, a lowercase SHA-256 of the evaluation inputs such as prompts and expected answers, to pin them. If the first epoch sends it, every later epoch must send the same value. If the first epoch omits it, later epochs must omit it too. A difference returns HTTP 409 with `eval_inputs_mismatch` and records nothing.

Supply baseline scores only on the first submission, for the starting parameters in the definition. Every later submission uses the stored baseline. Scores are arithmetic means per split, with higher values preferred. A `keep` promotes the candidate parameters and scores only if search and held-out scores both rise, the held-out gain meets the minimum, the held-out floor (if set) is met, and total spend stays within the cap. A `discard` leaves the baseline unchanged.

All accepted epochs count toward the limit and spend, including a `budget_stop` when measured cost exceeds the cap. Further submissions then require a sufficient budget increase. USD amounts accept up to nine fractional digits. The caller controls external spending before evaluation.
