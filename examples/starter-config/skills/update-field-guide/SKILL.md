---
name: update-field-guide
description: Refresh a Fleet Watch Field Guide HTML page (<YOUR_WORKSPACE>/Field-Guide.html) with the current main SHA, merged waves, open PRs, live gate board, gate queue, active product work, team roster, local/remote tools, and next steps. Use when the operator says "update the html", "update the field guide", or asks for the explainer page to be current.
---

# Update the Fleet Watch Field Guide

Edit `<YOUR_WORKSPACE>/Field-Guide.html` in place. Preserve layout, CSS, and section order. Stay read-only on repositories, gates, collaboration channels, remote compute services, and PRs. Use a scratch directory for any replacement script. Respect any active project holds (parked work stays out of the guide).

## 1. Gather a bounded report

Run your local gather script (or collect each section from bounded read-only queries):

```sh
python -I -X utf8 <YOUR_SKILLS_DIR>/update-field-guide/scripts/gather.py
```

Add `--refresh-main` when a fresh `origin/main` tracking ref is needed and fetching is permitted. Label cached refs explicitly; if a fetch fails, report that before falling back to cached data. The report should cover:

- Current page state marker, `origin/main` SHA, and new commits since the last guide update
- Open PRs (`<ORG>/<REPO>`) and live `gate_queue` status (running CORE PR, queued count, failed/passed totals)
- Live `team_gate` pool readings (usage %, pace gap, burn/hold/step-down reason, timestamp)
- Open product PRs (`<ORG>/<PRODUCT_REPO>`) for active product work and current priorities
- Top excerpts of the orchestrator handoff, restore bookmark, and recent `<YOUR_WORKSPACE>/collab.md` headers

For a missing fact (such as live install/rollback SHA or remote worker readiness), read only its source section or channel entry. Fall back to read-only `team_gate` MCP if a local query is unavailable.

## 2. Apply section updates

Update every affected section and the single state marker consistently:

| Section | What to update |
| --- | --- |
| **Hero eyebrow & Footer** | Current date/time (`<YYYY-MM-DD>`, `<HH:MM TZ>`), new `main` SHA, and gate timestamp |
| **Facts list** | `main` SHA, live install + rollback SHA (from handoff), open PRs / CORE queue state, merged PR count |
| **Top callout / Pacing** | Active pacing, `burn_mode`, `catch_up`, or `step_down` state when changed |
| **Feature cards** | Short, plain-language clause for newly merged user-visible capabilities (no internal IDs) |
| **Live gate board** | Heading timestamp, rounded `usage_percent`, signed `gap_pts` (one decimal), and pill reason (`BURN`, `hold`, etc.). Always write `null` as **unknown**, never `0` |
| **Crew / Roster** | Update cards only when the bookmark, handoff, or collab show a real role or runtime change |
| **Active product work & Priorities** | Sync current top priority, merged vs open PRs, and roadmap status from handoff/bookmark |
| **Progress table** | Update `Progress through PR #<N> on main` and group new merges by area in plain language |
| **What's next & Limitations** | Rebuild in-flight items, held items (with reasons), pending operator decisions, and cleared/new blockers |

Keep prose concise, plain, and factual.

## 3. Verify before reporting

Check all of the following on `<YOUR_WORKSPACE>/Field-Guide.html`:

- Exactly one state marker on the first line after `<div class="wrap">`:
  `<!-- fw-guide-state main=<new-7-char-sha> updated=<YYYY-MM-DDTHH:MM TZ> -->`
- Valid UTF-8 and balanced HTML tags (`<section>`, `<table>`, `<tr>`, `<div>`).
- No stale dates or old PR numbers left in headings, callouts, or footer.
- No `unknown` readings written as `0`, no leaked internal IDs or secrets, and no parked/private work.

Use browser preview only when the current request asks for it. Report changes by section, noting stale, unknown, or unusual source data.
