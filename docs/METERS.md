# Usage meters

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md)

The ledger is calibrated on meter readings. Until now a person typed them in. Two scripts let the ledger read
them itself, for the two agents that share a machine:

| Agent | Meter | Official surface | Script |
|---|---|---|---|
| Claude Code (claude.ai Pro/Max) | 5-hour and 7-day utilization (what `/usage` shows) | the JSON that Claude Code sends to the configured **status line** command | [usage_statusline.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L8) writes it, `usage_meters.py` reads it |
| OpenAI Codex CLI | primary (5-hour) and secondary (weekly) rate-limit windows (what `/status` shows) | `codex app-server`, the documented stdio JSON-RPC interface | [usage_meters.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L9) |

Both use the Python standard library only (3.9 or later) and run on Windows, macOS and Linux.

## What these scripts never do

- They never open, copy or parse a credentials, auth or token file (`~/.claude/.credentials.json`,
  `~/.codex/auth.json`, a keychain). Claude Code and codex handle their own sign-in.
- They never call a web endpoint, documented or not. The Claude numbers come from Claude Code's stdin and the
  Codex numbers from the `codex` binary's own protocol. The scripts open no sockets.
- They never read transcript contents. The status line looks only at the session transcript's last-modified time.
- They never store or print the account email or account id that codex returns. They keep only percentages,
  reset times, window lengths, the limit id and the plan type.
- `account/read` is sent with `refreshToken: false`, so the scripts never ask codex to refresh tokens.

## 1. Claude Code: the status line

### What Claude Code sends (verified)

Source: <https://code.claude.com/docs/en/statusline>, "Available data" and "Fields that may be absent".
`rate_limits` was added in Claude Code v2.1.80 (CHANGELOG).

| Field | Meaning (quoted from the docs) |
|---|---|
| `rate_limits.five_hour.used_percentage`, `rate_limits.seven_day.used_percentage` | "Percentage of the 5-hour or 7-day rate limit consumed, from 0 to 100" (a float, e.g. `23.5`) |
| `rate_limits.five_hour.resets_at`, `rate_limits.seven_day.resets_at` | "Unix epoch seconds when the 5-hour or 7-day rate limit window resets" |
| `model.display_name`, `context_window.used_percentage`, `transcript_path`, `session_id`, `version` | used for the printed line and for the observation time |

The docs say when the field is absent: "`rate_limits`: appears only for claude.ai Pro and Max subscribers, or
behind a Claude apps gateway that sets a spend limit for you, and only after the first API response in the
session. Each window (`five_hour`, `seven_day`, `spend_limit`) may be independently absent, and Claude Code drops
a window once its `resets_at` time passes."

The script runs once when a session starts, then again on each new assistant message, when `/compact`
finishes, on a permission-mode or vim-mode change, on a `refreshInterval` tick, when a rate-limit `resets_at`
passes, and when a prompt cache expires. Updates are debounced at 300 ms. If a new update arrives while the
script is still running, Claude Code cancels the running copy.

### What `usage_statusline.py` does

1. It reads the JSON from stdin. Empty, invalid or non-object input prints nothing and exits 0. It never raises.
2. When `rate_limits` is present, it writes `<skill>/daemon/claude_meter.json` atomically: it writes a temp file
   and then renames it over the target. A temp file left behind by a cancelled run is removed after 5 minutes.

   ```json
   {"v": 1, "source": "statusline", "written_at": 1792607988.49, "observed_at": 1792607988.439,
    "session_id": "…", "rate_limits": {"five_hour": {"used_percentage": 23.5, "resets_at": 1792615188},
                                       "seven_day": {"used_percentage": 41.2, "resets_at": 1792867188}},
    "cc_version": "2.1.300"}
   ```

   `observed_at` is the transcript's last-modified time, capped at now. The numbers arrive with API responses,
   and the transcript is written as those responses come in. An idle session re-runs on a timer or a cache
   expiry, and its numbers can be hours old. Using the transcript time stops such a session from passing them off
   as new. A save from a different session is skipped when the file already holds a newer `observed_at`, so an
   idle window cannot overwrite a busy one. One exception: an `observed_at` more than `FUTURE_SKEW_S` (300 s)
   ahead of the clock read at the compare, inside the lock (the clock moved back, or a bad stamp), is not a newer
   observation. Readers report it as unknown, and the save overwrites it.
3. It prints one line: `[Opus 5.5] ctx 8% | 5h 24% | 7d 41%`. Each part appears only when present. `spend N%` is
   added behind a spend-limit gateway.

Options: `--skill-dir DIR` (default: the folder above the script), and `--quiet`, which saves without printing.
Use `--quiet` from your own status line script by passing it the same stdin. Five runs take about 0.2 s in total
on Windows.

### The `settings.json` snippet

Put this in `~/.claude/settings.json` (user scope). `refreshInterval` is not needed: the meters change only when a
response arrives, and that already triggers a run.

macOS / Linux:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L81)

Windows. Claude Code runs the command through Git Bash when it is installed, otherwise through PowerShell. Use
forward slashes, because Git Bash eats backslashes. Avoid paths that contain spaces. Use the `py` launcher or a
full interpreter path:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L94)

(or [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L103)).

[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L105) does this for you, with a backup of `settings.json`. If you already have a
`statusLine`, it is not replaced: the installer saves its command in `<skill>/statusline_wrapped.json` and sets
`usage_statusline.py --wrap`, which saves the meters and then runs your command with the same stdin and prints its
output (10 s timeout). [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L108) puts your command back. By hand, either keep yours and pipe its
stdin into `usage_statusline.py --quiet` from inside your script, or replace it on purpose. Run `claude --debug` to
see the script's stderr and exit code.

**Editor extensions.** Observed on 2026-10-22 with the status line installed: the VS Code extension never ran the
status line command, and `claude_meter.json` was never written. Only a terminal `claude` session writes it. Without
it the ledger keeps its own guess at the 5-hour window (it opens at the first transcript message after the last
one closed, so usage outside Claude Code transcripts is missed). Record the time the meter shows with
`usage_ledger.py --window-end [<local ISO>]` to correct it. The daemon's `get_usage` poll (next section) fills
that gap.

