# Orbis UI design guide

> Historical implementation notes. For the native binaries and current setup, see [Orbis setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/ui-design-guide.md)

> **Canonical Source of Truth (RAG-Indexed):** Query this document via Orbis RAG (`doc_index.py` / `/v1/rag/probe`) **before** creating any new UI element, adding a control, or relocating a widget. Every page, section, DOM ID, CSS token, component primitive, and Rust `fw-daemon` API binding is cataloged below.

## Mobile release workflows

Keep Main Console and Subs easy to switch between. Use the First-Glance Agents sheet for a compact status view, expose long-press thread actions through an accessible control, and keep microphone and attachment actions adjacent to the composer. Show the selected Auto-mode route and allow editing supported task categories.

## 2. Design Tokens & Visual System

Use these design tokens as reference values. Reuse the styles in the target client when a corresponding token exists.

### 2.1 Surface Ladder (Obsidian Charcoal Default)
| Token | Value | Usage |
|---|---|---|
| `--bg` / `--bg-well` | `#07080A` | Root viewport canvas, chat backdrop |
| `--bg-shell` | `#0E0F12` | Top bar, bottom nav, sidebars, modal backdrop surface |
| `--bg-card` | `#14161A` | Primary cards, panels, composer pill, dialog containers |
| `--bg-raised` | `#1B1E24` | Nested rows, input wells, secondary pills, subagent cards |
| `--bg-hover` | `#21252D` | Hover/active interactive surface state |

### 2.2 Borders, Hairlines & Elevation
| Token | Value | Usage |
|---|---|---|
| `--line` | `rgba(255, 255, 255, 0.07)` | Default card/section hairline |
| `--line-strong` | `rgba(255, 255, 255, 0.13)` | Interactive controls, inputs, pill borders |
| `--line-focus` | `rgba(255, 255, 255, 0.24)` | Focus rings & active chip outlines |
| `--inset-top` | `inset 0 1px 0 rgba(255, 255, 255, 0.06)` | Top anodized glass highlight on cards |
| `--inset-keycap` | `inset 0 1px 0 rgba(255,255,255,0.07), inset 0 -1px 0 rgba(0,0,0,0.45)` | Tactile action buttons |

### 2.3 Typography & Ink Hierarchy
| Token | Value | Usage |
|---|---|---|
| `--font-sans` | `-apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter", "Segoe UI", Roboto, sans-serif` | Body copy, headings, labels, chat prose |
| `--font-mono` | `ui-monospace, "SF Mono", "JetBrains Mono", Menlo, Consolas, monospace` | Metrics, SHAs, percentages, tags, timestamps, code |
| `--ink` | `#EDEFF2` | Primary text, headings, chat replies |
| `--ink-2` | `#98A0AD` | Secondary copy, descriptions, snippets |
| `--ink-3` | `#636B78` | Muted metadata, timestamps, placeholders |

### 2.4 Semantic & Hardware LED Accents
| Token | Hex | Soft Fill (`*-soft`) | Border (`*-line`) | Meaning |
|---|---|---|---|---|
| `--accent` | `#5A8DEE` | `rgba(90, 141, 238, 0.13)` | `rgba(90, 141, 238, 0.36)` | Primary action, active tab, running agent/gate |
| `--ok` | `#34B37E` | `rgba(52, 179, 126, 0.12)` | `rgba(52, 179, 126, 0.32)` | Healthy, live, passed, under-pace headroom |
| `--amber` | `#E89B3C` | `rgba(232, 155, 60, 0.12)` | `rgba(232, 155, 60, 0.32)` | Warning, step-down, starting, pending review |
| `--danger` | `#E05252` | `rgba(224, 82, 82, 0.12)` | `rgba(224, 82, 82, 0.34)` | Stop/hold, failed gate, destructive action, stop button |
| `--violet` | `#9A7DF0` | `rgba(154, 125, 240, 0.12)` | `rgba(154, 125, 240, 0.34)` | Colab GPU / Orbis / AI routing highlight |

