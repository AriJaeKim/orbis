# Read-only Orbis MCP

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md)

Fleet Watch's read-only server advertises `fw` by default. Existing registrations and legacy
`claude-usage-watch` data paths remain valid; there is no need to rename installed files or change
client settings.

Compare returned usage and pacing with `fleet-watch status --json` and `fleet-watch pace --json`. Start troubleshooting with `fleet-watch doctor --json` when the client reports an unavailable tool or stale state.

## M2 saved snapshot and filters

There is still exactly one `usage_status` tool. Omitted arguments or `{}` retain the existing response shape
and all fields, including `age_s`, clock `pace`, weekly `work_days_pace`, daemon level and provider summaries.
Optional `provider` is `anthropic`, `openai`, `gemini`, `antigravity_claude` or `all`; optional `window` is `five_hour`, `weekly` or `all`.
Both default to `all`. Unsupported names, types or values are protocol errors before any file read. Paths and
clocks are server-owned, never tool arguments. Filters select window rows and provider summaries; each selected
provider summary still considers both of its windows so filtering cannot hide a limiting window. `available`
and `reason` describe the selected rows. Text content remains the same JSON as structured content.

`usage_status` and `queue_status` accept a comma-separated `fields` string for top-level keys, such as
`{"fields":"windows,daemon_heartbeat"}` or `{"fields":"counts,matched"}`. Absent keys are omitted.
Alternatively, `{"brief":true}` keeps `windows` for usage status and `counts`, `matched`, `limited`, and
`malformed` for queue status. Both projections retain `available` and `reason`.

The M1 adapter now supplies a bounded observed-stable pair of saved files, then the existing allowlisted wire
projector. It resolves the explicitly configured root (a trusted root alias is allowed), rejects redirected
descendants, reads only the two named files, and compares their bounded content twice. One bounded retry is
allowed for changing input. Each independently stable source is retained; only a source that still changes
is unknown. File opens keep main's four-attempt bounded PermissionError retry for transient Windows replace
locks (50/100/150 ms waits); exhaustion is unreadable, with no permission change or escalation. This is
observed stability, not a producer transaction guarantee. Non-finite JSON numbers are nulled field by field;
unused bad fields cannot discard valid readings. Duplicate keys and malformed documents remain rejected.
The configured root may resolve an alias. The resolved root and its descendants are then checked for
symlinks and junctions. On Windows the reader also checks the resolved root for reparse points and uses
`FILE_ATTRIBUTE_REPARSE_POINT` to check descendants when `Path.is_junction` is unavailable before Python 3.12.
Source states include `unsafe_path` and `changed_during_read`.
The Anthropic and OpenAI rows retain the wire format from `d598842`, including during transient locks.
`mcp_sources` owns bounded reading/parsing, `usage_mcp.project_saved_status` owns the wire projection, and
`mcp_usage_tools` owns filters/schema; `mcp_history` owns `usage_history` parsing over the same bounded reader
(`mcp_sources.read_bytes`, which `read_file` now wraps). The old alternate preview projection and stat cache are
removed; `read_source` remains a thin direct-reader compatibility wrapper. No install or live settings change occurs.

## team_gate

`team_gate` answers whether an agent pool may start new work now (the dispatch gate,
[DISPATCH_GATE.md](DISPATCH_GATE.md)). It takes an optional `pool` (for example `codex-teams`) or `agent` (for
example `Team A` or `N`), but not both. With neither, it covers every pool. The answer is
`{available, state, reason, admitted, observed_at, pools, errors}`. `state` is `open`, advisory `step_down`
(`admitted: false`), or `hold`. Each pool carries its
deciding `meter` (`provider/window`), `gap_pts` (used minus even, positive is over), `usage_percent` and
`dispatchers`.

A metered pool holds when its meter is over even pace, at the 99% cap, or unknown or stale. An unknown meter holds
only that meter's pools, and never reads as 0. A pool with no metered quota is always open. Pools are the built-in ones in
`team_gate.DEFAULTS`, with `config.json` `dispatch_gate.pools` adding, replacing or removing them. A `config.json`
that is present but unusable holds every pool (`config_unreadable`). `dispatch_gate.mcp_tool: false` removes the tool
from `tools/list`, and `dispatch_gate.enabled: false` makes every pool read open (`gate_disabled`).

