# Orbis hook opt-in

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_AUTOCLEAR.md)

The hooks pack starts disabled. Both the pack and a module must be enabled for
that module to run. Host registration is a separate step. The CLI reads and
previews provider registrations, and an explicit apply writes only the selected
Fleet Watch module config.

## Inspect and preview

Run the CLI from the repository root with Python 3.9 or later. Pass the path to
your Fleet Watch JSON config with `--config-path`. The default for inspection
and dry runs is `hooks-config.json` in your working directory. A missing file
loads disabled defaults in memory. Use
[config.example.json](../examples/hooks/config.example.json) as a template and
[schema.json](../examples/hooks/schema.json) as the configuration reference.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_AUTOCLEAR.md#L17)

- `status` reports the loaded config source, module opt-ins, and the
  registrations it can recognize in each provider file. A module can be
  opted in while the pack remains globally disabled.
- `doctor` uses the pack's runtime config validation and checks path types,
  permissions, reference roots, and reset-mode safety. It reports conflicting
  registrations. It checks filesystem metadata and access without test writes
  or hook execution.
- `preview --module NAME` shows the proposed opt-in and the exact registration
  entries to add. Repeat `--module` for multiple modules. `preview` without
  `--module` shows additions for modules already active in the config.
  If a requested module has no usable host among the selected targets, the
  preview returns exit code 2 and still lists the changes available for the others.
  `disable` in dry-run mode previews removal of matching entries.
  A changed matcher, stale managed command, or occupied Antigravity name can
  create a conflict. Resolve it in the provider's own registration workflow.

All commands accept `--json` for one JSON object on stdout and return exit
code 2 for errors. The JSON report distinguishes config settings from host
declarations. A declaration can be missing, disabled, partial, or conflicting.
The report reflects the file inspected. Host startup, trust approval, project
overrides, and hook delivery need their own verification.

| Target | Default user registration file |
| --- | --- |
| `claude` | `~/.claude/settings.json` or `$CLAUDE_CONFIG_DIR/settings.json` |
| `codex` | `~/.codex/hooks.json` or `$CODEX_HOME/hooks.json` |
| `antigravity` | `~/.gemini/config/hooks.json` |

The default `--target all` inspects each available registration provider.
Use `--host-home /path/to/test-home` to root all three in a disposable home
and bypass environment overrides. Use `--target claude --hooks-file
/path/to/settings-copy.json` to inspect a single provider fixture. If the
matching adapter or module has yet to land in your checkout, the CLI reports
the provider as unavailable or the module as unsupported.

## Enable and roll back

Start with a config in a private writable directory outside the hooks pack.
Set any paths the module needs, then use `doctor` against a test config and
registration file. For lifecycle modules, keep the state directory private
and use explicit, narrow reference roots for the files the module reads.

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_AUTOCLEAR.md#L65)

`enable` and `disable` default to dry run. `--apply` requires `--config-path`
and an existing parent directory. It saves the config atomically and uses a
local `.fleet-watch-cli-config.lease` file to serialize CLI writers. A competing
first save keeps its file and the CLI reports a conflict. On Windows the CLI
stages config bytes with a user-only DACL and preserves the existing config's
DACL when replacing it. Both dry run and apply require a selected host that
supports each requested module. Apply checks the installed pack sources without
opening provider settings.

If the process exits during lease initialization, retry the command. A partial
`.fleet-watch-cli-config.lease.*.tmp` can remain in the config directory.
The CLI leaves it alone because its name cannot establish ownership.

Enabling a module also enables the pack. If the disabled pack already has other module
opt-ins, select those modules explicitly before turning the pack on. Disabling
a module clears its opt-in.

Use the provider's registration workflow only after reviewing the preview.
An existing host declaration that points at the same config can start using the
new module flag on its next invocation. Disabling the module is the config
rollback. To remove the host declaration, review the `disable --dry-run`
removal plan and use the provider's workflow.

## Auto-clear and restore

The quickest route is `cli.py setup`, which writes a working `auto_clear`
config for T3 Code (`t3_thread_id: "auto"`, no thread IDs to copy) or for a
prompt-to-`/clear` reset in any CLI. See [Auto-clear setup](HOOKS_PACK.md).
The recipes below configure the same modules by hand.