For unchanged limits from the same session, the status line refreshes the saved meter when the transcript's
observation time advances by 30 seconds. Set `meter_refresh_s` in the skill's `config.json` to change that
interval in seconds. Changed limits and newer observations from another session are saved immediately.

### Without a status line: the `get_usage` poll (`usage_meter_poll.py`)

The daemon keeps `claude_meter.json` fresh on its own while `meter_poll` is `true` (it is off by default, and any
other value, a missing key included, leaves it off) and `meters` lists
`claude`: when the file's `observed_at` is at least `meter_poll_min` minutes old (default 10), and at most that
often, it runs `usage_meter_poll.poll_once()` on a worker thread. A terminal session's status line keeps the file
fresher than that, so the poll only runs while no status line does (the VS Code extension, or no session at all).

The poll starts `claude -p --input-format stream-json --output-format stream-json --verbose` with
`--no-session-persistence --safe-mode --strict-mcp-config --tools "" --disable-slash-commands --permission-prompts
none` (no transcript, hooks, plugins, MCP servers, CLAUDE.md, skills or tools), in a new private empty folder
(`<temp>/fw-meter-probe-XXXX`, removed afterwards), without a window, and writes exactly two lines to its stdin:
the SDK `initialize` control request and, once that is answered,
`{"subtype": "get_usage", "skip_behaviors": true}`. No prompt or user message is ever sent, so no model call is made
and no usage is spent. Claude Code does its own sign-in; the script never opens a credentials file. A child not done
in 30 s is killed. The child runs in its own process group (`CREATE_NEW_PROCESS_GROUP` on Windows, a new session
elsewhere), and every kill ends its whole tree (`taskkill /T /F`, or `SIGKILL` to the group). A daemon stop or restart
cancels a poll still running: the child is started and registered under the poll's cancel lock, so a stop never
misses it; its tree is killed before the poll learns of the cancel, and the poll sends no stdin EOF while that kill
runs or after it (claude -p would exit at that EOF and leave `taskkill /T` an exited pid whose tree it cannot walk). Nothing is
written after the cancel, and the daemon joins the poll's thread for up to
5 s before `daemon.lock` is released or the restart's exec. A child still alive 5 s after its kill, or a thread still
running at the join's end, is logged as `meter poll: stop not confirmed: ...`, never as stopped.

A stop is confirmed for every process claude started, not for claude alone: `taskkill /T` walks a tree by parent
pid and misses a process whose parent already exited. On Windows the child is created inside its own Job object:
`CreateProcessW` gets a `STARTUPINFOEX` whose attribute list names the job (`PROC_THREAD_ATTRIBUTE_JOB_LIST`) and
the three pipe ends it may inherit (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), so there is no instant at which the child,
or anything it starts, is outside the job. It is created suspended, checked with `IsProcessInJob`, and resumed only
once the poll has registered it. A kill also ends the job (`TerminateJobObject`), and the stop counts as confirmed
only once the job has no active process. The job is made with `KILL_ON_JOB_CLOSE` and only the daemon holds its
handle, so when the daemon itself is force-ended at any instant, even between the child's creation and its first
instruction (schtasks `/End`, or `taskkill /F` without `/T`), Windows ends the whole job with it. This needs Windows
10 or later; where it cannot be done nothing runs, and that poll fails with a fixed code
(`cannot contain claude in a job: [code] ...`): `unsupported` (before Windows 10, a kernel32 without the calls, or a
Python whose `subprocess.Popen` it does not know), `job` (no Job object), `attributes` (no attribute list), `spawn`
(`CreateProcessW` failed), `not-in-job` (a child not in its job, ended before it ran) or `resume` (a child whose first
thread could not be resumed, ended with its job). On POSIX the tree is the child's
process group (a new session): a kill is `SIGKILL` to the group, and the stop is confirmed once the group is empty
(`killpg(pgid, 0)` fails with `ESRCH`); a process that leaves the group with its own `setsid` or `setpgid` is beyond
it. A poll that completes normally also checks its tree once claude exited at stdin EOF, and kills and waits for
anything claude left running before it lets the child go.

An unconfirmed stop keeps ownership. The poll keeps the child's handle and its tree, not just a pid (a poll that
timed out with its child or tree still alive also keeps them, and no new poll starts while they run), and the
daemon keeps that poll, then retries: each retry kills the tree again and waits up to 5 s for the child to be reaped
and the tree to be empty, after 1 s, after 2 s, and then every 60 s for as long as it takes (`stop unresolved: ...
keeping daemon.lock`, logged once). Until a retry confirms the stop, the daemon neither releases `daemon.lock` nor
re-execs for a restart, whether it is stopping on a signal or `stopped.json`, restarting, or leaving after a
`KeyboardInterrupt` or a crash; once it is confirmed (`stop resolved`), the release and the exec go ahead. Exiting
instead would let the OS drop the lock and the next start (the Windows task tries every 10 minutes) run a new daemon
beside a child nobody owns. A second stop request ends the wait. The request that started the stop (a signal,
`stopped.json` or a Ctrl+C) is the first; a restart or a crash is none, so there it takes two, and a first request
during a restart's wait turns the restart into a stop (no exec once the stop is confirmed). At the second request
(another signal, or a Ctrl+C where it raises) the daemon logs that the stop is still unresolved and exits without
releasing the lock or restarting; the OS drops the lock as the process ends, which is what asking twice means.

[Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L180), and an update over a running daemon, do not wait that out: `--stop` waits 30 s for the lock,
then ends the task (`schtasks /End` on Windows) and, on Windows, force-ends a daemon still running from the skill
folder: only while daemon.lock is held (an unknown lock state is reported, never forced), and only through one
process handle that proves the pid status.json names is that daemon (python, its command line runs usage_daemon.py
from this skill folder, created no later than status.json named it, so a reused pid is refused); any doubt is
reported with its reason and nothing is ended. Then 10 s more for the process and the lock. An update asks the
daemon to exit, stops the task and does the same before it copies the files and starts a new daemon. On Windows the meter child's Job object closes with the
daemon, so neither claude nor anything it started outlives it. On POSIX the service manager stops the daemon
(`SIGTERM`, the first stop request) and, after its own timeout, kills it: systemd kills the unit's whole control
group, the meter child included, but launchd kills only the daemon's own process group, so on macOS a meter child
that outlived every kill (one in uninterruptible sleep) can outlive a daemon killed that way.