The tool evaluates live from the same rows `usage_status` serves. It reads the daemon's `daemon/team_gate.json` only
as hysteresis memory, and writes nothing. An unknown pool or agent gives `available: false`, `state: hold`,
`reason: unknown_pool`. When all held pools have an eligible stepped-down worker candidate for pace alone, `state` is
advisory `step_down` (`admitted: false`; exact-target enforcement still requires a concrete cheaper worker model and
checks all identified pools, title delimiters, `hook.targets`, and hard holds). The CLI
`team_gate.py --pool/--agent/--all` gives the same answer, exiting 0 only when admitted (`open`, or concrete
`--agent <name> --driver <driver> --model <model>` admission), 1 for `hold` or advisory `step_down`, and 2 for an error.

## pace_status

`pace_status` takes no arguments and returns one short line per agent, for an agent that only needs to know
whether it is over, even or under pace (instead of reading `headroom.json` or the whole `usage_status` table):

```
C Claude: wk 92% (max 93%) | even 90.4% | gap +1.6 | over, band 1 | reset 2026-11-20T21:00Z (14h32m) | age 19m
N Gemini: unknown (stale, age 3h00m)
S Codex: wk 22% (max 23%) | even 21.3% | gap +0.7 | even, band 7.8 | reset 2026-11-25T18:31Z (5d12h) | age 9m
AC Antigravity Claude: wk 30% (max 31%) | even 42.1% | gap -12.1 | under, band 5.7 | reset 2026-11-24T12:00Z (4d) | age 5m
```

The structured result is `{"available": bool, "lines": [...]}`; `available` is false (and `isError` true) when no
agent is known. Nothing about pacing is computed in the tool. It reads `<skill>/daemon/balance_input.json` (the
balancer's own input, through the bounded reader that refuses a redirected daemon folder) and asks
`usage_balance_reminder.pace_reading` about each agent's longest window, the same function behind the 3-state
pace reminders (#392). So `even` is that window's even-pace line, `gap` is used minus even (positive is over,
as in `usage_status`) and the band is the reminder's own over/even/under. `band` is its width in points,
max(1, 0.1 x (99 - even)): wide early in the week, 1 point near the reset. The state is **over** when gap > band
and **under** when even minus the upper bound (`max`, shown when it differs from `wk`) >= band, else **even**. So
gap +6.4 early in a week (band 8.5) is even, while +1.6 a day before the reset (band 1) is over. There is no 0.5-pt
dead-band: 0.5 is the reminders' hysteresis around a state already posted, and this tool has no previous state.
Agents are the file's default `C`, `N` and legacy Codex candidate `Mai` (shown as `C Claude`, `N Gemini`,
`S Codex`), plus optional `AC` (`AC Antigravity Claude`) when an `AC` candidate is configured in
`balance_input.json`; the Codex candidate keeps its one-hour-early reserve and is not one of the reminders'
pace agents (it gets no pace reminder), though the reading uses the same function.

`headroom.json` and `usage_status` use a different, coarser band and are not comparable line for line:
`headroom.json` gap_pts is even minus used (negative is over), its even pace runs to 100% with no reserve, and
its band is over whenever used passes even by any amount, under only 10 points below.

Unknown is never 0. An agent is shown as `unknown (<reason>, age <age>)` and without figures when its meters are
older than the file's `max_age_seconds` (at most 1800), from the future, past their reset, missing a window or a
value, or out of scope (`stale`, `incomplete data`), or `unknown (no data)` when the file has no candidate for it.
A missing, unparseable, unreadable or future-dated file gives `unknown (<reason>)` for the three default agents
(`C`, `N`, `S`; optional `AC` stays omitted until the file is readable and includes an `AC` candidate). Other agents'
lines are unaffected by one agent's unknown. `age` is the oldest meter the agent's line relies on.

## Gemini quota source

