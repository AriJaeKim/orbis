# Queue delivery evidence (disconnected contract)

`queue_delivery_evidence.classify` is a pure helper: it does not invoke Codex,
read a transcript, send a message, resume a thread, persist state, or authorize
a retry. Every result says `wake: unknown`, `retry_allowed: false`, and
`live_execution_allowed: false`.

An external trusted caller must independently verify each supplied observation,
including its nonsecret provenance and the correlation between a queue message ID,
target host/thread and any actual received turn or reply. `caller_verified` is a
trust assertion, not authentication. The helper cannot establish that such a
correlation mechanism exists. It never treats a channel claim as verified.

A successful queue result with a verified ID is `queued` only, including when a
resume warning is present. A matching verified receipt can yield `received`;
only a matching verified reply at or after that receipt can yield `replied`.
Missing, mismatched, unverified or future evidence yields unknown. None of these
states proves the cause of a thread starting, durable delivery, atomic admission,
or exactly-once execution. A caller must preserve uncertain state and apply its
own reviewed lifecycle and retention; this function holds no ledger.

The documented `codex queue` accepts an existing session UUID or exact name:
https://learn.chatgpt.com/docs/developer-commands . The CLI's exit status is not
proof of resume or execution. Before any live integration, separately establish a
supported owner-host route, reliable correlation/acknowledgment, atomic ownership,
usage admission and retry semantics. No such integration is enabled here.

## Native app-server candidate (not integrated)

The official Codex app-server documents a newline-delimited JSON stdio
transport, `thread/read`, `thread/resume`, `turn/start`, and turn notifications:
https://developers.openai.com/codex/app-server. This is a potential local
bridge for Fleet Watch, not evidence that a separately started server can see or safely
resume a particular desktop thread. A `turn/start` response can identify a
turn; a completed turn does not by itself establish the requested work made
progress. The agent host's native send tool has also returned only a thread ID;
that value must not be relabeled as a verified queue-message ID. The test
`test_host_send_thread_only_response_is_not_a_verified_queue_id` preserves this
boundary.

Before a default-off adapter can send, verify same-host session identity,
authorization, app-server lifetime and permissions, request-to-turn
correlation, independent progress evidence, durable ownership, all usage
gates and ambiguous-delivery behavior. Do not infer cloud Dot access from the
local protocol. The existing one-time host-tool diagnostic does not validate
Fleet Watch calling app-server. No bridge, listener or automatic dispatch is added by
this document.