### 2.5 Spacing, Density & Mechanical Craft (Anti-AI-Slop Standards)
Grounded in **Linear / Raycast mechanical precision**, **Edward Tufte data-ink ratio**, **Nielsen Norman progressive disclosure**, and **WCAG 2.2 AA**:
- **Strict 4px / 8px spacing grid:** Snap all padding, margins, and gaps to named constants (`4px`, `8px`, `12px`, `16px`, `24px`) — zero arbitrary fractional offsets or magic numbers.
- **Micro-borders over drop shadows:** Use crisp `1px` tonal borders (`var(--line)`) and hairline dividers instead of heavy drop shadows or nested rounded boxes.
- **Monochrome + 1 semantic accent:** No decorative purple/blue ambient gradients, floating glass blobs over empty space, or multi-hue washes. Color signals state only (`--ok`, `--amber`, `--danger`, `--accent`).
- **Kill redundant card grids for tabular data:** Render PRs, CORE gate runs, schedules, worktrees, lessons, and Tailscale peer lists as scannable, sortable, 1-line-per-row dense lists (`6–10px` vertical padding) with inline status LEDs and hover actions — never repetitive 3-line card grids.
- **Zero emoji decor & generic filler copy:** Use crisp SVG micro-icons (`14–16px`, `1.5px` stroke) and concise operational telemetry copy.
- **Instrument-panel numerals:** Apply `font-variant-numeric: tabular-nums` on every percentage, count, latency, SHA, port, and timestamp so live updates never jitter horizontally.
- **Explicit WCAG 2.2 AA focus & contrast:** Enforce a `2px` high-contrast `:focus-visible` ring on every interactive control, `>=4.5:1` body contrast, and `>=3:1` control contrast across all themes (Glass default, Obsidian, High-Contrast, Warm Paper Light).
- **Snappy motion (`80–120ms`):** All drawers, accordions, and hover transitions run in `80–120ms` with `prefers-reduced-motion` honored; zero sluggish eases.

### 2.6 Tufte-Grade Data Visualization (Zero Chartjunk)
- **Inline sparklines:** Word-sized SVG sparklines (7-day burn trajectory vs even-pace reference line) inline beside provider percentages instead of bulky gauge cards.
- **Small multiples:** Aligned same-scale (`0–100%`) small multiples for multi-provider comparison (Claude, Codex, Gemini, Colab, Local LLM) so anomalies pop in `<3s`.
- **Bullet graphs for resource envelopes:** Render `fw-daemon` RAM (smart-glasses target `<15 MB`), system RAM, VRAM, and disk footprint as compact Tufte bullet graphs (current bar + target tick + warning/critical bands).
- **Strict zero-baseline & honest `Unknown`:** All bar/area charts start at `0`; unknown/stale telemetry renders as `—` / `Unknown` with tooltip reason — NEVER `0` or fake bars.
- **CORE Gate Timeline Waterfall:** Compact horizontal duration waterfall (pass/fail color-coded, exact test counts, click to inspect failing receipt).
- **RAG Corpus Breakdown Strip:** Single-row proportional stacked bar + tabular breakdown (repos, languages, vector collections, files, chunks, vectors, MB on disk, freshness age) with a live `Re-index` action.

### 2.7 Interaction, Keyboard & Live Performance Craft
- **Global Command Palette (`Ctrl+K` / `⌘K`):** Sub-50ms fuzzy command palette executing real actions (`Switch Project`, `Search Threads (RAG)`, `Start/Stop Colab`, `Toggle Tailscale Sharing`, `Jump to Safety`, `Run CORE Drain`).
- **Keyboard-first navigation:** `↑`/`↓` row traversal (`<50ms` detail updates), `Enter` to open, `Esc` to dismiss modals/drawers, and `g` chords (`g c` Chats, `g p` Project, `g o` Orbis, `g f` Fleet).
- **Optimistic toggles with rollback:** Every toggle (`fleet_sharing`, safety hooks, schedules, provider pacing) updates immediately with a pending state and rolls back with an actionable toast if the `POST`/`PATCH` fails.
- **Non-blocking per-row probes:** Read-only actions like `Test Connection` use one in-flight probe per provider with a bounded timeout (`<=5s`) and late-result suppression — never a single global busy lock.
- **Real-time SSE delta updates & virtualization:** Drive live lists from `/v1/events/stream` SSE deltas (zero polling flicker or scroll-jump) and virtualize lists `>50` rows to stay locked at 60fps.
- **Consistent empty, loading & error states:** Geometry-matched skeleton rows during load and actionable error banners (`Retry`, `Check Daemon`, `View Logs`) instead of raw JSON or ad-hoc spinners.
- **Sticky contextual action bar:** No orphan floating buttons overlapping content; consolidate view actions into each section's header toolbar.

