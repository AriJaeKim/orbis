# Antigravity hooks for Orbis

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_ANTIGRAVITY.md)

Fleet Watch translates Antigravity lifecycle hooks into events for the shared
hooks-pack runtime. For user-level configuration, Antigravity reads
`~/.gemini/config/hooks.json`. The adapter runs from the source checkout.

## Preview and opt in

From the Fleet Watch checkout, run:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/HOOKS_ANTIGRAVITY.md#L11)

The default preview prints named entries for `auto_clear` and `auto_restore`
with `"enabled": false`. It does not look up your Antigravity config. Select
individual modules by repeating `--module`. Use `--config` with the absolute
path to your Fleet Watch module config. The default points to the disabled
example in the pack. `--hooks-file` previews a merge with a specific file.

| Option | Effect |
| --- | --- |
| `--dry-run` (default) | Prints the generated fragment or the proposed merge if `--hooks-file` is given. |
| `--apply` | Adds the requested named entries, disabled on creation. |
| `--apply --enable` | Adds or enables the selected entries. |
| `--apply --disable` | Adds the selected entries in a disabled state or disables existing entries. |
| `--apply --from-pack OLD_PACK` | Moves generated commands from the old absolute hooks-pack directory to the current one. |
| `--status` | Lists the Fleet Watch hook names and their enable flags. |
| `--uninstall` | Removes matching generated entries using the same options as `--apply`. |

Apply and uninstall preserve unrelated entries. Plain `--apply` preserves existing
enable flags and adds the event flag to older generated commands. Existing hooks
with no `enabled` field are enabled by default. Disable and uninstall validate
the selected entries so malformed unrelated hooks cannot prevent rollback. The helper
refuses a name collision or a customized handler under the same name. Use
`--hooks-file` with a disposable path to try the procedure before touching the
user config.
Apply and uninstall use a per-user registration lock under
`~/.fleet-watch/hook-registration/`.

If the original checkout was moved or removed, run the helper from the new
checkout with `--apply --from-pack` and the previous absolute hooks-pack path.
Use the original `--python` and `--config` values and specify the hook file with
`--hooks-file` if the provider uses a separate profile. The destination adapter
must exist. Existing enable flags are preserved by default.

To activate a hook, apply it with `--enable`. In the Fleet Watch module config
selected with `--config`, set the top-level `enabled` and the specific module's
`enabled` to `true`, and configure the module's paths. Both configs must opt in.

## Hook file format

Each top-level key names a hook. `SessionStart`, `PreInvocation`,
`PostInvocation`, and `Stop` use flat arrays of command handlers. `PreToolUse`
and `PostToolUse` group handlers by tool name with `matcher` and `hooks`; `*`
matches all tools. Commands receive camelCase JSON on stdin and return a JSON
object on stdout. Generated commands supply `--event <EventName>` so payloads
without `hookEventName` reach the right handler. Older commands can use the
reported event or infer it when the payload and module identify a single route.
The registration helper quotes paths for `cmd /c` on Windows and `sh -c` on POSIX.

| Event | Adapter behavior |
| --- | --- |
| `SessionStart` | Injects available restore context as a nested `injectSteps` system message. |
| `PreInvocation` | Injects context before a model call. Modules that only declare `UserPromptSubmit` receive that normalized event. |
| `PostInvocation` | Uses the same context format when a runtime module declares the event. |
| `PreToolUse` | Translates configured command guard decisions to `deny` or `ask`. `{}` leaves permissions to Antigravity. |
| `PostToolUse` | Fleet Watch registers no handlers because the host cannot display their context. Usage warnings are delivered at `PreInvocation`. |
| `Stop` | A registered `auto_clear` may request `{"decision":"continue","reason":"…"}` on normal completion (`NO_TOOL_CALL` or `model_stop`) with `fullyIdle: true`. Omitted `continuationActive` and `executionNum` default to false and zero. A continuation, a positive execution number, or malformed continuation metadata suppresses the request. |

A guard asks for confirmation if its configuration cannot be read or validated.
With a valid configuration, guard errors follow `on_error`, which defaults to
`ask`. Set it to `allow` to leave the decision to Antigravity on error.

## Auto-clear and restore

`auto_clear` consumes token and checkpoint hints from `transcriptPath`. Add the
transcript directory to `roots.references` in the Fleet Watch module config.
The adapter reads a tail of up to `limits.reference_bytes` (64 KiB by default) plus one
byte for the record boundary. It sums `input_tokens` and `cache_read_tokens` from
the latest usable `PLANNER_RESPONSE` and caps the total at 10,000,000 tokens.
A newer `CHECKPOINT` resets that estimate.
When the transcript exceeds the tail, `auto_clear` scans up to 8 MiB of valid
JSONL to count all checkpoints in the file snapshot. If the transcript exceeds
that cap or changes during the scan, the adapter supplies only the available
tail hints.

Antigravity's built-in compaction keeps the conversation in place. A configured
`auto_clear` continuation can ask the agent to save a handoff before starting
with fresh context. `auto_restore` can then inject configured bookmark or
handoff text on `SessionStart` or an enabled `PreInvocation`. Preview entries
can be generated before those modules land. Dispatch becomes active only once
the shared runtime contains the modules and the user enables them.

The focused tests use synthetic hook payloads and temporary config paths.
Installed-client behavior and the combined Fleet Watch package require separate
verification.
