# Colab and local LLM offload

## Headless CLI

Use a Google Desktop OAuth client with access to `https://www.googleapis.com/auth/colaboratory`. Supply `COLAB_CLIENT_ID` and `COLAB_CLIENT_SECRET` in the process environment for login and refresh. Keep credentials out of arguments, logs and shell history.

- `fleet-watch colab login` prints a Google consent URL. Open it in a browser on the same host within five minutes. The CLI listens on an ephemeral IPv4 loopback port, checks state and exchanges the code with S256 PKCE. Login requires the returned scope and an offline refresh token.
- `fleet-watch colab refresh` uses the same client and preserves the previous refresh token if Google omits a replacement. A failed exchange leaves the cache intact.
- `fleet-watch colab status` shows local token expiry and the authenticated daemon runtime view. Cached means unexpired locally. It does not prove Google still accepts the grant.
- `fleet-watch colab logout` removes the local cache. Revoke the grant separately in Google Account settings. Logout leaves runtimes running.
- `fleet-watch colab teardown RUNTIME_ID LEASE_ID` requests one managed worker stop. `fleet-watch colab teardown` only checks the account. Both require fresh proof of zero sessions, zero assignments and 0.00 CU/hr. If a stop is pending, retry verification without arguments. A surviving worker or standing T4 prevents account-wide success. Neither command clears a lock.

The CLI atomically stores tokens in the owner-only file `~/.orbis-colab/oauth.json`. Storage failures abort the operation. The token cache is local to the CLI. The daemon still uses its configured warm-server pilot account for runtime operations and live metering. Verify that account independently. CLI login does not switch the pilot account or authorize spending.

## Orbis 0.4 runtime pool

The daemon owns runtime admission. An independent 20 CU/hr account ceiling applies across all profiles. Admission includes the proposed profile's maximum hourly rate. A missing or excessive meter reading blocks inference and the warm watchdog stops work on a failed sample. The Colab controls show each profile's ID, loopback endpoint, health, job, busy state, reservation and CU/hr. **Runtime limit** defaults to 1. Set it to 2 to 5 to opt into concurrent profiles. The limit counts standing and worker runtimes together. Lowering it blocks new admissions until capacity returns. It never evicts a runtime.

Start from a verified empty account with an explicit daily cap. The installed warm server must support guarded daily caps, profile ledgers and authenticated loopback requests. The managed adapter uses its GPU setup, tunnel, watchdog and service lock. An existing single-runtime server expects exclusive account ownership. It cannot be adopted into a pool. Leave it alone until it ends normally. No setting change starts a replacement by itself.

### Admission and spending

- Use authenticated `PATCH /v1/colab/settings` with `{"max_concurrent_runtimes":2}`. The setting lives beside `daily_cu_cap` in `provider_pacing.colab`.
- Use `POST /v1/colab/start` with a tier and optional job label, for example `{"tier":"l4","project":"build-27"}`. Each tier has one managed profile. T4 is the standing endpoint on port 8099. L4, A100, H100 and G4 use 8098, 8097, 8100 and 8101. Launch and stop transitions serialize. Already-running profiles can serve concurrently. Inference request limits remain separate.
- The controller sums all daily ledgers in UTC and all active commitments. Under a cross-process lock the adapter checks the exact provider roster, rate, balance, day, cap and remaining slots again. Each launch reserves at most 50 CU, bounded by its share of unreserved daily headroom and the provider balance after reservations. Its runtime deadline uses the profile rate ceiling with a teardown margin. Unknown or inconsistent evidence blocks admission.
- `GET /v1/colab/status`, `/v1/colab/probe` and `/v1/colab/pacing` expose `fleet`. The same view appears at `/v1/live` under `colab.fleet`. The monthly planning report is separate from daily admission. The account meter reports aggregate CU/hr. An isolated roster addition establishes each runtime's rate by difference. The adapter checks the sum against subsequent readings. Settlements debit each balance interval once, carrying excess to surviving reservations. Per-profile settlements reflect that accounting order and cannot identify exact per-job costs.
- The controller reads bounded receipts. It returns null for incomplete totals and treats a managed status older than 90 seconds as unknown. The probe checks only fixed loopback addresses. Access keys and provider lock tokens stay out of responses.

### Worker cleanup

Use **Stop worker** or `POST /v1/colab/stop` with the exact `runtime_id` and current `lease_id` from status. Both daemon and worker check the lease. An empty stop cannot select a managed runtime. The standing T4 rejects stop and skips worker idle expiry. Its own spending deadline, remote watchdog and safety checks still apply. Workers follow the warm server's idle timeout after their last request. Cleanup stops only the generated session belonging to that lease.

Wait for `teardown_verified: true`. The target must have zero assignments and 0.00 CU/hr. The provider roster must match every surviving lease and the rate must exactly equal their combined rate. The final worker leaves `active_workers: 0` even if a standing runtime remains billable. The last runtime requires an explicitly empty account, zero assignments and 0.00 CU/hr before releasing admission. Failed or ambiguous verification retains the lease and lock. Never clear an unverified lock automatically.

### Manual recovery after a crash

If a stale lock blocks new starts, first confirm with the provider that no runtimes or assignments remain and usage is 0.00 CU/hr. Send an authenticated `POST /v1/colab/clear-lock` with JSON body `{}`. Recovery applies across all profiles, even if you supply a `tier`. It clears stale local locks and `last_error` and marks unverified receipts as `cleared`. It never stops remote runtimes. A failed post-stop idle check or ambiguous stop latches the existing `.colab-run-unverified` marker. Even a subsequent successful idle check leaves that lock in place until explicit recovery rechecks the provider roster, assignments and rate.

Resolve any refusal before retrying.

- `409 Conflict` means a start or stop is in progress, a managed lease remains, a warm server holds its service lock or the admission lock changed during recovery. If the admission lock exists, the daemon also returns `409` unless it can verify that the owner has exited.
- `503 Service Unavailable` can indicate an unsafe path or unreadable warm state.

## Historical single-session offload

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