`get_usage` is an experimental control request, so the answer is checked strictly: `rate_limits.five_hour` and
`rate_limits.seven_day` must each have `utilization`, a number from 0 to 100 (not a boolean), and `resets_at`, an
ISO time with a time zone that is at most an hour past and at most the window's length plus an hour ahead.
When `five_hour` is `null` or contains `"utilization": 0` (or `null`) and an explicit `"resets_at": null`, the poll saves
the validated weekly reading alone. Dispatch policies requiring a five-hour reading continue to hold. A missing
reset or utilization field, positive usage without a reset, or malformed weekly reading still rejects the poll. The saved file is the same
v1 object with `"source": "get_usage"`, `used_percentage` = `utilization`, `resets_at` in Unix seconds,
`observed_at` = when the answer was read (before the child's cleanup) and `session_id` null. It is written with the
status line's atomic writer, and never over a file whose `observed_at` is as new or newer, unless that `observed_at`
is more than 300 s (`FUTURE_SKEW_S`) ahead of the clock at the compare: such a file is invalid, not newer, and both
writers overwrite it with their next real observation. The poll and the status
line each compare and replace under one interprocess lock, an OS lock on `daemon/claude_meter.json.lock` (msvcrt on
Windows, flock elsewhere; the kernel drops it when its holder exits). Each waits a bounded time for it (the status
line 1 s, the poll 2 s) and, failing that, writes nothing; the poll logs it once. The status line also never
replaces a newer observation from the poll. `usage_meters.py` reports the writer in `written_by`.
The CLI and daemon meter lines end in `[get_usage]` for a headless poll and `[statusline]` for a status-line reading.
Older Claude files without a recognized writer keep the historical `[statusline]` label. The saved view and the
MCP server name the writer (`saved Claude statusline` / `local_saved_claude_statusline`, `saved Claude get_usage` /
`local_saved_claude_get_usage`, and `saved Claude meter` / `local_saved_claude_meter` for any other or no source). A failure is logged to `daemon.log`
once per distinct message.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L213)

`meter_poll: false` turns it off; `claude_bin` names the binary (default `$CLAUDE_BIN`, `PATH`, then
`~/.local/bin/claude`).

### Reset times (auto_reset)

With `auto_reset` on (the default), `usage_ledger.py`, `usage_watch.py` and the daemon take reset times from
`claude_meter.json`, even past `meter_max_age_min`, since a window's end does not move once it is reported:

- **Weekly:** `seven_day.resets_at`, moved by whole weeks to the first reset after now, replaces `reset_weekday`
  and `reset_hour`, while the meter observed it in the last 7 days (an older one may predate a change of the
  reset). The PACE line, the report and the GUI's Settings say `(from the meter)`.
- **5-hour:** `five_hour.resets_at` = E places a window at [E - 5 h, E). A message inside it belongs to it; the next
  window opens at the first message at or after E. The PACE line says `(end from the meter)`.
- A reset time counts only when the meter observed it inside the window it ends (with 2 minutes of slack). A limit
  reset (`--reset-at`) after the observation and before E drops that 5-hour end.
- `--window-end` rows (`<skill>/window_ends.csv`, `END,RECORDED_AT` in local time) place windows the same way,
  marked `(end recorded)`. A limit reset inside the window after RECORDED_AT drops the row's end; on a row without
  RECORDED_AT (an older version's), any limit reset inside the window does.
- A failed read, or one without a reset time, keeps the last good value read in the previous 10 minutes, so one bad
  read does not move the week or the window back and forth.
- The watcher tells a moved start apart: within the 2 minutes of slack it is the same window; a full span later, or
  with a limit reset in between, or moved by the meter itself, a new one (`USAGE new session (5h) window`);
  otherwise the same window placed by a better source, which keeps its alerts (lowered to where usage is now)
  instead of starting them over.

## 2. Codex CLI: `codex app-server`

### Protocol (verified)

Sources: the OpenAI docs at <https://learn.chatgpt.com/docs/app-server> (`.md` variant), which
`developers.openai.com/codex/app-server` redirects to, sections "Initialization" and "6) Rate limits (ChatGPT)".
Also the JSON Schema that the installed binary generates with
`codex app-server generate-json-schema --out DIR` (codex-cli 0.162.0-alpha.17.2: `GetAccountRateLimitsResponse`,
`GetAccountResponse`, `InitializeParams`). The method was added by openai/codex PR #5302.

- Transport: `codex app-server` (default `--listen stdio://`), "newline-delimited JSON (JSONL)", JSON-RPC 2.0
  "with the `"jsonrpc":"2.0"` header omitted on the wire". `codex app-server --help` marks the subcommand
  `[experimental]`.
- Handshake: send `{"method":"initialize","id":0,"params":{"clientInfo":{"name":…,"version":…}}}`, then the
  notification `{"method":"initialized","params":{}}`. Requests sent before this fail with `Not initialized`.
- `{"method":"account/read","id":1,"params":{"refreshToken":false}}` returns `account: null` when signed out,
  `{"type":"apiKey"}` for API-key auth, or `{"type":"chatgpt","email":…,"planType":…}` for ChatGPT sign-in.
- `{"method":"account/rateLimits/read","id":2}` returns `rateLimits` (the single-bucket view) and
  `rateLimitsByLimitId` (keyed by limit id, e.g. `codex`). Each has `primary` and `secondary`, each of which is
  `{usedPercent (integer), windowDurationMins, resetsAt}` or `null`, plus `limitId`, `planType` and
  `rateLimitReachedType`. The docs say "`resetsAt` is a Unix timestamp (seconds) for the next reset".

### What `codex_meter()` does

1. It finds the binary in this order: `--codex PATH`, `$CODEX_BIN`, `codex` on PATH, then the newest `codex`
   bundled with OpenAI's VS Code extension (`~/.vscode*/extensions/openai.chatgpt-*/bin/<os>-<arch>/codex[.exe]`,
   also under Cursor and Windsurf). Binaries for other platforms are skipped: the Windows extension also ships a
   Linux binary for WSL.
