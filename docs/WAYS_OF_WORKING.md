# Orbis / Fleet Watch — Ways of Working, Templates & User Rules

This document defines the standing engineering principles, user-facing product rules, safety invariants, and ready-to-use templates for building in Orbis (`AriJaeKim/orbis`). Every contributor (human or agent) and every continuous improvement loop validates changes against these rules.

---

## 1. Core Values & Long-Term Viability

1. **Long-term viability over shortcuts.** Never take the easy route for speed or convenience — always choose the design that best serves **usefulness, scalability, understandability, integrity, and transparency**. Prefer clean root-cause architecture and durable contracts over quick patches or bolt-on workarounds.
2. **Holistic planning over artificially bounded lists.** When creating roadmaps, backlogs, or task lists, map the complete end-to-end picture — architecture, UX, edge cases, integrations, observability, and long-term maintenance — rather than capping lists to an arbitrary count or only quick wins. Sequence execution into clean milestones without hiding or dropping the deeper work.
3. **Integrity, transparency, honesty, and empathy** across every decision, tool, UI panel, and error message.
4. **Zero fake or simulated telemetry.** Never fabricate metrics, progress, or status. If a reading is missing, offline, or unverified, report it plainly as **unknown** — never report an unknown value as `0`.
5. **Full visibility and user consent.** Every configuration, schedule, RAG source, and safety policy must be inspectable in plain JSON/UI. Auto-updaters and background automation must be opt-in or one-click removable; zero hidden telemetry.
6. **Plain user-facing copy.** Never expose internal wave labels, temporary branch/PR numbers, commit SHAs, or agent codenames in end-user UI strings or Human PR summaries.

---

## 2. Product & UX Rules

### Configurable = Editable + Custom-Creatable
Anything in Orbis that is configurable **must** be both directly editable and allow users to create their own custom entries in-app — never read-only or preset-locked. This applies to:
- Continuous Improvement Loops and 24/7 Autopilot Loops
- Schedules and cadence rules
- Providers (built-in and custom endpoints)
- RAG engines, indexed roots, and exclusion rules
- Hooks, Skills, and Custom Scripts
- Pace / Token profiles (including pre-reset burn windows)
- Safety rules and approval policies

### Safe Defaults & Responsive UX
- New features ship behind safe defaults; destructive or irreversible actions require explicit confirmation.
- Every web UI edit must preserve both Dark and Light themes, desktop and mobile layouts, and zero broken scripts.
- HTML previews must pass daemon validation (`/v1/preview/html/validate`) and render inside a strict sandbox (`sandbox="allow-scripts"`, `referrerpolicy="no-referrer"`).

---

## 3. Code & Architecture Standards

- **Memory safety:** Use `#![forbid(unsafe_code)]` by default. Where platform FFI requires `unsafe`, isolate it behind a safe Rust interface and document each block's safety assumptions in a `// SAFETY:` comment. See the [boot clock](../rust/crates/fw-core/src/boot_clock.rs) for examples on Windows, Linux and Apple platforms.
- **No magic numbers:** Never write unexplained numeric literals (timeouts, limits, thresholds, intervals, ports, weights, byte caps). Always declare clearly named constants with units and intent (e.g., `CLAUDE_PRE_RESET_BURN_WINDOW_MINS`, `MAX_PAGE_BYTES`).
- **Fail closed at untrusted boundaries:** Validate all HTTP inputs (`#[serde(deny_unknown_fields)]`), file paths (canonicalize, reject traversal and reparse/symlinks where required), MIME types (magic-byte sniffing via `html_render_safety`, never trust extensions), and subprocess arguments (`windows_spawn` verbatim quoting on Windows; reject `\r`, `\n`, `\0`, `%` for batch shims).
- **Bounded resources:** Cap request bodies, file reads, log buffers, history rings, and SQLite maintenance slices.
- **Smallest coherent change:** Reuse existing helpers and crates instead of duplicating logic. Pin new dependencies and verify licenses before adopting third-party code.
- **Behavioral tests:** Prefer behavioral assertions over implementation-detail mocks. Every bug fix or wiring PR includes focused regression tests covering the live call path.

---

## 4. Third-Party OSS Reuse & Licensing

