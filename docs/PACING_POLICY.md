# Provider pacing policy

Orbis compares observed provider quota utilization against the elapsed fraction of each fixed reset window (`five_hour` = 300 minutes, `weekly` = 10,080 minutes) to pace automated agents, pause work when over budget, and spend expiring headroom intentionally before reset.

Missing, stale (`> 1,800 s` default telemetry age), clock-skewed, out-of-range, or synthetic demo readings stay `unknown` — never `0%` — and fail closed by holding metered worker admission. See [usage meters](METERS.md), [work pacing advice](WORK_PACING_ADVICE.md), and [provider configuration](PROVIDERS_SCHEMA.md).

## HTTP API routes

| Route | Method | Role |
| --- | --- | --- |
| `/v1/pacing` | `GET` | Sanitized live pacing projection: per-provider meters, `maximize_usage`, `pace_models`, `cache_warming`, `burn_plan`, `pre_reset_burn`, `burn_goals`, and live `burn_goal_status`. |
| `/v1/dashboard/snapshot` | `GET` | Atomic single-generation snapshot bundling `status`, `pacing`, and `providers` without torn reads (`?demo=1` returns badged synthetic data). |
| `/v1/providers/pacing-mode` | `POST` | Sets one provider's mode (`{"provider_id": "<id>", "mode": "<wire_mode>"}`) and returns `provider_pacing_modes`. |
| `/v1/toggles` | `GET`, `PATCH`, `POST` | Reads or atomically patches `toggles.json`, including `provider_pacing`, `providers` (`burn_mode`, `step_down_enabled`, `daily_cu_cap`), `burn_mode_models`, and `burn_goals`. |

## Nine provider pacing modes

Every desktop control, web selector, and `/v1/providers/pacing-mode` / `/v1/toggles` write accepts the nine canonical wire values in `fw_contract::settings::ProviderPacingMode`:

| Mode (`wire`) | Label | Behavior |
| --- | --- | --- |
| `auto` | Auto | Daemon chooses posture automatically from live window utilization and pace gap. |
| `normal` | Normal | Tracks even weekly pace; over-pace workers step down (when `step_down_enabled` is on) or hold until usage drops below pace. |
| `catch_up` | Catch-up | Prioritizes a provider behind weekly pace in Auto routing and slot refill and permits parallel streams while host capacity allows. Priority exits at `0.0` gap points and re-enters at `<= -2.0` points. |
| `slow` | Slow | Conserves quota by lowering spend rate and stream concurrency. |
| `burn` | Burn | Ignores over-pace holds below the effective worker cap and admits automatic burn refill during active `pre_reset_burn_window_mins` (`0..=180`, default `30` for Claude and `0` otherwise) or Catch-up. Lightweight models (`Haiku`, `Luna`, `Terra`, `Carbon`, `Hydrogen`) cannot claim automatic burn slots. |
| `hold` | Hold | Explicitly blocks new work on the provider. Holds are never copied automatically onto sibling aliases and must be cleared by name. |
| `never_hold` | Never hold | Skips meter pacing holds and step-downs at normal concurrency. Explicit `hold`, unknown/stale telemetry, and hard quota caps still apply. |
| `never_hold_slow` | Never hold (slow) | Skips meter pacing holds and runs at most one serial worker when host occupancy is zero; hard caps still apply. |
| `never_hold_auto` | Never hold (auto) | Skips meter pacing holds; runs one worker when over pace or near host limits, and parallel workers when under pace or burning. |

Updating a provider's mode synchronizes true same-provider aliases (`claude`/`anthropic`, `codex`/`openai`, `antigravity`/`gemini`) except when setting or clearing an explicit `hold`, and clears legacy `burn_mode` flags when leaving `burn`.

## 85% / 95% worker caps, 5-hour reserve, and host guards

