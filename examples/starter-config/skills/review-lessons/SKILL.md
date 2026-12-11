---
name: review-lessons
description: List and summarize pending Coach Loop L2 lessons (l2_pending), and approve or reject them only when the operator explicitly confirms. Designed for fast, low-effort models. Use when asked to "review lessons", "check pending lessons", or "check coach lessons".
argument-hint: "[optional: L000048]"
---

# Review Pending Coach Loop Lessons

Fetch and summarize all `l2_pending` Coach Loop lessons so the operator can decide whether to approve or reject them.

## Step 1 — Fetch pending lessons

Run one command:

```sh
python -I -X utf8 <FLEET_WATCH_DIR>/tools/coach_lessons.py list --state l2_pending --json
```

If the operator passed a specific lesson ID (e.g. `L000048`), run:

```sh
python -I -X utf8 <FLEET_WATCH_DIR>/tools/coach_lessons.py get <ID>
```

If the list is empty (`[]`), tell the operator there are no pending L2 lessons and stop.

## Step 2 — Present each lesson clearly

For each lesson in the JSON array, output one concise bullet block:

- **`<id>`** (`<category>` · `<op>` on `<node_ids>` · proposed by `<proposer>`, verified by `<verifier>`, supersedes `<supersedes>` if present)
  - **Claim:** `<claim>`
  - **Why L2:** `<reasons>`
  - **Evidence:** `<verdict.note>`

Keep it short and plain so the operator can scan it once and decide.

## Step 3 — Wait for the operator's explicit decision

**Never run `approve` or `reject` unless the operator explicitly tells you which lesson ID(s) to approve or reject.**

Only after the operator names specific IDs and the action (`approve` or `reject`), run:

```sh
python -I -X utf8 <FLEET_WATCH_DIR>/tools/coach_lessons.py approve <ID> --confirm-id <ID>
```

or:

```sh
python -I -X utf8 <FLEET_WATCH_DIR>/tools/coach_lessons.py reject <ID> --confirm-id <ID>
```

If `--confirm-id` is refused because `coach.confirm_id_enabled` is off, give the operator the interactive terminal command (`python -I -X utf8 <FLEET_WATCH_DIR>/tools/coach_lessons.py approve <ID>`) to run directly.

## Guardrails

- Read-only until the operator explicitly instructs an `approve` or `reject`.
- Do not modify any repo files, config switches, or other lesson states.
