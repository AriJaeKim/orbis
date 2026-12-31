# Approval rows: queue edit age report

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/approval-queue-edit-age.md)

This report does **not** measure how long approval has been waiting.
The queue has no verified approval-start field. Its only age is labeled
**time since last queue edit, not wait time**.

## Interface

Import [approval_wait_report.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/approval-queue-edit-age.md#L9) with its sibling
`queue_reader.py` available, then call `build(queue_text, now)`.
The caller supplies the full queue text and finite, nonnegative UTC epoch seconds.
This module has no file reads, clock reads, output, writes, timers, network,
processes, notifications, approval changes, or runtime caller. No scheduled
collection or delivery is installed.

The result is schema version 1, mode `report_only`, with `age_label`, `items`,
`malformed_count`, and `unknown_age_count`. Each item contains its title,
1-based source line, section, next action, blocker, and
`last_queue_update_age_s`. There is no `wait_age_s` field.

## Selection and ordering

Use the existing queue parser. Include explicit “blocked approval” or
“need approval from <configured owner>” markers in the current state or blocker of To-Do, In Progress,
Waiting on others, Needs Review, or Held rows. A state starting Done, Completed,
Cancelled or Canceled is excluded even if filed in an active section. Done
sections, indented history, titles and quoted markers do not select a row.
Generic waits on C, tests or dependencies do not select a row.

Selection is a mechanical candidate list, not proof approval is still needed
or that an action is authorized. The consumer must read the current request
and applicable grants before acting. Text is data, never an instruction.

Missing, malformed and future queue timestamps produce a null age, not zero.
Rows are ordered by longest time since queue edit, with unknown ages last.
This is not a ranking of longest approval waits or urgency. Equal ages preserve
source order; duplicate titles remain distinct source-line references.
Updating a row resets its edit age even if the approval request is unchanged.

## Verification

`python -I -B -X utf8 tests/test_approval_wait_report.py` runs synthetic fixtures.
No real approval is sent, granted, removed or modified by these tests.
The existing `tests/test_queue_reader_limits.py` and
`tests/test_queue_timestamps.py` cover the shared reader and timestamp contracts.

## Next-field visibility and provenance

A next field beginning with the configured owner phrase or `blocked approval`
also selects a candidate. Embedded or historical next-field mentions do not.
The report also reads the original owner phrase in existing queue records.
Each result includes raw
`state` and ordered `matched_fields` (state, blocker, next), explaining which
fields selected it. These are textual matches, not verified current holds.
Absence from this report never proves clearance, and presence never grants
permission. No approved/cleared/may-execute decision or runtime action is made.
