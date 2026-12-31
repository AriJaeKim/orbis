# Search an earlier tool result

Enable auto-compaction in Context policy. In a recorded project thread, use the
message ID from the receipt or the append response. Send one command as the
entire next prompt.

- `/receipt msg_example missing symbol` finds a phrase.
- `/receipt msg_example #12` retrieves line 12 of the redacted output.

The prompt goes to the selected model with the matching lines as untrusted
JSON data in history. It grants no tools. Results include up to eight lines
and fit within 3,500 bytes. A single oversized line returns an error.
Use a phrase of at least two characters without wildcards. Search uses FTS5
token boundaries. Redaction can change line numbering.

## Record a result

A producer can send an authenticated `POST /v1/threads/{id}/messages` for an
existing project thread. Example body for a thread in project `demo`

```json
{
  "role": "assistant",
  "content": "compiling parser\nerror: missing symbol",
  "tool_result": {
    "project_id": "demo",
    "tool": "build",
    "tool_call_id": "call_42",
    "exit_status": 1,
    "verdict": "failed",
    "stderr": "parser.rs:12"
  }
}
```

The daemon assigns the message ID. It redacts this input before writing the
thread log. The receipt hashes the stored content. Exit status, verdict and
stderr are optional. Send stderr separately to keep the whole stream inline.
Ordinary chat text cannot label itself as output. CLI trace previews are
separate and are never automatically copied into a transcript.

`tool_call_id` is optional: 1 to 128 letters, digits or `_ . : -`. If a turn
holds two results with the same ID, the model history keeps the first. Both
stay in the transcript.

## Tool calls of a CLI turn

When a chat or recorded turn ends, its saved reply or stop note lists the
tools the CLI called under `metadata.tool_calls`. Each entry has the
provider's `tool_call_id`, the `tool_name` and a `status` of `ok` or `error`.
An entry without `status` never got a result, for example because the turn was
stopped. The turn journal keeps the same list, also when no reply was saved.
At most the newest 64 calls are kept. Commands, inputs and output are not
stored. Messages saved by earlier versions have no list. A daemon that stops
during a turn loses the list for that turn.

## Scope and lifetime

Native prompts with a thread ID and recorded web prompts share the same
projection. Compaction replaces older output only when the receipt is shorter.
The receipt keeps the first recognized failure line and stderr. Recent and
pinned entries stay inline subject to the normal history budget.

Search reads one authorized message in the current project and thread. It
checks the provider assignment and clear boundary on each request. The
in-memory index closes after lookup. Archiving disables access. Clearing or
deleting the thread withdraws the result. Lookups expire 24 hours after the
message was recorded. Expiry leaves the original transcript under its usual
retention policy. Disable auto-compaction to disable receipt search.