- **Default worker cap (`85%`, `WORKER_CAP_PCT`):** When no explicit `hard_cap_pct` is saved in `provider_pacing`, automated workers, reviews, continuations, and burn refill stop at `85%` utilization on both the 5-hour and weekly windows so interactive sessions keep headroom.
- **Explicit per-provider worker cap (up to `95%`, `HARD_CAP_PCT`):** Setting `provider_pacing.<provider>.hard_cap_pct` (`0..=100` in config) sets the worker ceiling for dispatch and slot refill, taking the strictest cap across same-provider aliases and clamping at the `95%` global ceiling (`HARD_CAP_PCT`).
- **5-hour reserve (`reserve_5h_pct`, "Keep free (5h) %"):** Reserves `reserve_5h_pct` of the 5-hour window for interactive work, bounding 5-hour worker admission to `min(100 - reserve_5h_pct, effective_hard_cap_pct)`. Values above `50%` (`RESERVE_5H_WARN_PCT`) trigger a UI and toggle warning because workers stop below `50%` used.
- **Stream & Colab limits:** `provider_pacing.<provider>` also validates `max_streams` (`1..=64`), `daily_cu_cap` (`1..=3000`), `per_runtime_cu_cap` (`1..=3000`), and `max_concurrent_runtimes` (`1..=5`).
- **Host resource ceilings:** Burn planning and elastic refill enforce `85%` RAM start (`RAM_START_PCT`), `90%` RAM stop (`RAM_STOP_PCT`), at most `2` heavy local jobs (`MAX_HEAVY`), and a `95%` CPU ceiling (overridable per short hostname via `ORBIS_HOST_CPU_CEILINGS=host=pct`).

## Burn Time Goals

Configure up to 64 Burn Time Goals (`burn_goals` in `PATCH /v1/toggles`, exposed in `GET /v1/pacing` and `POST /v1/dispatch/evaluate`) keyed by canonical cloud provider (`claude`, `codex`, `antigravity`, or their aliases) or a weekly-metered model ID (automatically resolving sundowned model IDs to their successors):

```json
{
  "burn_goals": {
    "codex": {
      "enabled": true,
      "mode": "by_deadline",
      "target_reset_at": "2027-01-05T18:00:00Z",
      "target_pct": 90.0,
      "note": "Pre-reset backlog sweep"
    },
    "claude": {
      "enabled": true,
      "mode": "to_on_pace",
      "target_pct": 85.0
    }
  }
}
```

- **`by_deadline`:** requires an RFC 3339 `target_reset_at` timestamp; burns until `max(session_pct, weekly_pct)` reaches `min(target_pct, 95%)` (`DEFAULT_BURN_GOAL_TARGET_PCT` is `95.0`) or the deadline expires.
- **`to_on_pace`:** burns until weekly utilization catches up to `min(even_pace_pct, target_pct, 95%)`, using `target_reset_at` when supplied or the weekly meter reset otherwise.
- **`burn_goal_status`:** reports `active` (`bool`), `status` (`burning`, `met`, `expired`, `paused`, or `unknown_meter`), `remaining_secs`, `required_pct_per_hour`, `current_pct`, and `even_pace_pct`. Send `null` for a key in `PATCH /v1/toggles` to delete that goal.

## CLI and MCP pacing tools

- **`fleet-watch pace [--json] [--skill-dir DIR] [--now ISO]`:** offline terminal evaluation over `daemon/balance_input.json` (falling back to saved live meters). Computes remaining headroom to the `99%` reserve ceiling (`RESERVE_CEILING`), hours to reset, and hourly allowance (`allowance_pct_per_hour`), exiting fail-closed with `unknown` when readings are stale or incomplete.
- **MCP `pace_status` (read-only, no arguments):** returns `available`, one compact status line per provider (`claude`, `gemini`, `codex`, plus `antigravity_claude` when configured) showing weekly usage, even-pace %, signed gap, band state (`under`, `even`, `over`), UTC reset, reading age, and `BURN` state, plus `burn_plan` projections from `daemon/slot_refill.json` when the tick is `<= 60 s` old (older or missing ticks report `state: "hold"` with `no_current_plan`).
- **MCP `team_gate` (read-only, optional `pool`, `agent`, `compact`):** evaluates configured `dispatch_gate` pools (`open`, advisory `step_down` with `admitted: false`, or `hold`) with latch reopen hysteresis (`reopen_margin_pts`, default `0.5` points under even pace), `hold_at_pct` (default `99%`), optional 429/rate-window throttling, and one-hop pool failover. Register `fw-hook-shim --module dispatch_gate_hook --skill-dir DIR` on `PreToolUse` to block agent dispatches while a mapped pool holds (see [Dispatch gate](DISPATCH_GATE.md)).