### 2.8 Responsive Layout Breakpoints
- **Mobile (`<768px`):** Single-column stack, fixed bottom 4-tab bar, full-width pill composer, slide-over thread drawer, touch targets `>=32px` (preferred `40px` for primary actions).
- **Tablet (`768px..1023px`):** 2-column card grids on `Project` and `Fleet`; collapsible left thread sidebar on `Chats`.
- **Desktop (`>=1024px`):** Persistent collapsible left thread rail (`260px–300px`) + centered readable chat column (`max-width: 820px`) on `Chats`; 12-column CSS Grid (`repeat(12, minmax(0, 1fr))`) on `Project` and `Fleet`.
- **Wide (`>=1360px`):** Optional right inspector drawer on `Chats` for live subagent/tool drill-down without leaving the conversation.

---

### 2.9 Glass cards and tab selection in the web console

In `web/index.html`, use the shared `.panel` or `.card` class for a new content card. Transparent and Ultra Clear resolve the fill through `--u-card` and the backdrop filter through `--u-surface-blur`. The theme sets both values. Keep page containers such as `.app-main` clear so adjacent cards have their own visible edges.

Fleet and Monitor use `.sub-tabs > .sub-tab` for section navigation. Apply `.is-active` to the current section. Its fill uses `--u-thumb`, and its border and heavier label distinguish it from the other tabs. Drawers and sheets use their own surface rules to keep text legible above the cards.

When changing either primitive, inspect the computed card fill and backdrop filter in Standard, Transparent and Ultra Clear. Switch between two sections and check that the selected appearance follows the tab in dark, light and high-contrast themes.

## 3. Component Primitives & Reuse Rules

Before creating a new component, reuse these existing primitives:

| Primitive | CSS Class / Element | Behavior & Accessibility |
|---|---|---|
| **Panel / Card** | `.panel`, `.quota-card`, `.overview-prov-card` | Rounded dark glass surface with `1px solid var(--line)`, `--inset-top`, optional `data-min-id` minimize toggle |
| **Pill Action Button** | `.mini-btn`, `.mini-btn.is-accent` | Compact `26px–32px` pill button (`border-radius: 999px`); always `type="button"` unless form submit |
| **Primary Keycap CTA** | `.keycap-btn`, `.keycap-btn.is-accent` | Tactile send / confirm / deploy buttons |
| **Hardware Toggle Switch** | `<button class="hw-toggle" role="switch" aria-checked="true|false">` | Binary on/off controls for safety hooks, autopilot loops, connectors, and modular blocks |
| **Status LED** | `<span class="led ok|accent|amber|danger|muted">` | 7–8px live indicator dot; pulses when `running`/`starting` |
| **Tag / Badge** | `<span class="tag mono ok|accent|amber|danger">` | Compact inline status, count, model, or score badge |
| **Meter Bar** | `.meter-track` > `.meter-fill` + optional `.meter-tick` | Quota, CU, and RAM bars; `.is-unknown` renders neutral hatched/muted full bar (never 0%) |
| **Pill Select** | `<select class="tool-select">` | Pace mode (`Auto`/`Burn`/`Catch-Up`/`Slow`/`Hold`), GPU tier (`T4`/`L4`/`A100`), project/ad-hoc selectors |
| **Modal / Sheet** | `<dialog>` via `showModal()` | Automatically integrates with mobile Back-button history stack (`__fwBackPatched`) |
| **Toast** | `showToast(message)` | Transient bottom feedback for live writes, errors, and state transitions |

---

## 4. Information Architecture: 4-Tab Navigation

The previous 5-tab bar (`Overview`, `Project`, `Orbis`, `Safety`, `Fleet`) consolidates into **4 focused tabs**:

| Position | Tab Label | `data-tab` | Purpose |
|---|---|---|---|
| **1 (Default)** | **Chats** | `chats` *(migrated from `overview`)* | T3-inspired chat workspace: active conversation, thread list + **Thread Conversation RAG** search, pill composer, inline subagent cards, floating `agents | queue` pill |
| **2** | **Project** | `project` *(migrated from `quotas`)* | Project-scoped engineering workspace: project switcher, workspace files/git, **Open PRs**, **CORE Gate Queue**, **Feature Request Bucket / Backlog**, **Regression Suites**, and **Design Docs** |
| **3 (Center)** | **Orbis** | `constellation` | Live 3D/2D orbital fleet visualizer & topology map with node inspection |
| **4** | **Fleet** | `fleet` | All infrastructure, compute, devices, autopilot loops, connectors, and **Safety & Guardrails** (absorbed from `Safety` tab) organized into clear collapsible sections |

---

