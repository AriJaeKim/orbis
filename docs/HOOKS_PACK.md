# Native hooks

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_PACK.md)

`auto_clear` resets a long agent session before its context gets expensive.
`setup` writes a working config for you, so you never copy thread IDs by hand.
It offers three choices:

| Choice | Use it when | What happens at the threshold |
| --- | --- | --- |
| `t3-auto` | Agents run inside T3 Code | The hook finds the session's own T3 thread. The agent saves a checkpoint for manual recovery and queues a fresh context in that thread |
| `prompt` | Plain Claude Code, Codex or Antigravity, no T3 | The agent saves a checkpoint and asks you to run `/clear`, then to give the new session the checkpoint path |
| `off` | You don't want resets | `auto_clear` and `auto_restore` are disabled |

## Quick start

Run from the repository root with Python 3.9 or later.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_PACK.md#L17)

In a terminal, `setup` asks which choice you want. It recommends `t3-auto`
when it finds T3 Code's state database, otherwise `prompt`. Like `enable`,
it is a dry run until you add `--apply`, and `--apply` writes only the Fleet
Watch config file and its private state folders. Register the hooks with
your provider after reviewing `preview` (see [Hook opt-in](HOOKS_AUTOCLEAR.md)).

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_PACK.md#L27)

### Scripted installs

