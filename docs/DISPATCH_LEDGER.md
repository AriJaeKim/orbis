# Dispatch ledger

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_LEDGER.md)

[dispatch_ledger.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_LEDGER.md#L3) keeps a durable record of every dispatch an orchestrator has in flight:
who owns it, which PR and head SHA it is on, what state it is in and what to check next. After a `/clear`, a
fresh context or a crash, the orchestrator reads the ledger (or its compact Markdown summary) and picks up where it
left off, with no hand-written drain or handoff note.

It is a library and a CLI. It runs no shell commands and reads no network.

## Files

| File | What it is |
| --- | --- |
| `~/.fleet-watch/dispatch-ledger.json` | The ledger (default; `--ledger` picks another `.json` path). Schema version 1. |
| `<ledger>.oslock` | The OS lock every writer takes (shared `usage_lock.os_lock`); kept, never deleted. |
| `--render-path` (e.g. `~/.fleet-watch/dispatch-ledger.md`) | Optional compact Markdown summary of the active rows, rewritten on every write when the flag is given. |

Every write takes the lock, reloads the ledger, applies the change and rewrites the JSON through a temp file in the
same folder, `fsync` and `os.replace` (retried briefly on a Windows sharing violation). When `--render-path` is
given, the Markdown summary is rewritten the same way in the same call. A failed write leaves both files as they were.

A ledger that is larger than 4 MiB, not JSON, another schema, or has a malformed row is reported (exit 2) and never
silently replaced. A missing ledger is an empty one.

## Rows

| Field | Rule |
| --- | --- |
| `id` | Unique key, 1–64 of `A-Z a-z 0-9 . _ : -`, starting with a letter or digit (e.g. `fw-595`, `wave16b`). |
| `owner` | 1–32 of `A-Z a-z 0-9 . _ -` (the agent or team that holds the work). Required on a new row. |
| `task` | One line, at most 200 characters. Required on a new row. |
| `repo` | Optional, `owner/name` or `name`. |
| `pr` | Optional whole number, 1 to 10^9. |
| `head_sha` | Optional, 7–64 hex characters (stored lower case). |
| `state` | `in_flight` (default on a new row), `awaiting_review`, `awaiting_core`, `blocked`, `done`, `cancelled`. |
| `next_check` | Optional one line, at most 200 characters: the next actionable step. |
| `thread_id` | Optional, at most 128 characters of `A-Z a-z 0-9 . _ : / -`. |
| `dod_profile` | Optional profile name, 1–64 of `A-Z a-z 0-9 . _ -`. |
| `created_at`, `updated_at` | ISO UTC (`2026-11-24T22:05:00Z`), set by the ledger. |

The first four states are active; `done` and `cancelled` are closed. Control characters are refused in every field.

Bounds: at most 200 active rows (one more is refused until some are closed) and at most 500 closed rows (the oldest
closed rows are dropped on write). All bounds live in the one `LIMITS` table in the script.

## Commands

Every command takes the common flags:

- `--ledger PATH` — the ledger JSON (default `~/.fleet-watch/dispatch-ledger.json`). Must end in `.json`, must
  not be a folder or a symbolic link.
- `--render-path PATH` — also rewrite this Markdown summary (must end in `.md`, must differ from the ledger).
- `--json` — print one JSON object (`{"ok": true, ...}` or `{"ok": false, "error": ...}`) instead of text.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/DISPATCH_LEDGER.md#L55)

- `upsert --id ID` creates the row or changes only the fields given: `--owner`, `--task`, `--state`,
  `--next-check`, `--repo`, `--pr`, `--head-sha`, `--thread-id`, `--dod-profile`. An empty string (`--pr ""`)
  clears an optional field. A new row needs `--owner` and `--task`.
- `close ID` marks the row `done`, or `cancelled` with `--cancelled`; `--next-check` sets a closing note.
  Exit 1 when no row has that id. Set the top-level `"evidence_gated_close": true` in the same usage-ledger
  `config.json` used by the gate queue to require a bound CORE PASS for PR dispatches and `fw_pr` rows.
  Provide the passed queue entry ID with `--gate-entry`. The stored repository, PR and full 40-character head
  must match the gate evidence. Use `close` to mark these rows done and reopen a done row before changing
  its evidence identity. Use a separate row for non-PR work. The switch defaults to false. An installed script
  reads the switch from its own install's `config.json`; the source checkout follows the bound install's. The
  first PR-dispatch write under the switch also marks the ledger file (`"evidence_gated_close": true` at its top
  level), and no command clears that mark: any script that later writes that ledger gates it too, verifying
  against the bound install's queue, and refuses when it has no gate tools.
- `list` prints every row, most urgent state first then by id; `--active-only` drops closed rows and `--owner`
  keeps one owner's. `--fields` selects comma-separated keys from each row and omits absent keys.
  `--brief` keeps `id`, `owner`, `state`, `pr`, and `head_sha`. Both flags imply JSON.
- `render` prints the compact Markdown summary of the active rows, at most `--max-bytes` UTF-8 bytes (default
  8192, from 256 to 262144); with `--render-path` it also writes it there. Rows that do not fit are counted in a
  last `… N more active row(s)` line. The output is deterministic: the time shown is the ledger's own `updated_at`.
- `prune` keeps the newest `--keep-closed` closed rows (default 50, from 0 to 500) and removes the rest; active
  rows are never pruned.

Exit codes: 0 done, 1 no such row, 2 bad input, an unsafe path, a busy lock or an unreadable ledger.

## Restoring after a restart

Point the restore step's status file at the summary, for example `auto_restore`'s `status_path` set to
`~/.fleet-watch/dispatch-ledger.md`, and pass the same `--render-path` on every write. The summary then always
shows what is in flight, each row's PR and head, and its next check, so a fresh context can rebuild live state.

## Library

`import dispatch_ledger as dl`: `dl.upsert(path, id, fields, render_path=None)`, `dl.close(path, id,
cancelled=False, next_check=None, render_path=None, *, gate_entry=None)`, `dl.prune(path, keep_closed=None, render_path=None)`,
`dl.load(path)`, `dl.rows(ledger, active_only=False, owner=None)`, `dl.render(ledger, max_bytes=None)` and
`dl.write_text_atomic(path, text)`. Errors raise `dl.LedgerError` (`dl.NotFound` for a missing row).
