# Orbis ↔ T3 Code Bidirectional Integration Design

## Goal
Enable **Orbis** (`fw-daemon`, `fw-mcp`, web/mobile/desktop UI) and **T3 Code** to work together seamlessly as complementary tools — sharing usage/quota truth, avoiding duplicate worktree/git collisions, and letting threads in either environment invoke and inspect work in the other.

## Non-Goals
- Replacing T3 Code's desktop app or rebranding T3 assets/trademarks.
- Storing credentials or upstream OAuth tokens in shared plaintext configs.
- Running two competing schedulers over the same worktree without a lease.

---

## Architecture Overview

### 1. T3 Code → Orbis (MCP + Loopback HTTP)
- **Deferred MCP tool surface:** Register `fw-mcp` in T3 Code (via `t3_mcp_server_update`) using Orbis's deferred tool exposure core (`mcp_tool_exposure`, keeping tool discovery under the 10 KB inline result budget).
- **Capabilities exposed to T3 threads:**
  - Read live multi-provider pacing, burn-mode status, and pre-reset burn windows.
  - Create, pause, edit, or trigger Orbis 24/7 Autopilot & Continuous Improvement Loops (`/v1/schedules*`).
  - Query Orbis's PC-wide / project-scoped RAG index (`/v1/rag/*`).
  - Inspect or hand off tasks to Orbis threads and delegates (`/v1/threads*`, `/v1/delegates*`).

### 2. Orbis → T3 Code (Interop, Quota Sync & Thread Handoff)
- **Unified quota & cost truth:** Orbis's `t3_quota.rs` and `usage_merge.rs` deduplicate native + WSL + T3 usage records (`physical_source_id` / `volume_id`) so pacing and pre-reset burn calculations reflect total real usage across both T3 and Orbis, while keeping unknown costs strictly `None` (never `$0`).
- **Session & thread discovery:** Orbis's incremental transcript reader (`fw-meters`) and optional T3 ACP/HTTP MCP bridge allow Orbis to inspect active T3 threads, surface them in the Orbis fleet overview, and hand off work to a T3 thread or linked environment when requested.
- **Shared project configuration:** Orbis reads both `orbis.json` and `t3.json` (`project_config.rs`) with identical command-approval fingerprints so worktree setup/settle scripts stay consistent across both tools.

### 3. Shared Safety & Coordination Contract
- **Worktree & checkout safety:** Coordinate git mutations and worktree cleanup through `workspace_lease` (shared/exclusive RW lock) and `shared_checkout_guard` so an Orbis loop never mutates or prunes a checkout actively used by a T3 thread.
- **Mode ceilings:** Enforce `dispatch_mode_limit` (`RuntimeMode` + `InteractionMode`) consistently so delegated children across the Orbis ↔ T3 boundary can never exceed their parent's or administrator's mode ceiling.
- **HTML & spawn parity:** Share `html_render_safety` and `windows_spawn` guarantees across both environments.

---

## Phased Rollout

- **Milestone 1 (Immediate):**
  - Register `fw-mcp` in T3 Code with deferred tool exposure (`wire-recovery-mcp-exposure`).
  - Expose Orbis pacing/schedules/RAG cleanly to T3 threads and keep `usage_merge` + `t3_quota` unified.
- **Milestone 2 (Next):**
  - Wire `workspace_lease` + `shared_checkout_guard` + `orbis.json`/`t3.json` config loader into `fw-daemon`.
  - Add `/v1/integrations/t3` status endpoint reporting live T3 bridge reachability, synced quota freshness, and active shared leases (honestly reporting `unknown` when T3 is offline).
- **Milestone 3 (Follow-up):**
  - Bidirectional thread handoff UI action ("Continue in T3" / "Continue in Orbis") preserving portable context handoff budgets (`handoff_budget`).

### Portable handoff v1

Choose **Export Handoff** in a saved thread's actions. Review the clipboard JSON before pasting it into an external editor as a prompt. To resume in Orbis, choose **Import Handoff**, paste the packet and select **Start new thread**. Import starts no run and grants no permissions. This is a manual exchange.

Both requests require daemon authentication. POST to `/v1/threads/:id/handoff` with `{}` (default target `t3`) or `{"target":"orbis"}`. POST the resulting JSON directly to `/v1/threads/import-handoff`. External producers can use the same format with source `t3` and target `orbis`.