## 5. Page-by-Page Blueprint & Element Relocation Map

### 5.1 Tab 1: `Chats` (Replaces `Overview`)
- **Primary Canvas:**
  - Active thread header (thread title, project badge, source connector badge e.g. `Native` / `T3 Code`, Clear/Handoff button, New Chat `+` button).
  - Borderless dark Markdown message stream with inline subagent execution cards (`[SUBAGENT]` / `[HOOK]` / `[DONE]` drill-down) and collapsible Live Execution Console drawer when needed.
  - Floating `agents | queue` pill when work is active (opens Threads & Subagents sheet).
  - Single-line pill composer (`#composerSlotSimple` / `#composerSlotPro` unified into `#chatComposerSlot`) pinned at bottom.
- **Thread Sidebar / Drawer:**
  - **Thread Conversation RAG Search** (`#fwTiSearchInput` -> `/v1/rag/threads/search`) searching all threads, messages, and delegate summaries across native & enabled connectors.
  - Filter chips: `All` | `Running` | `Completed` | `Scheduled` + connector filter (`All Sources` | `Native` | `T3 Code` | `Claude Code` | `Codex` | `Antigravity`).
  - Thread list sorted by recent activity; click opens thread directly in the main chat canvas.

### 5.2 Tab 2: `Project` (Workspace, PRs, Gates, Backlog & Regression)
Dedicated sections (scrollable, collapsible via `data-min-id`):
1. **Project Header & Workspace:** Active project selector, repo branch/git status, workspace file explorer (`/v1/workspace/*`), Project Design Docs (`/v1/projects/{id}/design-doc`).
2. **Open PRs (`#overviewOpenPrsPanel` relocated here):** Live open PR list with head SHA, review status, mergeability, and CI state.
3. **CORE Gate Queue (`#overviewGateQueuePanel` relocated here):** Active running/queued gate entries, pass/fail receipts, and worker count.
4. **Feature Request Bucket & Backlog (`#backlogPanel` relocated here):** Per-project Ad-Hoc feature requests (`/v1/feature-requests`), priority queue, and one-tap dispatch to Chats.
5. **Regression Suites & Auto-Checks:** Regression summary (`/v1/regression/summary`), pass/fail counts, and auto-generated regression checks on bug fixes.

### 5.3 Tab 3: `Orbis` (3D/2D Constellation)
- Full-bleed live orbital visualizer (`#tab-constellation`) showing providers, local/Colab GPU nodes, devices, schedules, watchdog, and active firing links.
- Tapping any node opens its live detail/control drawer (e.g., tapping `Colab GPU` shows live CU balance + Start/Stop controls; tapping a provider shows pace/quota).

### 5.4 Tab 4: `Fleet` (Compute, Devices, Schedules, Connectors & Absorbed Safety)
Organized into **6 clean, anchored sections** (each toggleable/collapsible):
1. **System Status & Guidance:** Relocated `#simpleStatusCard`, `#proGuidanceCard`, `#proKpiCard`, and `#simpleTempoCard` / `#newGuidedCard` (live status headline, KPI strip, Safe/Fast tempo rocker).
2. **Providers & Compute:** Relocated `#overviewProvidersSlotSimple` / `#overviewProvidersSlotPro` (Claude, Codex, Gemini, **Colab (CLB)** with live CU balance + **▶ Start Colab / ■ Stop Colab** + GPU tier `T4`/`L4`/`A100`, Local Qwen4/Ollama), pace mode selectors, and Maximize Usage / Token Economics (`/v1/token-economics`).
3. **Devices, Agents & Reviews:** Relocated `#defaultFleetHubPanel` (connected devices, Tailscale status `/v1/tailscale/status`, active agents, pending reviews) + existing Fleet device cards.
4. **24/7 Autopilot Loops & Custom Schedules:** Integral Orbis recurring loops (toggleable & editable in place) separated cleanly from custom user-created scheduled prompts (`/v1/schedules`).
5. **Thread & Service Connectors:** Agnostic opt-in connector switches (`t3-code`, `claude-code`, `codex`, `antigravity`, `custom-jsonl`, plus messaging/work-tracker connectors) — all `enabled: false`, `read_only: true`, `redact_on_ingest: true` by default.
6. **Safety & Guardrails *(Absorbed from `Safety` Tab)*:**
   - **Simple / Default (`data-mode="default"|"vibe"`):** The 3 plain-English hardware switches (`#simpleSafeFiles` `protectFiles`, `#simpleSafeDeploy` `confirmLive`, `#simpleSafeSecrets` `redactSecrets`) inside a dedicated **Safety & Guardrails** card in `Fleet`.
   - **Engineer / Complex (`data-mode="engineer"|"complex"`):** Full hook & policy matrix (`#proSafeFiles`, `#proSafeDeploy`, `#proSafeSecrets`, destructive FS guard, production deploy gate, secret redactor, standing grants SHA verification, OSS privacy guard status).
   - **Optional Companion (`#companionCard` — Mika):** Relocated to an opt-in collapsible card at the bottom of `Fleet` (or toggleable in Customize).

