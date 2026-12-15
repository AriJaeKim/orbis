# Fleet Watch Starter Config Templates

This directory contains redacted, ready-to-adapt starter templates modeled on a multi-agent Fleet Watch orchestrator setup. None of these files contain live credentials, machine-specific paths, or personal identifiers.

## Files

| File | Purpose | Where to copy / apply |
| --- | --- | --- |
| `AGENTS.template.md` | Orchestrator operating rules: pace-aware routing, two-tier blind review, worktree isolation, fail-closed gates, and RAM guardrails. | Copy to your repo or orchestrator workspace as `AGENTS.md` (or `LOCAL.md` under your skill folder) and fill in `<...>` placeholders. |
| `hooks.example.json` | Native guard settings and client registrations. | Copy `hooks_pack_config` to your private config, substitute absolute paths, and register `provider_hooks_template.hooks` with your client. |
| `schedules.example.json` | 24/7 Autopilot Loops template for `fw-daemon` (`/v1/schedules`): daily Tier-0 Colab smoke check, 15-minute queue/gate tick, worktree cleanup, smart-glasses perf audit, and morning review digest. | Post entries from `schedules` to `http://127.0.0.1:<DAEMON_PORT>/v1/schedules` with your local bearer token, or review and import selectively. |
| `skills/` | Nine agnostic starter agent skills (`command-words`, `work-queue`, `create-improvement-loop`, `review-lessons`, `sleepytime`, `sync-memory`, `update-field-guide`, `deploy`, `tail-logs`), each with a `SKILL.md` template free of personal paths or org names. | Copy the skill folders you want into your agent skills directory (for example `<YOUR_WORKSPACE>/.agents/skills/`) and replace `<...>` placeholders. |

## Starter Skills (`skills/`)

| Skill | Purpose |
| --- | --- |
| `skills/command-words/SKILL.md` | Delegates operator shorthand command definitions to a live local reference file instead of hardcoding them. |
| `skills/work-queue/SKILL.md` | Reads a bounded view of a live local work queue (via MCP or CLI) before picking or summarizing tasks. |
| `skills/create-improvement-loop/SKILL.md` | Blueprint for registering and running a 24/7 `fw-daemon` continuous improvement loop with RAG, pacing, and stall breakers. |
| `skills/review-lessons/SKILL.md` | Lists pending Coach Loop L2 lessons and enforces explicit operator confirmation before `approve` or `reject`. |
| `skills/sleepytime/SKILL.md` | Overnight handoff routine: surfaces pending human-only approvals once, then logs silent overnight progress to `collab.md`. |
| `skills/sync-memory/SKILL.md` | Keeps a canonical repo memory directory and a tool's local auto-loaded context mirror byte-identical. |
| `skills/update-field-guide/SKILL.md` | Refreshes a standalone HTML field guide in place from bounded read-only repo, PR, and gate summaries. |
| `skills/deploy/SKILL.md` | Generic Cloudflare Worker deploy workflow: defaults to staging, verifies account ID, and gates production on human sign-off. |
| `skills/tail-logs/SKILL.md` | Streams live Cloudflare Worker logs (`wrangler tail`) for staging or production debugging. |

## Quick Setup

1. **Customize placeholders:** Replace `<ORG>/<REPO>`, `<SKILL_DIR>`, `<WORKTREE_ROOT>`, `<LOCAL_DAEMON_PORT>`, `<YOUR_WORKSPACE>`, `<YOUR_PROJECT>`, and `<THREAD_ID>` with your own environment values. Keep live configs and tokens out of version control.
2. **Test the native hooks.** Follow the [guard test](../../docs/hooks.md#register-and-test) before enabling the client registrations.
3. **Register autopilot schedules (optional):**
   Start `fw-daemon` with `daemon_http` and `daemon_schedules` enabled in `<SKILL_DIR>/config.json`, then submit each schedule object in `schedules.example.json` to `POST /v1/schedules`. Note that templates default to `"status": "paused"` so nothing runs unattended until you activate them.

   The Tier-0 check requires an active Colab endpoint. Compare its daily reply with `["skip","recheck","recheck","recheck"]`. It probes model behavior on fixed examples without reading live repositories. For live observations, pass `--observed-tag owner/repo=v2` (alias of `--observed-release`) to `tools/research_dedup.py` or supply `tag` in candidate JSON.
4. **Verify privacy before committing local docs:**
   ```sh
   python -X utf8 -m unittest tests/test_oss_privacy_guard.py
   ```
   To guard against your own private org, project, or host names without committing them to a public repo, create a gitignored `.fleet-watch/local-privacy-patterns.json` (or set `FW_PRIVACY_PATTERNS_FILE=/path/to/patterns.json`) with `literals`, `patterns`, and/or `word_digests`.