`auto_clear` and `auto_restore` appear when their runtime and manifest entries
are present. They start disabled. Before opting in, review bookmarks and handoff
files, keep restore inputs under the approved reference roots, and run `doctor`
on the intended config.

- For a user-run clear, use `reset_mode: "prompt"`. The lifecycle hook can
  ask for a checkpoint and a clear where the adapter supports it.
- `auto_restore` can surface bounded context from the configured bookmark,
  handoff, notes, or status. Keep optional pre-invocation restoration off
  unless you intentionally want it and have verified the provider route.
  When a configured bookmark or handoff cannot be read or is empty, the notes
  and status that could be read are still shown, but the restore stays
  pending: the clear receipt is not recorded, so a replay or a later eligible
  event restores the checkpoint once it has usable text. Notes and status go
  out once per pending clear; retries add only the checkpoint. Each new clear
  is recorded as its own pending restore, even if an earlier one completed.
- Claude Code and Codex use their own supported event mappings. Antigravity
  previews create named Fleet Watch entries with `enabled: false`. Verify
  lifecycle delivery and native idle evidence before activating a provider
  route.

### Clear-safety gate

`clear_safety_gate` (default `false`) makes `auto_clear` check for live work
before it requests a reset on `Stop`. With it off, behavior is unchanged.
With it on, any of these defers the reset:

- the Stop event reports `background_tasks`, `active_delegates`,
  `pending_requests` or `subagents` (a non-empty list or object, a positive
  count, or `true`; the Claude Code adapter passes only the fact, not the
  contents);
- `gate_queue_path` is set and the gate queue has an entry in `starting`,
  `running` or `cancelling`, or a run in `launching` or `started`. The file
  must lie under a reference root and is read once, read-only, up to
  `limits.clear_gate_bytes`. A missing file means no gate is running. A file
  outside the roots, too large, or malformed counts as live, so the clear
  waits instead of guessing;
- the thread is found through a T3 lookup (`t3_thread_id` or
  `t3_source_conversation_id` set to `"auto"`) and T3 state shows an
  unfinished subagent or runtime request on that thread (no `completed_at` /
  `resolved_at`, and a status that is not terminal; T3 leaves finished
  subagents at `idle` with `completed_at` set). The read is
  read-only and bounded by `limits.t3_state_deadline_ms`; an unreadable
  database also defers.

A deferred reset writes nothing to the host. It records
`clear_deferred: {"reason": "clear_deferred_live_work", "signals": [...],
"first_deferred_at": ..., "deferred_count": N, "escalated": false}` in the
session's state and the diagnostic line reads
`hooks-pack:clear_deferred_live_work`. `first_deferred_at` is kept across
consecutive deferred Stops and `deferred_count` counts them. The reset is not
marked as requested, so the next idle Stop with no live work clears as usual
and drops the whole record. An idle Stop that proves the reset is no longer
due also drops it: with `trigger: "token_only"`, a known sample below
`token_limit`; on the ladder, a known compaction count, a known token sample
(when `token_limit` is positive or when `compact_token_limit` is positive
inside the compact window) and any post-compact reading all below their
thresholds, with no live work. A missing or unreadable signal keeps the streak.

`clear_defer_max_s` (integer seconds, `0` to `86400`, default `0`) caps how
long a deferral may run before it escalates. Once `now - first_deferred_at`
reaches the cap, each further deferred Stop records `"escalated": true` and
`"reason": "clear_deferred_escalated"`, and the diagnostic line reads
`hooks-pack:clear_deferred_escalated`. Escalation never clears over live work:
it only gives operators and monitors a distinct code to spot a stuck gate row
or a dead runner. `0` never escalates; a nonzero value requires
`clear_safety_gate`.

~~~json
"auto_clear": {
  "clear_safety_gate": true,
  "gate_queue_path": "/path/to/private/fleet/state/gate_queue.json",
  "clear_defer_max_s": 1800
}
~~~

To turn it off, set `clear_safety_gate` to `false`, clear `gate_queue_path`
and set `clear_defer_max_s` to `0` (the validator rejects a queue path or a
nonzero cap with the gate off). To keep the gate but drop escalation, set
`clear_defer_max_s` to `0`.