### 5.5 Complete Element Relocation Table (Zero Orphaned Widgets)
| Current DOM ID / Block | Old Tab | New Tab | New Section |
|---|---|---|---|
| `#composerSlotSimple` / `#composerSlotPro` | Overview | **Chats** | Bottom-pinned single-line pill composer |
| `#fwThreadInspectorDialog` + `#fwTiSearchInput` | Modal from Overview | **Chats** | Left Thread Sidebar / Drawer + Floating `agents \| queue` pill |
| Live Execution Console | Overview | **Chats** | Embedded inline subagent cards + collapsible console drawer |
| `#overviewOpenPrsPanel` (`openPrs`) | Overview | **Project** | Open PRs |
| `#overviewGateQueuePanel` (`gateQueue`) | Overview | **Project** | CORE Gate Queue |
| `#backlogPanel` (`backlog`) | Overview | **Project** | Feature Request Bucket & Backlog |
| `#simpleStatusCard` / `#proGuidanceCard` (`statusBanner`) | Overview | **Fleet** | Section 1: System Status & Guidance |
| `#proKpiCard` (`kpiStrip`) | Overview | **Fleet** | Section 1: System Status & Guidance |
| `#simpleTempoCard` / `#newGuidedCard` (`tempoCard`) | Overview | **Fleet** | Section 1: System Status & Guidance |
| `#overviewProvidersSlotSimple` / `#overviewProvidersSlotPro` (`providerBlocks`) | Overview | **Fleet** | Section 2: Providers & Compute |
| `#defaultFleetHubPanel` (Devices, Agents, Reviews) | Overview | **Fleet** | Section 3: Devices, Agents & Reviews |
| `#companionCard` (Mika) | Overview | **Fleet** | Section 6 (opt-in collapsible card) |
| `#tab-safety` (`#simpleSafe*`, `#proSafe*`, hook matrix) | Safety *(removed tab)* | **Fleet** | Section 6: Safety & Guardrails |

---

## 6. Rust `fw-daemon` API Contract Map (UI -> Backend)

All UI elements bind strictly to Rust `fw-daemon` routes (cookie `fw_session` on same-origin `:8444` or `Authorization: Bearer <token>`):

| UI Feature / Section | Endpoint(s) | Method(s) |
|---|---|---|
| Live Telemetry Snapshot | `/v1/live`, `/api/live`, `/v1/dashboard/snapshot` | `GET` |
| Threads & Messages | `/v1/threads`, `/v1/threads/{id}`, `/v1/threads/{id}/messages`, `/v1/threads/{id}/clear` | `GET`, `POST` |
| **Thread Conversation RAG Search** | `/v1/rag/threads/search`, `/api/rag/threads/search` | `GET`, `POST` |
| Live Prompt Execution | `/v1/prompt`, `/v1/harness/prompt` | `POST` |
| Delegated Subagents | `/v1/delegates`, `/v1/delegates/{id}`, `/v1/delegates/{id}/logs`, `/v1/delegates/{id}/cancel` | `GET`, `POST` |
| **Colab Control & Live Pacing** | `/v1/colab/status`, `/v1/colab/start`, `/v1/colab/stop`, `/v1/colab/settings`, `/v1/colab/pacing` | `GET`, `POST`, `PATCH` |
| Toggles, Pace Modes & Safety Hooks | `/v1/toggles`, `/api/toggles`, `/v1/providers/pacing-mode` | `GET`, `POST`, `PATCH` |
| Feature Request Bucket (Ad-Hoc) | `/v1/feature-requests`, `/v1/feature-requests/{id}` | `GET`, `POST`, `PATCH`, `DELETE` |
| 24/7 Autopilot Loops & Schedules | `/v1/schedules`, `/v1/schedules/{id}`, `/v1/schedules/{id}/run` | `GET`, `POST`, `PATCH`, `DELETE` |
| Workspace, Git & Design Docs | `/v1/workspace/tree`, `/v1/workspace/file`, `/v1/workspace/git`, `/v1/projects/{id}/design-doc` | `GET`, `PUT` |
| Regression & Tailscale Status | `/v1/regression/summary`, `/v1/tailscale/status` | `GET` |
| Code/Doc RAG Probe | `/v1/rag/contents`, `/v1/rag/probe` | `GET` |
| Live SSE Stream | `/v1/events/stream` | `GET` (SSE) |

