---
name: sleepytime
description: Overnight handoff procedure when the founder or operator types "Sleepytime" (or says they are heading to bed). Summarizes any pending operator-only approvals and the overnight plan in one concise reply, then enforces silent overnight operation with results logged to collab.md and Morning Review.
---

# Sleepytime

Activate immediately whenever the founder/operator types `Sleepytime` (or says they are going to sleep or stepping away overnight).

## Procedure

1. **Check live state (fast):** Verify current open PRs, active parallel workstreams, provider pace/holds, and whether any item is blocked on an operator-only decision.
2. **Send ONE concise approvals & overnight plan reply:**
   - **Approvals needed:** List any pending operator-only gates up front (production deploys, external messages, protected branch/merge-order changes, secrets, billing/export approvals, or unanswered product decisions). If none, state plainly that nothing needs approval overnight.
   - **Overnight plan:** Summarize active and queued parallel workstreams (within standing grants), live provider pace/holds, and scheduled loop status in 3-5 short bullets.
3. **Go silent overnight:**
   - After that single reply, send **no progress messages** to the operator overnight unless explicitly asked.
   - Route all status updates, reviews, merges, and verified installs to `<YOUR_WORKSPACE>/collab.md` and Morning Review.
4. **Hard rules:**
   - Never disclose the operator's schedule or away/sleep status to external channels or third-party collaborators.
   - Never bypass operator-only gates, standing grants, configured RAM caps, or heavy-job concurrency limits.
   - Keep non-clashing workstreams running in parallel per the standing priority order (`<YOUR_WORKSPACE>/restore-bookmark.md`).
