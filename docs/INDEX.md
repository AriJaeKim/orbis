# Orbis Documentation Index

Orbis documentation is organized into the four [Diataxis](https://diataxis.fr/) quadrants — **Tutorials**, **How-To Guides**, **Reference**, and **Explanation** — plus a historical **Archive** of retired pre-Rust notes.

- **New to Orbis?** Start with [Set up Orbis](SETUP.md) or try zero-key Demo mode (`fleet-watch demo`).
- **Looking up an endpoint, tool, or feature?** Check the generated [Architecture Map](ARCHITECTURE_MAP.md) and [Feature Catalog](FEATURE_CATALOG.md).

---

## Tutorials

Step-by-step onboarding, first-time setup, and quickstarts.

- [Set up Orbis](SETUP.md) — Install checksum-verified releases or build from source, run `fw-daemon`, verify health, and select a footprint profile.
- [Choose an installation](FIRST_INSTALL_CHOICE.md) — Decide between standalone operation and T3 Code integration during onboarding.
- [Configure agent clients](skill-sync.md) — Register `fw-mcp` and install `fw-hook-shim` modules in Claude Code, Codex, and Antigravity.
- [Native HTTP harness quickstart](HARNESS.md) — Send chat-completion prompts through `fw-daemon`'s OpenAI-compatible loopback harness (`POST /v1/harness/prompt`).
- [Installation status for agents](AGENT_INSTALL_JSON.md) — Verify binaries, provider configuration, and local API readiness via `fleet-watch doctor --json`.

---

## How-To Guides

Task-oriented procedures for operations, releases, peers, Colab, mobile testing, and troubleshooting.

### Operations, Releases & Rollback

- [Updates and rollback](UPDATES.md) — Verify SHA-256 checksums, check Ed25519-signed manifests offline, and roll back binaries.
- [Release checklist](RELEASE_CHECKLIST.md) — Synchronize package versions, run pre-tag gates, and validate cross-platform release artifacts.
- [Peer computers](PEER_NODES.md) — Pair daemons across machines over private HTTPS or Tailscale and dispatch cross-host work.
- [Colab and local LLM offload](COLAB_OFFLOAD.md) — Configure Colab runtime profiles, compute-unit admission, and local model offload.
- [Worktree hygiene](WORKTREE_HYGIENE.md) — Reclaim stale linked Git worktrees and Cargo build outputs across registered repositories.
- [Pinned packs and engine checksums](CONTENT_PINS.md) — Pin imported packs to commit SHAs and detect content digest changes.
- [Eval-gated experiments](EXPERIMENTS.md) — Create, configure, and record measured epochs for `/v1/experiments` studies.

### Agent Hooks, Workflows & Collaboration

- [Orbis hooks](hooks.md) — Install, configure, and troubleshoot `fw-hook-shim` guard, pacing, RAG, and handoff modules.
- [Hook opt-in and auto-clear](HOOKS_AUTOCLEAR.md) — Preview, enable, and back out advisory context-compaction and checkpoint hooks.
- [Collab MCP registration](COLLAB_MCP_REGISTER.md) — Plan and apply `collab` MCP server registration across local agent clients.
- [Uncertain collaboration delivery](COLLAB_UNCERTAIN_DELIVERY.md) — Inspect and reconcile unconfirmed channel deliveries without duplicate execution.
- [Delegate results and recovery](DELEGATES.md) — Request schema-checked structured results from `delegate_task` and recover interrupted runs.
- [Run an approved feature](FEATURE_WORKFLOW.md) — Operate disjoint feature worktrees with commit-bound verification and rollback steps.
- [Review packet](REVIEW_PACKET.md) — Build deterministic, diff-filtered pull-request review packets and risk-first views.
- [Search an earlier tool result](tool-receipts.md) — Retrieve compacted tool outputs by receipt ID inside recorded project threads.

### Mobile, Remote Access & Diagnostics

- [Remote desktop from your phone](REMOTE.md) — Connect a phone to a host PC over Tailscale and Remote Desktop.
- [Android phone test packet](ANDROID_PHONE_TEST.md) — Build and verify the offline Android companion APK on a physical device.
- [Android synthetic phone meter preview](PHONE_METER_PREVIEW.md) — Run the isolated `--sample` phone meter preview build.
- [Saved usage inputs](MCP_SAVED_INPUT_EVIDENCE.md) — Compare MCP usage outputs against `fleet-watch status --json` to diagnose stale readings.
- [Provider source availability](PROVIDER_SOURCE_CHECK.md) — Run credential-free `HEAD` reachability checks against provider status pages.

---

## Reference

Authoritative inventories, wire contracts, schemas, CLI/MCP surfaces, and meter rules.

### Generated System Inventories

- [Application Architecture Map](ARCHITECTURE_MAP.md) — Workspace crates, `/v1/*` HTTP operations, CLI commands, MCP tools, UI panels, and storage tables.
- [Feature Catalog](FEATURE_CATALOG.md) — Surface-by-surface capability inventory and live wiring scorecard (`Live & Wired` vs open gaps).
- [Internal Rust modules](INTERNAL_MODULES.md) — Compiled and tested `fw-daemon` / `fw-core` modules that currently have no production caller.

### API, Provider & Template Schemas

- [OpenAPI v1 specification](openapi.v1.json) and [v1 wire contracts](contracts/v1/) — Canonical HTTP route and payload schemas generated from `fw-contract`.
- [Provider registry schema](PROVIDERS_SCHEMA.md) — `config.json` `providers` contract (`schema_version: 1`), auth modes, endpoints, and meter bindings.
- [Provider capability probe template](PROVIDER_CAPABILITY_PROBE_TEMPLATE.md) — Schema v1 probe prompt and strict response validator (`fw_core::provider_capabilities`).
- [Model registry](MODEL_REGISTRY.md) — `/v1/models/registry` endpoints and `model_registry.json` record fields.
- [LLM work and capability templates](LLM_WORK_TEMPLATES.md) — Six normalized templates for ingestion, delegation, failover, change packets, blind reviews, and evaluations ([JSON schema](schemas/llm_work_templates.json)).
- [External connectors](CONNECTORS.md) — `NotificationSink` and `WorkTrackerSource` adapter contracts and configuration fields.
- [Custom Core v1 template](custom-core-template.md) — Template prompt for `GET /v1/cores/template` ([JSON schema](custom-core.schema.json)).

### MCP, Meters, Hooks & Licensing

- [Read-only Orbis MCP](mcp-read-only.md) — Tool schemas, allowlisted response fields, and freshness rules for usage and queue MCP tools.
- [Collab MCP server](collab-mcp.md) — Tool contracts, watermarks, and channel operations for `collab_*` and `lesson_*` MCP tools.
- [Usage meters](METERS.md) — Meter snapshot schemas, window selection, staleness thresholds, and locked CSV ledger recording.
- [Provider reset times](PACIFIC_FALLBACK.md) — Timestamp offset preservation and provider window matching rules.
- [Native hooks reference](HOOKS_PACK.md) — Hook event input payloads, module flags, and exit-code contracts.
- [Symbol index](SYMBOL_INDEX.md) — Local code symbol extraction rules, language support, and query outputs.
- [Phone meter transport](PHONE_METER_TRANSPORT.md) — Offline wire format, clock ordering, and integration gates for phone meter snapshots.
- [Queue delivery evidence](QUEUE_DELIVERY_EVIDENCE.md) — Pure classification states for disconnected queue delivery receipts.
- [Queue details](queue-field-report.md) and [Queue sections](queue-section-state-report.md) — Dashboard task field and status section references.
- [Licensing FAQ](LICENSING.md) — MIT open-source license terms and optional offline Ed25519 license verification behavior.

---

## Explanation

Architecture, pacing and routing design, multi-agent coordination models, and durability/performance audits.

### Architecture & Design Principles

- [Runtime architecture](ARCHITECTURE.md) — How `fw-daemon`, `fleet-watch`, `fw-mcp`, `fw-hook-shim`, and desktop/mobile surfaces fit together.
- [Executive overview](EXECUTIVE_OVERVIEW.md) — How local quota pacing, token cost visibility, and commit-bound gates govern agent work.
- [Ways of working](WAYS_OF_WORKING.md) — Engineering principles, verification gates, and reusable rule templates for multi-agent workflows.
- [T3 Code bidirectional integration](T3_ORBIS_INTEGRATION.md) — Shared quota deduplication, deferred MCP tool exposure, and thread handoff design.
- [UI design guide](ui-design-guide.md) — Visual hierarchy, theme tokens, typography, and layout principles across desktop and mobile web views.

### Pacing, Routing & Coordination

- [Provider pacing policy](PACING_POLICY.md) — How used quota is compared against elapsed reset windows to compute pace signals.
- [Work pacing advice](WORK_PACING_ADVICE.md) — Operational weekly-gap pacing bands, step-down verification windows, and orchestrator exemptions.
- [Provider quota and scheduling](PREWAKE_COST.md) — Headroom evaluation and cloud fallback considerations before waking scheduled tasks.
- [Dispatch router](DISPATCH_ROUTER.md) — Task-tier classification, provider eligibility, and quota-aware fallback design.
- [Dispatch gate](DISPATCH_GATE.md) — Pool admission thresholds, reopen hysteresis, and commit-bound gate enforcement.
- [Dispatch ledger](DISPATCH_LEDGER.md) — Durable tracking of active claims, exact heads, and verification receipts.
- [Local choice rule](LOCAL_SELECTION.md) — Deterministic intersection of user-approved and runtime-supported local model/effort pairs.
- [Local Fable token comparison](FABLE_PRICE_PROXY.md) — Methodology and limits of the illustrative API-price proxy in local transcript reports.
- [Agent collaboration protocol](COLLAB.md) — Append-only `agent-collab` channel design, checkout ownership, rotation, and SQLite archive indexing.
- [Coach lessons (L2.5)](COACH_LESSONS.md) — Verified lesson lifecycle, prompt-injection safeguards, and trace sanitization.

### Security, Isolation, Durability & Performance Audits

- [Restart durability audit](NANOCODE_DURABILITY_AUDIT.md) — Audit of daemon stores against atomic rename, crash window, SQLite WAL, and orphan lock recovery patterns.
- [Web UI performance audit](MOBILE_PERF_AUDIT.md) — Analysis of dashboard bundle size, main-thread style recalculation, and mobile load latency.
- [xMemory retrieval benchmark](XMEMORY_BENCHMARK.md) — Evaluation comparing flat hybrid FTS5/vector search against hierarchical decision trees.
- [Synthetic screen-reading boundary](SYNTHETIC_SCREEN_OBSERVATION.md) — Fail-closed isolation contract for synthetic percentage-parsing fixtures.

---

## Archive

- [Legacy Python documentation archive](archive/legacy-python/README.md) — Historical Python- and Tkinter-era implementation notes and unimplemented pre-cutover proposals superseded by native Rust `fw-daemon`.
