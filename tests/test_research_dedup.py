import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


TOOL = Path(__file__).resolve().parents[1] / "tools" / "research_dedup.py"
SPEC = importlib.util.spec_from_file_location("research_dedup", TOOL)
research_dedup = importlib.util.module_from_spec(SPEC)
sys.modules["research_dedup"] = research_dedup
SPEC.loader.exec_module(research_dedup)


REPRESENTATIVE_LOG = """# Fleet Watch Online Research Log

## Run: 2026-11-29

### 1. Deferred MCP Tool Discovery & Progressive Disclosure
- **Focus:** Multi-agent orchestration & wake/handoff token efficiency (1, 4)
- **Effort:** M
- **Actionable next step:** Audit `tools/list` token counts across FW's `collab` and `fw` MCP servers; group rarely used admin/history tools behind a compact discovery or lazy-load surface and measure before/after live wake tokens.

### 2. External Artifact Handles ("Evidence Envelopes") for Heavy Wake & Tool Payloads
- **Focus:** Wake/handoff token efficiency (1)
- **Effort:** S
- **Actionable next step:** Enforce a byte/line cap on `collab_read`, `verify.py` summaries, and wake digest blocks; spill anything above the cap to a scratch receipt file and return `{summary, counts, receipt_path}`.

### 3. Windows Lock Hardening Against TOCTOU & Symlink/Junction Attacks (CVE-2025-68146) + Explicit DACLs
- **Focus:** Windows daemon/hook reliability & atomic file locking (3)
- **Effort:** S
- **Actionable next step:** Audit FW's lock helpers to ensure they pin patched `filelock` (or use `LockFileEx` with `O_CREAT|O_EXCL` / no-follow checks), reject symlink/junction lock targets, and store locks in a dedicated user-only directory.

## Run: 2026-12-03 (01:04 PST — Overnight)

### 1. `llama-server` Host-RAM Prefix Checkpointing (`--cache-ram`) & Windows WDDM Shared-VRAM Spill Guard
- **Date:** 2026-12-03
- **Focus:** `[Local LLM / Pacing]`
- **Effort:** S
- **Actionable next step:** Benchmark `--cache-ram 2048` alongside `-fa on -ctk q8_0 -ctv q8_0` on `bonsai_warm_server.py`, and add a lightweight WDDM shared-VRAM spill check to `bonsai_status` / pre-dispatch admission.

### Orchestrator Handoff (Overnight — Ready to Scope for Neon)
1. **Warm Bonsai `--cache-ram` + WDDM Shared-VRAM Spill Guard:** Should not be parsed as a numbered research item.

## Run 2026-12-03 06:04 PST (Overnight)
<!-- entry-id: fleet-watch-online-research-2026-12-03-0604-pst -->

### 1. Make required Codex hook failures block tool execution

- **Focus** `[Harness / Quota Watch]` · **Effort** `S`
- **Action** For the Codex 0.173.0 registration preview, check whether Fleet Watch's existing mandatory synchronous `PreToolUse` guards can emit `onFailure: block`. Scope the setting to those guards and check CLI and T3 registration separately. In an isolated harness, use an inert tool and simulate a missing helper, timeout, unusable hook output, and a working check.
- **Measure** Require zero tool executions across the three failed checks and one successful execution with the working check.

### 2. Keep an interrupted Antigravity quota probe from refreshing the meter

- **Focus** `[Harness / Quota Watch]` · **Effort** `S`
- **Action** Replay `finished_reason` values `print_timeout`, `interrupted`, and `error` against the existing `gemini_meter.py` JSON parser. Treat a probe carrying one of those reasons as incomplete even if its payload has quota groups. Route it through the existing fallback or stale path and honor the current backoff.
- **Measure** In an offline replay with three incomplete fixtures and two successful controls, require zero fresh meter updates from incomplete results.

### 3. Surface Claude login expiry in the existing readiness check

- **Focus** `[FW]` · **Effort** `S`
- **Action** Read Claude Code's optional `loginExpiresAt` from Fleet Watch's existing `claude auth status --json` result. Show an advisory when the expected expiry falls within the next scheduled unattended window. Keep the reported sign-in status authoritative and show unknown for absent or malformed expiry values.

### Orchestrator Handoff

1. **Antigravity meter replay (`S`).** Not a numbered `###` entry.

## Run 2026-12-03 07:04 PST (Overnight)
<!-- entry-id: fleet-watch-online-research-2026-12-03-0704-pst -->

### 1. Mark capped Bonsai results incomplete

- **Focus** `Local LLM / Pacing` · **Effort** `S`
- **Action** In `bonsai_mcp_server.py`, use the existing `finish_reason` when reporting completion to structured-result consumers. For `length`, preserve the partial text and usage for inspection and mark the result incomplete even when the text parses as JSON. Leave retry decisions with the caller under existing pacing.

### 2. Preserve Claude error subtypes in worker telemetry

- **Focus** `Harness / Quota Watch` · **Effort** `S`
- **Action** In `usage_agent_events.py`, make terminal-event classification honor Claude’s explicit result subtype alongside `is_error`, using the strict Feature Lane receipt as the reference. Preserve the error subtype and any reported usage when an error payload has exit code zero or inconsistent flags. Treat missing subtype as unknown when success cannot be established.

## Run 2026-12-03 16:04 PST
<!-- entry-id: fleet-watch-online-research-2026-12-03-1604-pst -->

### 1. Cap Antigravity probe output before buffering

- **Focus** `[Harness / Quota Watch]` | **Effort** `M`
- **Action** Apply the Antigravity meter’s existing 4 MiB stdout ceiling while reading the subprocess, and cap retained stderr separately. Drain both pipes concurrently. On overflow, use the existing tree teardown and return a distinct failure without refreshing the quota sample.

### 2. Discard Codex quota samples that straddle an account switch

- **Focus** `[Harness / Quota Watch]` | **Effort** `S`
- **Action** Replay account changes between the meter’s `account/read` and `account/rateLimits/read` calls. Reject observations after an intervening auth-change notification. Test whether one final `account/read` with `refreshToken:false` is needed for same-mode switches, comparing any returned identity only in memory.

### 3. Update Fleet Watch document search rows incrementally

- **Focus** `[FW]` | **Effort** `M`
- **Action** Pilot deleting and inserting only the affected `doc_index` FTS5 rows inside the existing chunk transaction. Cover root replacement as well as file changes. Keep a full rebuild for initial repair or schema migration. Today a changed file can trigger a rebuild of every FTS row.

### 4. Isolate cache effects in Bonsai regression trials

- **Focus** `[Local LLM / Pacing]` | **Effort** `S`
- **Action** In one admitted 16K Bonsai benchmark, replay fixed-seed, temperature-zero review fixtures serially with request-level `cache_prompt:false` and with ordinary warm reuse on a controlled slot. Keep both trials on the same build, template, and context. Compare verdicts and parsed fields as well as generated text.
"""


