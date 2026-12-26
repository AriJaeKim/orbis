# Dispatch gate

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md)

The dispatch gate tells whoever starts work for an agent pool whether to start more now. It is the balancer's
machine-readable answer: **open** or **hold**, with a reason, the meter that decided it, and that meter's gap from even
pace. Before the gate there were only reminder lines in the balance channel. They used a band several points wide,
so a meter +3.6 points over even pace still read as "even".

Code: [team_gate.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L8) (the gate, its CLI and its one defaults table) and
[dispatch_gate_hook.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L9) (the optional enforcement hook). Configuration: the `dispatch_gate` block
of `<skill>/config.json` (documented in `config.example.json`). Tests: `tests/test_team_gate.py`.

## Configuration

Everything lives in `config.json` → `dispatch_gate`. Top-level keys in this block are optional and default to
`team_gate.DEFAULTS`. A missing `config.json` means all defaults.

```json
"dispatch_gate": {
  "enabled": true,
  "enforce": true,
  "pools": {
    "review-pool": {"agents": ["Review"], "dispatchers": ["Coordinator"], "meters": ["openai/weekly"]},
    "build-pool":  {"agents": ["Build"], "dispatchers": ["Coordinator"], "meters": ["gemini/weekly"], "enabled": false},
    "local-lm": null
  },
  "reopen_margin_pts": 0.5,
  "hold_at_pct": 99,
  "channel": "<absolute-channel-path>",
  "hook": {"threads": {"<thread id>": "review-pool"}}
}
```

A `config.json` that is present but cannot be used (unreadable, malformed JSON, not an object, too large, or behind a
symlink or junction that leaves the skill folder) **holds every pool** with reason `config_unreadable`, and the CLI
exits 2. A broken override never opens a pool. An invalid single value (a toggle that is not a boolean, a number out of
range) keeps its default and is listed in `errors` as `setting_invalid:<name>`.

### Switches

Each part of the gate can be switched off on its own. Nothing else changes when one is off.