The Colab card and both pacing routes use the same UTC month. Each installed warm profile needs a readable budget ledger with a YYYY-MM period_id (or period) and nonnegative spent CUs. A previous month contributes no spend. An unresolved active reservation, a failed read or no current ledger holds dispatch. Only dated daily_date and daily_spent pairs establish daily use. The bar shows consumption and its label can exceed 100%.

Bank is the monthly planning allowance. Available shows the provider balance when present, otherwise the remaining planning allowance. Spent comes from current ledgers and reservations come from active commitments. Dispatch headroom subtracts reservations from the lower of available and remaining planning CUs. Unknown amounts stay blank or display ?unknown?.

---

## 7. Pre-Flight Checklist for Creating or Modifying Any UI Element

1. **Query RAG first:** Search `docs/ui-design-guide.md` for the target tab, section, CSS tokens, and existing primitives before writing HTML/CSS/JS/TSX.
2. **Place in the right home:**
   - Chat / thread / composer / inline subagent UX -> **Chats**
   - Repo / PRs / CORE gate / backlog / regression / design docs -> **Project**
   - 3D/2D topology -> **Orbis**
   - Compute / Colab / quotas / devices / schedules / connectors / safety -> **Fleet**
3. **Reuse tokens & primitives:** Use `--bg-*`, `--ink-*`, `--line*`, `.panel`, `.mini-btn`, `.hw-toggle`, `.tag`, `.led`, `.meter-track`. Never invent one-off colors or break Glass consistency.
4. **Preserve 4-mode & mobile parity:** Verify `default`, `vibe`, `engineer`, and `complex` modes at both mobile (`390px`) and desktop (`1280px+`) widths.
5. **Enforce `Unknown != 0%` and redaction:** Missing telemetry shows `Unknown`; all user/thread previews pass through redaction.
6. **Verify live deploys safely:** Back up `personal-live/index.html` before edits, run `node --check` on edited script blocks, and verify HTTP `200` on loopback `:39180` / Tailscale `:8444`.

---

## 8. Continuous Design Improvement Loop

This design guide is a **living, versioned specification** designed to improve continuously as Orbis evolves:

1. **Research Ingestion:** Every UI/UX/accessibility/performance finding from Orbis's recurring Online Research & Competitor Efficiency loops (`online-research-log.md`, `competitor-efficiency-log.md`, and `desktop-gui-refinement-queue.md`) that passes payoff-vs-effort review is distilled into a concrete, measurable rule in this guide (never vague prose).
2. **Measurable Quality Rubrics:** Each revision is evaluated against objective gates:
   - **Data Integrity:** Zero `Unknown -> 0%` coercions; 100% real `/v1/*` bindings; zero unredacted secrets.
   - **Visual Discipline:** Zero AI-slop violations (no decorative gradients, no orphan floating buttons, no repetitive card grids for tabular data, `tabular-nums` on all metrics, strict `4/8px` grid).
   - **Accessibility & Speed:** WCAG 2.2 AA contrast & `:focus-visible` rings, `<50ms` master-detail/palette response, `<120ms` transitions, mobile (`390x844`) + desktop (`1440x900`) parity, zero console errors.
3. **Automatic RAG Refresh:** After every edit to `docs/ui-design-guide.md`, re-run [Archived command](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/ui-design-guide.md#L245) so the RAG server immediately serves the updated rules, tokens, and page map to all orchestrators, subagents, and UI builders.
4. **Feedback & Audit Cadence:** User screenshots, friction reports (e.g., empty filter dead-ends, missing controls, stale telemetry), and automated Playwright/Vitest visual-regression failures feed directly back into the next guide revision and corresponding UI PR.

*Guide Revision:* `v1.1` (2026-12-09 — integrated 35-item Anti-AI-Slop / Linear-Raycast / Tufte / WCAG 2.2 AA research, 4-tab `Chats`/`Project`/`Orbis`/`Fleet` IA with absorbed `Safety`, and Continuous Design Improvement Loop).
