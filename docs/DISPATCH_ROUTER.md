# Dispatch router

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_ROUTER.md)

`tools/dispatch_router.py` lets one caller (Neon) send one request that fans out to several team threads. For each
item it configures the target thread's model and effort (`t3_thread_configure`) and then sends the message
(`t3_thread_send`) over one short-lived T3 `/mcp` session, and prints one compact result.

```
python tools/dispatch_router.py --file batch.json            # or --file - for JSON on stdin
python tools/dispatch_router.py --file batch.json --dry-run  # validate and resolve only
python tools/dispatch_router.py --set enabled off            # the switch (also respect_gate); --status lists state
```

## Payload

`{"items": [...]}`, a bare list, or one item. Each item:

| field | meaning |
|---|---|
| `target` | roster name (`TMC`, `TMF`, `TCR`, `TCB2`, ...), case-insensitive. Required. |
| `message` | text to send. Required. |
| `model`, `effort` | optional pair, checked against `providers`; `effort` needs a `model`. No model = send only. |
| `require_model` | `true` requires the specified model, for example for an Opus review. Default false. |
| `provider` | optional provider instance override when a model is supplied (default: the target's). |
| `fresh_context` | `true` sends with `freshContext`. Default false. |
| `mode` | `auto`, `queue`, `steer` or `restart`. Default `queue`. |
| `affinity_key` | optional cache-affinity key (e.g., `AriJaeKim/fleet-watch#941` or `wt:<path>`). Used only when `sticky_affinity` is enabled. |

## Result

`{"ok": bool, "summary": {"dispatched","failed","held","dry_run"}, "items": [{target, thread_id, status, error?}]}`.
Exit 0 = all dispatched (or dry-run clean), 1 = any item failed or was held, 2 = bad payload or router off.
One bad item never stops the others. A failed configure means that item's message is not sent. Each send carries a
`clientRequestId` built from the payload hash and the item index.

## Where the mappings come from

A target's thread id is `dispatch_router.targets.<NAME>.thread_id`, else the approved
`collab_t3_notify` binding whose recipient is that name (two different threads for one name is an error).
Its gate checks `targets.<NAME>.pool`, `dispatch_gate.hook.threads[thread_id]`, and pools associated with any other
names bound to the same thread. The default instance for a model-bearing item is `targets.<NAME>.provider`.
`providers` (instance → driver + model → allowed efforts), `effort_keys` (driver → option
id), `modes`, `max_items`, `timeout_s` and `session_ttl_min` default in the script's `DEFAULTS` and can be overridden
in `config.json` `dispatch_router`. The values come from `orchestrator_capabilities`; keep them current there.

## Gate and switches

The PreToolUse dispatch-gate hook cannot see these calls, so the router asks `team_gate` before the first call and
again before sending if it configured the thread. A config change during the batch holds remaining items with
`gate_error`. A pool that holds,
a target with no pool (`gate_missing_pool`) and a pool the gate does not know (`gate_unknown_pool`) are all reported
`held` and not sent. `respect_gate false` skips the check and marks each item `"gate": "skipped"`. `enabled false`
refuses every payload. Both are written through `usage_collab.update_config`. The router has no merge, launch or
delete action.

For a `STEP_DOWN` worker dispatch, specify a model and use `queue` or `restart`. The router configures the
cheaper supported model before sending and reports it in the result, including on a dry run. An unsupported
effort is dropped so the cheaper model can use its default. An orchestrator binding on any alias protects the
thread's model. Exact-model requests and bare sends cannot use step-down. BURN uses the requested model and effort.

A bare send uses the thread's current selection, which can change between items or batches. It checks every
pool in `dispatch_gate.hook.targets` in addition to the destination's pools. The same rule applies to `auto`
and `steer` when the send can reach an existing turn. A model-bearing `queue` or `restart` request checks the
explicit selection. Router processes using the same skill directory serialize calls to each thread. A competing
item is held with `gate_target_busy` while other threads can proceed. T3 exposes configure and send as separate
calls. Serialize configuration from other tools or skill directories with the router for that same thread.

An unreadable config.json or an invalid `dispatch_router` value (wrong type, non-positive limit, a bare string where
a list belongs, a model table that is not `{model: [efforts]}`) refuses the whole payload with exit 2; it never
falls back to defaults silently.

After configure succeeds, the result includes `"configured": true`. A gate that closes before send produces
`held`, and a send error produces `failed`. A retry that needs a specific selection should include its model and
provider.

## Opt-in atomic model binding (prototype)

Set `dispatch_router.atomic_model_binding` to `true` (default `false`) to stop mutating the destination thread's
default model for plain `queue` sends (no `fresh_context`) that carry a `model`/`effort`. The admitted
`(provider, model)` rides on the enqueued `t3_thread_send` request as `modelSelection`, and `t3_thread_configure` is
not called, so the gate's last-moment check runs on exactly what is bound:

- A gate flip to HOLD or a definitive enqueue rejection (`tool_error`) leaves the thread default untouched.
- A lost acknowledgement (transport error) is retried once with the same `clientRequestId`, so the queue holds one
  item, bound to the originally admitted selection even if the thread was edited meanwhile. The row reports
  `bound`, `retry_id` and `attempts`; an unconfirmed send reports `unconfirmed: true`.
- `steer`, `auto`, `restart` and `fresh_context` items keep the configure-then-send flow.

## Opt-in sticky PR / worktree affinity

Set `dispatch_router.sticky_affinity` to `true` (or `python tools/dispatch_router.py --set sticky_affinity on`) to
enable cache-aware routing for items that carry `affinity_key`. Defaults to `false`.

- On a successful non-step-down `queue` or `restart` dispatch with a configured model (and `require_model: false`),
  the router records `{thread_id, provider, driver, model, effort?, updated_at}` under `affinity_key` in
  `<skill-dir>/.dispatch-router-affinity.json` (bounded by `sticky_ttl_s`, default 1800 s, and `sticky_max_entries`,
  default 256).
- On a later item targeting the same `thread_id` with the same `affinity_key` (`require_model: false`, mode `queue`
  or `restart`), the router checks whether the cached `(provider, model)` is still configured and admitted by
  `team_gate` (without silent step-down). If admitted, it prefers that provider/model to preserve prompt-cache hits
  (`"affinity": "applied"`); if held by pacing/quota, it falls back to the item's requested selection
  (`"affinity": "bypassed_gate"`). Entries recorded for a different `thread_id` are treated as a miss.
- `require_model: true`, `STEP_DOWN` dispatches, `--dry-run`, held or failed sends, and `auto`/`steer` sends never
  override or pollute the cache. A missing, corrupt, or oversized affinity file is ignored gracefully.

## Opt-in warm-prefix cache-bust guard

Set `dispatch_router.protect_warm_cache` to `true` (or `python tools/dispatch_router.py --set protect_warm_cache on`)
to protect live conversations (`queue` or `restart` with `fresh_context: false`) against blind mid-thread model swaps
during `STEP_DOWN`. Defaults to `false` for full backwards compatibility.

- When enabled and `_step_down` would switch to a different model lineage while `fresh_context` is `false`, the router
  withholds the mid-thread swap, holds the item (`gate_hold: <reason>`), preserves the requested selection, and flags
  `cache_bust_risk: true` and `recommended_fresh_context: true` so the caller can hand off with `fresh_context: true`.
- When `fresh_context` is `true`, or when the step-down resolves to the same model (no lineage switch), step-down
  proceeds normally with `cache_bust_risk: false`.


## Check an Antigravity child budget from a capture

For one headless Antigravity run recorded as `stream-json`, build a receipt
from the saved stdout, optional bounded stderr, exit code, and the dispatch's
authorized child budget.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_ROUTER.md#L124)

The budget defaults to zero for single-worker dispatches. For an authorized
swarm, pass the child count approved at dispatch. Supply the version recorded
when the capture was made, if available. Pass `--stderr` (bounded by
`--max-stderr-bytes`, default 65536 bytes) and `--exit-code` to also surface
Antigravity headless permission-denial notices even when the CLI exits zero.
The receipt summarizes the distinct child conversation IDs observed in the
capture and emits `verdict` (`complete`, `incomplete_permission_denied`, or
`failed`). Exit 0 means the run is `complete` with no warnings. Exit 1 emits
quota, permission-denial, or nonzero-exit warnings in the JSON receipt, and
exit 2 indicates invalid input. Replay reads local evidence and does not launch
agy or send a T3 message. The live router receives T3 delivery acknowledgments,
so it requires a separate headless capture for this check.