- Audit upstream licenses **before** copying or porting code (MIT / Apache-2.0 / BSD-3-Clause only).
- Preserve upstream copyright notices in `NOTICE`, credit projects in `THANKS.md`, and add a top-of-file attribution comment (`Portions derived from <org/repo> (MIT License, ...)`).
- **Never** copy trademarks, wordmarks, logos, or brand trade dress; rename all user-facing identifiers to Orbis.

---

## 5. Git, PR, Review & Gate Workflow

1. **Isolated worktrees:** Develop in dedicated git worktrees outside the user's primary `Documents` workspace (e.g., `~/orbis-wt/<task>`), branched from `origin/dev`.
2. **Draft PRs first:** Open PRs as drafts targeting `dev`, using the PR template below. Never push directly to `dev` or `main`.
3. **Exact-head verification:** Run affected unit tests and `python -I -B -X utf8 tools/verify.py --suite core` at the exact PR head SHA. Update the PR body whenever the head or base moves.
4. **Risk-tiered review:**
   - **High-risk PRs** (install/update/release/rollback, hooks, destructive pruning, delivery/lock/gate safety, APK/IPA signing, security/auth/migrations) require independent blind dual review (`ACCEPT`/`REVISE` with severity, `file:line`, and rationale).
   - **Routine low-risk PRs** require an independent single review at the exact head SHA.
5. **Merge & post-merge hygiene:** Merge only through the verified merge script (`neon_merge.py <pr> --base dev --dry-run`, then live). After merge, verify remaining open PRs for conflicts and dispatch rebases immediately.
6. **Headless local installs:** Back up live binaries and `index.html` with dated `.bak-*` files before hot-swapping, record rollback SHAs, spawn zero visible windows, and respect host RAM ceilings (`<= 90%`, `<= 2` heavy local jobs).

---

## 6. Templates

### 6.1 PR Description Template

```markdown
## Human

- **What:** Plain-English summary of what changed and why.
- **Players:** Who is affected (desktop users, mobile users, daemon operators, contributors).
- **Risk:** Low / Medium / High and what could go wrong.
- **Undo:** How to revert cleanly.
- **Checks:** Plain-English summary of what was tested and verified.

## AI

- Head: `<exact 40-char commit sha>`
- Regression: PASS at `<exact 40-char commit sha>` (`<exact command>`, `<counts>`)
- Callers checked: `<list of live callers, routes, and schemas verified>`
```

### 6.2 Design Doc Template

```markdown
# <Feature Title>

## Goal
One paragraph explaining the user outcome and why it matters.

## Non-Goals
Explicit boundaries so scope does not creep.

## Design & Live Wiring
- Data model & named constants (no magic numbers)
- Live entrypoints (HTTP routes, MCP tools, daemon ticks, UI panels)
- Editable & custom-creatable configuration surface

## Safety, Privacy & Failure Modes
- Untrusted input validation & fail-closed behavior
- Excluded paths / secrets handling
- Rollback & recovery behavior

## Verification Plan
- Unit/integration behavioral tests
- Live smoke checks
```

### 6.3 Rust Module Template (`fw-core` / `fw-daemon`)

```rust
//! Short module purpose.
//!
//! (Optional) Portions derived from <upstream> (<License>).
#![forbid(unsafe_code)]

/// Named constants with explicit units and intent (no magic numbers).
pub const EXAMPLE_LIMIT_BYTES: usize = 64 * 1024;
```

### 6.4 Continuous Improvement Loop Template

```json
{
  "name": "<Loop Name>",
  "category": "custom",
  "cadence": { "kind": "interval", "interval_secs": 21600 },
  "provider": "auto",
  "status": "active",
  "prompt": "Audit <scope> against docs/WAYS_OF_WORKING.md. Report concrete file:line violations with severity and smallest coherent fix."
}
```

---

## 7. Continuous Enforcement

Orbis includes a built-in **Design Cohesiveness & Ways-of-Working Auditor** continuous improvement loop (editable and custom-creatable in the Loop Editor) that periodically inspects recent commits, UI surfaces, routes, and docs against Sections 1–6 above and surfaces concrete findings or follow-up PRs.