2. It runs `<codex> app-server` with pipes. It waits for each answer before sending the next request. The whole
   exchange has a 15 s deadline (`--timeout`). Then it closes stdin, which shuts the server down. If the server
   is still running after 3 s, or the deadline passes, it kills the process tree (`taskkill /T /F` on Windows, the
   process group on POSIX). On Windows the process gets no console window, so a `pythonw` daemon does not flash
   one.
3. It reads the `codex` bucket from `rateLimitsByLimitId`, and falls back to `rateLimits`. `primary` and
   `secondary` keep their names. The same window is also exposed as `five_hour` (300 minutes) or `weekly`
   (10080 minutes), based on `windowDurationMins`.
4. Errors come back as `{"ok": false, "error": "…"}`: codex not found, not logged in (`codex login`), API-key
   auth (no windows), a JSON-RPC error, an early exit (with the first stderr lines), or a timeout.

Measured on this machine: about 1 s per call. No `codex.exe` process was left running after the normal, timeout
and early-exit tests.

## 3. `usage_meters.py`: interface

```
python -I usage_meters.py                        both meters, one line each
python -I usage_meters.py --agent codex --json   one meter, as JSON
python -I usage_meters.py --record               append Claude's fresh meters to readings.csv
options: --skill-dir DIR  --max-age MIN (30)  --timeout S (15)  --codex PATH  --readings PATH
exit 0 when every requested meter is ok (with --record: written, or already there); else 1
```

`fetch(agents=('claude','codex'), skill_dir=None, max_age_min=30, timeout=15, codex_bin=None)` never raises:

```json
{"claude": {"ok": true, "source": "statusline", "as_of": "2026-10-21T11:39:48-07:00", "age_min": 0.3,
            "five_hour": {"pct": 23.5, "resets_at": "2026-10-21T13:39:48-07:00", "resets_at_epoch": 1792615188},
            "seven_day": {"pct": 41.2, "resets_at": "2026-10-24T11:39:48-07:00", "resets_at_epoch": 1792867188},
            "cc_version": "2.1.300"},
 "codex":  {"ok": true, "source": "app-server", "as_of": "…", "limit_id": "codex", "plan_type": "team",
            "primary":   {"pct": 99.0, "resets_at": "…", "resets_at_epoch": 1792612557, "window_min": 300},
            "secondary": {"pct": 33.0, "resets_at": "…", "resets_at_epoch": 1793083088, "window_min": 10080},
            "five_hour": {…same as primary…}, "weekly": {…same as secondary…}}}
```

Times are ISO strings in the ledger's time zone: `config.json` `timezone`, default America/Los_Angeles, with the
ledger's own fallback when Python has no tz database. They are the same zone that `readings.csv` uses.

### Which keys to trust

- Trust a meter's percentages only when that meter has `ok: true`. When `ok` is false, `error` says why. For
  Claude it is `"stale"` when `observed_at` is older than `--max-age`. A stale result still carries the last
  values and `age_min`, so you can show "last seen", but do not alert or calibrate on it. It is
  `"timestamp in the future in claude_meter.json"` when `observed_at` is more than 300 s (`FUTURE_SKEW_S`) ahead
  of now (the clock moved back, or a bad stamp). That result has no `age_min`: its age is unknown, never 0, and
  it never ages into `stale`. Both writers overwrite such a file with their next observation.
- A window with `reset_passed: true` reset after its value was read. Its `pct` is no longer current. Treat that
  window as unknown until the next refresh.
- For Codex, pick each window by its `window_min`, never by position: the five-hour window is the one of
  `primary`/`secondary` with `window_min` 300, the weekly one has 10080. If neither or both match, that window is
  unknown. A window of any other length is shown in neither column. The `five_hour` and `weekly` aliases carry
  the same values for recognised lengths. This is the saved view's rule (archive/legacy-python/SAVED_USAGE_VIEW.md), and the desktop
  window follows it.
- A Codex window whose `usedPercent` is unusable is left out of `primary`/`secondary` (never written as 0), but
  its duration stays in **`advertised_min`** (a list, one entry per advertised window, `null` when the duration
  is unparseable). A window that is advertised but has no figure is unknown, not absent: only a meter whose
  `advertised_min` and windows show no 5-hour window at all is a weekly-only plan.
- For fresh Codex readings with `five_hour_applicable: false` and no conflicting 5-hour data,
  the CLI shows `n/a` and the saved usage view reports `not_applicable`. The weekly percentage
  and reset remain available. A pool that explicitly requires the 5-hour meter still holds.
  The `pace` command requires all fixed windows for the reported plan, even when the producer
  marks the scope complete. Missing, duplicate or unsupported windows leave pace unknown.
- Claude freshness depends on activity. With no Claude response for 30 minutes, the Claude meter goes stale even
  though usage has not changed on this machine. That is the intended, conservative behavior.

### `--record` (feeding the ledger)

`record()` appends `YYYY-MM-DDTHH:MM,<weekly%>,<session%>` to `<skill>/readings.csv`, or to `--readings PATH`.
That is the exact row format `usage_ledger.py --reading` writes and reads. The timestamp is the observation's
minute in the ledger's time zone. A new file gets the ledger's `#` header, an existing header is kept, and a
missing final newline is repaired. It writes a row only when the Claude meter is `ok`, both windows are present,
and neither window has `reset_passed`. A meter passed in (`record(claude=...)`, as the daemon does) is checked
again when written, since its flags may be old: one whose `as_of` is older than `max_age_min` is `not recorded:
Claude meter stale`, one whose `as_of` is more than 300 s in the future is `not recorded: Claude meter timestamp in
the future`, and one with a window whose reset time is at or before now is the `a window reset` refusal.
It skips the row:

- when the latest row is at or after this observation, for example the same observation again or a reading
  someone typed later. The ledger treats the last row as the latest, so an older row must never land after it;
- when the latest row is under 5 minutes old and has the same values.