On Windows, when `%LOCALAPPDATA%\agy\bin\agy.exe` (or `AGY_BIN`) is present, the daemon collects
Gemini quota out of the box via direct argv execution (`agy.exe -p "/usage" --print-timeout 60s
--output-format json`, no shell, hidden window) even if `gemini_expected_account` is unset. Set
`gemini_expected_account` in the skill's local `config.json` (no default) to cross-check the local
Antigravity language server's active `GetUserStatus` session: `account_verified` checks only that
language-server account (`true` when `GetUserStatus` matches `gemini_expected_account`, `false` when
unset or when no language server is running; it does not check `agy.exe`'s own CLI sign-in), while
`account_mismatch` is enforced if the language server reports a different account. Setting
`gemini_expected_account` is also required for language-server fallback after a CLI probe failure.
A missing `agy.exe` returns `cli_unavailable` immediately.

Before invoking `-p "/usage"` on an unseen binary, a bounded `--version` and `--help` pre-check
confirms slash-command print support (`--disable-slash-commands`, `--print-timeout`, `--output-format`);
at runtime the reading is accepted only when `num_turns == 0`, all `usage` token counters are `0`,
`conversation_id` is empty, and `command.name == "usage"`. Unsupported binaries or rejected runs
persist `cli_not_slash_command`, and 2 consecutive `cli_timeout` or `cli_failed` runs persist a
30-minute back-off, in the single shared state file (`%LOCALAPPDATA%\claude-usage-watch\gemini_cli_state.json`,
used by both the daemon and standalone script) keyed to binary mtime/size/version until the binary
changes or the back-off expires. In all of those failure cases (`cli_not_slash_command`, `cli_timeout`,
`cli_failed`, or missing buckets), the collector falls back to the local Antigravity language server
when `gemini_expected_account` is configured (keeping the CLI reason if the language server is
unavailable or unconfigured); only `cli_pending` (non-blocking background probe in flight),
`no_account_quota` (exit code `2`), and `account_mismatch` skip the language-server fallback. Probes
run at most once every 10 minutes, and `stop()` / timeouts terminate the entire subprocess tree cleanly.

Language-server discovery (one hidden `powershell.exe` run) is cached in-process for
`gemini_discovery_ttl_s` seconds (default `60`; `0` turns the cache off and discovers on every poll).
When every cached port fails, the collector rediscovers once and retries. Each discovery run is capped
at 4 s and at the time left in the collector's 5 s budget. Discovery is skipped (`discovery_failed`)
when that budget is already spent.
Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L138) directly as a
standalone script to fetch and inspect the current reading (`--account` sets the expected account email
to verify; `--json` outputs single-line JSON).
`daemon/status.json` stores only normalized usage, source flags, and timestamps (omitting accounts and
RPC tokens). In the same single CLI or language-server response, the collector also extracts any
Antigravity Claude (`3p-*` / `Claude and GPT models`) `5h` and `weekly` buckets separately under
`gemini_meter.antigravity_claude` so `gemini` pacing is unchanged while `antigravity_claude` exposes its own
provider row (`local_antigravity_claude_quota`) and optional balancer pace candidate (`AC`). MCP reads that
snapshot and reports independent fixed statuses for `sources.gemini_meter` (Gemini rows only) and
`sources.antigravity_claude_meter` (Antigravity Claude rows only); any absent window or expired reading has unknown
freshness and a null usage percentage.

## Weekly work-days pace

The `anthropic` `weekly` window also carries `work_days_pace`, separate from its provider meter and
clock-time `pace`. It copies the daemon ledger's saved `weekly_pct` as `usage_percent` and
`weekly_elapsed_pct` as `elapsed_pct` (the configured work-days share, not raw elapsed clock time).
`gap_pts` is ledger usage minus that elapsed share: positive means over pace. This is the MCP sign,
opposite to the older `session_pace.py` hook's elapsed-minus-used sign. `level` is `over` above zero,
`under` below -10 points, otherwise `on`. The daemon's own `level` is copied as `daemon_level`, strictly
`OK`, `HOLD` or `STOP`; it may reflect session limits too, and is not the MCP's separate `pacing` policy.

