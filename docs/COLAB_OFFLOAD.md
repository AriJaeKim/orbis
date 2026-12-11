# Colab and local LLM offload

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLAB_OFFLOAD.md)

Run a fixed, non-GUI FW suite (`unittest`, later `fuzz`) on Google Colab and prove the runtime is gone afterwards.
**Advisory only:** a receipt is fast off-PC feedback. It is never the exact-head Windows CORE/GUI gate and cannot
authorize a merge, install or deploy.

## Who does what
Colab is shared by every team and agent, and **one designated dispatcher owns spend**: queue order, CU pacing and
teardown. Agents never launch sessions themselves.

| Role | Commands |
| --- | --- |
| Any agent | `--suite unittest --submit --requester NAME --opt-in [--head SHA] [--accelerator cpu\|l4]`, `--queue-status`, `--job-receipt ID`, `--suite unittest --dry-run` (local, spends nothing) |
| Dispatcher | `--drain [--max-jobs N]` (oldest first, one at a time), `--suite … --dispatcher --opt-in` (direct), `--clear-unknown` |

A direct launch without `--dispatcher` is refused (`dispatcher_only`). All state (lock, unknown-state marker, `queue/pending`,
`queue/done/<id>.receipt.json`) is one machine-wide directory: `~/.fleet-watch/colab-offload`, or `FW_COLAB_STATE_DIR`.

## Rails (fail closed)
- A job names a suite; it can never supply commands, env, URLs or paths. Suites, caps, accelerators and CLI flags live in `CONFIG`; `enabled` is the off switch.
- Archive: tracked regular files at the pinned 40-hex `head` only. Symlinks/submodules are refused (`unsafe_entry`); secret-named, excluded-dir and oversize files are skipped; any blob matching a secret pattern blocks the upload (`secret_detected`, path and pattern name only).
- Admission: opt-in, no unknown-state marker, one lock, balance ≥ `max_cu`, 0 live runtimes. A lock older than 2× `max_session_s` is treated as a crashed run: it becomes the unknown-state block, never silently reused.
- Teardown, always, in every outcome (pass, fail, timeout, guard stop, cancel, launch failure): stop the session, then require `sessions` to omit it **and** `usage` to show `0.00 CU/hr` / `0` assignments. Otherwise `CLEANUP_FAILED`, exit 3, launches blocked until `--clear-unknown` re-verifies. `--drain` stops at the first unverified teardown and leaves the rest queued.
- Environment refusals during a drain (low balance, live runtime, lock held) leave jobs queued; a per-job refusal (e.g. secret detected) is recorded in that job's receipt and the drain continues.

## Receipt
`advisory`, `label`, `suite`, `head`, `accelerator`, `archive` stats + `manifest_sha256`, `status` (PASS, FAIL, TIMEOUT, MISSING_RECEIPT, CANCELLED, GUARD_STOP, LAUNCH_FAILED, CLEANUP_FAILED, ERROR), per-command exit/wall/redacted tail, `teardown_verified`, `balance_before/after`, `cu_delta`, `wall_s`; queued jobs add `job_id` and `requester`. Exit codes: 0 PASS/DRY_RUN, 1 other result, 2 refusal before launch, 3 `CLEANUP_FAILED`.

## Notes
Needs the `colab` CLI on PATH (`FW_COLAB_CLI` overrides). The `colab new` flag for L4 (`--gpu L4`) and the CPU runtime (no flag) match the existing pilot; the first live run confirms them. Windows-only tests that do not skip themselves will fail on Colab's Linux, so treat a FAIL as "look", not "broken".
Tests: `python -I -B -X utf8 tests/test_colab_offload.py` (mocked CLI, no network, no CU).

## Config and enforcement
Settings live in the `CONFIG` dict at the top of [colab_offload.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLAB_OFFLOAD.md#L34) (suites, caps, accelerators, queue limits, `enabled` off switch); it is not yet wired into `config.example.json`/`config.json` (follow-up if the team wants one consolidated file). `--dispatcher` and `--drain` are a **convention, not authentication**: any local process that can run the tool can pass them. The real controls are the machine-wide lock (one session at a time), the unknown-state block, the `max_cu` cap and balance check, and the dispatcher's own pacing (`--max-jobs`). Agents are told to use `--submit` only; the CLI refuses a direct launch without `--dispatcher` so it cannot happen by accident.

State safety: only an absent state file or `"clear"` allows a launch (rechecked under the lock and again at launch). `"unknown"`, a leftover `"launching"` (a run died mid-session) and any other value block until `--clear-unknown` verifies teardown. A crash or Ctrl-C inside teardown records `"unknown"` before propagating. `colab usage` and `colab sessions` must both exit 0 for teardown to count as verified. A malformed queue entry is moved to `done/` with a `BAD_JOB` receipt and the drain continues.