| Switch | Default | Off means | CLI |
|---|---|---|---|
| `enabled` | on | Gate evaluation stops: every pool reads **open** with reason `gate_disabled`, the CLI exits 0. The daemon still writes `team_gate.json` (marked `"enabled": false`). Per-pool lines stop; one line says the gate was switched off, and one more when it is switched back on. | `--disable` / `--enable` |
| `daemon_file` | on | The daemon does not write `daemon/team_gate.json`. The CLI, MCP tool and hook still evaluate live, without hysteresis memory; the collab lines go quiet as the file ages out. | `--set daemon_file off` |
| `posts` | on | The collab service reads no gate file and posts no gate lines. `collab.dispatch_gate_posts` is the collab side's own switch: either one off stops the lines. | `--set posts off` |
| `mcp_tool` | on | The MCP server leaves `team_gate` out of `tools/list` and refuses calls to it. | `--set mcp_tool off` |
| `enforce` | on | The enforcement hook allows every call (it is inert until registered anyway). | `--enforce off` |
| `throttle` | off | Retry-After cooldowns and `rate_limits` windows are ignored, and `--record-429` / `--record-request` write nothing (see [Throttling and failover](#throttling-and-failover)). | `--set throttle off` |
| `step_down` | on | Soft pace holds offer no cheaper-model admission. | `--set step_down off` |
| `pace_exemptions` | on | Named agents follow soft pace holds in metered pools. | `--set pace_exemptions off` |
| `failover` | off | A held pool never names a failover pool. | `--set failover off` |
| `pools.<name>.enabled` | on | That pool is always **open** (`pool_disabled`) and never announced. | `--set pool:<name> off` |

[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L55) lists every switch with its value and default.
`--status` prints one read-only line (`dispatch gate: on (...); 2/6 pools hold: ...`). The Settings screen of the FW
window has checkboxes for `enabled` and `enforce`.

Switch changes from the CLI or the window go through `usage_collab.update_config`, the one `config.json` writer: it
takes the config lock, re-reads the file, replaces only the `dispatch_gate` block, keeps the old file as
`config.json.bak`, and lands the new one with an atomic replace. Setting `pool:<name>` on a built-in pool that has no
override copies its built-in definition into `config.json` first.

### Numbers

Every threshold is named in `team_gate.DEFAULTS` and can be set under `dispatch_gate`. Out-of-range values keep the
default (`team_gate.RANGES` holds the accepted ranges).

| Key | Default | Meaning |
|---|---|---|
| `reopen_margin_pts` | 0.5 | A latched pool reopens once every meter is this many points under even pace. |
| `hold_at_pct` | 99 | A meter at or above this percent used holds (`at_cap`). |
| `prior_max_age_s` | 1800 | How long the daemon's last document is used as hysteresis memory. |
| `post_min_gap_s` | 900 | At most one collab line per pool in this many seconds. |
| `doc_max_age_s` | 600 | A gate document older than this is not announced from. |
| `stuck_after_s` | 1800 | A pending or refused collab line stops holding its pool after this long. |
| `clock_skew_s` | 60 | How far in the future a timestamp may be and still be believed. |
| `max_doc_bytes` | 1 MiB | The most of `team_gate.json` the collab service reads. |
| `hook_log_max_bytes` | 256 KiB | `daemon/dispatch_gate_hook.log` is rotated past this size. |
| `team_status_max_age_s` | 300 | The MCP `team_status` tool reports a snapshot older than this as stale. |
| `retry_after_default_s` | 60 | A recorded 429's cooldown when its Retry-After is missing or unreadable. |
| `retry_after_max_s` | 3600 | The longest cooldown one Retry-After can set. |
| `rate_window_s` | 60 | The rolling window `rate_limits` count over (60: requests and tokens per minute). |

Fixed limits on what a config can make the gate carry (`team_gate.LIMITS`, not tunable): 32 pools, 24 labels per
list, 8 meters per pool, 200-character notes, 40-character names; the hook parses at most 1 MiB of its event and 4 KiB
of any title or command.
The 32-pool limit includes built-ins after overrides and removals. Exceeding it makes the gate configuration unusable
and holds recognized dispatch until the pool count is within the limit.

## Pools

A pool is a set of agents that spend one quota, plus the dispatchers who start their work. Pools are data, never code.
The built-in pools are in `team_gate.DEFAULTS['pools']`; `dispatch_gate.pools` adds a pool, replaces one by name, or
removes one (`null`).

| Field | Meaning |
|---|---|
| `agents` | 1–24 names (letters, digits, space, `._-`). `--agent` matches them case-insensitively, as it does the pool name. |
| `dispatchers` | Who starts the pool's work. Transition lines are addressed to them. |
| `meters` | Required list of `<provider>/<window>` rows from `usage_status` (`anthropic`, `openai`, `gemini`, `antigravity_claude` × `five_hour`, `weekly`). Use an explicit `[]` for no metered quota. That pool stays open. |
| `note` | Optional free text, up to 200 characters. |
| `enabled` | Optional, default `true`. `false`: always open, never announced. |
| `rate_limits` | Optional `{"requests": n, "tokens": n}` (either or both, whole numbers > 0) per `rate_window_s`. Omit the field to disable limits. Both `null` and `{}` put the pool on hold with a configuration error. |
| `failover` | Optional name of another pool to route overflow to while this one holds for pacing. |

The built-in pool names and their meter defaults are listed below. The active agents and dispatchers
for each pool appear in `team_gate.py --all` output and can be overridden in `dispatch_gate.pools`.

| Pool | Meter |
|---|---|
| `codex-teams` | `openai/weekly` |
| `claude-subagents` | `anthropic/weekly` |
| `neon` | `gemini/weekly` |
| `gemini-workers` | `gemini/weekly` |
| `antigravity-opus` | `antigravity_claude/weekly` |
| `mai-subagents` | none (always open) |
| `clb` | none (Colab has its own compute budget) |
| `bonsai` | none (local compute) |
| `local-lm` | none (always open) |

A pool that fails validation (a typo, an unknown window) **holds** with reason `config_invalid`. It keeps recoverable
agent and dispatcher names from the config and any built-in names for the pool. The hold is announced and its error
appears in `errors`.

## The decision

Each meter comes from the usage view (`usage_status`). The hook and MCP tool round elapsed
percentage to one decimal place at observation time, subtract it from unrounded usage, then
round the gap to one decimal place. Both steps use ties to even. The cap uses unrounded usage.

| Meter reading | Meter state | Reason |
|---|---|---|
| Not fresh, no reading, or no pace | hold | `unknown` (never read as 0) |
| used ≥ `hold_at_pct` | hold | `at_cap` |
| gap > 0 (used above even pace) | hold | `over_pace` |
| otherwise | open | `at_or_under_pace` |

A pool holds when any of its meters holds, and takes the worst reason (`unknown` > `at_cap` > `over_pace`; ties go to
the largest gap). An unknown or stale meter holds only the pools that draw on it.

Hysteresis: a pool held for `over_pace` or `at_cap` is **latched** (`"latched": true` in the document). It reopens
only when every meter is at least `reopen_margin_pts` under even pace; until then it holds with reason `reopen_wait`.
The latch is kept in `team_gate.json`, so it survives a pass through an `unknown` or `config_unreadable` hold: a meter
that goes stale while over pace does not reopen at the first fresh reading that is only just under. A pool held only
because a meter was unknown (never latched) reopens as soon as the reading comes back at or under pace.

### Worker admission over pace

A pool held for `over_pace` or `reopen_wait` with one supported provider and no other hold can carry
`step_down` with the provider name.
Without a concrete launch payload, `query()` / MCP / CLI `step_down` is **advisory only** (`admitted: false`):
it conservatively reports that at least one configured non-orchestrator worker can pass exact-target admission with a
cheaper model across all its pools and `hook.targets`. The CLI shows `STEP_DOWN` and still exits 1 so no script can
treat an advisory query as unconditional authorization. Pass `--agent <name> --driver <driver> --model <model>`
to evaluate a concrete worker dispatch. `--instance <id>` selects an exact provider instance. Without it, a sole
compatible configured instance is inferred. Multiple compatible instances hold with `ambiguous_provider` unless
one is explicitly selected. Register alternate provider instances under `dispatch_router.providers` with their
driver and supported models so driver/model calls can resolve instance-specific entries in `hook.targets`.
The query checks the thread, aliases and every mapped pool. It exits 0 only when admitted and reports the deciding
pool on a quota or mapping hold. The daemon pool row stays `hold` so callers bind a cheaper model explicitly and
preserve the pace latch.

The hook, router and concrete CLI share that resolution. A pool name identifies quota scope. Step-down needs a
worker identity, which can come from a pool's agents or a bound roster alias. An orchestrator on any alias protects
the thread. A dispatcher title takes precedence over a shorter matching worker prefix. The router tries one
cheaper tier when any applicable pool has an eligible pace hold and checks the candidate against every pool.
A hard hold on the requested selection or the candidate keeps the item held.

| Provider | Worker tiers |
|---|---|
| Claude | Opus 5.5 → Sonnet 5.5 → Haiku 5.5 |
| Codex | GPT-6.2 Sol → GPT-6.1 Terra → GPT-6 Luna |
| Gemini | Gemini 4 Neon → Gemini 4 Hydrogen |

Workers already on the lowest tier can use it. The hook admits recognized worker launches or delegations that
explicitly select a cheaper tier on the matching provider. Bare sends have no current model or instance in the
T3 payload. For a known destination they check its thread and alias pools plus every pool in `hook.targets`.
This applies to native thread sends, recognized send scripts and model-less router items, even after an
earlier configure. A roster provider supplies a configure default.
Orchestrators keep their configured models. Use the `antigravity-opus` pool for Antigravity Opus review and
`require_model: true` on router items that need an exact model for review.

In `dispatch_gate`, `worker_tiers` maps providers to ordered model IDs from most to least expensive,
`worker_drivers` maps T3 driver IDs to those providers, and `no_step_down_pools` lists protected pool names.
`orchestrators` and `pace_exempt_agents` take case-insensitive agent labels. Each setting replaces its
default list or map in full. Invalid values report `setting_invalid:<setting>` and use the default.

Set top-level `"burn": true` to admit work without the pace restriction on supported providers, or set
`"burn_mode": {"openai": true}` for a single provider. Per-provider booleans override the top-level switch.
BURN permits the requested model and its supported reasoning effort. Unknown readings, throttling, and the
hard cap still hold. BURN honors the lower of `hold_at_pct` and 99%.

CLB, Bonsai, and Mai have built-in unmetered pools. For named dispatches through a metered pool, their standing
exemption also clears pace-only holds, including `reopen_wait`. Cap, unknown, throttle, and configuration holds
still apply to metered assignments. Map thread IDs for these lanes to their unmetered pools when using the hook.

### Throttling and failover

Opt in separately with `team_gate.py --set throttle on` and `team_gate.py --set failover on`.
Both features stay off when their switches are omitted, even when a pool has rate limits or a failover target.

With `throttle` on, a pool that the meters leave open can still hold:

| Recorded state (`daemon/throttle.json`) | Reason | `retry_at` |
|---|---|---|
| A provider of one of its meters got a 429 and is cooling down | `cooldown` | the latest cooldown's end |
| Its providers' requests or tokens in the last `rate_window_s` reach a `rate_limits` value | `rate_window` | when the oldest of them leaves the window |

A dispatcher records a 429 with `team_gate.py --record-429 openai --retry-after "<header>"` (or `team_gate.record`).
The Retry-After value may be delta-seconds or an HTTP date; it is bounded by `retry_after_max_s`, and a missing or
unreadable one is `retry_after_default_s`. A later, shorter Retry-After never shortens a cooldown already in force.
Requests are recorded with `--record-request openai --tokens N`; each provider keeps its last 512
(`LIMITS['max_throttle_events']`), so a `rate_limits.requests` value above 512 is `pool_rate_limits_invalid`. While a
dropped request is still inside the window, a `tokens` limit holds (`rate_window`): the kept sum is only a floor.
`--tokens` and `--retry-after` without their record option are usage errors.
Neither reason latches, and a meter's own hold (`unknown`, `at_cap`, `over_pace`, `reopen_wait`) keeps its reason.
An unreadable or malformed `throttle.json` is ignored: the meters still gate. A `cooldown_until` further out than
`retry_after_max_s` plus `clock_skew_s` could not have come from `record()` and is dropped as malformed.

With `failover` on, a pool holding for `cooldown`, `rate_window`, `at_cap`, `over_pace` or `reopen_wait` whose
`failover` pool is **open and healthy** (`at_or_under_pace`, or `no_meter`; never `pool_disabled` or
`gate_disabled`, `FAILOVER_TARGET_REASONS`) carries `"failover": "<pool>"` in its row, in `query()`'s answer and in its line
(`-> failover <pool>`). The held pool still holds (exit 1); the dispatcher routes eligible overflow to the named pool.
It is one hop only, and never for `unknown` or a config error (fail closed). A `failover` naming a missing pool or the
pool itself is dropped with the error `pool_failover_invalid:<pool>`.

## Where it lives

- **Daemon.** After each `status.json` write (good or bad poll), `usage_daemon.refresh_gate()` writes
  `<skill>/daemon/team_gate.json` (schema `fw.team_gate/1`): `enabled`, `switch {enabled, since}`, `toggles`,
  `settings`, `meters`, and for each pool its state, reason, meter, gap_pts, usage_percent, latched, since and
  previous. A failure is logged once per distinct error and never stops the poll loop. The file then ages out, and
  readers treat it as stale.
- **CLI.** [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L233) with the example config, `--agent "Review"`
  (optionally with `--driver <driver> --model <model> [--instance <id>]` for concrete worker admission) or `--all`. Add
  `--json` for JSON output. Exit codes (`team_gate.EXIT`): **0 when admitted** (`open`, or concrete `--agent --driver --model`
  `step_down`), **1 for hold or advisory `step_down`** (no concrete launch payload), **2 error** (unknown pool or agent,
  an unusable `config.json`). A query without `--driver`/`--model` returns advisory `step_down` (`admitted: false`) when
  all held pools offer an eligible stepped-down worker candidate under the same eligibility rules as the hook; any hard
  hold takes precedence. Pool rows retain `hold` to enforce eligible model selection and preserve the pace latch.
  With no pool and
  no agent and an unusable config, the answer is hold with `input_unreadable: true`.
- **MCP.** The read-only `team_gate` tool on the FW server takes `pool` or `agent`, or neither for every pool. It
  returns `{available, state, reason, admitted, observed_at, pools: [...], errors}`. Without concrete launch fields,
  `step_down` is advisory (`admitted: false`). An unknown name gives
  `available: false, state: hold, reason: unknown_pool`.

The CLI, MCP tool and hook evaluate live from the usage view. They use the daemon's file only as the hysteresis
memory: a previous document of the same schema, up to `prior_max_age_s` old. All reads are confined to the resolved
skill folder (`mcp_sources.read_file` with that root).

## Gate queue status

The current gate queue CLI also supports:

| Command | Behavior |
|---|---|
| `status [--all] [--json]` | Reports queue counts, slot holders, active runs and recent history. Text output shows recent runs; `--all` includes older history. JSON includes all runs. |
| `ack-dead [--json]` | Acknowledges confirmed dead runs after their open entries and slot leases clear. Logs, entries and leases are preserved. |
| `regression-line --id ID [--json]` | Prints a standalone regression line only when local queue and receipt evidence agree. Use `--pr PR [--slot SLOT]` to select an entry. |
| `list [--pr PR] [--head SHA] --json` | Returns matching entries in queue order. Each passed entry includes `regression_line` when its receipt validates. |

Dead runs, unreadable slots and pending cancellations keep status nonzero. A missing, invalid or mismatched receipt prevents a regression line.

When a PR watcher reports no hosted checks, use [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L264) to look up that revision's local gates. An empty array means the queue contains no entry for that PR and commit. A row with `regression_line: null` supplies no passing evidence. Omit `--head` to see earlier attempts for the same PR.

Use `gate_queue.py list --format compact` for a lossless JSON table. Zip each `rows` array with `columns`, then merge in `extras[str(index)]` when present. `extras` holds fields present only on some rows, keyed by the zero-based row index. `--fields` or `--brief` can also select the fields before serialization.

From the checkout, [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L268) shows queue counts, slot holders,
all running or launching runs, and up to five of the most recent other runs. The text output reports how
many older runs it hid. Add `--all` to show the full text history. With `--json`, the report already
includes all runs. The history limit only affects display. Dead runs and entries, unreadable slots,
and pending cancellations still cause exit 1.

For smaller JSON responses, use `list --fields id,pr,state` to select keys from each matching entry or
`status --fields counts,dead_runs` to select report keys. `list --brief` includes ID, PR, full head SHA, slot
and state. `status --brief` omits run history. Both flags imply JSON and omit absent keys.

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L278) to acknowledge confirmed dead runs
after their open queue entries and slot leases are clear. It marks eligible run records `aborted` and
preserves their logs, entries and leases. If any confirmed dead run still owns an open entry or holds
a slot, the command skips that run and exits 1. `--json` reports the `acknowledged` and `skipped` run IDs.

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L283) to print a standalone
`Regression: PASS at <head>` line for a PR body. Use `--pr PR [--slot SLOT]` to select the newest
matching queue entry. The command reads local queue and receipt evidence and exits nonzero if the
entry did not pass or its receipt is missing, invalid, or mismatched. `--json` returns an object
with a `regression_line` field. `list --json` also includes that field on each entry, with `null`
when the entry has no valid passing evidence.