class ResearchDedupTest(unittest.TestCase):
    def setUp(self):
        self.entries = research_dedup.parse_research_log(REPRESENTATIVE_LOG)
        self.index = research_dedup.ResearchDedupIndex(self.entries, top_k=3)

    def test_parse_research_log_handles_both_action_formats_and_ignores_handoffs(self):
        self.assertEqual(len(self.entries), 13)
        self.assertEqual(self.entries[0].run, "Run: 2026-11-29")
        self.assertIn("tools/list", self.entries[0].action)
        self.assertEqual(
            self.entries[4].entry_id,
            "fleet-watch-online-research-2026-12-03-0604-pst",
        )
        self.assertEqual(
            self.entries[-1].heading,
            "Isolate cache effects in Bonsai regression trials",
        )
        for entry in self.entries:
            self.assertNotIn("Orchestrator Handoff", entry.heading)
            self.assertTrue(entry.action)

    def test_exact_normalized_action_and_heading_duplicates_caught_locally(self):
        # Exact action with different punctuation, backticks, casing, and smart quotes.
        cand_action = research_dedup.Candidate(
            index=0,
            heading="Different heading for FTS5 incremental updates",
            action=(
                "Pilot deleting and inserting ONLY the affected doc_index FTS5 rows "
                "inside the existing chunk transaction! Cover root replacement as well "
                "as file changes; keep a full rebuild for initial repair or schema "
                "migration. Today a changed file can trigger a rebuild of every FTS row."
            ),
        )
        dec_action = self.index.evaluate(cand_action)
        self.assertEqual(dec_action.status, "duplicate")
        self.assertEqual(dec_action.reason, "exact_action")
        self.assertFalse(dec_action.needs_semantic_check)
        self.assertIsNotNone(dec_action.matched_entry)
        self.assertEqual(
            dec_action.matched_entry.heading,
            "Update Fleet Watch document search rows incrementally",
        )

        # Exact normalized heading with reworded action.
        cand_heading = research_dedup.Candidate(
            index=1,
            heading="  Mark Capped Bonsai Results Incomplete! ",
            action="Return incomplete status whenever llama-server stops on token cap.",
        )
        dec_heading = self.index.evaluate(cand_heading)
        self.assertEqual(dec_heading.status, "duplicate")
        self.assertEqual(dec_heading.reason, "exact_heading")
        self.assertFalse(dec_heading.needs_semantic_check)

    def test_high_overlap_paraphrase_resolved_locally_as_duplicate(self):
        cand = research_dedup.Candidate(
            index=0,
            heading="Ignore incomplete Antigravity quota probes",
            action=(
                "Replay finished_reason values print_timeout, interrupted, and error "
                "against the existing gemini_meter.py JSON parser. Treat probes carrying "
                "those reasons as incomplete even if the payload includes quota groups, "
                "routing through the existing fallback or stale path with current backoff."
            ),
        )
        dec = self.index.evaluate(cand)
        self.assertEqual(dec.status, "duplicate")
        self.assertEqual(dec.reason, "high_overlap")
        self.assertFalse(dec.needs_semantic_check)
        self.assertIsNotNone(dec.matched_entry)
        self.assertIn("Antigravity quota probe", dec.matched_entry.heading)

    def test_ambiguous_candidate_returns_top_k_closest_priors_for_semantic_review(self):
        # Moderate overlap with the FTS5 incremental update entry: not an exact/high-overlap
        # duplicate, but close enough to require semantic confirmation with top-K priors.
        cand = research_dedup.Candidate(
            index=0,
            heading="Incremental SQLite FTS5 indexing for changed doc_index files",
            action=(
                "Avoid full FTS5 index rebuilds on single-file edits in doc_index by "
                "updating only modified document rows inside the transaction."
            ),
        )
        dec = self.index.evaluate(cand)
        self.assertEqual(dec.status, "ambiguous")
        self.assertEqual(dec.reason, "semantic_review_needed")
        self.assertTrue(dec.needs_semantic_check)
        self.assertIsNone(dec.matched_entry)
        self.assertGreaterEqual(len(dec.closest_priors), 1)
        self.assertLessEqual(len(dec.closest_priors), 3)
        self.assertEqual(
            dec.closest_priors[0].heading,
            "Update Fleet Watch document search rows incrementally",
        )

    def test_distinct_actions_never_auto_rejected(self):
        distinct_candidates = [
            research_dedup.Candidate(
                index=0,
                heading="Add Tailscale ACL health probe for remote Colab tunnels",
                action=(
                    "Verify that Tailscale serve routes reject non-tailnet peers before "
                    "opening an outbound Colab WebSocket bridge."
                ),
            ),
            research_dedup.Candidate(
                index=1,
                heading="Compress weekly SQLite archive snapshots with zstd",
                action=(
                    "Rotate closed telemetry archives older than 30 days into zstd "
                    "compressed files and verify SHA-256 checksums before pruning."
                ),
            ),
            research_dedup.Candidate(
                index=2,
                heading="Pin GitHub Actions checkout versions by full commit SHA",
                action=(
                    "Replace floating major tags in workflow YAML files with immutable "
                    "40-character commit SHAs and run an offline pin-check linter."
                ),
            ),
            research_dedup.Candidate(
                index=3,
                heading="Add keyboard shortcut cheat-sheet modal to tray UI",
                action=(
                    "Expose a read-only hotkey overlay in the desktop tray window listing "
                    "pause, resume, and status refresh bindings."
                ),
            ),
        ]
        report = self.index.prefilter(distinct_candidates)
        self.assertEqual(report.local_duplicates, 0)
        for dec in report.decisions:
            self.assertNotEqual(dec.status, "duplicate")

    def test_representative_20_candidate_replay_achieves_at_least_50pct_reduction(self):
        # 20 labeled candidates:
        # - 6 exact/normalized duplicates (expected: local duplicate)
        # - 2 high-overlap paraphrases (expected: local duplicate)
        # - 4 moderate paraphrases / related-topic ambiguous cases (expected: ambiguous, top-1 matches prior)
        # - 8 distinct new proposals (expected: never duplicate; majority local distinct)
        labeled = [
            # Exact / normalized duplicates (6)
            (
                "dup",
                "Cap Antigravity probe output before buffering",
                "Apply the Antigravity meter's existing 4 MiB stdout ceiling while reading the subprocess, and cap retained stderr separately. Drain both pipes concurrently. On overflow, use the existing tree teardown and return a distinct failure without refreshing the quota sample.",
            ),
            (
                "dup",
                "Discard Codex quota samples that straddle an account switch",
                "Replay account changes between the meter's account/read and account/rateLimits/read calls. Reject observations after an intervening auth-change notification. Test whether one final account/read with refreshToken:false is needed for same-mode switches, comparing any returned identity only in memory.",
            ),
            (
                "dup",
                "Reworded title for Claude login expiry",
                "Read Claude Code's optional loginExpiresAt from Fleet Watch's existing claude auth status --json result. Show an advisory when the expected expiry falls within the next scheduled unattended window. Keep the reported sign-in status authoritative and show unknown for absent or malformed expiry values.",
            ),
            (
                "dup",
                "Preserve Claude error subtypes in worker telemetry",
                "Make terminal event classification honor Claude explicit result subtype alongside is_error.",
            ),
            (
                "dup",
                "Deferred MCP Tool Discovery & Progressive Disclosure",
                "Lazy load rarely used collab and fw MCP tools behind a compact router.",
            ),
            (
                "dup",
                "Reworded title for cache_prompt trial",
                "In one admitted 16K Bonsai benchmark, replay fixed-seed, temperature-zero review fixtures serially with request-level cache_prompt:false and with ordinary warm reuse on a controlled slot. Keep both trials on the same build, template, and context. Compare verdicts and parsed fields as well as generated text.",
            ),
            # High-overlap paraphrases (2)
            (
                "dup",
                "Block tool execution on mandatory Codex hook failures",
                "For the Codex 0.173.0 registration preview, check whether Fleet Watch existing mandatory synchronous PreToolUse guards emit onFailure: block. Scope the setting to those guards and check CLI and T3 registration separately. In an isolated harness, use an inert tool to simulate a missing helper, timeout, unusable hook output, and a working check.",
            ),
            (
                "dup",
                "Spill heavy wake payloads to evidence envelope files",
                "Enforce a byte/line cap on collab_read, verify.py summaries, and wake digest blocks; spill anything over the cap to a scratch receipt file and return {summary, counts, receipt_path}.",
            ),
            # Ambiguous paraphrases / close-topic proposals (4)
            (
                "ambig",
                "Incremental FTS5 updates for doc_index edits",
                "Update only affected doc_index FTS5 rows in the chunk transaction instead of rebuilding the whole FTS5 table on single-file edits.",
            ),
            (
                "ambig",
                "Treat length-capped Bonsai completions as partial",
                "Check finish_reason in bonsai_mcp_server.py and mark length-truncated JSON responses incomplete while retaining partial text and usage.",
            ),
            (
                "ambig",
                "Detect WDDM shared VRAM spill in bonsai_warm_server.py",
                "Add a WDDM shared-VRAM spill telemetry check to bonsai_status alongside --cache-ram benchmarking on bonsai_warm_server.py.",
            ),
            (
                "ambig",
                "Verify Codex account identity across rate limit reads",
                "Reject Codex quota meter readings when an account switch notification occurs between account/read and rateLimits/read.",
            ),
            # Distinct new proposals (8)
            (
                "distinct",
                "Add zstd compression for archived JSONL telemetry logs",
                "Compress rotated telemetry JSONL logs older than 14 days using zstd and verify checksums prior to cleanup.",
            ),
            (
                "distinct",
                "Pin GitHub workflow actions to immutable 40-char SHAs",
                "Audit .github/workflows YAML files and replace floating major version tags with full commit SHAs.",
            ),
            (
                "distinct",
                "Export Prometheus histograms for PR merge queue latency",
                "Record time from PR draft-ready to merge completion in a local histogram file for weekly bottleneck charts.",
            ),
            (
                "distinct",
                "Validate UTF-8 BOM absence in PowerShell generated scripts",
                "Add a pre-commit check rejecting UTF-8 BOM prefixes in Python and JSON config files to prevent parser errors.",
            ),
            (
                "distinct",
                "Add dry-run diff preview to worktree hygiene pruner",
                "Show candidate stale branches and disk savings before removing orphaned directories during hygiene runs.",
            ),
            (
                "distinct",
                "Cache git merge-base lookups across multi-PR status sweeps",
                "Memoize merge-base SHA queries within a single preflight invocation to cut redundant git subprocess spawns.",
            ),
            (
                "distinct",
                "Verify Tailscale funnel exposure stays disabled on host",
                "Run a periodic read-only tailscale status check confirming no local inference port is exposed publicly.",
            ),
            (
                "distinct",
                "Track peak disk IOPS during parallel unittest execution",
                "Sample Windows PerfMon disk queue length during CI runs to detect storage saturation on NVMe drives.",
            ),
        ]
        self.assertEqual(len(labeled), 20)

        candidates = [
            research_dedup.Candidate(index=i, heading=h, action=a)
            for i, (_, h, a) in enumerate(labeled)
        ]
        report = self.index.prefilter(candidates)

        self.assertEqual(report.total_candidates, 20)
        for (expected, _, _), dec in zip(labeled, report.decisions):
            if expected == "dup":
                self.assertEqual(
                    dec.status,
                    "duplicate",
                    f"Expected local duplicate for candidate {dec.index}: {dec.heading}",
                )
            elif expected == "ambig":
                self.assertIn(
                    dec.status,
                    ("ambiguous", "duplicate"),
                    f"Known paraphrase should not slip to distinct: {dec.heading}",
                )
                self.assertTrue(dec.closest_priors)
            elif expected == "distinct":
                self.assertNotEqual(
                    dec.status,
                    "duplicate",
                    f"Distinct candidate auto-rejected: {dec.heading}",
                )

        # >=50% reduction in candidates requiring paid semantic review.
        self.assertGreaterEqual(report.reduction_pct, 50.0)
        self.assertLessEqual(report.needs_semantic_check, 10)

        semantic_payload = report.semantic_candidates()
        self.assertEqual(len(semantic_payload), report.needs_semantic_check)
        for item in semantic_payload:
            self.assertLessEqual(len(item["closest_priors"]), 3)

    def test_edge_cases_empty_log_empty_candidate_and_invalid_thresholds(self):
        empty_index = research_dedup.ResearchDedupIndex([])
        dec_empty_log = empty_index.evaluate(
            research_dedup.Candidate(0, "New idea", "Do something new.")
        )
        self.assertEqual(dec_empty_log.status, "distinct")
        self.assertEqual(dec_empty_log.reason, "empty_log")
        self.assertFalse(dec_empty_log.needs_semantic_check)

        dec_blank = self.index.evaluate(research_dedup.Candidate(0, "   ", ""))
        self.assertEqual(dec_blank.status, "ambiguous")
        self.assertEqual(dec_blank.reason, "empty_candidate")
        self.assertTrue(dec_blank.needs_semantic_check)

        with self.assertRaises(ValueError):
            research_dedup.ResearchDedupIndex(self.entries, top_k=0)
        with self.assertRaises(ValueError):
            research_dedup.ResearchDedupIndex(
                self.entries, ambiguous_threshold=0.8, duplicate_threshold=0.5
            )

    def test_cli_json_semantic_only_and_text_modes_and_error_handling(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            log_path = tmp_dir / "online-research-log.md"
            log_path.write_text(REPRESENTATIVE_LOG, encoding="utf-8")

            cand_path = tmp_dir / "candidates.json"
            cand_path.write_text(
                json.dumps(
                    [
                        {
                            "heading": "Cap Antigravity probe output before buffering",
                            "action": "Cap stdout at 4 MiB and stderr separately.",
                        },
                        {
                            "heading": "Incremental SQLite FTS5 indexing for doc_index",
                            "action": (
                                "Update only affected doc_index FTS5 rows inside the "
                                "existing chunk transaction on file edits."
                            ),
                        },
                        {
                            "heading": "Compress rotated telemetry logs with zstd",
                            "action": "Archive JSONL logs older than 30 days with zstd.",
                        },
                    ]
                ),
                encoding="utf-8",
            )

            env = {**os.environ, "PYTHONIOENCODING": "utf-8"}

            # Default JSON mode
            res = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-X",
                    "utf8",
                    str(TOOL),
                    "--log",
                    str(log_path),
                    "--candidates",
                    str(cand_path),
                    "--top-k",
                    "2",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                env=env,
                check=False,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            payload = json.loads(res.stdout)
            self.assertEqual(payload["prior_entries_count"], 13)
            self.assertEqual(payload["total_candidates"], 3)
            self.assertEqual(payload["local_duplicates"], 1)
            self.assertEqual(payload["local_distinct"], 1)
            self.assertEqual(payload["needs_semantic_check"], 1)
            self.assertGreaterEqual(payload["reduction_pct"], 66.0)
            self.assertEqual(len(payload["semantic_candidates"]), 1)
            self.assertLessEqual(
                len(payload["semantic_candidates"][0]["closest_priors"]), 2
            )

            # --semantic-only mode
            res_sem = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-X",
                    "utf8",
                    str(TOOL),
                    "--log",
                    str(log_path),
                    "--candidates",
                    str(cand_path),
                    "--semantic-only",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                env=env,
                check=False,
            )
            self.assertEqual(res_sem.returncode, 0, res_sem.stderr)
            sem_list = json.loads(res_sem.stdout)
            self.assertEqual(len(sem_list), 1)
            self.assertIn("doc_index", sem_list[0]["action"])

            # --text mode with inline --candidate
            res_txt = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-X",
                    "utf8",
                    str(TOOL),
                    "--log",
                    str(log_path),
                    "--candidate",
                    "Mark capped Bonsai results incomplete :: Return partial text on length.",
                    "--text",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                env=env,
                check=False,
            )
            self.assertEqual(res_txt.returncode, 0, res_txt.stderr)
            self.assertIn("DUPLICATE (exact_heading)", res_txt.stdout)

            # Missing log returns exit code 2
            res_missing = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-X",
                    "utf8",
                    str(TOOL),
                    "--log",
                    str(tmp_dir / "missing.md"),
                    "--candidate",
                    "Test",
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                env=env,
                check=False,
            )
            self.assertEqual(res_missing.returncode, 2)
            self.assertIn("research log not found", res_missing.stderr)


if __name__ == "__main__":
    unittest.main()