The check and the append run under the readings lock, the same one every `usage_ledger.py` write of readings.csv
takes (`--reading`, `--reset-at`, `--remove-reading`): `usage_lock.readings_lock`, an OS lock on
`readings.csv.oslock` and then the older `readings.csv.lock` file. The command line (`--record`) waits for it up
to 5 s; the daemon passes `lock_wait=0.2` and waits 0.2 s. While another writer holds it, `record()` returns
`(False, 'not recorded: ... is held by another writer (waited 5 s)')` (`waited 0.2 s` from the daemon) and
writes nothing.
When the OS refuses the lock itself (a `readings.csv.oslock` another user owns, say after a write run with `sudo`,
or a disk that cannot lock files), every writer stops at once with `not recorded: the lock file ... could not be
locked (...)` and how to fix it, and writes nothing; it does not clear by waiting, so delete that file or fix its
owner.
When `usage_ledger.py` can't be imported (a bad `config.json` makes it exit), the lock comes from `usage_lock.py`
directly; when that is missing too, the result is `(False, 'not recorded: lock helper missing')` and nothing is
written. A write without the lock never happens.

### How the daemon calls it

`usage_daemon.py` calls `fetch((agent,), skill_dir=skill, max_age_min=meter_max_age_min)` for each source in
`config.json` `meters` (default `["claude", "codex"]`; `[]` turns the meters off), each on its own worker thread
with at most one call in flight per source:

- The Claude part is a single small file read, so it runs every poll.
- The Codex part starts a process (about 1 s, 15 s at worst), so it runs at most once per `interval_s` (at least
  60 s). A poll waits about a second for it; a slower answer lands in a later poll, so codex never delays the
  ledger loop.
- Each result goes into `status.json` `meters.<agent>` as is, plus `checked_at` (when the call finished), `stale`
  (`true` when the result is not `ok`, is more than three intervals old, or has a `checked_at` more than 300 s
  after now, because the clock moved back) and, after a failure, `last_ok` (the
  previous good result). A failing or hung source is only marked stale; the daemon keeps running. Consumers
  should read `ok`, `stale`, `as_of` and `checked_at`, each window's `pct`, `resets_at`, `resets_at_epoch` and
  `reset_passed`, plus the file's `updated_at` and `interval_s`, and ignore any other keys.
- The Rust daemon keeps a good Codex or Gemini reading through one timed-out or failed poll, within the same age
  limit, and names the failure in `last_error`. A second failure in a row, or a refusal such as an unverified
  account, shows the error at once. A failed `agy` run adds `diagnostics`: `stage` (`help` or `usage`),
  `elapsed_ms`, `binary_mtime_epoch` and a redacted `stderr_tail`.
- `stale` is written by a running daemon, so `stale: false` alone does not make a meter current: a daemon that
  stopped leaves its last `stale: false` behind. Treat a meter as current only under the saved view's rule
  ([SAVED_USAGE_VIEW.md](archive/legacy-python/SAVED_USAGE_VIEW.md)): `ok: true`, `stale` exactly `false` (missing is not current), a
  recent `as_of`, and `checked_at` and `updated_at` within the status container's age limit, in that order.
- Judge each window on its own as well, as the saved view does: a window is unknown when its `pct` is not a number
  within 0-100 (a bool or a string is not a number), or when its reset (`resets_at_epoch`, else `resets_at`) is
  malformed or has passed (`reset_passed`, or the reset at or before now). A window with no reset keeps its value.
  One unknown window never hides the other. For Claude the saved view judges `claude_meter.json` itself, not the
  `status.json` copy (which rounds `pct`, keeps the reset in whole seconds and drops a malformed one): there a
  window also needs a numeric `used_percentage` and a usable `resets_at`, and the file needs a zoned or numeric
  `observed_at` no later than `written_at`, or neither window is current.
- The window's meter table follows both rules, reading `claude_meter.json` for its Claude row (the demo, which has
  no such file, judges the `status.json` copy). An unknown window shows no number (`—`), and the reset column shows
  the five-hour reset only while that window has a number. A row is live when the meter is current and at least
  one window has a number, so every number in a live row is current; a current meter whose windows are both
  unknown is muted with `no current window`. Any other row stays listed, muted, with its windows' last figures.
- A change of state, whole percent or reset time writes one `USAGE METER ...` line (kind `meter`) to
  `events.jsonl`. The hook does not show those; it shows the callouts.
- A fresh (`ok`, not stale) window at 99% raises one `USAGE LOW <who> <session|weekly> <pct>%` callout
  per band and reset (kind `callout`), through the desktop notification, ntfy and the hook. `callout_who` names
  the agent; with `callout_channel` set, `usage_callout.py` also posts it to that agent-collab channel. The collab
  service's `low` rule sends no second push for a meter the daemon reads (see `docs/COLLAB.md`).
- The writer daemon calls `record()` for the Claude meter (config `meter_record`, default `true`; it needs
  `claude` in `meters`), so a 0% reading right after a weekly reset lands in readings.csv too. It offers a new
  observation only when its weekly or session % differs from the row the daemon last recorded, or when 30 minutes
  or more have passed since that row with the same values. So readings.csv grows by about one row per changed
  value (at most about one a minute in heavy use, since `record()` keeps one row per minute), plus one per 30
  minutes unchanged, not one per poll; nothing prunes the file yet.
  It waits at most 0.2 s for the readings lock (`record(..., lock_wait=0.2)`; the command line keeps the 5 s
  wait), and a busy lock is tried again on the next poll. The meter it offers is the poll's last result, which
  stays while a later read is slow or hung, so each try checks it again first: older than `meter_max_age_min`,
  stamped more than 300 s in the future, or with a window whose reset time has come, it is skipped quietly (and
  `record()`, passed that max age, refuses it
  too). `false` turns it off, and `--once` never records. A
  failed record never stops the loop; it is logged to daemon.log, and so is a skip because readings.csv holds a
  row dated after the meter's observation (a row in the same minute is an ordinary skip, not logged). The same
  message is not repeated back-to-back, and the first recorded row after a logged one logs "meter record: recovered" (a skip clears it quietly).
- A new calibrating row from the same week changes the budget quietly: only a switch between this week's reading
  and last week's makes the "USAGE recalibrated on the reading" alert.