To see this advisory before waking a thread, pass `--defer-state PATH` to
`prewake.py check` or `send`, or set `prewake.defer_state_path` in Fleet
Watch's config. Use the absolute path to the matching session's
`auto-clear-<digest>.json` file under `auto_clear.state_root`. The
option is off by default. With it enabled, prewake reports
`clear_deferred_escalated` and, for a valid escalated streak, includes
`deferred_count` and `first_deferred_at` (Unix seconds). Missing, unreadable,
malformed, or larger-than-64-KiB files yield `false`. The advisory is
read-only and leaves the wake decision unchanged.

### Provider presets

The example starts with both lifecycle modules off and `trigger: "ladder"`.
Each recipe is an explicit opt-in. With `trigger: "token_only"`, a Stop must
confirm the session is idle and supply a current context count at or above
`token_limit`. The same limit applies at all hours. Compaction counts,
legacy token percentages, and pre-turn events cannot request a clear in
this mode. A long turn can cross the limit before its Stop event.

Keep every clear limit at least 40,000 tokens below the limit at which the
provider compacts on its own. With `compact_mode: "off"` the hook settings do
not record that native limit for Antigravity, so once such a config is enabled
`fleet-watch doctor` reports `context_precedence` as `unknown`
(`antigravity_native_limit_unknown`). That means the headroom could not be
verified, not that it is wrong.

#### Gemini