Pass `--auto-clear t3-auto|prompt|off` to skip the question. Without it, and
without an interactive terminal (or with `--json`), `setup` exits with code 2
and changes nothing, so a script never gets a surprise default.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--auto-clear` | ask | `t3-auto`, `prompt` or `off` |
| `--state-dir` | `<config dir>/hooks-state` | Private state and checkpoints (created by `--apply`) |
| `--token-limit` | 150000 | Context tokens that trigger a reset |
| `--t3-state-path` | `~/.t3/userdata/statev2.sqlite` | T3 Code's state database (`t3-auto`) |
| `--target codex` | | Write the Codex/T3 config instead (`t3-auto`) |
| `--codex-sessions` | `$CODEX_HOME/sessions` | Codex rollout folder (`--target codex`) |
| `--transcript-root` | | Folder holding Antigravity transcripts, Antigravity's token signal. Repeatable |
| `--metric-path`, `--metric-field` | | Live context-token JSON for Claude Code. Its folder is allowlisted |

`setup` checks that `--transcript-root` and the `--metric-path` folder exist
and are narrow: a drive root or your home folder is refused. These folders
are added to `roots.references`, the only places the hooks may read.

## `t3-auto`: one config for every T3 thread

`setup --auto-clear t3-auto` sets `t3_thread_id: "auto"`. At each eligible
Stop, the hook looks up the T3 thread that owns this session. It opens T3
Code's database read-only, with a short deadline, and needs every one of
these:

- exactly one T3 thread whose active provider thread has this session's
  native ID as a strong reference, for this provider's driver
  (`claudeAgent`, `codex`, `antigravity`);
- that thread is a root thread: not a subagent thread, not archived or
  deleted, and its active provider thread is not owned by a remote node;
- if `T3CODE_THREAD_ID` is set, it names the same thread. The variable alone
  never resolves a thread.

Anything else does nothing: no state is written and no reset is requested.
That covers subagents (including Claude Code subagent hooks, which share the
parent's session ID), ambiguous matches, a missing, locked or changed database
and sessions outside T3. A reset can never be queued into another thread.

Each thread gets its own checkpoint. Checkpoint paths carry a `{thread_key}`
placeholder, which becomes a file-safe name derived from the thread ID:

~~~json
"handoff_path": "/path/to/hooks-state/auto-clear/threads/{thread_key}.md"
~~~

Rules the config enforces:

- `"auto"` needs `{thread_key}` in every bookmark and handoff path of
  `auto_clear` and `auto_restore`, so two threads never share a checkpoint.
- A path that uses a placeholder (or any path under `"auto"`) holds exactly
  one placeholder and no other braces. `{thread_key}` needs a `t3_thread_id`
  (with a pinned ID it keys paths by that thread). `{session_key}` is only for
  `auto_clear` paths without a `t3_thread_id` (see `prompt` below). A path
  without a placeholder is literal and may contain braces.
- `limits.t3_state_busy_ms` (default 500) and `limits.t3_state_deadline_ms`
  (default 1000) bound the database read and must fit inside the hook timeout.
- `modules.auto_clear.t3_state_path` overrides the database location.

`t3-auto` uses the `token_only` trigger, so recovery is manual and
`auto_restore` stays off. At the threshold, the Stop instruction to the
current agent names the checkpoint file. The agent saves its work there, then
queues a fresh context. That context only says "Fleet Watch requested a fresh
context. Wait for the operator to provide the next task." To continue, point
the new context at the checkpoint file.

### Provider notes

Each provider needs a token signal, or the threshold is never reached and
nothing happens:

| Provider | Token signal | Setup |
| --- | --- | --- |
| Claude Code | `context_tokens` from an integration, or a metric JSON file | `--metric-path` + `--metric-field` (the file needs the matching `session_id` and a current `timestamp`) |
| Claude Code (`t3-auto`) | Also `fully_idle: true` on Stop, from an integration | A Stop without it never resets |
| Antigravity | `PLANNER_RESPONSE` rows in its transcript | `--transcript-root` |
| Codex (`--target codex`) | Its rollout file | `--codex-sessions` |

- **Antigravity**: works with the same config. `t3_source_conversation_id`
  is optional with `"auto"`. Leave it empty unless you want to restrict the
  config to one conversation.
- **Codex**: Codex under T3 uses the scoped Codex/T3 route, which needs its
  own config file. Run `setup --auto-clear t3-auto --target codex` with a
  separate `--config-path`. It writes a `codex_t3` block with one
  `{"thread_id": "auto", "handoff_path": ".../codex/{thread_key}.md"}`
  binding. Explicit per-thread bindings still win over the `auto` binding.
  The `auto` binding serves only root threads whose active provider row is
  not owned by a remote node. No pinned handoff may match its file name
  pattern (`<prefix>{thread_key}<suffix>` in the same folder), so an expanded
  name never lands on a pinned checkpoint.

### Pinned threads still work

A config with a fixed `t3_thread_id` and a literal Antigravity
`t3_source_conversation_id` behaves exactly as before and never opens the T3
database. That literal ID stops matching once a fresh context rotates the native
conversation, so prefer `t3_source_conversation_id: "auto"`: the pinned thread
then acts only for the session T3 lists as its active provider session, and the
database must be readable (a failed lookup stays inert). An enabled pinned T3
config with no source still loads (other modules keep running), but `auto_clear`
stays inert, and `doctor` and `enable` flag the missing source. Switch to `"auto"` by rerunning `setup --auto-clear t3-auto`.

## `prompt`: any CLI, no T3

`setup --auto-clear prompt` sets `reset_mode: "prompt"` with the shipped
compaction ladder (and `--token-limit` when the host reports context tokens).
When a reset is due, the agent saves its work to the checkpoint file and asks
you to run `/clear`, then to give the new session the checkpoint path. It
needs no T3 Code and no thread IDs.

The checkpoint path is `checkpoints/{session_key}.md`. `{session_key}` becomes
a file-safe digest of the provider and session ID, so concurrent sessions that
share one config each write their own checkpoint and never overwrite another.
An event without a session ID stays inert.

`auto_restore` stays off. A plain CLI cannot prove which new session
continues which, so an automatic restore could hand one session's checkpoint
to an unrelated one. The reset reason names the exact file to hand over.

## `off`

`setup --auto-clear off --apply` disables `auto_clear` and `auto_restore`.
Other module settings stay as they were. Remove host registrations with
`disable --dry-run` and your provider's workflow.

## `handoff_snapshot`: a zero-LLM handoff at every idle Stop

`handoff_snapshot` is an opt-in module, off by default. When it is on, every
idle `Stop` writes a short Markdown handoff, so a thread that never rewrites its
own handoff still leaves a fresh one. A pre-wake check can then trust the
file's mtime. The module makes no model call, launches no process and uses no
network.

```json
"handoff_snapshot": {
  "enabled": true,
  "handoff_path": "C:/agents/handoffs/{thread_key}.md",
  "state_root": "",
  "max_bytes": 4096,
  "excerpt_chars": 1500,
  "manual_handoff": "preserve",
  "workspace_state": true,
  "verification_receipts_dir": "",
  "dispatch_ledger_path": "",
  "dispatch_ledger_max_items": 8
}
```

Turn it on with `enable --module handoff_snapshot --apply`, then register the
pack's Claude Code hooks as usual. `status` reports it, and `doctor` checks
that `handoff_path` sits in an existing, writable folder under
`roots.references`, and that a set `verification_receipts_dir` is a folder
under `roots.references` (it may not exist yet).

**When it writes.** Only on a top-level `Stop` with nothing left running. It
skips a `Stop` that is busy, continuing (`stop_hook_active`) or has background
tasks, and it skips every subagent hook. It applies the same binding rules as
`auto_clear`:

- If `auto_clear` pins a T3 thread, the event must come from that thread's
  source.
- `{thread_key}` and `{session_key}` in `handoff_path` follow the
  `auto_clear` checkpoint rules.
- An event without a session or thread binding stays inert.

**What it writes.** The file is written to a temp file in the same folder and
then renamed into place, so a reader never sees half a file. It holds:

- the snapshot marker, the UTC time, the provider, session, thread and working
  directory
- the git branch and HEAD, read from `.git` files under a reference root
  (`workspace_state`)
- with `verification_receipts_dir` set, a `## Last verification` section
  (see below)
- with `dispatch_ledger_path` set, an `## In-flight dispatches` section
  (see below)
