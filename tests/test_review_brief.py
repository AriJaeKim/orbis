"""Unit tests for tools/review_brief.py against real temporary git repositories."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "tools" / "review_brief.py"
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools import review_brief  # noqa: E402


class ReviewBriefTests(unittest.TestCase):
    @classmethod
    def git(cls, *args):
        return subprocess.check_output(
            ["git", *args],
            cwd=cls.repo,
            env=cls.env,
            timeout=15,
        ).decode("utf-8").strip()

    @classmethod
    def write_and_commit(cls, message, files):
        for rel, content in files.items():
            target = cls.repo / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8")
        cls.git("add", ".")
        cls.git("commit", "--quiet", "-m", message)
        return cls.git("rev-parse", "HEAD")

    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.repo = Path(temp.name)
        cls.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        cls.env.update(
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_AUTHOR_NAME="Fixture",
            GIT_COMMITTER_NAME="Fixture",
            GIT_AUTHOR_EMAIL="fixture@example.com",
            GIT_COMMITTER_EMAIL="fixture@example.com",
        )
        cls.git("init", "--quiet", "--initial-branch=main", "--template=")
        cls.base_sha = cls.write_and_commit(
            "base commit",
            {
                "src/billing_engine.py": (
                    "def compute_invoice_total(items):\n"
                    "    return sum(items)\n"
                ),
                "src/checkout_flow.py": (
                    "from src.billing_engine import compute_invoice_total\n\n"
                    "def finalize_order(items):\n"
                    "    return compute_invoice_total(items)\n"
                ),
                "src/reports/monthly_invoice_summary.py": (
                    "from src.billing_engine import compute_invoice_total\n"
                    "total = compute_invoice_total(items)  # 円\n"
                    "taxed = compute_invoice_total(items, tax_rate=0.1)\n"
                ),
                "src/large_fixture.txt": "line\n",
            },
        )
        cls.r1_sha = cls.write_and_commit(
            "feature commit",
            {
                "src/billing_engine.py": (
                    "def compute_invoice_total(items, tax_rate=0.0):\n"
                    "    subtotal = sum(items)\n"
                    "    return subtotal * (1.0 + tax_rate)\n"
                ),
            },
        )
        cls.r2_sha = cls.write_and_commit(
            "targeted r2 fix",
            {
                "src/billing_engine.py": (
                    "def compute_invoice_total(items, tax_rate=0.0):\n"
                    "    if tax_rate < 0:\n"
                    "        raise ValueError('tax_rate must be non-negative')\n"
                    "    subtotal = sum(items)\n"
                    "    return subtotal * (1.0 + tax_rate)\n"
                ),
            },
        )
        # Create a moved base branch with an unrelated upstream commit after base_sha.
        cls.git("switch", "--quiet", "-c", "moved-base", cls.base_sha)
        cls.moved_base_sha = cls.write_and_commit(
            "unrelated upstream commit",
            {
                "src/unrelated_upstream.py": "UPSTREAM_ONLY = True\n",
            },
        )
        # Create a sibling non-ancestor branch to simulate a force-push/rebase.
        cls.git("switch", "--quiet", "-c", "rebased", cls.base_sha)
        cls.rebased_sha = cls.write_and_commit(
            "rebased commit",
            {
                "src/billing_engine.py": (
                    "def compute_invoice_total(items, tax_rate=0.0):\n"
                    "    return sum(items) * (1.0 + max(tax_rate, 0.0))\n"
                ),
            },
        )
        cls.git("switch", "--quiet", "main")

    def run_cli(self, *args, expected_code=0):
        proc = subprocess.run(
            [sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), "--repo", str(self.repo), *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            env=self.env,
            timeout=30,
            check=False,
        )
        self.assertEqual(proc.returncode, expected_code, (proc.stdout, proc.stderr))
        return proc

    def test_full_brief_json_is_deterministic_and_discovers_callers(self):
        first = self.run_cli("--base", self.base_sha, "--head", self.r1_sha, "--format", "json")
        second = self.run_cli("--base", self.base_sha, "--head", self.r1_sha, "--format", "json")
        self.assertEqual(first.stdout, second.stdout)

        packet = json.loads(first.stdout)
        self.assertEqual(packet, review_brief.build_review_brief(
            repo=self.repo, base=self.base_sha, head=self.r1_sha,
        ))
        self.assertEqual(first.stdout, json.dumps(packet, sort_keys=True, separators=(",", ":")) + "\n")
        self.assertEqual(packet["schema_version"], 1)
        self.assertEqual(packet["mode"], "full")
        self.assertEqual(packet["recommended_effort"], "high")
        self.assertFalse(packet["delta_recheck"])
        self.assertEqual(packet["effort_reason"], "initial_review")
        self.assertEqual(packet["base_sha"], self.base_sha)
        self.assertEqual(packet["head_sha"], self.r1_sha)
        self.assertEqual(packet["diff_base_sha"], self.base_sha)
        self.assertEqual(packet["changed_files"], ["src/billing_engine.py"])
        self.assertIn("compute_invoice_total", packet["symbols_searched"])
        self.assertIn("billing_engine", packet["symbols_searched"])
        self.assertFalse(packet["diff_truncated"])

        caller_paths = {hit["path"] for hit in packet["callers"]}
        self.assertEqual(caller_paths, {"src/checkout_flow.py", "src/reports/monthly_invoice_summary.py"})
        caller_symbols = {hit["symbol"] for hit in packet["callers"]}
        self.assertIn("compute_invoice_total", caller_symbols)

    def test_grouped_callers_preserve_order_and_bounded_diff(self):
        packet = review_brief.build_review_brief(
            repo=self.repo, base=self.base_sha, head=self.r1_sha,
            max_caller_lines=6, max_diff_bytes=80,
        )
        expected = [(h["path"], h["line"], h["symbol"], h["text"]) for h in packet["callers"]]
        md = review_brief.render_markdown(packet)
        self.assertIn(f"- **Head SHA**: `{self.r1_sha}`\n", md)
        callers, diff = md.split("## Unified Diff\n\n")
        self.assertIn("[TRUNCATED: unified diff exceeded 80 bytes", packet["unified_diff"])
        self.assertEqual(diff.encode(), f"```diff\n{packet['unified_diff']}```\n".encode())
        _, rows, notice, _ = callers.split("## Discovered Callers & Importers\n\n")[1].split("\n\n")
        self.assertEqual(notice, "_[TRUNCATED: showing 6 of 7 caller matches.]_")

        actual = []
        paths = []
        for row in rows.splitlines():
            if header := re.fullmatch(r"- `(.+)`", row):
                paths.append(header[1])
            else:
                hit = re.fullmatch(r"  - `(\d+)` \(`(\w+)`\): `(.*)`", row)
                self.assertIsNotNone(hit, row)
                actual.append((paths[-1], int(hit[1]), hit[2], hit[3]))
        self.assertEqual(paths, ["src/checkout_flow.py", "src/reports/monthly_invoice_summary.py"])
        self.assertEqual(actual, expected)
        flat = "\n".join(f"- `{p}:{n}` (`{s}`): `{t}`" for p, n, s, t in expected)
        self.assertLess(len(rows.encode()), len(flat.encode()))

    def test_delta_r2_mode_diffs_prev_head_to_head_and_recommends_low_effort(self):
        proc = self.run_cli(
            "--base", self.base_sha,
            "--head", self.r2_sha,
            "--prev-head", self.r1_sha,
            "--format", "json",
        )
        packet = json.loads(proc.stdout)
        self.assertEqual(packet["mode"], "delta_r2")
        self.assertEqual(packet["recommended_effort"], "low")
        self.assertTrue(packet["delta_recheck"])
        self.assertEqual(packet["effort_reason"], "targeted_delta_recheck")
        self.assertEqual(packet["base_sha"], self.base_sha)
        self.assertEqual(packet["prev_head_sha"], self.r1_sha)
        self.assertEqual(packet["diff_base_sha"], self.r1_sha)
        self.assertTrue(packet["prev_head_is_ancestor"])
        self.assertEqual(packet["commits_in_range"], 1)
        self.assertIn("tax_rate must be non-negative", packet["unified_diff"])
        self.assertNotIn("-def compute_invoice_total(items):", packet["unified_diff"])

    def test_delta_r2_falls_back_to_high_on_non_ancestor_history(self):
        proc = self.run_cli(
            "--base", self.moved_base_sha,
            "--head", self.rebased_sha,
            "--prev-head", self.r1_sha,
            "--format", "json",
        )
        packet = json.loads(proc.stdout)
        self.assertEqual(packet["mode"], "delta_r2")
        self.assertFalse(packet["prev_head_is_ancestor"])
        self.assertEqual(packet["recommended_effort"], "high")
        self.assertFalse(packet["delta_recheck"])
        self.assertEqual(packet["effort_reason"], "non_linear_history")
        self.assertEqual(packet["base_sha"], self.moved_base_sha)
        self.assertEqual(packet["diff_base_sha"], self.base_sha)
        self.assertEqual(packet["changed_files"], ["src/billing_engine.py"])
        self.assertNotIn("unrelated_upstream.py", packet["unified_diff"])
        self.assertIn("-    return sum(items)", packet["unified_diff"])

    def test_full_brief_uses_merge_base_when_base_branch_moved(self):
        proc = self.run_cli(
            "--base", self.moved_base_sha,
            "--head", self.r1_sha,
            "--format", "json",
        )
        packet = json.loads(proc.stdout)
        self.assertEqual(packet["mode"], "full")
        self.assertEqual(packet["base_sha"], self.moved_base_sha)
        self.assertEqual(packet["head_sha"], self.r1_sha)
        self.assertEqual(packet["diff_base_sha"], self.base_sha)
        self.assertEqual(packet["changed_files"], ["src/billing_engine.py"])
        self.assertNotIn("unrelated_upstream.py", packet["unified_diff"])

    def test_markdown_rendering_and_diff_truncation_notice(self):
        proc = self.run_cli(
            "--base", self.base_sha,
            "--head", self.r2_sha,
            "--prev-head", self.r1_sha,
            "--max-diff-bytes", "80",
            "--format", "markdown",
        )
        md = proc.stdout
        self.assertIn("# Blind Review Brief (Delta R2 Re-check)", md)
        self.assertIn("`low` (`targeted_delta_recheck`)", md)
        self.assertIn(f"`{self.r1_sha}..{self.r2_sha}`", md)
        self.assertIn("[TRUNCATED: unified diff exceeded 80 bytes", md)
        self.assertIn("src/checkout_flow.py", md)

    def test_rejects_flag_injection_and_missing_inputs(self):
        bad = self.run_cli("--base=--exec=evil", expected_code=2)
        self.assertIn("invalid base ref", bad.stderr)
        missing = self.run_cli(expected_code=2)
        self.assertIn("must specify either --base", missing.stderr)

    def test_pr_mode_uses_gh_metadata_and_output_file(self):
        fake_pr = {
            "number": 777,
            "title": "Demo PR",
            "url": "https://example.test/pr/777",
            "base_ref": "dev",
            "head_ref": "feat/demo",
            "base_oid": self.base_sha,
            "head_oid": self.r1_sha,
        }
        with mock.patch.object(review_brief, "_resolve_pr_metadata", return_value=fake_pr):
            packet = review_brief.build_review_brief(repo=self.repo, pr=777)
        self.assertEqual(packet["base_sha"], self.base_sha)
        self.assertEqual(packet["head_sha"], self.r1_sha)
        self.assertEqual(packet["pr"]["number"], 777)

    def test_recommend_effort_bounds(self):
        large = review_brief.recommend_effort(
            prev_head_sha="a" * 40,
            head_sha="b" * 40,
            prev_head_is_ancestor=True,
            commit_count=2,
            changed_files=2,
            changed_lines=review_brief.DELTA_RECHECK_MAX_CHANGED_LINES + 1,
        )
        self.assertEqual(large.effort, "high")
        self.assertFalse(large.delta_recheck)
        self.assertEqual(large.reason, "delta_exceeds_recheck_bounds")

        same = review_brief.recommend_effort(
            prev_head_sha="a" * 40,
            head_sha="a" * 40,
            prev_head_is_ancestor=True,
            commit_count=0,
            changed_files=0,
            changed_lines=0,
        )
        self.assertEqual(same.effort, "low")
        self.assertTrue(same.delta_recheck)
        self.assertEqual(same.reason, "unchanged_head")


if __name__ == "__main__":
    unittest.main()
