---
name: work-queue
description: Team work queue with To-Do, In Progress, Needs Review, and Done lists across active projects. Activate whenever the operator types "Queue", "Status", or "Work", asks what is queued, or when picking the next task.
---

# Work Queue

This skill points to the live local work queue maintained by the operator/team. Do not duplicate queue contents inside this skill.

## Instructions

1. The live local queue lives at `<YOUR_WORKSPACE>/.collab/ref/work-queue.md` (which may grow large — avoid reading the entire file into context):
   - Prefer the Fleet Watch MCP server's `queue_status` tool when available.
   - Fallback CLI: `python -I -X utf8 <YOUR_WORKSPACE>/scripts/queue.py brief` (also `status`, `top`, `stale`).
   - Open the file directly only to inspect or edit a specific row after locating its title.
2. For the **Queue** command, show only the top 5 **To-Do** items in queue order.
3. Treat historical queue snapshots as read-only archives, not live state.
4. Check `<YOUR_WORKSPACE>/collab.md` and newer direct instructions from the founder/operator before acting; both override the file. Note clearly if an item looks stale.
5. Never share private queue files outside your local collaboration setup (no external chat, public PRs, or public artifacts).