Use a 250,000-token clear with Antigravity and T3. Gemini 4 uses implicit
caching. The threshold leaves room below the fleet's observed cache eviction
above roughly 300,000 tokens. Treat that observation as local operating
experience. [Gemini context caching](https://ai.google.dev/gemini-api/docs/caching)

Save this as a separate config and replace the example paths. Keep the
checkpoint and state in private directories. With `t3_thread_id: "auto"` each
session resolves its own T3 thread, and the `{thread_key}` placeholder keeps one
checkpoint per thread (see [Auto-clear setup](HOOKS_PACK.md)). A pinned thread
ID still works. Set `t3_source_conversation_id: "auto"` beside it so the binding
follows the native conversation ID that each fresh context rotates in: a
session acts only while T3 lists it as the pinned thread's active provider
session, and a failed lookup keeps it inert. A literal native ID also works, but
it stops matching after the first fresh-context reset. An enabled pinned T3
config without a source still loads, but `auto_clear` stays inert, and `doctor` and
`enable` flag it. Use `--target antigravity`
to preview and enable `auto_clear`. The current session saves the
checkpoint for manual recovery. The fresh context waits for operator input.
Keep `auto_restore` disabled until the route can verify which successor session
belongs to the reset.

~~~json
{
  "enabled": false,
  "roots": {"references": ["/path/to/private/orchestrator"]},
  "modules": {
    "auto_clear": {
      "enabled": false,
      "state_root": "/path/to/private/orchestrator/state",
      "handoff_path": "/path/to/private/orchestrator/{thread_key}.md",
      "trigger": "token_only",
      "token_limit": 250000,
      "soft_compactions": 0,
      "cap_compactions": 0,
      "force_compactions": 0,
      "compact_mode": "off",
      "compact_token_limit": 0,
      "post_compact_clear_cached_tokens": 0,
      "compact_schedule": null,
      "reset_mode": "t3_fresh_context",
      "t3_thread_id": "auto"
    },
    "auto_restore": {"enabled": false}
  },
  "limits": {"stop_retries": 1}
}
~~~

#### Managed agent sessions and stock Claude Code

For a managed agent session, follow the provider's lifecycle policy and ensure
only one integration controls clearing and restoration. Choose token thresholds
and compaction settings appropriate to the model and its cache behavior.
[Claude prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)

For stock Claude Code, save the following as a separate config, replace
the paths, and preview and enable `auto_clear` with `--target claude`. Use an
integration that reports affirmative idle (`fully_idle: true`) and a
session-bound live context metric. Supply `context_tokens` on the Stop for
that session, or configure `metric_path` and `metric_field` for a current JSON
sample with the matching `session_id` and a Unix `timestamp` in seconds.
The hook asks the user to run `/clear` after the checkpoint is saved, then to
give the new session the checkpoint path. `{session_key}` gives each session
its own checkpoint file.

~~~json
{
  "enabled": false,
  "roots": {"references": ["/path/to/private/claude"]},
  "modules": {
    "auto_clear": {
      "enabled": false,
      "state_root": "/path/to/private/claude/state",
      "handoff_path": "/path/to/private/claude/{session_key}.md",
      "trigger": "token_only",
      "token_limit": 150000,
      "soft_compactions": 0,
      "cap_compactions": 0,
      "force_compactions": 0,
      "compact_mode": "off",
      "compact_token_limit": 0,
      "post_compact_clear_cached_tokens": 0,
      "compact_schedule": null,
      "reset_mode": "prompt"
    },
    "auto_restore": {"enabled": false}
  },
  "limits": {"stop_retries": 1}
}
~~~

#### OpenAI Codex workers

The scoped Codex/T3 recipe uses a 150,000-token idle Stop threshold for Teams
A–F. The orchestrator uses `freshContext: true` between
unrelated tasks and keeps the current context for same-task continuations
until a clear is requested. Operators can set
`model_auto_compact_token_limit = 260000` as a mid-turn backstop. This gives
110,000 tokens of nominal headroom between the two settings. Check the
effective model configuration and compaction counting scope.
[Codex configuration reference](https://developers.openai.com/codex/config-reference)

Use a separate pack config for Codex/T3. Set the explicit projection database
and Codex rollout directory. Add each team's verified logical T3 thread ID with
its own handoff destination. Pre-create the private receipt directory and the
handoff parent under a reference root. On Windows, use a directory with a
private ACL, such as one under the worker's private profile.

~~~json
{
  "schema_version": 1,
  "enabled": true,
  "roots": {"references": ["C:/path/to/private/handoffs"]},
  "codex_t3": {
    "projection_path": "C:/path/to/t3/userdata/statev2.sqlite",
    "rollout_root": "C:/path/to/codex/sessions",
    "bindings": [
      {"thread_id": "mcp:replace-with-team-thread-id", "handoff_path": "C:/path/to/private/handoffs/team-f.md"}
    ]
  },
  "modules": {
    "auto_clear": {
      "enabled": false,
      "state_root": "C:/path/to/private/receipts",
      "trigger": "token_only",
      "token_limit": 150000,
      "soft_compactions": 0,
      "cap_compactions": 0,
      "force_compactions": 0,
      "reset_mode": "codex_t3_fresh_context"
    },
    "auto_restore": {"enabled": false}
  },
  "limits": {"stop_retries": 1}
}
~~~

Run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_AUTOCLEAR.md#L340)
to check the projection and paths. The reader supports the audited layout of
T3 Code Nightly 0.1.12.0 and requires SQLite 3.37 or later. Run
`preview --target codex --module auto_clear
--config-path PATH` to see the Stop entry. `enable --apply` with the same flags
writes the pack configuration. Review the preview and migrate the Codex hook
entries through the normal Codex trust flow. Remove the corresponding legacy
clear and restore entries before installing the scoped Stop entry so there is
one lifecycle writer.

On an eligible Stop, save the receipt-marked checkpoint requested by the hook.
The `check-reset` command rechecks the same root run and checkpoint before
issuing a single queue permit. Use those arguments verbatim for one
`t3_thread_send` call. The new context waits for the operator. If the enqueue
fails, its acknowledgement is lost, or the command output is unavailable,
recover manually using the original checkpoint. The check never reissues a
recorded permit. A `check-reset` failure before permit issuance (such as an
invalid checkpoint) fails closed, leaving the receipt `pending` and requiring
manual recovery for that session. After the stale-intent window, `doctor` and
`status` report pending or issued receipts without including checkpoint contents.

For rollback, preview `disable --target codex --module auto_clear` and apply
the pack disable. Remove the scoped Stop entry and retain the receipt directory and
checkpoints for manual reconciliation. Standalone legacy Codex restore uses
a config without the Codex/T3 binding.

Fleet planning assumes no separate cache-write charge for the Codex
billing route. Verify the deployed model and billing route before
estimating savings. The 2× input price above 272,000 input tokens applies
to specified API models and tiers, such as GPT-5.4.
[OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)
[GPT-5.4 pricing](https://developers.openai.com/api/docs/models/gpt-5.4)

#### ChatGPT Dot

Keep `auto_clear.enabled` and `auto_restore.enabled` false. Leave Dot threads
outside lifecycle hook enrollment.

### Antigravity with T3

For the hybrid ladder, set these fields under `modules.auto_clear` in addition to the private state
root and reference roots. Set `t3_thread_id: "auto"` so each session resolves
its own T3 thread, and put `{thread_key}` in the checkpoint paths
([Auto-clear setup](HOOKS_PACK.md)). With a pinned thread ID instead, pair it
with the native Antigravity `conversationId` for that thread. Get the source ID
from Antigravity's hook metadata and verify the pair before applying. A missing
or mismatched source ID makes `auto_clear` skip transcript reads, state access,
and T3 requests. If a fresh context changes the native conversation ID, update
the binding before it can request another T3 action. Enable `auto_restore`
separately with its bookmark or handoff set.

~~~json
{
  "compact_mode": "t3_compact",
  "compact_token_limit": 200000,
  "compact_schedule": {
    "weekdays": [0, 1, 2, 3, 4],
    "start_hour": 10,
    "end_hour": 15
  },
  "post_compact_clear_cached_tokens": 75000,
  "reset_mode": "t3_fresh_context",
  "t3_thread_id": "auto",
  "token_limit": 150000,
  "soft_compactions": 0,
  "cap_compactions": 0,
  "force_compactions": 0
}
~~~

Clearing must be able to run before compaction. Keep `token_limit` positive and
at least 40,000 tokens below `compact_token_limit`, and keep a
`compact_schedule` so the token clear has hours in which it can run. The
`context_precedence` check in `fleet-watch doctor` reports `blocked` when either
is missing.

Keep `limits.stop_retries` at 1. Run `doctor` and `preview` with
`--target antigravity` before applying. Antigravity must report a fully idle
Stop, and the hook defers while the host is busy or handling a continuation.
Inside the schedule, at 200,000 context tokens, the hook asks the agent to queue one `/compact` for
the current compaction count. A replay leaves that request recorded for the
cycle. On a later idle Stop, if a new planner response still reports at least
200,000 tokens and the checkpoint count has stayed the same, the hook requests
a full clear using the configured reset mode. The fallback waits for both
planner progress and a confirmed compaction count.

The first planner response with a positive cache-read count after the latest
checkpoint determines whether to clear. Below 75,000 cached tokens the cycle
is marked healthy and normal compaction continues. At 75,000 or more the
hook asks the agent to save its work and queue a fresh context so the restore
hook can resume from the saved checkpoint. The cache decision waits for a
visible checkpoint boundary and a known cumulative count. A truncated or
ambiguous transcript can leave the decision unavailable.

Both hybrid token thresholds default to 0 (off), so set both. With compaction enabled,
`force_compactions` adds an optional in-window full-clear backstop. Legacy
threshold rules apply when compaction is off. Positive compaction-count
thresholds must stay in ascending order, with equal values allowed.

#### Compaction schedule

`compact_schedule` under `modules.auto_clear` restricts hybrid compaction to
selected days and hours. The example above compacts on weekdays from 10:00 to
15:00 and requests a full clear at 150,000 tokens at all other times.

The hook uses the host's local wall-clock time at each decision. Weekdays are
unique integers from 0 (Monday) to 6 (Sunday). The start hour is inclusive and
the end hour is exclusive. Use 24 for an end at midnight. Windows stay within
one day. Omitting the schedule or setting it to `null` keeps hybrid mode on at
all hours. The token clear can then never run, so `context_precedence` reports
`clear_cannot_fire_t3_compact_no_schedule`.

Inside the window, `compact_token_limit` controls compaction and the fallback
after a missed checkpoint. The post-checkpoint cache threshold or
`force_compactions` can also trigger full clear.
Outside the window, an idle Stop requests full clear at `token_limit` tokens.
The off-hours decision uses the exact token limit, independent of the
compaction count, cache sample, and legacy token percentages. A zero token
limit disables the off-hours clear and is reported as `blocked`. The CLI reports the configured window in
`status`, `preview`, and `doctor`.

If the hook records a high cache sample in the window while the agent is busy,
the sample stays pending across the off-hours period. It can trigger a clear at
the next window's first idle Stop that confirms the same compaction cycle, even
if the sample itself has dropped out of the transcript tail. A full clear or
a newer checkpoint ends that carryover.