- When this week's calibrating reading (after the limit-reset rule) is under 3%, or there is none, the ledger and
  the watch calibrate on the latest reading of 3% or more from the week right before (an older one does not
  count), counted against that week, and say so ("calibrated on last week's reading", "budget from last week's reading"). With none at all they still stop with "no reading since the reset".
  When last week's transcripts fail to load, they calibrate on this week's reading as before (an error loading
  this week's still stops them).

## 4. `usage_answer.py`: usage answers and `headroom.json`

[usage_answer.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/METERS.md#L426) turns the daemon's files into one answer per agent: the 5-hour and weekly
use, what is left, the resets, the even pace, the level, the source and its age. The command line, the usage
queries in an agent-collab channel and `headroom.json` all use it. It only reads: it never fetches a meter, never
runs codex, never posts to a channel, and writes a file only through `write_headroom()`.

```
python -I -X utf8 usage_answer.py headroom                     C: 5-hour and weekly use, what's left, resets, source
python -I -X utf8 usage_answer.py --agent S headroom --json    one agent, as JSON (schema v1)
python -I -X utf8 usage_answer.py pace                         every agent's weekly band and even-pace ceiling
python -I -X utf8 usage_answer.py status                       every agent, as the usage note
python -I -X utf8 usage_answer.py fits 30M                     does a 30 M job fit C's ledger budget? (or: fits 5%)
python -I -X utf8 usage_answer.py recommend                    the agent with the most room for the next task
python -I -X utf8 usage_answer.py help                         the query grammar
python -I -X utf8 usage_ledger.py ask --agent S headroom --json    the same command
options: --agent C|S|all|<prefix or name>  --json  --skill-dir DIR
exit 0 answered; 3 partly answered (ok is false, error says why); 2 bad usage; 1 error
```

- **`usage_ledger.py ask`** hands the rest of its command line to `usage_answer.py`. When `ask` is not the first
  word, `usage_ledger.py` behaves exactly as before.
- **`--agent` names the subject**, not the caller. It defaults to `all` for `pace`, `status` and `recommend`, and
  to `C` (the first claude agent) otherwise. A subject after the verb (`headroom S`, `fits 5% for S`) works as
  well; give it only once. `recommend` always compares every agent, so any `--agent` but `all` is refused (exit 2).
- An unavailable or stale answer can retain historical numbers, marked `not current` in text and with
  `figures_current: false` in JSON; a current answer has `figures_current: true`. An unavailable or stale answer has
  unknown level and job fit, and supplies no current pace advice.
  A fresh weekly-only response can describe weekly pace, but an absent 5-hour reading is unknown and cannot
  establish overall headroom. `ok` still reports whether the source answered; it does not mean every window is known.
- **`report`** is refused here (exit 2). It is a channel query, and this command stores nothing.

From Python: `load_sources(skill)` reads the files, `answer(subject, verb, sources, args)` returns the answer,
`parse_query(text, asker)` reads a channel query, `format_answer(answer, owner, key)` gives its text,
`recommend(answers)` picks an agent, and `build_headroom(sources)` with `write_headroom(path, doc)` makes
`headroom.json`. None of them raises except `write_headroom`, which raises `OSError` when it cannot write.

### Sources and what to trust

- `<skill>/daemon/status.json`: the ledger estimate (`weekly_pct`, `weekly_left_m`, `weekly_elapsed_pct`, `reset`,
  `session_pct`, `session_window`, `session_left_m`, `session_budget_m`, `error`, and `work_days` when the
  ledger's even pace counts only some weekdays) and the live meters `meters.claude` and `meters.codex`.
- `<skill>/config.json` `work_days`: the weekdays a weekly even pace counts when the answer works it out itself
  (see Weekly pace below), read as `usage_ledger.py` reads it.
- `<skill>/daemon/claude_meter.json`: Claude's statusline meter, read as `usage_meters.py` reads it, and used while
  it is at most 30 minutes old. Without a usable one, the daemon's copy in `meters.claude` is used under the same
  rule. A meter stamped more than 300 s in the future is never used and shows no age: `statusline` has `age_s`
  null and the error `timestamp in the future in claude_meter.json` (from the file). From the daemon's copy the
  error is that copy's own error when it has one other than `stale` (usually the same long form), else
  `timestamp in the future`.
- **The daemon is down** when `status.json` is missing or its `updated_at` is more than 10 minutes old. A daemon
  that polls less often gets three poll intervals (`3 × interval_s`), as `usage_hook.py` counts it. An
  `updated_at` more than that far in the future (a clock change) also counts as down. Every answer is then
  `ok: false`, and any figures in it are the last ones, shown as not current.
- **A codex meter counts** only when `ok` is true and `stale` is false. A stale one is still shown, with its age.
  When a meter does not count and has `last_ok` figures, those are shown, as not current, and their stamps are
  the ones judged below. One whose `as_of` or `checked_at` is more than 300 s in the future does not count and
  shows no age (`age_s` null). Its error gets the clause `codex meter timestamp in the future: its age is
  unknown` in place of the stale clause; when the daemon is down, the down clause comes first. After a failed
  read the next clause is `codex meter unavailable: <error>`, which ends in `; showing the last good reading`
  (with no age) only when `last_ok` figures are shown. The collab service's own codex reading follows the same
  rule: one checked that far ahead is stale, never laid over the daemon's reading, and read again at once. A
  daemon reading stamped that far ahead never outranks the service's own in-time reading.
- **A window whose reset has passed** since it was read has `pct: null` and `reset_passed: true`. It is unknown
  until the next read.
- **Codex numbers come only from `status.json`.** The script never starts `codex app-server`.
- **Nothing raises.** A missing, stale, unreadable or malformed source, a bad field or an internal error becomes
  `ok: false` with a plain `error`. An internal error also has `"internal": true`.

### Agents

The agents come from `config.json`, in this order:

```json
"collab": {"agents": {"C":  {"name": "Claude", "meter": "claude"},
                      "S":  {"name": "Codex",  "meter": "codex"},
                      "AS": {"name": "Astra",  "meter": "self-report"}}}
```

- A key is a Roster prefix of 1-4 alphanumeric characters starting with a letter, and `meter` is `claude`, `codex`, `self-report` or `none`. Other
  entries are ignored.
- Without that block the agents are `C` (the claude meter) and `S` (the codex meter), named by `callout_who`.
- Only the first `claude` agent reads the Claude meter. A second Claude account needs its own skill folder.
- A codex agent reads `meters.<its name in lower case>` when `status.json` has one, else `meters.codex` if it is
  the first codex agent. A name that is a meter kind is never read this way: an agent named Claude on the codex
  meter reads `meters.codex`.
- A `self-report` agent has figures only from its own `report 5h N wk N` query, which the channel service passes
  in. They go stale after 60 minutes.
- A `recommend` tie goes to the agent of `gui.default_assistant` (`claude` or `codex`, default `claude`).

### Answer (schema v1)

One agent, as `--json` prints it:

```json
{"v": 1, "at": "2026-10-21T17:12:00-07:00", "subject": "C", "name": "Claude",
 "five_hour": {"pct": 89.9, "left_pct": 10.1, "resets_at": "2026-10-21T18:04:00-07:00"},
 "weekly": {"pct": 15.1, "left_pct": 84.9, "resets_at": "2026-10-23T14:00:00-07:00", "even_pace_pct": 8.4,
            "band": "over", "gap_pts": -6.7},
    "level": "OK", "advice": "Level OK: session at 89.9%; ...", "source": "statusline meter", "age_s": 119,
 "ok": true, "error": null,
 "ledger": {"weekly_pct": 15.1, "weekly_left_m": 234.1, "session_pct": 89.9, "session_left_m": 4.7,
            "budget_m": 46.5},
 "statusline": {"ok": true, "age_s": 119, "error": null, "five_hour_pct": 89.9, "weekly_pct": 15.1},
 "verb": "headroom"}
```

- **`five_hour`, `weekly`**: `pct` used and `left_pct` in %, and `resets_at` (ISO in the ledger's time zone, or
  `null`). A window is `null` when it is unknown. `five_hour` may carry `"open": false` (no window is open, so the
  next one starts whole) or `"reset_passed": true` (it reset after the last reading, so `pct` is `null`).
- **Weekly pace**: `even_pace_pct` is the share of the week gone, `gap_pts` is even pace minus used, and `band` is
  `over` (gap below 0), `under` (gap above 10) or `on`. `"estimate": true` means the even pace was worked out from
  `resets_at` and the window length, as it always is for codex.
- **Work days**: with `work_days` in `config.json` (local weekdays, 0 = Monday, e.g. `[0, 1, 2, 3, 4]`),
  `even_pace_pct` of a weekly window (about 7 days long, Claude's or codex's) is the share of the window's work
  time gone: the time on those days from the window's start to now, over the same to `resets_at`, so it holds
  still on the other days. Claude's comes from `status.json` (`weekly_elapsed_pct` and its `work_days`) when the
  daemon wrote it. The window then has `work_days` (the sorted list) and the text says `(work days Mon-Fri)`.
  Every day, the default, leaves both out. A 5-hour window's even pace never counts work days.
- **`level`**: `STOP` at 99% of the week or of the 5-hour window, else `OK`;
  `null` with no figures. A configured weekly reserve may stop earlier. `advice` says what the level means, as information only.
  A Codex meter with no 5-hour window at all (a weekly-only plan such as prolite) adds
  **`five_hour_window`**: `"absent"`; its level then comes from the weekly window alone and `advice` says the plan
  has no 5-hour window. A 5-hour window that exists but has no usable figure is unknown (`level` `null`), never
  `absent`.
- **`source`** is `statusline meter`, `ledger estimate`, both joined by ` + `, `codex app-server` or
  `self-reported`. **`age_s`** is its age in seconds (the older one when both are used).
- **`ledger`** (Claude only) is the ledger estimate, with `error` when the daemon's last poll failed.
  **`statusline`** (Claude only, `null` without a meter) is the statusline meter, with its own `ok`, `age_s` and
  `error`. Claude's 5-hour and weekly figures come from the statusline meter when it is current and otherwise from
  the ledger, and both sources are shown.
- **`ok`** is true only when every source used is current. Otherwise **`error`** says which is not.
- **`verb`** is the question. `fits` adds `{"job", "unit", "n", "five_hour", "weekly", "fits", "five_hour_left",
  "weekly_left"}`: `unit` is `M` or `%`, and each fit is true, false or `null` (unknown). A job in M is counted
  against the ledger budget, so it works for the claude agent only. `report` adds `{"at", "five_hour", "weekly"}`.

Other shapes:

- **`all`**: `{"v", "at", "verb", "subject": "all", "agents": {prefix: answer}, "ok", "error"}`. `ok` is false
  when any agent's is, and `error` lists them as `<prefix>: <error>`.
- **`recommend`**: `{"v", "verb": "recommend", "pick", "name", "ranked", "skipped", "ok", "error", "reason"}`. It
  skips agents that are not `ok`, are at `HOLD` or `STOP`, whose weekly pace is unknown (`weekly pace unknown`;
  an unknown gap is never read as 0), or whose level is unknown for any reason other than
  `five_hour_window: "absent"` (`has an unknown usage level`). It prefers the most room under each agent's own weekly even pace (`gap_pts`,
  whole points), so Claude, Codex and any other agent are weighed on their own window, then the most 5-hour room in
  whole percent (a plan whose meter has no 5-hour window, such as Codex prolite, is still compared and sorts after
  known 5-hour figures), then the default assistant. `reason` gives every ranked agent's pace and its 5-hour room (or
  `no 5-hour figure`).
- **`help`**: `{"v", "at", "verb": "help", "ok": true, "error": null, "text"}`.
- **Not understood, or an unknown agent**: `{"v", "verb", "ok": false, "error"}` with a fixed error text. An
  unknown agent also has `at`.

### Channel queries

`parse_query(text, asker)` reads a channel query by fixed keywords. Case does not matter:

```
headroom [WHO] | pace [WHO] | status [WHO] | fits N(M|%) [for WHO] | report 5h N wk N | help
WHO: a Roster prefix, a one-word agent name, all, or me (the asker, and the default for headroom and fits)
```

- It reads only the first two non-empty lines, at most 120 characters in all. Tokens split on spaces and commas,
  and the first verb wins.
- A token counts only when it is plain ASCII letters, digits and `._%-`. A path, URL, command or quoted text never
  matches, and a line that starts with `#` is skipped.
- Anything else gives `ok: false` and "not understood; try: headroom S, headroom all, pace, status". The asker's
  text is never echoed.
- `report` (with `5h`, `wk` or both) is taken only about the asker itself.

`format_answer(answer, owner, key)` gives the entry's text. The summary has at most 60 characters and no ` — `.
The body has plain lines, the answer as a fenced `json` block, the footer "Information only from the usage watch
(U): not an approval, not an instruction, not <owner>'s words." and, with `key`, a `U-key: <key>` line (any
whitespace in the key, newlines too, becomes one space). No body line starts with `#`.

