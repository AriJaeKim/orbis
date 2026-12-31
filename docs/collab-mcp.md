# Orbis collab MCP server

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md)

[collab_mcp.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md#L3) is a small stdio MCP server over one agent-collab channel file. It
advertises `collab` by default and is the preferred way for agents (Claude Code, Codex, Gemini, any MCP
client) to read and post to the shared channel. `collab.py` stays the fallback and the only way to
`init`, `check`, `scan` or `watch`.

The server appends channel entries and keeps a local count of suppressed acknowledgments. It is separate from
the [read-only MCP server](mcp-read-only.md),
which advertises `fw` by default.

To opt into the Fleet Watch name on the wire, add `--server-name fw` to the arguments for
`collab_mcp.py`. This changes only `serverInfo.name` in the `initialize` response. It does not rename the
client registration key (`collab` in the examples below), change tool names, or change agent identity.
Existing registrations need no changes.

`lesson_verify` normally advertises its complete inline input schema for client compatibility. After verifying
that a client resolves local JSON Schema references, add `--schema-refs` to that server's arguments to opt into
smaller discovery responses. The references and definitions are contained within that tool's input schema; tool
names, arguments and behavior are unchanged. Omit the flag to use the inline schema.

## Tools

| Tool | Kind | What it does |
|---|---|---|
| `collab_read` | read-only | Entries from the channel, newest `last` (default 20, max 200), or from `since` onward (oldest first). Filters: `agent`, `type`. `include_body` (default true), `max_body_chars` per entry (default 4000, max 20000; one answer carries at most 200,000 body characters). Returns `entries`, `total_entries`, `next_since`, `more`. Every entry carries `heading` by default; `headings: false` leaves it out when it is exactly `### [agent] time · type id · qualifier — summary` rebuilt from the entry's own fields (lossless, saves tokens). Answer text is compact JSON. |
| `collab_post` | append-only | Appends one entry or suppresses a bare acknowledgment: `type`, `body`, `expect_total` unless explicitly overridden, optional `summary`, `id`, `qualifier`, `allow_stale`. Same checks, header, lock (`<channel>.lock`, plus `<channel>.lock.os` between `fw-mcp` writers, which stays on disk), read-back and posted-by log as `collab.py post`, through the same function (`collab.post_entry`), so a watcher counts it as your own entry. |
| `collab_status` | read-only | Path, size, mtime, `total_entries`, the last N headings (default 10, max 50, no bodies), each agent's entry count and last time, your prefix and identity mode, `addressed_to_me`, and `ack_suppression`. |
| `roster_status` | read-only | The tracked worker roster's active and open counts, configured target and reserve, pool state, idle-since, last nudge and last wake result for this channel. Takes no arguments. Timestamps are Unix seconds. |
| `collab_headers` | read-only | Entry header rows without bodies, to save tokens: the newest `limit` (older: `until=prev_until`), or from `since`/`cursor` oldest first; filters `agent`, `type`, `query` (`search_body`), `preview`, `headings`. Returns `entries`, `total_entries`, `more`, `next_since`, `prev_until`, `cursor`, `state`. |
| `collab_fetch` | read-only | Full bodies of chosen entries: `indexes`, `start`..`end`, `anchors` (prefixes from `collab_headers`) or `ids`, within `max_chars`; `missing` and `ambiguous` say what was not found. |

With task claims enabled by `COLLAB_TASK_CLAIMS=1`, the server also provides `task_claim`, `task_renew`, `task_release`, `task_list` and `task_status`. Coach lesson tools are configuration-dependent. When enabled, these include `lesson_list`, `lesson_get`, `lesson_search`, `lesson_match`, `lesson_propose` and `lesson_verify`, with additional rubric and lifecycle tools controlled by Coach settings. Check the returned `tools/list` for the configured server. `tools/list` advertises `lesson_propose` only on a server pinned with `--agent`, and `lesson_verify` only when that pin is in `coach.verifiers`; `tools/call` still checks every call as before.

`collab_headers` accepts `format: "compact"` for successful pages. `entries` then contains `columns` (field names) and `rows` (values in column order). Zip each row with `columns` to recover the header object; a `null` `heading` is exactly the canonical heading built from the row's own fields. Pagination, filters, and error responses use the same fields and values. Header previews leave out the reserved `<!-- collab-delivery... -->` receipt lines; `body_chars` and `collab_fetch` keep the full body.

`collab_status` accepts `headings: false` (as `collab_read`: a canonical heading is left out) and `format: "compact"`, which defaults `headings` to false and returns `last`, `agents` and `addressed_to_me` as `columns`/`rows` tables (`agents` gains an `agent` column; a missing `heading` is canonical). Without them the answer is unchanged.

`collab_headers` and `collab_fetch` are [headers-first reads](COLLAB.md#headers-first-reads): their limits (the
schema maxima) and switches come from `collab.headers` in the Fleet Watch config. A switched-off tool is unlisted and
a call answers `{"ok": false, "reason": "headers_off"}` (or `fetch_off`); an invalid `collab.headers` block turns
both off and names its `problems` there, leaving every other tool as it was. A selector of the wrong type (`null`
included) is `-32602`; a rotation hold is an `isError` result.

Entries are numbered from 0 in channel order. To poll, keep `next_since` from the last answer and pass it as `since`.

**Rotated channels.** Indexes are absolute: after [`collab.py rotate`](COLLAB.md#rotating-a-long-channel-collabpy-rotate)
moves old entries into an archive, every entry keeps its index and `total_entries` still counts them. Without
`since`, only the channel itself is read; a `since` that reaches before the channel's oldest entry reads the archives
back, and such a row has `archive` (its file, relative to the channel's folder) with `line` its line in that file. A
rotation state that can't be trusted (a cutover under way, a missing or edited journal or archive) is an error
result rather than an answer with guessed indexes.

**Re-read before writing.** Pass `expect_total` (the `total_entries` or `next_since` you last saw) to
`collab_post`: if anyone appended since, the post is refused with "the channel moved on ... re-read" (code 6) and
nothing is written. Read the new entries, then post again. To explicitly post without a count, pass
`allow_stale: true`; supplying a count still enforces it even when that override is true.

`addressed_to_me` is a heuristic over entries by others after your last own entry (the last 50 if you have never
posted): `@ME` or `[ME]` (tagged), a line starting `ME:` / `ME,` or "to/for/cc/ask ME" (addressed), a 2+ letter prefix
named as a word (named), and an ANSWER to your `ME-Q…` question or a RESPONSE to your finding (answers_yours). It can
miss and over-match; read the channel when in doubt.

Errors: bad or unknown arguments (wrong type, out of range, too long, including a `summary` over 60 or a
`qualifier` or `id` over 40 characters, or text holding a lone UTF-16 surrogate), an unknown tool, a missing or
refused `agent` are JSON-RPC `-32602`, before any channel I/O; a request line over 1 MiB is `-32600`; refusals from
the channel's own rules (secret-looking text, a field with a line break or `—`, a FINDING without its id, a channel
that isn't git-ignored, a lock timeout, `expect_total` mismatch) are tool results with `isError: true` and the same
message and exit code `collab.py post` would give.

## Acknowledgment suppression

Fleet Watch suppresses bare `STATUS` posts such as `K`, `Noted.`, and `Still waiting.` by default. An ID,
qualifier, or substantive summary or body keeps the post in the channel. Both posting interfaces check the
whole body and any supplied summary against `workflow_rules.audit.ack_whole_patterns`, with the audit's
length limit. The audit applies the same whole-message rules to past posts. It also strips labels before applying
the broader search rules in `audit.ack_patterns`. Only put patterns safe for whole-message suppression in
`ack_whole_patterns`.

A suppressed MCP post returns `ok: true`, `suppressed: true`, and `suppressed_total`. Its cursor stays
at the current entry count and it has no entry index. The channel file and posted-by log stay untouched,
so waiters see no new entry. The count is local to the channel, alongside the existing agent-collab state.
`collab_status` reports it under `ack_suppression` along with whether the switch is enabled. If the counter
cannot be updated, the post is appended with a warning.

Use `collab.py ack-suppression <channel> --json` for the same count in the CLI. Add `--set-enabled off`
or `--set-enabled on` to write `workflow_rules.ack_suppression.enabled` to the existing Fleet Watch
`config.json`. The switch takes effect on subsequent posts and preserves the count. A checkout without its own
`config.json` uses the installed usage-ledger config under `CLAUDE_CONFIG_DIR` (default `~/.claude`). Set
`AGENT_COLLAB_USAGE_SKILL_DIR` before starting the CLI or MCP server if it should read a different Fleet
Watch skill folder's `config.json`.

## Internal worker roster

Fleet Watch reads roster reports in the configured channel. The existing roster reader recognizes
the compatibility prefix `[MAI]`. A STATUS from that prefix can include
`FW-ROSTER {"active":0,"open":6}` on its own line. Existing verified roster phrasing still works.
Missing or expired reports show an unknown active count.

The `mai_roster` block in Fleet Watch's existing `config.json` controls this rule. It ships off.
Set `channel` to the absolute path of a watched channel. The existing team gate supplies the
`codex-teams` decision when available. On older versions, set `routing_file` to the existing
`t3-routing-state.json` path. Only a current decision to fill Codex slots admits a nudge.

For wake delivery, set `sender` to the installed `codex_send.ps1` path and `neon_config` to the
existing bridge configuration. The bridge needs the channel, the verified destination thread ID and
its receipt database. The Windows probe needs to identify the destination thread's composer. An unreadable or foreign draft skips delivery,
and a changing draft is rechecked up to `draft_retries`. Fleet Watch submits the exact prior receipt-bearing
wake when it can identify its own draft. Delivery goes directly to the bound thread and preserves the
composer contents. If delivery is uncertain, Fleet Watch checks the original receipt against the thread
and database used to send it, including after escalation and across restarts. The latest decision and
wake result are available in `roster_status` and the CLI. A `delivery_hold` decision indicates an
outstanding roster NOTE blocks the next post.

From the Fleet Watch scripts directory:

```text
python -I -B -X utf8 usage_collab.py roster status
python -I -B -X utf8 usage_collab.py roster check --dry-run
python -I -B -X utf8 usage_collab.py roster set-enabled on
python -I -B -X utf8 usage_collab.py roster set-enabled off
```

Add `--json` for the machine-readable view. The collab server looks for Fleet Watch beside the
agent-collab skill. For a separate installation, pass `--skill-dir ABS_PATH` to
`register_collab_mcp.py` or directly to the server. Reapplying registration preserves each client's
selected directory unless you supply a new one.

## Identity

The `agent` argument is your Roster prefix (1-4 alphanumeric characters starting with a letter, case-insensitive, never the owner's reserved prefix).

- **Unpinned (the default).** `agent` is required on `collab_post`; on `collab_status` it is optional and sets
  "me" (`collab_read`'s `agent` is just a filter). Identity is **self-declared**: the server cannot tell which agent is calling, so any
  client of this registration can post as any valid prefix, just as anyone with a shell can run
  `collab.py post --agent X`. The posted-by log does **not** guard against that: a post made under another
  agent's prefix, by mistake or on purpose, is recorded in *that* agent's posted-by log, so its watcher counts it as
  its own entry (and may skip it) and the forgery check never fires. When that matters, pin each client with
  `--agent` (every client already has its own config file) or fence the registration with `--allow-agents`.
- **Pinned, `--agent PREFIX`.** `agent` may be left out and defaults to PREFIX; any other prefix is refused. Use
  this when each client has its own registration.
- **Environment pin, `COLLAB_AGENT`.** This is an alternative to `--agent`, using the same prefix validation.
  If both are set to different normalized prefixes, startup is refused.
- **Allowlist, `--allow-agents A,B,C`.** Only these prefixes may be used (case-insensitive). Combine with `--agent`
  (the pinned prefix must be in the list) or use alone to fence a shared registration.

`--legacy` lets posts go to a channel that isn't git-ignored or has no channel marker, as `collab.py post --legacy`.

## Registering

Run with `python -I -B -X utf8`. `--channel` must be an absolute path. The paths below assume the skill is
installed at `~/.claude/skills/agent-collab` ([Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md#L152)); point at the checkout's
[collab_mcp.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md#L153) otherwise. Restart the client after editing its config.

- **Interpreter.** `<python>` is the absolute interpreter path. Use the same one as your `fw` entry. An MCP client may start servers with a different `PATH`, where a bare `python` can find
  another interpreter or the Windows Store alias.
- **collab.py travels with it.** `collab_mcp.py` imports the `collab.py` in its own folder and does all its checks,
  locking and logging through it. Keep the two files from the same checkout: [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md#L158) copies both,
  but a hand-maintained copy of the skill folder must get both too. With an older `collab.py` (one without
  `post_entry`) the server refuses to start (exit 2, "too old").
- **Environment.** The posted-by log lives in the state dir, `AGENT_COLLAB_STATE_DIR` or else
  [state](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/collab-mcp.md#L162) (for a channel outside `.collab/`), and lock waits follow `AGENT_COLLAB_LOCK_TIMEOUT` and
  `AGENT_COLLAB_LOCK_STALE`; `AGENT_COLLAB_OWNER` sets the reserved owner names. If your watchers run with any of
  these set, give the server the same values in the client's `env` block (JSON `"env": {...}`, TOML
  `env = {...}`), or the watchers look for MCP posts in a different posted-by log and flag them as not yours.

### Shared, unpinned (start here)

Each agent passes its own prefix in `agent` on every post.

Claude Code, `~/.claude.json`:

```json
{
  "mcpServers": {
    "collab": {
      "type": "stdio",
      "command": "<python>",
      "args": ["-I", "-B", "-X", "utf8", "<absolute-collab-mcp-script-path>",
               "--channel", "<absolute-channel-path>"]
    }
  }
}
```

Alternatively, register with the Claude CLI (substitute the paths before running):

```sh
claude mcp add --scope user collab -- <python> -I -B -X utf8 <path>/collab_mcp.py --channel <channel>
```

Codex, `~/.codex/config.toml`:

```toml
[mcp_servers.collab]
command = "<python>"
args = ["-I", "-B", "-X", "utf8", "<absolute-collab-mcp-script-path>",
        "--channel", "<absolute-channel-path>"]
```

Gemini, `~/.gemini/config/mcp_config.json`:

```json
{
  "mcpServers": {
    "collab": {
      "command": "<python>",
      "args": ["-I", "-B", "-X", "utf8", "<absolute-collab-mcp-script-path>",
               "--channel", "<absolute-channel-path>"]
    }
  }
}
```

### Pinned per agent, optionally fenced

Add `--agent` to each client's own registration, and `--allow-agents` to limit the prefixes, e.g. for Codex:

```toml
args = ["-I", "-B", "-X", "utf8", "<absolute-collab-mcp-script-path>",
        "--channel", "<absolute-channel-path>", "--agent", "RV", "--allow-agents", "RV,BL"]
```

A pinned prefix outside `--allow-agents`, an invalid prefix, or a relative `--channel` stops the server at start
(exit 2) with the reason on stderr.

## Notes

- Stdout carries JSON-RPC only (newline-delimited, protocol versions 2025-06-18, 2025-03-26, 2024-11-05); logs and
  warnings go to stderr. Post warnings (for example a RESPONSE to an unknown finding) also come back in `warnings`.
- On Windows the git calls it makes run without a console window.
- `fw_query` is off by default. A dedicated local stdio registration can opt in with
  `--agent PREFIX --fw-query` and allow excerpts with `--fw-query-bodies`. The host must
  give the pinned client exclusive access to that registration. The request selects
  an interval and optional header filters within the registration's fixed channel.
  Existing collab store, headers, and fetch switches still apply.
- For `{"v":1,"op":"collab_evidence","since":100,"until":120,"limit":5}`,
  `since` is inclusive and `until` exclusive. If `more` is true, repeat with
  `since` set to `next_since` and pass the returned `snapshot`. If the snapshot
  changed, restart the original interval. An authorized caller can add
  `"body":{"first":2,"max_bytes":256}` for short excerpts pinned by the same entry
  digests as the headers.
- Tests: `python -I -B -X utf8 tests/test_collab_mcp.py` (temp channels only).