- up to `excerpt_chars` of the last assistant message, taken from the Stop
  payload or from the transcript tail

The whole file is cut to `max_bytes`, which ranges from 1024 to 65536. The
verification and dispatch sections come before the excerpt, so the excerpt is
cut first.
The pack never launches processes, so there is no dirty-file count.

**Last verification (opt-in).** `verification_receipts_dir` (default `""`,
off) names an absolute folder under `roots.references` that holds
`tools/verify.py` receipts, such as the gate_queue receipts folder. When it is
blank nothing extra is read and the snapshot is unchanged. When it is set, the
Stop hook lists the folder read-only:

- Candidates are `*.json` files. Dot files (in-progress temp files),
  `*.sidecar.json`, `*.meta.json` and every `<receipt>.json.<kind>.json`
  sidecar (`.gate.json`, `.core-shards.json`, `.core-timings.json`) are
  skipped, as are symlinks, reparse points and non-regular files.
- At most `limits.verification_scan_files` entries (default 4096) are listed.
  The newest `limits.verification_receipt_reads` candidates (default 8) by
  mtime, ties by file name, are read in turn, each up to
  `limits.verification_receipt_bytes` (default 256 KiB), and the first valid
  receipt wins: a `head` SHA, `status` `passed` or `failed`, a boolean
  `dirty` and `ran`/`failed`/`skipped` counts for each selected suite.
- The section shows the receipt file name, status (and `dirty`), each suite's
  counts, the short head SHA and the receipt mtime in UTC. When a versioned
  `<receipt>.gate.json` sidecar's `receipt_sha256` matches the receipt bytes,
  it adds the PR number, PR head, tested merge SHA and slot; a sidecar that is
  unreadable or bound to other bytes is reported as such instead.

Fail-soft rules: a missing or empty folder, or one with no `*.json`
candidates, omits the section. A JSON object that is not a receipt (a
gate_queue cancel record) is skipped silently. A newer unreadable, oversized
or malformed file is skipped and counted in a `Skipped:` line under the
receipt that is shown. A folder that is a symlink or reparse point, lies
outside the reference roots, or has no valid receipt among the reads gives the
single line `- Last verification: unavailable`. None of these stops the
snapshot being written.

**In-flight dispatches (opt-in).** `dispatch_ledger_path` (default `""`, off)
names the absolute ledger JSON that [dispatch_ledger.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_PACK.md#L251)
writes (see `docs/DISPATCH_LEDGER.md`), under `roots.references`. When it is
blank nothing extra is read and the snapshot is unchanged. When it is set, the
Stop hook reads the ledger once, read-only: it never creates, locks or changes
it.

- The read is capped at `limits.dispatch_ledger_bytes` (default 1 MiB,
  at most 4 MiB, the ledger's own cap).
- Rows in an active state (`in_flight`, `awaiting_review`, `awaiting_core`,
  `blocked`) are listed in `dispatch_ledger.py render` order, by state and
  then id; `done` and `cancelled` rows are left out.
- Each row is one line, `- <id> [<state>] <owner>: <task> (<repo>#<pr>)`, with
  control characters and runs of whitespace folded to one space and the line
  cut to 240 characters.
- At most `dispatch_ledger_max_items` rows (default 8, from 1 to 20) are
  listed; the rest are counted in one `- ... N more active dispatch(es) not
  shown` line.

Fail-soft rules: a missing ledger, or one with no active rows, omits the
section, so the snapshot is byte-identical to the default. An active row with
a mismatched or invalid id, or a non-text owner or task, and a row that is not
an object, are skipped and counted in a `Skipped:` line. A ledger that is a
symlink, reparse point or folder, lies outside the reference roots, is larger
than the limit, is not JSON, or is not schema 1 with a `rows` object gives
the single line `- In-flight dispatches: unavailable`. None of these stops the
snapshot being written.

**Manual handoffs win.** A file at `handoff_path` that does not begin with
`<!-- fleet-watch:handoff-snapshot v1 -->` counts as a manual handoff.

- `preserve` (the default): a manual handoff is never overwritten.
- `replace_stale`: a manual handoff is overwritten only when its mtime is
  older than the current turn's start. `UserPromptSubmit` records that start
  in `state_root`, which this policy requires. A handoff written during the
  turn is kept, and so is any manual file when no turn start was recorded.

A snapshot always replaces an earlier snapshot.

**Scope.** It runs on the Claude Code adapter only. Codex and Antigravity
report it as `unsupported`, and it stays inert when `codex_t3` is configured.
`auto_clear` and `auto_restore` behave exactly as before whether
`handoff_snapshot` is on or off.

**Freshness checks.** The `Stop` hook runs before the host records the turn
as complete. A snapshot's mtime can therefore be up to the hook timeout
(`timeout_seconds`, 5 s) earlier than that turn's `completed_at`. A detector
that compares `handoff_mtime >= completed_at` should allow that much slack.