These numbers use the same ledger values as the daemon heartbeat, not the provider meter percent, which
can differ. No free-text `pace_line` is returned and no work-day schedule is re-derived. This object is
only on the Claude weekly row, never Codex or five-hour rows. Its source is independently checked:
`status.json` must have a fresh, non-future write heartbeat (`updated_at`) and a fresh ledger capture
(`snapshot_at`) at or before that write. Older files that omit `snapshot_at` use `updated_at` for both.
The percentages must be in 0–100 and the unexpired ledger `reset` must fall within a weekly window of
capture (the same 60-second slack as `pace()`). Missing, stale, future,
rolled-over or invalid data gives null numeric fields and `unknown` levels, never an invented zero.
An unrecognized daemon level alone gives `unknown` for that field. These are advisory saved ledger
values even if the provider meter is unavailable; they do not establish account identity or daemon liveness.

[usage_mcp.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L171) is a stdio MCP server: newline-delimited JSON-RPC 2.0, Python standard
library only, no SDK. Request frames are capped at 1 MiB including their terminating newline.
An oversized frame returns `request too large` (-32600), is drained through its newline (or EOF),
and does not prevent the next request from being answered. Oversized whitespace is rejected too.
Unquoted `NaN`, `Infinity` and `-Infinity` tokens are rejected as parse errors (-32700), including
inside nested values; quoted strings with those names and finite JSON numbers are unchanged. It answers `initialize`, `notifications/initialized`, `ping`, `tools/list` and `tools/call`.
It pins protocol version `2025-06-18` and echoes `2025-03-26` or `2024-11-05` when a client asks for one of those.
Unknown methods get `-32601`, malformed JSON `-32700`, a bad request `-32600` and bad params or an unknown tool
`-32602`. Stdout carries protocol messages only; logs go to stderr. It exits with status 0 at end of input.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L181)

The server ends on stdin EOF, and also when the process that started it exits, even if that process left the
stdin pipe open (some clients do; each finished session would otherwise leave a server running). By default it watches its direct
parent; `--parent-pid PID` makes it watch that process instead, for a launcher that outlives the server, and PID must be a
positive process id. `--idle-exit-s N`
additionally ends it after N seconds with no input; N must be a positive finite number, and by default there is
no idle limit. Only enable it for a client that starts the server again on demand. Both checks poll the pipe
without threads and print one `usage_mcp: exiting (parent-exit|idle)` line to stderr.

`--skill-dir` defaults to the skill folder above the script, as in `usage_answer.py`. Tests point it at a temporary
folder. `--queue-file` names the markdown work queue that `queue_status` reads. It has no default and Fleet Watch knows
no queue path of its own: without it, `queue_status` answers `queue_not_configured`. A relative path is taken
from the server's working directory.

Alternatively, `--sources-config` names an absolute path to a UTF-8 JSON object, read once at startup
through the bounded source reader (at most 4 MiB). Its only supported key is `queue_file`, whose value
must be an absolute path string, for example:

```json
{"queue_file": "C:/Users/you/work/queue.md"}
```

An empty object configures no queue. Unknown or duplicate keys, invalid JSON, non-absolute paths,
invalid value types, and unreadable or oversized configuration files fail startup with a sanitized
stderr diagnostic and nonzero exit before any protocol response. Do not combine `--sources-config`
with `--queue-file`. Changes to the configuration require restarting the server; the selected queue
file itself is still read on each `queue_status` call. Configuration contents are never returned in
tool results. No hooks or other optional sources are configured by this slice.

When MCP is explicitly selected, the pure setup plan carries `mcp_registration_args`: absolute
`--skill-dir` plus `--sources-config` when chosen. These arguments are covered by the plan digest;
the plan neither registers a server nor chooses an interpreter or frozen-executable command prefix.

## What it does

