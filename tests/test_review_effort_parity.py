"""Review effort must be decided the same way by the daemon and by tools/review_brief.py.

fw-daemon's review_process.rs reads VECTORS_JSON from this file and runs the same cases.
"""
from __future__ import annotations

import json
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from tools import review_brief  # noqa: E402

RUST_SOURCE = ROOT / "rust/crates/fw-daemon/src/review_process.rs"
CONSTANTS = (
    "DEFAULT_EFFORT",
    "DELTA_RECHECK_EFFORT",
    "DELTA_RECHECK_MAX_COMMITS",
    "DELTA_RECHECK_MAX_FILES",
    "DELTA_RECHECK_MAX_CHANGED_LINES",
)
VECTORS_JSON = """
[
  {"prev": null, "head": "b", "ancestor": true, "commits": 1, "files": 1, "lines": 1, "expect": ["high", false, "initial_review"]},
  {"prev": "", "head": "b", "ancestor": true, "commits": 1, "files": 1, "lines": 1, "expect": ["high", false, "initial_review"]},
  {"prev": "  ", "head": "b", "ancestor": true, "commits": 1, "files": 1, "lines": 1, "expect": ["high", false, "initial_review"]},
  {"prev": "b", "head": "b", "ancestor": false, "commits": 0, "files": 0, "lines": 0, "expect": ["low", true, "unchanged_head"]},
  {"prev": " b ", "head": "b", "ancestor": false, "commits": 0, "files": 0, "lines": 0, "expect": ["low", true, "unchanged_head"]},
  {"prev": "b", "head": " b ", "ancestor": false, "commits": 0, "files": 0, "lines": 0, "expect": ["low", true, "unchanged_head"]},
  {"prev": "a", "head": "b", "ancestor": false, "commits": 1, "files": 1, "lines": 1, "expect": ["high", false, "non_linear_history"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 0, "files": 1, "lines": 1, "expect": ["high", false, "missing_delta_commits"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 1, "files": 0, "lines": 0, "expect": ["low", true, "targeted_delta_recheck"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 5, "files": 10, "lines": 400, "expect": ["low", true, "targeted_delta_recheck"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 6, "files": 10, "lines": 400, "expect": ["high", false, "delta_exceeds_recheck_bounds"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 5, "files": 11, "lines": 400, "expect": ["high", false, "delta_exceeds_recheck_bounds"]},
  {"prev": "a", "head": "b", "ancestor": true, "commits": 5, "files": 10, "lines": 401, "expect": ["high", false, "delta_exceeds_recheck_bounds"]}
]
"""


class ReviewEffortParityTests(unittest.TestCase):
    def test_thresholds_match_the_daemon(self) -> None:
        source = RUST_SOURCE.read_text(encoding="utf-8")
        for name in CONSTANTS:
            found = re.findall(rf"const {name}: [^=]+= ([^;]+);", source)
            self.assertEqual(len(found), 1, name)
            self.assertEqual(json.loads(found[0]), getattr(review_brief, name), name)

    def test_decisions_match_the_shared_table(self) -> None:
        for case in json.loads(VECTORS_JSON):
            with self.subTest(case=case):
                got = review_brief.recommend_effort(
                    prev_head_sha=case["prev"],
                    head_sha=case["head"],
                    prev_head_is_ancestor=case["ancestor"],
                    commit_count=case["commits"],
                    changed_files=case["files"],
                    changed_lines=case["lines"],
                )
                self.assertEqual([got.effort, got.delta_recheck, got.reason], case["expect"])

    def test_the_daemon_runs_the_same_table(self) -> None:
        source = RUST_SOURCE.read_text(encoding="utf-8")
        self.assertIn('include_str!("../../../../tests/test_review_effort_parity.py")', source)


if __name__ == "__main__":
    unittest.main()