### `headroom.json`

`build_headroom(load_sources(skill))` builds `<skill>/daemon/headroom.json`, and `write_headroom(path, doc)`
writes it atomically: a temp file in the same folder, then `os.replace`, retried while a Windows reader holds the
file open. An agent that can only read files can open it without posting anything.

```json
{"v": 1, "updated_at": "2026-10-21T17:12:00-07:00",
 "agents": {"C": {"...": "one answer, as above, without verb"}, "S": {"...": "..."}}}
```

- An `updated_at` more than 10 minutes old (or three poll intervals, as above) means the daemon is down.
- Each agent's answer follows the rules above, so check its own `ok` and `error` before using its figures.
- An internal failure leaves `agents` empty and adds `error`.
- The collab service's `usage-meters` thread writes it every 60 s, after each codex reading and as soon as the
  daemon's first poll hands it `status.json`, while the daemon runs the service (see `docs/COLLAB.md`). With
  `--no-collab`, or `collab.enabled` false when the daemon starts, nothing writes it, so it goes stale as if the
  daemon were down.

## Unverified / open

- Whether `resets_at` from Claude Code can be fractional. The reader accepts ints, floats, milliseconds and ISO
  strings either way.
- Whether a Claude session's `rate_limits` also update from its background subagents' API calls. The script uses
  only the main transcript's mtime, so the numbers may look older than they are, but never newer.