- Checks `<skill>/daemon/claude_meter.json` and `<skill>/daemon/status.json` as a bounded stable pair on every call, adds `age_s` to each window (from the view's `reading_at`, so a stale window keeps its age while its values stay null; null when the time is unknown or in the future, never 0) and `pace` (below), runs the
  [saved usage view](archive/legacy-python/SAVED_USAGE_VIEW.md) over them and returns only the allowlisted fields below.
- With `--queue-file`, `queue_status` reads that one file on each call (read-only, at most 4 MB, parsed in memory
  by [queue_reader.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L222)) and returns a filtered slice. It reads no other file for it.
- `usage_history` reads `<skill>/config.json`, `<skill>/readings.csv` and `<skill>/window_ends.csv` on each call
  (bounded, parsed in memory by [mcp_history.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L224)) and returns recorded rows (below).
- Keeps no source state between server calls. Two servers can run at the same time over the same files.

## What it does not do

It never writes anything (not even temp files, caches or `__pycache__`), runs no process, opens no socket or
listener, starts no thread or poller, and changes no task (the queue file is only read, never edited or claimed). It
never reads credentials or auth files, the collab channel or `daemon.lock`. The daemon heartbeat is the saved freshness of `updated_at` in `status.json` alone, not proof the process is alive. `main()`
installs a Python audit hook that refuses writes, processes, sockets and threads for the rest of the process.

## Tools

| Tool | Result |
|---|---|
| `usage_status` | the allowlisted saved view, plus `available`, `reason`, `sources` and `daemon_heartbeat` |
| `queue_status` | a filtered slice of the configured queue file (below); `available: false` with `isError: true` when no file is configured or it can't be read |
| `usage_history` | recorded ledger rows in a UTC range, oldest first and paged (below); `available: false` with `isError: true` and a typed `reason` and `remedy` when a file is missing, unreadable or malformed or the time zone is unknown |

No other tool is listed. The old placeholders `claim_task`, `report_progress` and `request_resume` were removed:
they had no authoritative source, so a call to any of them now gets the unknown-tool `-32602` error like any other
unlisted name.

`usage_status` fields (anything else in the view, now or later, is dropped):

- top level: `snapshot_at`, `windows`, `providers`, `scope` (fixed labels: `readings` `advisory_saved_local`,
  `account_identity` `unverified`, `cloud_dot` `unknown`). These are saved local readings, not an authoritative
  allowance for the MCP caller
- `policy`: the fixed advisory label: hold at 99%, 1% reserve. This is distinct from the daemon's legacy alert bands and is not an admission decision.
- each window: `provider` (`anthropic`, `openai`, `gemini` or `antigravity_claude`), `window` (`five_hour` or `weekly`), `freshness` (`fresh` or
  `unknown`), `usage_percent` (0-100), `reset_at`, `observed_at`, `pacing` (`normal`, `slow`, `hold` or
  `unknown`), `allowance_pct_per_hour`, `source` (`local_saved_claude_statusline`,
  `local_saved_claude_get_usage`, `local_saved_claude_meter` (a meter file with no known writer),
  `local_saved_host_codex`, `local_antigravity_quota`, `local_antigravity_claude_quota` or `unknown`; never view()'s free text)
- each window, added by the server: `age_s` and `pace` (see "Pace" below)
- each provider: `provider`, `pacing`, `limiting_windows`, `unknown_windows`
- added by the server: `available` (true only when at least one window is fresh), `reason` (`current` or
  `no_current_reading`), `sources` (`claude_meter` and `daemon_status`, each `ok`, `missing`, `unreadable`,
  `malformed`, `too_large`, `unsafe_path` or `changed_during_read`; plus `gemini_meter` and
  `antigravity_claude_meter`), `daemon_heartbeat` (`fresh`, `stale`, `future_dated` or `unknown`)

A value that fails its check becomes `null` or `unknown`, never 0. Missing, unreadable, malformed, stale,
future-dated or ambiguous data is reported that way; a source file with a duplicate JSON key anywhere is
`malformed`. Account ids, emails, paths, tokens, errors and other free text
are never returned.

### Pace

Every window carries `pace`, so a caller can ask "am I ahead of or behind the even-pace line" without doing the
arithmetic. It is separate from `pacing` (the 99% hold policy), which is unchanged.

```json
{"provider": "anthropic", "window": "five_hour", "usage_percent": 80, "reset_at": 1794003600,
 "observed_at": 1793999950, "pacing": "normal", "...": "...",
 "pace": {"elapsed_pct": 79.7, "gap_pts": 0.3, "level": "over"}}
```

- `elapsed_pct`: the share of the window's time gone, 0-100, one decimal. The window begins one window length
  (5 hours or 7 days) before `reset_at`, and the share is taken at `observed_at`, when the percent was true, not
  at the time of the call. It is plain clock time: it does not know about the ledger's work-days setting.
- `gap_pts`: `usage_percent` minus `elapsed_pct`, one decimal. Positive is over even pace, negative is under.
  (The ledger's own `usage_answer.py` reports its `gap_pts` the other way round, even pace minus used.)
- `level`: `over` when `gap_pts` is above 0, `under` when it is more than 10 points below (`gap_pts` < -10),
  else `on`; `unknown` when it can't be worked out. This is the band of `usage_watch.band`, without its
  notification dead band, so `on` means "under the line by 0 to 10 points".

All three are unknown (`null`, `null`, `"unknown"`), never 0 and never a guess, when the window is not fresh, when
`usage_percent`, `observed_at` or `reset_at` is null, when the reading was taken at or after the reset or the reset
has passed (the window rolled over, so the percent belongs to the old window), when the reset is more than one
window length (plus 60 seconds) after the reading, or when the window length is not known and above 0. A percent
outside 0-100 is already null. `elapsed_pct` is clamped to 0-100.

## `queue_status`

Arguments, all optional; any other argument or a wrong type is a `-32602` error:

- `section`, `area`: case-insensitive exact match on the `# ` section (To-Do, In Progress, ...) or the `## ` area
  (FW, Sample Project, ...); an item before any area heading in its section has area `null` and matches no `area` filter
- `owner`: case-insensitive substring of the owner field
- `stale_min`: only items whose `updated` time is at least this many minutes old; items whose `updated` can't be
  read or are in the future are left out and counted in `stale_unknown`. An exact-now timestamp is fresh
  (included when `stale_min` is zero). Without this filter, future-dated rows remain visible.
- `limit`: 1-100, default 20
- `include_done`: default `false`, so the Done section is skipped unless this is true or `section` is `Done`
- `format`: `full` (default) returns the item objects described below. `compact` returns `items` as a columnar
  table. To recreate a full item, restore omitted fields to `null` and an omitted `truncated` to `false`.

Result: `available`, `reason` (`current`, or when unavailable `queue_not_configured`, `queue_missing`,
`queue_unreadable` or `queue_too_large`; an unavailable result has no counts or items, never zeros), `counts` (items
per section over the whole file, at most 50 sections; `counts_truncated` when more sections are omitted or any
section label is cut to 300 characters; clipped labels can share a key and aggregate their counts),
`malformed` (bold bullets in a section with no closing `**` or no known field), `matched` (items passing the filters),
`limit`, `limited` (true
when `matched` is over the limit), `stale_unknown` (null without `stale_min`), `source_mtime` and `source_age_s`
(null when the mtime is in the future), and `items` in file order. Each item has `section`, `area`, `title`,
`owner`, `reviewer`, `state`, `next`, `blocker`, `updated` (missing fields are null), `line` (1-based),
`detail_lines` (indented lines under the item: counted, never returned) and `truncated` (a field was cut to 300
characters). The path is never returned.

Format read by `queue_reader.parse()`: `- **Title** · owner: X · reviewer: Y · state: ... · next: ... · blocker:
... · updated: YYYY-MM-DD HH:MM UTC`, fields split on ` · ` (or ` | `) in any order, LF or CRLF. The file is
untrusted data: nothing in it is followed, control, zero-width and bidi characters are removed from every returned
string, and invalid UTF-8 becomes U+FFFD.

## `usage_history`

A bounded reader of the usage-ledger skill's own files: `readings.csv` (rows `local time,weekly %,session %`, the
session cell may be empty, and `local time,RESET,` for a limit reset) and `window_ends.csv` (rows `end,recorded
at`), with `#` comment lines and no header, as `usage_ledger.py` writes them. It never calls `usage_ledger.load`
and reads no transcript.

Arguments, all optional; any other argument, a wrong type or a bad value is a `-32602` error before any file read:

- `start`, `end`: RFC3339 UTC times (`Z` or `+00:00`), `start` inclusive and `end` exclusive. Defaults: `end` is
  now (whole seconds) and `start` 7 days before `end`. The range is at most 90 days.
- `limit`: 1-200, default 50.
- `format`: `full` (default) returns observation objects. `compact` returns `observations` as a columnar table.
- `cursor`: the `next_cursor` of the previous page. It binds the range, the position and the files' generation (a
  hash of both files' bytes, the time zone and the schema), and carries an integrity check against edits (not a
  secret: a forged cursor can ask for no more than `start` and `end` can). `start` and `end` may be left out with a
  cursor; when given they must equal its own, so a cursor never widens or moves its range. A cursor this server
  didn't issue is `-32602`; if either file changed since it was issued, the result is `restart_scan`.

For either compact table, pair each `rows` entry with the names in `columns`, then merge any fields from
`extras` keyed by the zero-based row index as a string. The surrounding result fields and history cursors have
the same format for both choices.

Time zone: the saved times are naive local times in the ledger's zone, so the server reads `"timezone"` from
`<skill>/config.json` the way `usage_ledger.py` does: a missing file, a missing or null key, or a file that isn't
a JSON object gives the ledger default `America/Los_Angeles` (`timezone_source` `ledger_default`; a broken or
non-object `config.json` also adds warning `config_ignored`). The zone comes from the tz database, or, for the default zone only, the
ledger's own US Pacific rule when this Python has no tz database (as under `python -I` on Windows). The
machine's own zone is never used. A name the tz database doesn't hold (or a value that isn't a name) gives
`timezone_invalid`, any other zone on a Python with no tz database gives `timezone_data_missing`, and a config file that can't be read (locked, a link, over 4 MB) gives
`timezone_unknown`. A time that a DST change makes ambiguous (the repeated hour) or nonexistent (the skipped
hour) is never guessed: it is left out of `observations` and listed in `uncertain` with `earliest_at` and
`latest_at`, and `coverage.complete` is false. A time saved with an offset is read as that exact instant.

Result: `available`, `reason` (`recorded`, `none_in_range` or `no_recorded_rows`), `observations`, `count`,
`limit`, `partial` (more pages follow), `next_cursor` (null on the last page), `coverage` (`start`, `end`,
`matched` in the range, `position`, `first_at`/`last_at` of the matches, `history_first_at`/`history_last_at` of
all rows, `uncertain`, `complete`), `uncertain` (at most 20, `uncertain_truncated` when more), `warnings` (codes:
`out_of_order_rows`, `duplicate_times` with a per-file `count`, `uncertain_times_outside_range`,
`uncertain_recorded_at`, `config_ignored`), `timezone`, `timezone_source` (`config` or `ledger_default`),
`sources` (each file's state), `source_mtime` and `source_age_s` of `readings.csv` (null when in the future) and
`scope` (fixed labels: `readings` `advisory_saved_local`, `account_identity` `unverified`, `samples`
`recorded_only`). Each observation has `kind` and `at` (RFC3339 UTC), sorted by time with file order breaking
ties:

- `recorded_reading`: `weekly_percent` and `session_percent` (0-100; null when the row has none)
- `reset`: a RESET row, a boundary with no percent. A drop between two readings is never reported as a reset.
- `window_end`: a recorded 5-hour window end, with `recorded_at` (null when the row has none)

Errors (`available: false`, `isError: true`, a fixed `remedy`, and `source` naming `readings`, `window_ends`,
`config` or `skill_folder`): `history_missing` (no `readings.csv`; a missing `window_ends.csv` is fine),
`history_unreadable`, `history_unsafe_path`, `history_too_large` (over 4 MB; the file is never loaded in full),
`history_changed_during_read` (still changing after one retry), `malformed_history` (with `line` and `detail`:
`bad_time` (also a time with an offset whose UTC instant is outside year 1 to 9999), `bad_number`, `out_of_range`,
`wrong_field_count`, `not_utf8` or `unterminated_last_line`; one bad row anywhere fails the call rather than being
skipped; `remedy` is one string that names the usual fix, and for `out_of_range` and `unterminated_last_line` a
specific one), the time zone reasons above and `restart_scan`. File paths,
row text and exception text are never returned.

Every call, each cursor page too, reads and parses both whole files again (nothing is cached), bounded by the 4 MiB
read limit; there is no row cap.

## Manual registration

Registration is opt-in and changes client configuration. Replace every example path with your own absolute
path and choose an installed Python interpreter. No watcher is required. With no saved meter/status files,
`usage_status` returns unknown/null, never zero; registering does not start a producer or refresh readings.
Manual readings may populate history without supplying a current provider meter.

For an optional queue, save a UTF-8 JSON file such as `C:/FW/sources.json` containing
`{"queue_file": "C:/work/queue.md"}`. Restart the server after changing this startup configuration.
The server command for a client registration can then be:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L400)

Omit `--sources-config` if no queue is needed. It cannot be combined with `--queue-file` and configures no
hooks or other sources. On macOS/Linux use an absolute POSIX path and `python3` instead.

Fleet Watch never registers itself. For Claude Code:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L409)

and, for Codex, add to `~/.codex/config.toml`:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L415)

