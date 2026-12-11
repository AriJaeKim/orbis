# Inspecting an uncertain collaboration delivery

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB_UNCERTAIN_DELIVERY.md)

> **Status (Rust migration):** The standalone Python inspection prototype [usage_collab_inspect.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB_UNCERTAIN_DELIVERY.md#L3) was retired in Wave 3 (`#1483`) as part of the migration to native Rust `fw-daemon`/`fw-mcp`/`fleet-watch`. The uncertain-delivery safety rules and hold semantics below remain binding.

An uncertain delivery is **not a failed delivery**. Do not clear its refusal, reset
service state, remove its key, or repeatedly run a post to “see whether it works.”
Those actions can duplicate a message that was already appended. Restarting the
service and waiting 14 days do not release an uncertainty hold.

## What is actually recorded

The per-channel `<stem>.usage-service.json` has `refused[key]` records with
`delivery_uncertain: true`. These are separate from the daemon's summary
`daemon/collab/service.json`. The service's `_paths`/`_state_dir` methods determine
the actual path: normally `<checkout>/.collab/.state/<stem>.usage-service.json`,
but `AGENT_COLLAB_STATE_DIR` and non-`.collab` channels use other locations. Verify
the running service's configuration, channel path and prefix; do not guess that
an unrelated same-named state file belongs to your channel.

New uncertain holds retain `expected_body_sha256`, the hash of the normalized
body taken **before** the attempted post. No message body is retained in the
hold. Older holds lack this evidence: the pending body hash was removed when the
post became refused. Never reconstruct missing expected evidence from whatever
message happens to be in the channel now.

## Read-only inspection (historical prototype retired)

The standalone [usage_collab_inspect.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB_UNCERTAIN_DELIVERY.md#L28) prototype was
retired in Wave 3 (`#1483`) during the Rust migration (`fw-daemon`/`fw-mcp`/`fleet-watch`).
Previously, in packages that shipped this helper, read-only inspection took the
verified state file, channel, and configured service prefix (replacing all
placeholders):

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/COLLAB_UNCERTAIN_DELIVERY.md#L34)

This reads only those two files, does not discover credentials or configuration,
does not create locks or state, and never posts or releases anything. Output
contains action-key/body hashes and candidate counts—not message bodies,
headings, refusal reasons or paths. Keep even these metadata local: hashes are
correlation identifiers, not anonymization. Optionally select one report entry
with `--key-sha256 <hash-from-report>`.

Inputs are limited to 16 MiB each. Exit 0 means inspection completed and the bytes
were unchanged on reread, **not** that delivery was confirmed. Exit 1 means
inspection failed; exit 2 means input changes were observed or arguments were
invalid (the JSON `error` distinguishes invalid arguments). Missing inputs,
malformed state and errors are not treated as absence of delivery. Matching
filenames and unchanged rereads do not authenticate the input pair or provide an
atomic snapshot. Stop if the operator cannot establish the correct pair/prefix.

## Interpret evidence without releasing the hold

| Inspection | Operator conclusion and safe next action |
| --- | --- |
| Expected hash missing | Unknown. Preserve hold; obtain independent original attempt evidence. Never backfill from channel contents. |
| No candidate or no matching expected body | Still unknown: an append may have been removed, hidden, or rewritten. Preserve hold; investigate independently. |
| Exactly one matching candidate | Candidate body matches the expected content, not proof of service authorship, append timing or recipient acknowledgement. Verify the actual entry locally against independently retained attempt evidence and channel history. Preserve hold while reviewing. |
| Multiple candidates/matches | Possible duplicate or forged/replayed content. Preserve hold; inspect history before deciding anything. |
| Files changed during inspection | Discard this observation for decision-making; retry read-only inspection when stable. Do not retry the post. |

To consciously resolve an incident, the operator records the exact action-key
hash, independently verified input pair/prefix, observation time, evidence and
decision in their approved incident record. A verified delivered result means
**do not resend**; leaving the hold in place is a safe terminal operational
disposition. A canceled action likewise stays held. An unproven result stays
unresolved and held. Inspection neither marks anything acknowledged nor changes
the service's state.

## State-changing reconciliation is not yet provided

The existing `usage_collab.py` CLI has no supported uncertainty release or
delivered-acknowledgement command. `show`/`status`/`doctor` are not reconciliation
commands. This guide deliberately provides no blind JSON-edit or deletion recipe.

If a machine-readable terminal disposition or retry is required, request a
separately reviewed reconciliation operation. Its safety contract must include:

1. Explicit operator choice and independent evidence; a missing channel entry
   alone never authorizes retry. Old records cannot gain evidence by guessing.
2. Existing service state lock, re-read and compare of the same hold/evidence,
   plus coordination with other channel writers; stale observations must abort.
3. Atomic durable resolution/audit record before any eligibility change.
4. A delivered/canceled resolution must suppress reposting and consistently
   reconcile ledger/rule state without inventing a recipient acknowledgement.
5. An explicitly authorized retry must address why the original cannot still be
   delivered/observed; otherwise keep the hold. It cannot promise global
   exactly-once delivery across external writers or erased state.

Until that operation exists, preserve the hold. Retention is one record per
uncertain channel/action key with no silent TTL or cap eviction: storage cleanup
must not turn an ambiguous delivery into an automatic resend.