## Transition lines

The collab service reads `daemon/team_gate.json` and posts **one line per open↔hold change of a metered pool**,
addressed to its dispatchers. The post is a `[U]` NOTE built by `collab_rules._dispatch_gate`, so forgery detection
still applies. Examples:

```
Coordinator: hold new review-pool starts (over even pace; openai/weekly +3.4 pts).
Coordinator: review-pool may start new work again (at or under even pace; openai/weekly -0.6 pts).
Coordinator: the dispatch gate is switched off (dispatch_gate.enabled false); every pool reads open until it is switched back on.
```

- Channel: `dispatch_gate.channel`, else the balance reminder's channel (from `daemon/balance_input.json`, whatever
  its age and whether or not the reminder is on), else the first `collab.channels` entry. With none, the service logs
  once and posts nothing. Enroll the chosen destination in `collab.channels` or use a marked `.collab` channel in
  `collab.repos`. The service reports an unenrolled destination in its log and status errors.
- Key: `gate/<pool>/<state>/<since>`, and `gate/_switch/<on|off>/<since>` for the gate switch. The latest delivered
  state for each pool and the switch survives a long service outage so dispatchers hear when a hold ends.
- The first sight of a pool announces only a hold. An open pool is the quiet default. The first sight of the switch
  announces only "off".
