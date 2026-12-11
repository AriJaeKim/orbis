# Reviewing lessons

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/proposals/review-lessons/SKILL.md)

**Status: draft proposal only.** This file is not an installed or live skill. It must be reviewed and separately
approved before use.

## Purpose

Give the human owner a concise, read-only morning summary of Coach lesson state and explain the owner-only path
for legacy L2 records. The skill must not make lesson decisions or write to the Coach store.

## Read-only review

From a Fleet Watch checkout, run:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/proposals/review-lessons/SKILL.md#L15)

Use `digest --json` when structured output is needed. Report the counts and statuses returned by the digest as-is.
`unknown`, `missing`, `off`, `unreadable` and `uncovered` are not zero. Do not open or infer state from private
stores when the digest reports that they cannot be read.

The digest does not approve, reject, migrate or otherwise change lessons. New lessons activate only through the
pinned cross-provider verification path; there is no owner-approval step for new proposals. `recent_l3` reports
what became active without an approval.

## Legacy L2 records

- `l2_pending` is historical state. Only the owner may decide to reject such a record. The skill may list IDs and
  summarize the documented owner-mediated choices, but must never run `reject` or present a lesson as approved.
- Legacy `approved` lessons remain live until the owner coordinates migration. The skill may explain the
  read-only `migrate-l2` plan, but must never run `migrate-l2 --apply`.
- Never run `approve`, `reject`, `migrate-l2 --apply`, `retire`, rollback, configuration changes, or any command
  that writes to the lesson store. Do not call a Coach MCP mutation tool.
- If the owner asks to take a state-changing action, explain the documented manual owner path and stop; this
  proposal grants no authority to execute it.

## Output

Summarize the digest's lesson, wake and recent-L3 sections with their reported statuses. Include legacy pending
IDs only as a review queue, clearly marked as owner decisions. Keep the report read-only and distinguish observed
values from unknown or unavailable evidence.

## Source of truth

Follow `docs/COACH_LESSONS.md`, especially `Digest` and `Removed L2 tier`. That document governs if this proposal
is stale or inconsistent. Reconcile this proposal with current code and owner direction before any skill is
installed.