The examples above opt in to the queue from `sources.json`. Alternatively replace `--sources-config` and its
value with `--queue-file` and an absolute queue path, never both. Omit both for usage-only access.

## Security notes

- Same OS user only: the client starts the server as a child process over stdio, so it can read what that user
  can read, and nothing more.
- Read-only: the two saved files above, the three history files for `usage_history`, and the queue file when
  `--queue-file` is given, are the only files it opens at run time (plus the tz database, when this Python has one).
- No listener: no port, socket or pipe server, so nothing else on the machine or network can reach it.

## Report-only stall classifier (library, not a tool)

[stall_report.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/mcp-read-only.md#L434) is a pure function, `classify(evidence, now)`, for plan v9 stage C
detection. It reads nothing itself: no file, clock, process, socket or thread, and it imports only `math`. It never
nudges, wakes, sends, spawns or writes. The server above does not call it.

`evidence` maps each source to a record (every field required, plus `observed_at`), `"unavailable"` or nothing:

| Source | Fields | Live collector |
|---|---|---|
| `session` | `provider` (`claude_code_local`, `codex_local`, `cloud_dot`), `identity` (`verified`, `unverified`), `host` (`open`, `not_loaded`, `closed`, `disconnected`) | none yet |
| `runtime` | `turn`, `tool`, `child_work`, `pending_request` (`present`, `none`, `uncertain`), `last_turn_outcome` (`yielded`, `interrupted`, `errored`, `unknown`), `last_activity_at` | none yet |
| `control` | `pause` (`none`, `paused`, `stopped`) | none yet |
| `wait` | `kind` (`none`, `approval`, `dependency`) | none yet |
| `completion` | `state` (`completed`, `not_completed`) | none yet |
| `usage` | `pacing` (`normal`, `slow`, `hold`, `unknown`) | the saved usage view, not wired here |

The report has fixed fields only: `state` (`working`, `idle`, `waiting_on_owner`, `completed`,
`stalled_candidate`, `unknown`), `reason` (a fixed list in `REASONS`), per-source `status` (`fresh`, `stale`,
`future_dated`, `missing`, `unavailable`, `malformed`) and `age_s`, `quiet_s`, and the constants
`report_only: true`, `task_authority: "unverified"`, `admission: "held"`, plus `holds` (`report_only`,
`task_authority_unverified`, `cost_unknown` always; `usage_unknown`, `usage_slow` or `usage_hold`). No input
string is ever copied out.

Rules:

- The session must be fresh, a supported local target (`cloud_dot` is `unsupported_target`), identity-verified and
  `open`. `not_loaded` is not proof of open; `closed` and `disconnected` are `session_closed`.
- Fresh positive evidence decides, in this order: stopped, paused, approval wait, dependency wait (all
  `waiting_on_owner`), then an active turn, running tool, child work or pending request (`working`, however long
  it has been silent), then an uncertain delivery (`unknown`), then `completed`. Completed together with busy,
  paused or waiting is `ambiguous_evidence`. Stale evidence decides nothing.
- `idle` and `stalled_candidate` need `runtime`, `control`, `wait` and `completion` all fresh and clear.
  `stalled_candidate` also needs a last turn that ended `interrupted` or `errored` at least `min_quiet_s` (600)
  ago. A `yielded` turn is `idle`. Silence, heartbeat age or an `unknown` outcome alone is never a stall.
- Usage never changes the state; it only adds holds. Cost has no source, so admission is always held.
