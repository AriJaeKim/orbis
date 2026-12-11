# Work pacing advice: fixture-only contract

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORK_PACING_ADVICE.md)

> **Status (Rust migration):** The standing work-pacing rule (2026-12-07) below remains active operational guidance. The legacy Python fixture/balance-reminder scripts referenced in the later sections (`usage_collab_inspect.py` retired in Wave 3 `#1483`; `usage_saved_view.py`, `usage_pacing_policy.py`, `usage_balance_reminder.py`, `usage_balance_input.py`, `usage_balance_writer.py`, `usage_mcp.py`, and [plan_window_metadata.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORK_PACING_ADVICE.md#L3)) are superseded by native Rust pacing and routing in `fw-core` (`pacing.rs`, `maximize_usage.rs`), `fw-daemon` (`pace.rs`, `auto_router.rs`), `fw-cli` (`fleet-watch pace`), and `fw-mcp` (`pace_status`, `usage_status`).

## Standing work-pacing rule (2026-12-07)

For operational work pacing, `gap` is weekly usage minus the even-pace target,
in percentage points. Non-orchestrator workers use these bands:

| Weekly gap | Guidance |
| --- | --- |
| `gap <= -3` | `catch_up` |
| `-3 < gap < -1` | `normal` |
| `-1 <= gap <= +1` | `mid-weight` |
| `+1 < gap <= 10` | `step_down`; at most one active stream |
| `gap > 10` | Hold new work |

Step-down and hold windows are CORE and local-verification windows: use them
for CORE work and local verification.

Orchestrators (`N`/`Neon`, `Main Orchestrator`, `TC`, `C`, and `CO1`–`CO3`)
are exempt from pacing holds. Their weekly gap never triggers an `over_pace` or
`reopen_wait` hold. The hard `at_cap` stop still applies at 99% usage or above.

These standing rules are operational guidance. The fixture-only advice below
remains advisory and does not enforce or authorize dispatch.

For one already queued task, compare suitable options by the smallest gap
between their own used percentage and an even pace through 99% of each
applicable window. Require caller-supplied complete identity, freshness,
window/reset, fixed-window semantics, a conservative upper bound on observed
usage accounting for rounding, task/model fit and per-window percentage-cost bounds.
Unknown, inconsistent or partially overlapping scope abstains; slow and hold
options are not promoted. Shared identical account/window scopes are grouped.

The result is relative progress against each meter's own budget; it is not a
conversion between providers, a measured token total or permission to spend.
Only recommend if the whole supplied cost bound fits below-pace headroom in
every window. This is pure advisory code, not a collector, live dispatcher or
authenticated identity mechanism. Real account coverage, provider identity,
task fit and trustworthy cost bounds must be established separately.

Acceptance for later integration: preserve source timestamps and required
window coverage; show unknown instead of ranking stale or partial evidence;
group identical shared scopes and abstain on partially overlapping ones;
never elevate a slow/hold option; require a suitable queued task and a bounded
cost that fits all windows. Explain the selected option and preserve ties.
No recommendation authorizes dispatch or spending unused allowance for its
own sake.

## Read-only saved report

The existing `usage_saved_view.py --skill-dir PATH` report accepts the optional
`--work-advice-stdin` flag. With that flag it reads one bounded JSON object on
standard input: `{"max_age_seconds": 60, "candidates": [...]}`. Each candidate
contains `agent`, Boolean `task_fits` and `model_fits`, `scope_complete: true`, and `meters`.
Each meter supplies the identity and observation fields accepted by
`usage_pacing_policy.pacing`, plus `window_is_fixed: true`, a conservative
`usage_upper_pct` and a positive `task_cost_upper_pct`. A caller
must have established those values; the report does not infer them from the
saved meters, identify a real account, or find a queued task. Input is limited
to 65,536 characters, 24 candidates and 16 windows per candidate; maximum
reading age may not exceed 1,800 seconds. Bad or incomplete input returns
unknown without echoing raw input or account labels. Recommendations include
the caller-supplied agent labels. The `work_advice` output is labeled
`caller_supplied_unverified`. Without the flag the existing report is unchanged.
The existing saved-usage GUI explicitly shows work preference as unknown,
because its snapshots do not establish shared accounts, task fit or bounded
costs. It never presents a caller-supplied recommendation as verified.
This report path is not connected to a live channel or dispatcher.

## Balance reminder: pure policy

`usage_balance_reminder.decide(candidates, *, owner, task_id, now,
max_age_seconds, state=None, config=None)` takes the same caller-supplied
candidate list as `recommend()` and calls it twice with the same `now` and
maximum age: once on the full list and once on the owner's own candidate. The
owner name must match exactly one candidate. It reminds only if the full result
is a recommendation, the owner is outside the best group and the best group's
below-even-pace fraction exceeds the owner's by at least `min_gap`. A suitable
owner with known evidence but no recommendable headroom (including over-pace or
hold) has fraction zero. Unknown evidence, an unfit owner, a shared best scope
or any doubt stays silent. The minimum gap and cooldown still apply.

The task id and every label in the output must match `^[A-Za-z0-9._-]{1,40}$`,
otherwise it abstains without echoing the value. The message is generic:
"Balance: task <id> may suit <agents>. Advice only; inputs unverified." It has
no task text or usage figures. State is `{v: 2, recent: [{key, fired_at}]}`, at
most 32 keys; the same task/owner/agents key waits `cooldown_seconds` (300 to
86,400, default 7,200), while a different key fires at once. Entries past the
cooldown are pruned; when all 32 kept keys are still inside it, nothing fires
(`recent_full`) rather than forgetting a live key. Malformed state (`bad_state`), a
clock before any `fired_at` (`clock_reversed`) and out-of-range config
(`bad_config`; `min_gap` 0 to 1, default 0.05) abstain and return the state
unchanged; resetting it is the caller's choice. The result is
`{remind, message, reason, state}`. The module does no I/O, delivery or
scheduling and reads no live configuration; candidates and the owner are
unverified caller assertions. The task id and agent labels are caller-provided
and appear in the message and state, so callers must not encode sensitive text
in them.

## Balance reminder in the collab service (slice 2)

Off by default. With `collab.balance_reminder: true` in `config.json` (read live,
like the other collab keys) the collab service reads one caller-written file,
`<skill>/daemon/balance_input.json`, checks it with
`usage_balance_input.parse`, and passes it to `decide()` above. With the switch
off the file is never read. There is no UI, hook or other activation, and
nothing collects the file: a caller writes it.

**The input is UNVERIFIED.** Passing the check means only that the bytes have
the expected shape, are fresh by their own timestamps and declare exactly the
windows of a dated provider record. The task, owner, candidates, fit flags,
cost bounds and readings stay the caller's assertions: they are not proof of a
real queue, an identity, an account or a measured cost.

Schema (version 1, at most 65,536 bytes, strict UTF-8 JSON without a BOM,
duplicate keys or NaN; exactly these keys at every level):

- top: `v` (1), `channel` (absolute path; must be the channel being decided),
  `task_id`, `owner`, `written_at` (Unix seconds), `max_age_seconds` (capped at
  1,800), `candidates` (1 to 24), and optionally `work` (agent label to one line
  of text naming that agent's top open work-queue item; labels must be candidates);
- candidate: `agent`, `provider`, `plan`, `task_fits`, `model_fits`,
  `scope_complete`, `meters` (1 to 16);
- meter: `recommend()`'s keys (`provider`, `account`, `meter`, `window`,
  `usage_percent`, `usage_upper_pct`, `window_is_fixed`, `usage_state`,
  `freshness`, `observed_at`, `reset_at`, `window_minutes`,
  `task_cost_upper_pct`). Each meter's own `observed_at` must be within the
  maximum age: a file written just now with an old reading is stale.

The window policy is a copy of [plan_window_metadata.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORK_PACING_ADVICE.md#L132) (version
`2026-10-31.1`, checked 2026-10-31, valid 90 days; a test pins the copy to it)
keeping only plans whose every window is documented with a duration in
`usage_saved_view.WINDOWS`: `anthropic`/`pro` and `openai`/`plus`, each with
exactly one `five_hour` (300 min) and one `weekly` (10,080 min) meter.
Beside that copy, `ATTESTED` lists owner-attested plans outside the provider
documentation and GUI catalog. It includes `anthropic`/`team-premium`
with the same two windows, and `openai`/`prolite` with exactly one `weekly`
meter. Prolite's five-hour limit is not measured, so it is left out of the
scope, never read as 0 % or guessed; a prolite input carrying a `five_hour`
meter is refused. Any other provider or plan, a missing or extra window
(including a weekly-only set on any other plan), or a policy past its age
abstains. Nothing is guessed.

Reason codes (one per abstention, shown as `balance` in the channel's report
and logged once when it changes): from the validator `input_missing`,
`input_unreadable`, `input_too_large`, `input_unparseable`, `bad_schema`,
`bad_label`, `input_stale`, `input_future`, `too_many_candidates`,
`too_many_meters`, `window_policy_stale`, `window_policy_unknown`,
`window_set_mismatch`, `provider_mismatch`, `meter_unknown`, `meter_stale`,
`meter_future`, `label_is_account`; from the rule `channel_mismatch`,
`pair_pending`, `pair_held`, `clock_reversed`, `cooldown`, `keys_full`
(32 balance keys kept); otherwise `decide()`'s own reason, and `remind` when it
fires.

**Privacy.** The service logs reason codes only: never the file's contents,
task text, labels, accounts, mappings or quota values. The file is read with
the service's usual file access; nothing assumes its folder is private, so
treat it like any other file in the skill folder. Labels (`task_id`, `owner`,
`agent`) are posted in plain text in the NOTE: never put sensitive text in
them. `label_is_account` refuses a label equal to an account, but a label that
differs from every account is not thereby anonymous.

**Keys and holds.** A fire posts one NOTE keyed
`balance/<pair>/<best>/<bucket>`: `pair` is sha256 of `task|owner` (16 hex, a
correlation id, not a privacy control), `best` a hash of the best group and
`bucket` `now // cooldown`. While any key of the pair is pending or refused
nothing more is posted for it, whatever the best group or bucket. A balance
post is never retried: a timeout, a kill, a child that couldn't be started,
exit 0 without exactly one verifiable new entry, exit 4 or an unknown code,
exit 5 after an append, a forged entry under the key, or a key still pending
at a restart that isn't provably this post all become a hold marked
`delivery_uncertain`; exits 1, 2, 3 and 5 with nothing appended are held too,
without that mark, because `collab.py` refuses those before it appends anything
(exit 2 is uncertain only when the channel can no longer be read to check).
Holds never expire, are never released by elapsed time and
there is no release tool. Operators follow the read-only inspection contract in
[COLLAB_UNCERTAIN_DELIVERY.md](COLLAB_UNCERTAIN_DELIVERY.md) (the standalone
`usage_collab_inspect.py` prototype was retired in Wave 3 `#1483`) and decide by
hand. Three consequences to know: a service stop or update in the middle of a
balance post can leave a hold; once 32 balance keys are kept, the rule abstains
with `keys_full` until an operator edits the state by hand; and an older
service version (before slice 2) run on the same state forgets these holds, so
don't roll back while balance keys exist.

**Invalid state.** The service never resets a channel's state file. One that
exists but is unreadable, not JSON, repeats a key at any level, not an object, has a map that is not an
object, or a malformed `balance` entry skips the whole channel with a
`service state invalid (<code>)` error (`state_unreadable`,
`state_unparseable`, `state_duplicate_key`, `state_not_object`, `state_bad_map`,
`state_bad_balance`) and is left byte for byte as it is. A missing file is a
fresh start, and old state without a `balance` key works as before. An empty
(zero-byte) file, which the older writer could leave after a power cut, also
counts as `state_unparseable` and skips the channel for every rule; with nothing
in it to keep, an operator stops the service and deletes it. State is now
written with an fsync before the replace (and of the folder after it on POSIX),
in the same format.

The validator ships with the package: [install.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORK_PACING_ADVICE.md#L200) copies it (and lists it in
`KNOWN_SCRIPTS`), and [build_zip.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/WORK_PACING_ADVICE.md#L201) requires it in the release zip that
`--update` applies. Tests: `tests/test_usage_balance_input.py` and
`tests/test_collab_balance.py`.

## Under-pace spend reminder

`decide()` suggests moving one queued task to a less-used agent once the fixed
`min_gap` threshold is met. An agent can have room to take on work late in the
week even when the gap is too small to suggest moving a task.

`usage_balance_reminder.decide_spend(candidates, *, now, max_age_seconds, work,
fired, config)` adds the missing signal. For each candidate it measures the gap
on its longest window by subtracting `usage_upper_pct` from the agent's even-pace target
(`_pace_target`). It fires when the gap is at least
`max(floor_pp, share * (99 - target))` (defaults 1.0 pt and 0.10), so the bar
shrinks as the reset nears. A raw usage reading at or above the target is
`over_pace`. A raw reading below the target with `usage_upper_pct` at or
above it is `at_pace`. Neither reason sends a reminder; the gap threshold
still uses the upper bound, and the flat cost must fit every window
(`no_headroom`, often the five-hour one). Other reasons: `unfit`, `unknown`
(evidence), `gap_below_threshold`, `cooldown` (one per agent per
`cooldown_seconds`, default 3,600), `clock_reversed`, `bad_label`, `remind`.

The NOTE uses `SPEND_ADDRESS` for recipient routing and names the agent's
`work` entry, falling back to `STANDING_WORK`. The refresher uses `select_work`
to find the first open row per agent, excluding shared rows.

In the collab service it runs under `collab.balance_reminder` and its own
`collab.balance_spend` switch (default `true`). Keys are
`balance/spend/<agent>/<hour bucket>`; a pending or refused key holds that agent.
The refresher log gains `spend` (agent to reason).

## Pace states for metered agents

`usage_balance_reminder.decide_pace(candidates, *, now, max_age_seconds,
work=None, last=None, config=None)` assigns a state from the longest window for each supported
pace agent. The built-in agent keys `C`, `N` and `AC` retain their existing routing.
Examples use a fictional Reviewer and the spend threshold as the band.

- `under`: even pace minus the usage upper bound meets the threshold. The
  Reviewer gets the next work item when the applicable windows have room.
- `even`: usage is within the pace band. The Reviewer keeps the current load.
- `over`: usage exceeds the upper edge of the band. The Reviewer holds new
  work and finishes in-flight work, subject to the 99% hard stop.

If the shorter window lacks room for the flat cost, an under-pace reminder
indicates when that window resets. Unknown evidence suppresses the reminder.
A state repeats at most once per hour. A state change can fire after 15 minutes.

The service uses `collab.balance_reminder` and `collab.balance_pace_states`
(default `true`). It keeps the newest done key per agent in the form
`balance/pace/<agent>/<state>/<15-minute bucket>`. While the pace switch is on, `C`, `N` and `AC` are excluded from the ordinary
spend reminder. The optional Antigravity Gemini reading supplies
agent `N`; an unknown reading omits that candidate while retaining other
available readings. The refresher logs each agent's state or reason in `pace`.

## Saved-meter writer (slice 3, explicit invocation only)

`usage_balance_writer.build(claude_record, status_record, *, bindings,
candidates, channel, task_id, owner, now, max_age_seconds)` produces validated
schema-v1 bytes, or `{ok: false, reason: <fixed code>}`. It is pure and does not
change its inputs. `write_from_files(claude_path, status_path, output_path,
**assertions)` reads only those explicit paths, calls `build`, and writes only
on success. There are no default live paths, CLI activation, configuration
changes, collectors, daemon integration, or reminder delivery. This source
slice does not add the writer to the install/release manifests.

The source schemas are the same saved files used by `usage_mcp.usage_status`:
Claude's `claude_meter.json`, and `status.json`'s `meters.codex` entry. The
latter represents the saved **host Codex** meter, not cloud dot usage. Source
provider/meter names are fixed: `anthropic`/`claude`, `openai`/`codex`.
Bindings are unverified caller attestations, not account discovery:

- Supply exactly one binding per used source (`claude` or `codex`), containing
  `account` (opaque scope label), `plan`, and `windows`. Claude accepts `pro`
  or `team-premium`; Codex accepts `plus` or `prolite` (validator `POLICY`).
  A saved Codex `plan_type` other than the bound plan, or another limit id, is
  refused.
- `windows` contains exactly the plan's policy windows: `five_hour` and
  `weekly`, or only `weekly` for `prolite`. The saved record must report
  exactly those windows too: a prolite Codex record with a 300-minute window,
  or a weekly-only record on any other plan, is `window_set_mismatch`. Each
  attestation contains
  the exact normalized `observed_at`, `usage_percent`, `reset_at`, and
  `window_minutes` from that saved observation, plus `window_is_fixed: true`
  and a caller-established conservative `usage_upper_pct`. Changed timestamps,
  percentages, resets or durations invalidate the attestation. The caller must
  account for upstream rounding, including Codex's two-decimal saved percentage.
  The writer cannot verify that bound or the claimed fixed-window semantics.
- Each candidate has exactly `agent`, `source`, `task_fits`, `model_fits`,
  `scope_complete`, and `costs`. `costs` maps those same windows to positive
  percentage cost upper bounds. `scope_complete` must be true. A candidate
  cannot override its source's account, plan, provider or meter. Multiple
  candidates sharing a source retain identical scope and observed bounds.
  The owner must match exactly one candidate, and agent names are unique
  case-insensitively. All remaining label checks use the unchanged validator.

For example, a synthetic Claude binding for `acct-a`/`pro` can attest a
five-hour reading at timestamp T, percentage 20, reset R, duration 300 minutes,
upper bound 21 and fixed-window true, with a corresponding weekly attestation.
A candidate `{agent: C, source: claude, task_fits: true, model_fits: true,
scope_complete: true, costs: {five_hour: 1, weekly: 1}}` uses that binding.
These illustrative values are not real account evidence or a spending grant.

Every used source requires an `ok: true`, `stale: false` saved status entry,
ordered observation/check/container timestamps, and the saved-view age limits
(Claude 1,800 seconds; Codex three times max(interval, 60); container max(600,
three times interval)), additionally bounded by the caller's maximum age,
which must be positive and at most 1,800 seconds. Claude's file observation
is preserved exactly in output and caller attestations. Its whole-second
projection must equal the status entry's `as_of`: the Claude writers save
milliseconds, while `usage_meters._iso` and daemon timestamps emit whole
seconds. Raw `observed_at <= written_at` remains exact; the whole-second
projection of `written_at` must be at or before status `checked_at`. The
status entry's rounded percentage and whole-second reset projections must
also match each Claude source window. This serialization-aware comparison
does not add future/age slack or authenticate distinct same-second records
whose projected values are identical. Both raw and status timestamps retain
their independent strict future/age checks. Timezone-free strings, future or stale
readings, missing/duplicate windows, failed status, conflicting reset aliases,
unknown percentages, expired resets and implausible reset spans abstain.
Epochs mean seconds; ISO timestamps require an explicit zone. The writer does
not guess timezones, account identity, missing values, or cloud coverage.
Source JSON is bounded to 1 MiB per file and rejects duplicate keys, BOMs and
nonfinite constants. Unknown source metadata is not copied into output, and
source files are never modified. Output must pass `usage_balance_input.parse`
unchanged, including its dated window policy, before any write.

**Retained output:** Every abstention or failure before replacement leaves the
previous destination bytes intact. Such an old file can still be consumed
until its own timestamps expire; refusal does not revoke a prior valid input.
There is no fallback to zero and no fresh timestamp applied to stale readings.
Success means a same-directory temporary file was flushed/fsynced and replaced
atomically; it is not a delivery acknowledgment or a directory-durability
promise across power failure. Temporary cleanup is best effort on write
failure. The caller must serialize writes to each destination; competing
writers are not supported. The function creates no directories. Input paths
must differ from the destination, including resolved symlink aliases.

Fixture-only checks:
`py -3 -I -B tests/test_usage_balance_writer.py -v`
`py -3 -I -B tests/test_usage_balance_input.py Validator -v`
No live account compatibility or end-to-end delivery is tested in this slice.

## Bounded sub-agent split hints

A selected below-pace agent may receive "may split into N sub-agents", with
N = floor(min over applicable windows of surplus / flat task cost) - 1,
clamped through `max_subagents` (default `"unlimited"`, also written `null`, where
only the measured surplus bounds N; or any whole number from 0). Zero disables
hints. Unknown, over-pace, unfit or insufficient-cost evidence yields no hint.
A best-group owner with N>=1 can receive the hint without a reassignment gap;
the existing cooldown and bounded recent-state protections still apply.
These are estimates and advice only, not dispatch or permission. The existing
15-agent cap and memory guard remain unchanged. `max_subagents` is accepted by
the pure reminder API config; the daemon currently uses its default.