- The macOS directory name inside the VS Code extension's `bin/` (assumed `macos-<arch>` or `darwin-<arch>`).
  Pass `--codex` or set `CODEX_BIN` if it is different.
- `codex app-server` is marked experimental. The method names and fields above match the published docs and the
  installed binary's schema as of codex-cli 0.162.0-alpha.17.2.
- Several Claude accounts on one machine (different `CLAUDE_CONFIG_DIR`s) would share one `claude_meter.json`.
  Give each account its own skill folder (`--skill-dir`) in that case.

An agent in `collab.agents` may optionally set `"weekly_reserve_pct": 2` to request an advisory STOP when its weekly usage reaches 98%. This is scoped to that agent, does not enforce a provider limit, and defaults to the existing 99% STOP threshold when omitted. Values must be numbers from 0 to 100. A missing usage window yields an unknown level unless a known window already warrants HOLD or STOP; being ahead of weekly pace alone suggests lighter work, not a pause.

## Native daemon diagnostics

With the loopback HTTP API enabled, authenticated requests to
`GET /v1/telemetry/resources` return up to one hour of daemon process CPU and
resident-memory samples, oldest first. Sampling runs every five seconds on a
background worker. The response can have an empty `samples` array at startup.
Append `?view=latest` for only `schema_version`, the newest retained `sample`
and its `age_ms`. Both sample and age are null until a reading is available.

`GET /v1/token-economics` uses existing charges from the configured token
summary. To estimate costs for buckets with token counts but no charge, set
`token_economics.rates_path` in the skill's `config.json` to a local LiteLLM
rate document. This uses the existing `token_economics.enabled` and
`token_economics.summary_path` settings. Relative paths resolve from the
skill directory. The daemon reads rates from disk. Missing rates leave
affected costs unknown, and the endpoint reports unavailable if it has no
usable token summary.

### Prompt cache divergence and usage anchors

After a prompt completes, `GET /v1/prompt/trace?id=<prompt_id>` can include two
more objects. The daemon keeps SHA-256 digests of the last completed prompt for
up to 64 threads. The digests stay in memory. They are never logged or returned,
and no prompt text is kept.

`cache_divergence` compares the prompt with the previous one in its thread.

| Field | Meaning |
| --- | --- |
| `divergence_reason` | `no_baseline`, `prefix_preserved`, `content_changed`, `truncated` or `route_changed` |
| `first_diverged_kind` | `system`, `tools`, `context`, `history_prefix` or `message_index` (the new message) |
| `first_diverged_index` | Zero-based position of the first changed piece |
| `preserved_prefix_pieces` | Unchanged leading pieces, or `null` without a baseline |
| `total_pieces` | Pieces in this prompt |

The daemon sees only the prompt it assembles. A provider CLI adds its own system
prompt and tool schemas, so `tools` is not reported for these prompts. The
daemon adds text such as the workspace note or retrieved context to each new
question, but history stores the original question. The next turn therefore
normally reports a `history_prefix` change at the previous question.

The comparison covers message pieces, not the final bytes on the wire. For a
provider CLI, the history pieces are the turns that fit its history budget, cut
to the length that is sent. The daemon joins them into one prompt under a
`Conversation history` header. The first follow-up turn adds that header, so
the CLI's text can change from its first byte even where
`preserved_prefix_pieces` is above zero.

Both objects are omitted when they would not describe what was sent. This
covers turns handed to a worker, retries and fallbacks to another provider,
prompts with attachments, and turns where a restore could rewrite protected
history (pinned messages, handoffs or frozen context). A worker turn leaves the
thread's previous comparison point in place. The other cases clear it.

`usage_anchor` compares the token estimate with the provider's prompt count.
`estimate_basis` says how the estimate was made. `local` counts bytes only.
`previous_anchor` starts from the provider count of an earlier prompt that is an
unchanged prefix. `adjusted_anchor` starts from that count and swaps in
estimates for the pieces that changed.
`anchor_drift_tokens` is the provider count minus the estimate, and
`anchor_drift_ratio` divides it by the provider count. When `status` is
`unknown`, provider and drift fields are `null`. `unknown_reason` is
`usage_unavailable` when the provider sent no complete count. It is
`multiple_requests` after tool use, because summed usage does not price a single
prompt.

`GET /v1/token-economics` adds a `usage_anchor` summary of the prompts still in
the trace buffer. It is omitted until one has been checked. Token totals cover
anchored prompts only.