- At most one line per pool per `post_min_gap_s`. After a flap, the newest state wins.
- A gate document older than `doc_max_age_s`, or one for another channel, is not announced.
- The service skips an invalid snapshot or malformed pool record and continues processing other channel work.
- A line still pending or refused holds back that pool's next line for at most `stuck_after_s`. The service checks the
  channel for evidence of delivery. If delivery is still uncertain after `stuck_after_s`, the service records the
  line as delivered. A lock timeout before append or a failure to open the channel for append can retry after the
  normal backoff, even if the lock or file was unavailable for longer than `stuck_after_s`.

## Enforcement hook

[dispatch_gate_hook.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_GATE.md#L320) is a Claude Code **PreToolUse** hook for the dispatcher's own session.
It is shipped with the skill but **never registered by the installer**: register it yourself. It denies a call that
would start new work for a pool that holds.

What it looks at (`dispatch_gate.hook`, defaults in `team_gate.DEFAULTS['hook']`):

| Key | Default | Meaning |
|---|---|---|
| `tools` | `mcp__t3-code__delegate_task` → `delegate`, `mcp__t3-code__t3_thread_launch` → `launch`, `mcp__t3-code__t3_thread_send` → `thread` | Tool name → how its target is found. `delegate`/`launch`: use the title and selected provider, instance and model. `thread`: use the thread ID in `threads`, the router roster or the approved `collab_t3_notify` bindings. |
| `shell_tools` | `Bash`, `PowerShell` | Shell tools whose command is checked for a send script. |
| `scripts` | `codex_send.ps1` | Send scripts. Their `-ExpectTitle` / `-SidebarItem` value is matched as a title; `-ThreadId` through `threads`. |
| `title_delims` | `:`, ` -`, ` (`, ` —` | A title names a label when it is the label, or starts with it and one of these. |
| `threads` | `{}` | Thread id → pool. |
| `targets` | `{}` | Target model / provider / instance text → pool. |

The longest matching title label wins. A pool's own dispatchers do not identify that pool by their agent alias.
A pool name always identifies its pool. A dispatcher may still be another pool's agent. Exact memberships,
thread bindings, aliases and selection mappings can each add pools.
A held pool or an explicit thread or target mapping to a missing pool is enough to deny dispatch.

Decisions:

- If the event cannot be decoded within 1 MiB, the hook checks for one more byte. When more input exists,
  active enforcement denies the call because the hook cannot identify its target. A complete event at the
  limit is evaluated normally. Either off switch in a valid config still allows oversized input.
- With unreadable configuration, **deny recognized dispatch tools and send-script calls**, even without a known
  thread or target mapping. Unrelated tools and shell commands are unaffected.
- Otherwise **allow** (exit 0, no output) when `enforce` or `enabled` is off, when the call is not one it looks at, or when it
  cannot tell the pool. That last case **fails open** and is logged to `<skill>/daemon/dispatch_gate_hook.log`.
- **Deny** (exit 0 with `permissionDecision: "deny"`) when the pool holds, with the reason and the command that
  switches enforcement off. Also deny when the pool is known but the gate cannot be evaluated: unknown is never open.

To register it, add this to the dispatcher's `settings.json` (adjust the path to the installed skill):

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "mcp__t3-code__delegate_task|mcp__t3-code__t3_thread_launch|mcp__t3-code__t3_thread_send|Bash|PowerShell",
        "hooks": [
          {"type": "command",
           "command": "python -I -B \"<skill-dir>/scripts/dispatch_gate_hook.py\""}
        ]
      }
    ]
  }
}
```

With an existing valid skill configuration, run `team_gate.py --enforce off` or use the Settings checkbox.
For a new skill configuration, create `<skill>/config.json` with `{"dispatch_gate":{"enforce":false}}`.

`team_refill` (the team-launcher MCP) already refuses new team work when a meter is over pace. It is not registered
in the live MCP config. If it becomes the dispatch path, it should call `team_gate.query` instead of its own check.