- The envelope contains `schema_version` (1), `source`, `target`, `thread_id`, `title`, nullable `cwd` and `branch`, `truncated`, `summary`, `messages`, `deeplink_or_prompt`, `byte_len` and `token_estimate`. Paths and prompts are informational. Orbis threads have no stored checkout, so both checkout fields export as null.
- A retained clear summary precedes chronological `{role, content}` messages (user or assistant). No system instructions, run metadata or attachments transfer. Mark rolled-back runs with message metadata `status: "rolled_back"` and a shared `run_id`.
- Orbis counts the entire compact UTF-8 JSON packet, including both counters. Set `token_estimate` to `ceil(byte_len / 4)` and recalculate until stable. Import limits the raw body to 64,000 bytes and accepts `byte_len` from 1 to 64,000 with a matching token estimate. Whitespace, Unicode escapes and omitted null checkout fields can change the wire size. Import rejects unknown fields and does not require a byte-for-byte match with the Orbis encoding.

---

## Milestone 2 daemon contract

Both GET routes use the daemon's normal bearer or session authentication. Configure the HTTP usage provider with the daemon origin and `/v1/integrations/t3/quota-source`. An empty account list means no usable windows. A measured zero with a valid reset remains zero.

`/v1/integrations/t3` reports the local bridge TCP probe, available quota freshness, the latest usage scan timestamp and deduplicated session count, project summaries and in-process leases. A fresh source does not prove that a client consumed it. `syncConfirmed` stays null without a client acknowledgment. Offline or missing evidence yields unknown freshness or null data.

The daemon inspects allowlisted repositories and workspace roots. It prefers `orbis.json` over `t3.json`, checks the exact bytes against the skill directory's project trust store and reports trigger fingerprints without command text. Inspection neither grants command approval nor executes scripts.

At startup the daemon discovers `userdata/statev2.sqlite` under `T3CODE_HOME` (default `~/.t3`). Once discovered, inaccessible or incompatible state blocks mutation. Orbis refuses to open the database if it, a `-wal`, `-shm` or `-journal` sidecar, or any parent folder is a symlink, junction or other reparse point. To keep T3 data on another drive, point `T3CODE_HOME` at the real folder instead of linking to it. Managed worktree changes and subprocess delegates check active runs against canonical checkout paths. Local reservations cover the child lifetime. The external check is an admission snapshot. Preventing a new external run from starting after admission requires a lock shared by both processes.

### Thread reads

`GET /v1/integrations/t3/threads` and `GET /v1/integrations/t3/threads/{id}` read T3's local database. They never call T3's MCP server. All parameters below are optional, and a request without them keeps its original answer.

| Parameter | List | Thread | Meaning |
|---|---|---|---|
| `limit` | 1 to 100, default 100 | 1 to 100, default 10 | Page size |
| `offset` | yes | no | Rows to skip |
| `tail` | no | 1 to 100 | The newest messages |
| `before` or `before_id` | no | yes | Messages older than this message ID |
| `since_position` | no | yes | Messages newer than this message ID, oldest first |
| `view=summary` | empties `recent_outputs` | shortens long messages, omits traces | Smaller answer |

- Read older messages by passing `next_before_id` as `before_id` until it is null. Read newer ones by passing `next_since_position` as `since_position` until it is null. An unknown message ID returns 409 `cursor_expired`.
- `since_position` does not repeat a message that changed after it was read, for example one that was still streaming. Read the tail to see such edits.
- Saved threads that T3 no longer has are added to the first list page beyond its `limit`.

The daemon keeps recent answers in memory. Before each use it asks SQLite whether T3 has committed anything, and any commit discards every kept answer. Sends and transfers also discard them. The daemon closes the database when T3 goes offline and within 40 seconds of the last read. Saved copies of threads are parsed again only when their files change. Both routes return an `ETag`.

Consecutive sends and transfers reuse one authenticated T3 session for up to 40 seconds. The daemon checks the session before each use and discards it after any failure, a T3 restart or an emergency stop. It never repeats a tool call.

## Verification Plan
- Unit tests for `fw-mcp` deferred tool listing/search, `usage_merge` deduplication, and `workspace_lease` contention.
- Live loopback smoke test verifying T3 → `fw-mcp` tool call round-trip and `/v1/integrations/t3` offline/online honesty.
