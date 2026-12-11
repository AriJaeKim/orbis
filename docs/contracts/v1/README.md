# Fleet Watch JSON contracts v1

These schemas freeze the saved state and wire shapes exercised by the Python
implementation at `8bc7151578516ecb9551c741d1d26b66aedf2a8b`. They use JSON
Schema Draft 2020-12. The fixtures contain synthetic files, inputs and outputs
judged at a fixed clock.

## Compatibility

Add optional fields within v1. Keep existing field names, types, nullability,
units, meaning and omission rules. Readers must tolerate unknown fields in
extensible objects. Preserve the validation rules of strict input blocks,
including the dispatch pool parser. Removing or renaming a field, changing a
type or unit, or changing a field's meaning requires a v2 contract with an
explicit transition. Update the schemas and fixtures with each contract change.

Use UTF-8 JSON and finite numbers. A boolean and a number are distinct.
Fractions are allowed where the schema says number. A usage percentage is in
points on a 0–100 scale, and a pace gap is a signed difference in percentage
points. A field ending in `_m` in the dashboard is millions of weighted
tokens. Epoch values use seconds. Zoned timestamp strings retain their offset
or UTC designator. A missing or unknown reading is represented by omission or
`null` as defined for that surface. A recorded zero is a known reading.

| Schema | Current surface |
| --- | --- |
| [status.schema.json](status.schema.json) | Daemon `status.json`, provider meter results under `$defs/meter` and the saved meter record under `$defs/savedMeterRecord` with its statusline variant under `$defs/statuslineMeter`. |
| [config.schema.json](config.schema.json) | The canonical `config.json` keys used by the watcher, saved usage meters and dispatch gate. Other feature blocks extend this object. |
| [team_gate.schema.json](team_gate.schema.json) | The `fw.team_gate/1` evaluator and daemon document, and the compact MCP `pace_status` response under `$defs/paceStatus`. |
| [hook_decision.schema.json](hook_decision.schema.json) | Usage context and dispatch deny envelopes and the shared shape of hooks-pack PreToolUse decisions. |
| [cli_status.schema.json](cli_status.schema.json) | The headless dashboard from `fleet-watch status --json`, with `schema: 1`. |

## Behavior to preserve

- Daemon status separates `updated_at`, the write heartbeat, from
  `snapshot_at`, the last successful snapshot. A failed poll can update the
  heartbeat and `error` while leaving the prior reading in place. The first
  failed poll can leave the readings null. Meter entries carry their own
  `as_of`, `checked_at` and `stale` evidence. A meter failure may carry
  `last_ok`.
- The saved statusline record uses `v: 1`, seconds for `written_at` and
  `observed_at`, and a rate-limit map. A statusline invocation can render
  plain UTF-8 text ending in LF and can update that record as a separate
  effect. An invalid event leaves the prior record intact. Provider input
  scalars can be numeric strings, and parsed meter windows report numbers.
- Provider meter windows can be absent. The model for an advertised Codex
  window uses its duration (300 or 10,080 minutes), since primary and
  secondary slots can have different meanings. An advertised duration does
  not prove the provider supplied a usable reading. The meter reader can
  retain a percent with `reset_passed: true`, including at the exact reset.
  The dashboard suppresses that window and its reset text, while a separately
  current window can keep the row live. Dashboard rows preserve input meter
  order. A missing or unreadable status file produces an unknown dashboard
  and a successful CLI exit.
- Missing gate config selects defaults. An unreadable or corrupt config
  holds all evaluated pools, including unmetered pools. With usable config
  and missing, corrupt, stale or ambiguous usage evidence, a metered pool
  holds for unknown. The optional dispatch gate pool definition replaces a
  named pool as a whole. A null pool entry removes it. A valid pool without
  meters has an explicit empty list.
- With fresh values, a positive pace gap holds. The gate can retain a prior
  hold until the configured reopen margin is met. Per-provider burn mode
  waives the soft over-pace hold and still requires fresh values. In burn
  mode, the cap is the smaller of the configured cap and 99 percent.
  The compact `pace_status` response is a separately formatted advisory:
  `available` requires at least one known candidate. It can display BURN
  beside unknown data.
- The Usage Ledger hooks exit successfully for their normal responses.
  The dispatch hook signals a block through `permissionDecision: "deny"`
  inside the PreToolUse envelope. An allow is empty stdout. A context hook
  can emit additional context on its first look and stay silent on repeat
  calls. The hooks-pack adapter has a separate transport where `{}` is a
  valid JSON response. The statusline is a text transport with a JSON
  sidecar.
- The pinned Python CLI exposes `status --json`. It does not expose
  `license --json` or `diagnostics --json`. Those command contracts can be
  defined when their interfaces land.

## Running parity checks

Run `python -m pytest tests/test_rust_parity.py` or
`python -m unittest discover -s tests -p test_rust_parity.py` at the repository root.
The Python contract checks exercise the dashboard CLI, statusline meter
reader, team gate, pace advisory and three Usage Ledger hook entry points.
Fixture file names are relative to a disposable skill directory. Files from
the installed application and live provider calls are outside the test inputs.
The harness checks every schema document and validates the inputs, Python
outputs, and native outputs against the applicable schema or fragment.

Set `FLEET_WATCH_RUST_BIN_DIR` to the directory containing both native
executables. If set, a missing executable fails the native parity tests.
Without an override, discovery checks `rust/target/release`; when no native
executables are present, only native parity tests are skipped. Names end in
`.exe` on Windows. Each present binary must execute successfully and match
the Python reference and v1 fixtures.

| Executable | Commands exercised |
| --- | --- |
| `fleet-watch` | `status --json --skill-dir DIR --now ISO`. |
| `fw-hook-shim` | `usage_hook`, `usage_statusline`, `dispatch_gate_hook` modules. |

The binaries consume the same stdin bytes and act on the same fixture files as
their Python counterparts. The harness injects the deterministic hook clock
and normalizes the temporary config path in the repair diagnostic. It compares
exit status, JSON values, array order, silence, rendered statusline bytes and
sidecar content. Neutral goldens summarize legacy default gate pools and omit
legacy pace line prefixes. Differential comparisons include complete supported
documents and lines. Meter, team gate and pace status remain Python-only cases.
