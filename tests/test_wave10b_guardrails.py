"""Tests for Wave 10B-2: mutation_spot_check, verify.py guardrail wiring, and web UI contract."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / "tools"
PYTHON = [sys.executable, "-I", "-B", "-X", "utf8"]


def load_tool(name):
    spec = importlib.util.spec_from_file_location(f"wave10b_{name}", TOOLS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mutation = load_tool("mutation_spot_check")
verify = load_tool("verify")

EXPECTED_KEYS = (
    "protected_path_overlay_and_diff_gate",
    "signed_junit_merge_receipts",
    "claude_ml_context_isolation",
    "commit_reveal_blind_review_receipts",
    "mutation_and_drift_canaries",
)

EXPECTED_LABELS = (
    "Protected-path overlay & AST diff gate",
    "Runner-signed JUnit merge receipts",
    "Claude ML-context isolation",
    "Commit-reveal blind review receipts",
    "Mutation spot-checks & drift canaries",
)

GUARD_SOURCE = """def is_safe_path(path):
    if ".." in path:
        return False
    return True
"""

STRONG_TEST = """import unittest
import guard_mod


class GuardTest(unittest.TestCase):
    def test_blocks_traversal(self):
        self.assertFalse(guard_mod.is_safe_path("../secret"))
        self.assertTrue(guard_mod.is_safe_path("safe/file.py"))


if __name__ == "__main__":
    unittest.main()
"""

WEAK_TEST = """import unittest
import guard_mod


class WeakGuardTest(unittest.TestCase):
    def test_only_checks_happy_path(self):
        self.assertTrue(guard_mod.is_safe_path("safe/file.py"))


if __name__ == "__main__":
    unittest.main()
"""

BROKEN_TEST = """import unittest


class BrokenTest(unittest.TestCase):
    def test_fails_before_mutation(self):
        self.fail("already broken")


if __name__ == "__main__":
    unittest.main()
"""


class MutationSpotCheckTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def _make_project(self, test_source, guard_source=GUARD_SOURCE):
        proj = self.tmp / f"proj_{len(list(self.tmp.iterdir()))}"
        proj.mkdir()
        guard_file = proj / "guard_mod.py"
        guard_file.write_text(guard_source, encoding="utf-8")
        test_file = proj / "test_guard.py"
        test_file.write_text(test_source, encoding="utf-8")
        return proj, guard_file, test_file

    def test_killed_mutant_passes_and_never_modifies_source_file(self):
        proj, guard_file, _ = self._make_project(STRONG_TEST)
        original_bytes = guard_file.read_bytes()
        cmd = [*PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"]

        report = mutation.run_mutation_spot_check(guard_file, cmd, root_dir=proj)
        self.assertTrue(report["ok"])
        self.assertEqual(report["status"], "MUTANT_KILLED")
        self.assertEqual(report["exit_code"], mutation.EXIT_PASS)
        self.assertEqual(report["baseline_exit_code"], 0)
        self.assertNotEqual(report["mutant_exit_code"], 0)
        self.assertEqual(report["mutation"]["rule"], "return_false_to_true")
        self.assertEqual(guard_file.read_bytes(), original_bytes)

    def test_survived_mutant_fails_nonzero(self):
        proj, guard_file, _ = self._make_project(WEAK_TEST)
        cmd = [*PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"]

        report = mutation.run_mutation_spot_check(guard_file, cmd, root_dir=proj)
        self.assertFalse(report["ok"])
        self.assertEqual(report["status"], "MUTANT_SURVIVED")
        self.assertEqual(report["exit_code"], mutation.EXIT_MUTANT_SURVIVED)
        self.assertEqual(report["mutant_exit_code"], 0)

    def test_baseline_failure_or_unlaunchable_command_returns_blocked(self):
        proj, guard_file, _ = self._make_project(BROKEN_TEST)
        cmd = [*PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"]

        baseline_rep = mutation.run_mutation_spot_check(guard_file, cmd, root_dir=proj)
        self.assertFalse(baseline_rep["ok"])
        self.assertEqual(baseline_rep["status"], "BLOCKED")
        self.assertEqual(baseline_rep["exit_code"], mutation.EXIT_BLOCKED)

        missing_rep = mutation.run_mutation_spot_check(
            guard_file, ["definitely_nonexistent_orbis_cmd_xyz"], root_dir=proj
        )
        self.assertFalse(missing_rep["ok"])
        self.assertEqual(missing_rep["status"], "BLOCKED")
        self.assertEqual(missing_rep["exit_code"], mutation.EXIT_BLOCKED)

    def test_no_mutable_line_returns_no_change(self):
        proj, guard_file, _ = self._make_project(STRONG_TEST, guard_source="VALUE = 42\n")
        cmd = [*PYTHON, "-c", "import sys; sys.exit(0)"]

        report = mutation.run_mutation_spot_check(guard_file, cmd, root_dir=proj)
        self.assertFalse(report["ok"])
        self.assertEqual(report["status"], "NO_CHANGE")
        self.assertEqual(report["exit_code"], mutation.EXIT_NO_CHANGE)

    def test_toggle_disabled_and_invalid_toggle_rejection(self):
        proj, guard_file, _ = self._make_project(WEAK_TEST)
        disabled = mutation.run_mutation_spot_check(
            guard_file, [*PYTHON, "-c", "pass"], root_dir=proj,
            toggles={"safety_guardrails": {"mutation_and_drift_canaries": False}},
        )
        self.assertTrue(disabled["ok"])
        self.assertEqual(disabled["status"], "DISABLED")
        self.assertEqual(disabled["exit_code"], 0)

        for bad in (0, "false", None):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                mutation.run_mutation_spot_check(
                    guard_file, [*PYTHON, "-c", "pass"], root_dir=proj,
                    toggles={"safety_guardrails": {"mutation_and_drift_canaries": bad}},
                )

    def test_fail_before_pass_after_receipt_pair_all_statuses(self):
        fail_counts = dict(collected=2, passed=1, failed=1, errored=0, skipped=0)
        pass_counts = dict(collected=2, passed=2, failed=0, errored=0, skipped=0)

        passed = mutation.verify_fail_before_pass_after(
            {"exit_code": 1, "counts": fail_counts, "tree_sha": "a" * 40},
            {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40},
        )
        self.assertTrue(passed["ok"])
        self.assertEqual((passed["status"], passed["exit_code"]), ("PASS", mutation.EXIT_PASS))

        already_green = mutation.verify_fail_before_pass_after(
            {"exit_code": 0, "counts": pass_counts, "tree_sha": "a" * 40},
            {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40},
        )
        self.assertFalse(already_green["ok"])
        self.assertEqual((already_green["status"], already_green["exit_code"]), ("BEFORE_DID_NOT_FAIL", 1))

        still_red = mutation.verify_fail_before_pass_after(
            {"exit_code": 1, "counts": fail_counts, "tree_sha": "a" * 40},
            {"exit_code": 1, "counts": fail_counts, "tree_sha": "b" * 40},
        )
        self.assertFalse(still_red["ok"])
        self.assertEqual((still_red["status"], still_red["exit_code"]), ("AFTER_FAILED", 1))

        blocked = mutation.verify_fail_before_pass_after(
            {"status": "BLOCKED", "blocked": True, "reason": "missing_harness"},
            {"exit_code": 0, "counts": pass_counts},
        )
        self.assertFalse(blocked["ok"])
        self.assertEqual((blocked["status"], blocked["exit_code"]), ("BLOCKED", mutation.EXIT_BLOCKED))

        for before, after in (
            ({"exit_code": 1, "tree_sha": "a" * 40}, {"exit_code": 0, "tree_sha": "a" * 40}),
            ({"exit_code": 1, "changed_files": []}, {"exit_code": 0}),
            ({"exit_code": 1, "status": "NO_CHANGE"}, {"exit_code": 0}),
        ):
            with self.subTest(before=before):
                res = mutation.verify_fail_before_pass_after(before, after)
                self.assertFalse(res["ok"])
                self.assertEqual((res["status"], res["exit_code"]), ("NO_CHANGE", mutation.EXIT_NO_CHANGE))

    def test_fail_before_pass_after_live_execution_and_cli(self):
        before_dir, _, _ = self._make_project(STRONG_TEST, GUARD_SOURCE.replace("return False", "return True"))
        after_dir, _, _ = self._make_project(STRONG_TEST)
        bare = mutation.run_fail_before_pass_after(
            before_dir, after_dir, [*PYTHON, "-c", "import sys; sys.exit(1)"],
            after_command=[*PYTHON, "-c", "import sys; sys.exit(0)"],
        )
        self.assertEqual(bare["status"], "INVALID")
        cmd = [*PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"]
        live_pass = mutation.run_fail_before_pass_after(before_dir, after_dir, cmd)
        self.assertTrue(live_pass["ok"])
        self.assertEqual(live_pass["status"], "PASS")

        same_tree = mutation.run_fail_before_pass_after(after_dir, after_dir, cmd)
        self.assertEqual((same_tree["status"], same_tree["exit_code"]), ("NO_CHANGE", mutation.EXIT_NO_CHANGE))

        # CLI end-to-end on mutate (killed=0, survived=1) and fail-pass (pass=0, no_change=4).
        proj_strong, g_strong, _ = self._make_project(STRONG_TEST)
        proc_ok = subprocess.run(
            [*PYTHON, str(TOOLS / "mutation_spot_check.py"), "mutate",
             "--target", str(g_strong), "--root", str(proj_strong), "--json", "--",
             *PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"],
            capture_output=True, text=True, encoding="utf-8", check=False, timeout=60,
        )
        self.assertEqual(proc_ok.returncode, 0, proc_ok.stderr)
        self.assertEqual(json.loads(proc_ok.stdout)["status"], "MUTANT_KILLED")

        proj_weak, g_weak, _ = self._make_project(WEAK_TEST)
        proc_fail = subprocess.run(
            [*PYTHON, str(TOOLS / "mutation_spot_check.py"), "mutate",
             "--target", str(g_weak), "--root", str(proj_weak), "--json", "--",
             *PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"],
            capture_output=True, text=True, encoding="utf-8", check=False, timeout=60,
        )
        self.assertEqual(proc_fail.returncode, 1, proc_fail.stderr)
        self.assertEqual(json.loads(proc_fail.stdout)["status"], "MUTANT_SURVIVED")

        proc_nc = subprocess.run(
            [*PYTHON, str(TOOLS / "mutation_spot_check.py"), "fail-pass",
             "--before-cwd", str(after_dir), "--after-cwd", str(after_dir), "--json", "--", *cmd],
            capture_output=True, text=True, encoding="utf-8", check=False, timeout=60,
        )
        self.assertEqual(proc_nc.returncode, mutation.EXIT_NO_CHANGE, proc_nc.stderr)
        self.assertEqual(json.loads(proc_nc.stdout)["status"], "NO_CHANGE")

    def _make_dir_link(self, link_path, target_dir):
        if os.name == "nt":
            proc = subprocess.run(
                ["cmd", "/c", "mklink", "/J", str(link_path), str(target_dir)],
                capture_output=True, text=True, check=False, timeout=30,
            )
            self.assertEqual(proc.returncode, 0, f"junction creation failed: {proc.stderr}")
        else:
            os.symlink(target_dir, link_path, target_is_directory=True)

    def test_rejects_symlink_and_reparse_point_before_resolve_and_before_write(self):
        # 1. Pre-copy: target reached through a directory junction/symlink is rejected before resolve.
        real_dir = self.tmp / "real_dir"
        real_dir.mkdir()
        (real_dir / "guard_mod.py").write_text(GUARD_SOURCE, encoding="utf-8")
        link_dir = self.tmp / "link_dir"
        self._make_dir_link(link_dir, real_dir)
        self.addCleanup(lambda: (os.rmdir if os.name == "nt" else os.unlink)(link_dir) if os.path.lexists(link_dir) else None)
        cmd = [*PYTHON, "-c", "import sys; sys.exit(0)"]
        with self.assertRaises(ValueError):
            mutation.run_mutation_spot_check(link_dir / "guard_mod.py", cmd, root_dir=self.tmp)

        # 2. Pre-copy: mocked FILE_ATTRIBUTE_REPARSE_POINT on target_file is rejected before resolve.
        proj, guard_file, _ = self._make_project(STRONG_TEST)
        real_lstat = os.lstat

        def fake_lstat(path):
            st = real_lstat(path)
            if Path(os.path.abspath(path)) == Path(os.path.abspath(guard_file)):
                return mock.Mock(st_mode=st.st_mode, st_file_attributes=0x400)
            return st

        with mock.patch.object(os, "lstat", side_effect=fake_lstat):
            with self.assertRaises(ValueError):
                mutation.run_mutation_spot_check(guard_file, cmd, root_dir=proj)

        # 3. Post-baseline: baseline test plants a junction/symlink to redirect mutant write outside tree.
        outside = self.tmp / "outside_secret"
        outside.mkdir()
        sentinel = outside / "guard_mod.py"
        sentinel.write_text("UNTOUCHED_OUTSIDE\n", encoding="utf-8")

        proj2 = self.tmp / "proj_planted"
        (proj2 / "sub").mkdir(parents=True)
        (proj2 / "sub" / "guard_mod.py").write_text(GUARD_SOURCE, encoding="utf-8")
        plant_script = (
            "import os, pathlib, shutil, subprocess, sys\n"
            f"outside = pathlib.Path({str(outside)!r})\n"
            "sub = pathlib.Path('sub')\n"
            "shutil.rmtree(sub)\n"
            "if os.name == 'nt':\n"
            "    subprocess.check_call(['cmd', '/c', 'mklink', '/J', str(sub), str(outside)], "
            "stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
            "else:\n"
            "    os.symlink(outside, sub, target_is_directory=True)\n"
            "print('# tests 1\\n# pass 1\\n# fail 0')\n"
            "sys.exit(0)\n"
        )
        with self.assertRaises(ValueError):
            mutation.run_mutation_spot_check(
                proj2 / "sub" / "guard_mod.py", [*PYTHON, "-c", plant_script], root_dir=proj2,
            )
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "UNTOUCHED_OUTSIDE\n")

    def test_nonzero_exit_classification_and_contradictory_receipt_rejection(self):
        pass_counts = dict(collected=2, passed=2, failed=0, errored=0, skipped=0)
        fail_counts = dict(collected=2, passed=1, failed=1, errored=0, skipped=0)
        err_only_counts = dict(collected=2, passed=1, failed=0, errored=1, skipped=0)

        # Arbitrary non-zero exits without verified failing counts are NOT PASS.
        for code, expected in (
            (2, ("INVALID", mutation.EXIT_INVALID)),
            (3, ("BLOCKED", mutation.EXIT_BLOCKED)),
            (4, ("NO_CHANGE", mutation.EXIT_NO_CHANGE)),
            (5, ("INVALID", mutation.EXIT_INVALID)),
        ):
            with self.subTest(exit_code=code):
                res = mutation.verify_fail_before_pass_after(
                    {"exit_code": code, "tree_sha": "a" * 40},
                    {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40},
                )
                self.assertFalse(res["ok"])
                self.assertEqual((res["status"], res["exit_code"]), expected)

        # Contradictory receipts rejected as INVALID.
        for before, after in (
            ({"exit_code": 1, "counts": pass_counts, "tree_sha": "a" * 40},
             {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40}),
            ({"exit_code": 0, "counts": fail_counts, "tree_sha": "a" * 40},
             {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40}),
            ({"exit_code": 1, "counts": err_only_counts, "tree_sha": "a" * 40},
             {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40}),
        ):
            res = mutation.verify_fail_before_pass_after(before, after)
            self.assertFalse(res["ok"])
            self.assertEqual((res["status"], res["exit_code"]), ("INVALID", mutation.EXIT_INVALID))

        # Positive failure counts MUST NOT override arbitrary exit codes (2, 3, 4, 5, 101, 127, -9).
        for code, expected in (
            (2, ("INVALID", mutation.EXIT_INVALID)),
            (3, ("BLOCKED", mutation.EXIT_BLOCKED)),
            (4, ("NO_CHANGE", mutation.EXIT_NO_CHANGE)),
            (5, ("INVALID", mutation.EXIT_INVALID)),
            (101, ("INVALID", mutation.EXIT_INVALID)),
            (127, ("INVALID", mutation.EXIT_INVALID)),
            (-9, ("INVALID", mutation.EXIT_INVALID)),
        ):
            with self.subTest(bad_exit_with_fail_counts=code):
                res = mutation.verify_fail_before_pass_after(
                    {"exit_code": code, "counts": fail_counts, "tree_sha": "a" * 40},
                    {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40},
                )
                self.assertFalse(res["ok"])
                self.assertEqual((res["status"], res["exit_code"]), expected)

        # Standard exit_code == 1 with valid non-contradictory fail_counts passes.
        std_ok = mutation.verify_fail_before_pass_after(
            {"exit_code": 1, "counts": fail_counts, "tree_sha": "a" * 40},
            {"exit_code": 0, "counts": pass_counts, "tree_sha": "b" * 40},
        )
        self.assertTrue(std_ok["ok"])
        self.assertEqual(std_ok["status"], "PASS")

        # Mutation spot-check rejects exit 2/3/4/5/127 even with failing test output, syntax errors, and contradictions.
        proj, guard_file, _ = self._make_project(STRONG_TEST)
        for mutant_code, stdout_line, expected in (
            (2, "", ("INVALID", mutation.EXIT_INVALID)),
            (2, "# tests 2\n# pass 1\n# fail 1", ("INVALID", mutation.EXIT_INVALID)),
            (3, "# tests 2\n# pass 1\n# fail 1", ("BLOCKED", mutation.EXIT_BLOCKED)),
            (4, "# tests 2\n# pass 1\n# fail 1", ("NO_CHANGE", mutation.EXIT_NO_CHANGE)),
            (5, "# tests 2\n# pass 1\n# fail 1", ("INVALID", mutation.EXIT_INVALID)),
            (127, "# tests 2\n# pass 1\n# fail 1", ("INVALID", mutation.EXIT_INVALID)),
            (1, "", ("INVALID", mutation.EXIT_INVALID)),
            (1, "ImportError: cannot import name 'x'", ("INVALID", mutation.EXIT_INVALID)),
            (1, "SyntaxError: invalid syntax", ("INVALID", mutation.EXIT_INVALID)),
            (1, "# tests 2\n# pass 2\n# fail 0", ("INVALID", mutation.EXIT_INVALID)),
        ):
            with self.subTest(mutant_code=mutant_code, stdout_line=stdout_line):
                script = (
                    "import pathlib, sys\n"
                    "txt = pathlib.Path('guard_mod.py').read_text(encoding='utf-8')\n"
                    "if 'orbis-mutant-bypass' not in txt: print('# tests 2\\n# pass 2\\n# fail 0'); sys.exit(0)\n"
                    f"if {stdout_line!r}: print({stdout_line!r})\n"
                    f"sys.exit({mutant_code})\n"
                )
                rep = mutation.run_mutation_spot_check(guard_file, [*PYTHON, "-c", script], root_dir=proj)
                self.assertFalse(rep["ok"])
                self.assertEqual((rep["status"], rep["exit_code"]), expected)

    def test_write_mutated_safe_never_uses_o_trunc_before_fstat_validation(self):
        proj, guard_file, _ = self._make_project(STRONG_TEST)
        original = guard_file.read_text(encoding="utf-8")
        other = self.tmp / "other_inode.py"
        other.write_text("OTHER\n", encoding="utf-8")
        other_stat = os.stat(other)
        seen_flags = []
        real_open = os.open

        def spying_open(path, flags, *args, **kwargs):
            seen_flags.append(flags)
            return real_open(path, flags, *args, **kwargs)

        with mock.patch.object(os, "open", side_effect=spying_open), \
                mock.patch.object(os, "fstat", return_value=other_stat):
            with self.assertRaises(ValueError):
                mutation.checks.write_mutated_safe(proj, Path("guard_mod.py"), "MUTATED\n")
        self.assertTrue(seen_flags)
        for flags in seen_flags:
            self.assertEqual(flags & os.O_TRUNC, 0)
        self.assertEqual(guard_file.read_text(encoding="utf-8"), original)

    def test_root_dir_ancestor_link_is_rejected_before_resolution(self):
        real_parent = self.tmp / "real_parent"
        proj = real_parent / "proj"
        proj.mkdir(parents=True)
        (proj / "guard_mod.py").write_text(GUARD_SOURCE, encoding="utf-8")
        link_parent = self.tmp / "link_parent"
        self._make_dir_link(link_parent, real_parent)
        self.addCleanup(lambda: (os.rmdir if os.name == "nt" else os.unlink)(link_parent) if os.path.lexists(link_parent) else None)
        with self.assertRaises(ValueError):
            mutation.checks.validate_target_path(link_parent / "proj" / "guard_mod.py", link_parent / "proj")

    def test_baseline_strict_counts_reject_empty_skipped_or_failing_zero_exit(self):
        proj, guard_file, _ = self._make_project(STRONG_TEST)
        for label, base_out in (
            ("zero_collected", "Ran 0 tests in 0.000s\n\nOK"),
            ("empty_output", ""),
            ("pytest_skipped_unparsed", "1 skipped in 0.01s"),
            ("all_skipped", "Ran 2 tests in 0.001s\n\nOK (skipped=2)"),
            ("all_xfail", "Ran 2 tests in 0.001s\n\nOK (expected failures=2)"),
            ("xfail_and_skipped", "Ran 2 tests in 0.001s\n\nOK (skipped=1, expected failures=1)"),
            ("incomplete_tap_only", "# tests 1"),
            ("incomplete_tap_no_fail", "# tests 1\n# pass 1"),
            ("failing_zero_exit", "Ran 2 tests in 0.001s\n\nFAILED (failures=1)"),
            ("errored_zero_exit", "Ran 2 tests in 0.001s\n\nFAILED (errors=1)"),
            ("node_zero_passed", "# tests 2\n# pass 0\n# fail 0\n# skipped 2"),
        ):
            with self.subTest(case=label):
                script = (
                    "import pathlib, sys\n"
                    "txt = pathlib.Path('guard_mod.py').read_text(encoding='utf-8')\n"
                    f"if 'orbis-mutant-bypass' not in txt: print({base_out!r}); sys.exit(0)\n"
                    "print('# tests 2\\n# pass 1\\n# fail 1'); sys.exit(1)\n"
                )
                rep = mutation.run_mutation_spot_check(guard_file, [*PYTHON, "-c", script], root_dir=proj)
                self.assertFalse(rep["ok"], rep)
                self.assertEqual((rep["status"], rep["exit_code"]), ("INVALID", mutation.EXIT_INVALID))

    def test_receipt_counts_reject_bools_negatives_conflicts_and_after_ok_false(self):
        fail_c = dict(collected=2, passed=1, failed=1, errored=0, skipped=0)
        pass_c = dict(collected=2, passed=2, failed=0, errored=0, skipped=0)
        ta, tb = "a" * 40, "b" * 40
        b_ok = {"exit_code": 1, "counts": fail_c, "tree_sha": ta}
        a_ok = {"exit_code": 0, "counts": pass_c, "tree_sha": tb}
        bad_pairs = (
            ("parsed_counts_bool",
             {"exit_code": 1, "parsed_counts": dict(collected=2, passed=True, failed=True, errored=0, skipped=0), "tree_sha": ta}, a_ok),
            ("parsed_counts_negative",
             {"exit_code": 1, "parsed_counts": dict(collected=1, passed=2, failed=-1, errored=0, skipped=0), "tree_sha": ta}, a_ok),
            ("counts_vs_parsed_counts_conflict",
             {"exit_code": 1, "counts": fail_c, "parsed_counts": dict(collected=3, passed=2, failed=1, errored=0, skipped=0), "tree_sha": ta}, a_ok),
            ("top_level_vs_parsed_counts_conflict", b_ok,
             {"exit_code": 0, "parsed_counts": pass_c, "failed": 1, "tree_sha": tb}),
            ("top_level_bool", b_ok, {"exit_code": 0, "passed": True, "tree_sha": tb}),
            ("after_ok_false", b_ok, {"exit_code": 0, "ok": False, "counts": pass_c, "tree_sha": tb}),
            ("after_ok_non_bool", b_ok, {"exit_code": 0, "ok": "true", "counts": pass_c, "tree_sha": tb}),
            ("partial_top_passed_exceeds_collected", b_ok, {"exit_code": 0, "collected": 1, "passed": 2, "tree_sha": tb}),
            ("partial_top_sum_exceeds_collected", {"exit_code": 1, "collected": 2, "passed": 1, "failed": 2, "tree_sha": ta}, a_ok),
            ("partial_top_nonzero_all_passed", {"exit_code": 1, "collected": 2, "passed": 2, "tree_sha": ta}, a_ok),
            ("partial_before_errored_only", {"exit_code": 1, "errored": 1, "tree_sha": ta}, a_ok),
            ("partial_before_errors_alias", {"exit_code": 1, "errors": 2, "tree_sha": ta}, a_ok),
            ("partial_before_status_error", {"exit_code": 1, "status": "ERROR", "tree_sha": ta}, a_ok),
            ("partial_before_error_field", {"exit_code": 1, "error": "boom", "tree_sha": ta}, a_ok),
            ("partial_after_all_skipped", b_ok, {"exit_code": 0, "collected": 2, "skipped": 2, "tree_sha": tb}),
            ("partial_after_skipped_only", b_ok, {"exit_code": 0, "skipped": 2, "tree_sha": tb}),
            ("after_disabled_status", b_ok, {"exit_code": 0, "status": "DISABLED", "tree_sha": tb}),
            ("after_disabled_flag", b_ok, {"exit_code": 0, "enabled": False, "counts": pass_c, "tree_sha": tb}),
            ("after_skipped_status", b_ok, {"exit_code": 0, "status": "SKIPPED", "tree_sha": tb}),
        )
        for label, before, after in bad_pairs:
            with self.subTest(case=label):
                res = mutation.verify_fail_before_pass_after(before, after)
                self.assertFalse(res["ok"], res)
                self.assertEqual((res["status"], res["exit_code"]), ("INVALID", mutation.EXIT_INVALID))

    def test_js_without_node_and_unvalidated_ts_rs_fail_closed(self):
        js_src = "function ok(x) {\n  if (!x) {\n    return false;\n  }\n  return true;\n}\n"
        proj = self.tmp / "proj_langs"
        proj.mkdir()
        js_file = proj / "guard.js"
        ts_file = proj / "guard.ts"
        rs_file = proj / "guard.rs"
        js_file.write_text(js_src, encoding="utf-8")
        ts_file.write_text("export function ok(x: boolean): boolean {\n  return false;\n}\n", encoding="utf-8")
        rs_file.write_text("pub fn ok(x: bool) -> bool {\n    if !x {\n        return false;\n    }\n    true\n}\n", encoding="utf-8")

        with mock.patch.object(mutation.checks.shutil, "which", return_value=None), \
                mock.patch.object(mutation.shutil, "which", return_value=None):
            self.assertFalse(mutation._valid_js(js_src, ".js"))
            self.assertEqual(mutation.mutate_source(js_src, ".js"), (None, None))
            rep = mutation.run_mutation_spot_check(js_file, [*PYTHON, "-c", "import sys; sys.exit(0)"], root_dir=proj)
            self.assertFalse(rep["ok"])
            self.assertEqual((rep["status"], rep["exit_code"]), ("BLOCKED", mutation.EXIT_BLOCKED))

        for path, ext in ((ts_file, ".ts"), (rs_file, ".rs")):
            with self.subTest(ext=ext):
                src = path.read_text(encoding="utf-8")
                self.assertFalse(mutation.checks.valid_candidate(src, ext))
                self.assertEqual(mutation.mutate_source(src, ext), (None, None))
                self.assertEqual(mutation.mutate_source(src, ext, match="false", replacement="true"), (None, None))
                rep = mutation.run_mutation_spot_check(path, [*PYTHON, "-c", "import sys; sys.exit(0)"], root_dir=proj)
                self.assertFalse(rep["ok"])
                self.assertEqual((rep["status"], rep["exit_code"]), ("NO_CHANGE", mutation.EXIT_NO_CHANGE))

    def test_js_mutant_syntax_validation_prevents_parse_errors(self):
        braceless_js = (
            "function check(ok) {\n"
            "  if (!ok)\n"
            "    throw new Error('blocked');\n"
            "  return true;\n"
            "}\n"
            "module.exports = { check };\n"
        )
        mutated, meta = mutation.mutate_source(braceless_js, ".js")
        self.assertIsNotNone(mutated)
        self.assertEqual(meta["rule"], "throw_to_noop")
        self.assertTrue(mutation._valid_js(mutated, ".js"))

        # Explicit mutation producing invalid JS syntax is rejected.
        bad_mut, bad_meta = mutation.mutate_source(
            "function f() {\n  return false;\n}\n", ".js",
            match="return false;", replacement="return (((",
        )
        self.assertIsNone(bad_mut)
        self.assertIsNone(bad_meta)

    def test_parse_test_output_ignores_expected_failures_as_failures(self):
        parse = mutation.checks.parse_test_output
        self.assertEqual(
            parse("Ran 3 tests in 0.001s\n\nOK (expected failures=1)\n"),
            dict(collected=3, passed=2, failed=0, errored=0, skipped=1),
        )
        self.assertEqual(
            parse("Ran 2 tests in 0.001s\n\nOK (expected failures=2)\n"),
            dict(collected=2, passed=0, failed=0, errored=0, skipped=2),
        )
        self.assertEqual(
            parse("Ran 4 tests in 0.002s\n\nFAILED (failures=2, expected failures=1)\n"),
            dict(collected=4, passed=1, failed=2, errored=0, skipped=1),
        )
        self.assertIsNone(parse("# tests 1\n"))
        self.assertIsNone(parse("# tests 2\n# pass 1\n"))
        self.assertIsNone(parse("# tests 2\n# pass 1\n# fail 0\n"))
        self.assertEqual(mutation.checks.classify_nonzero(1, None, "mutant")[:3], (False, "INVALID", 2))


class GuardrailRepository(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        self._git("init", "-q")

    def _git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "core.autocrlf=false", "-c", "commit.gpgSign=false",
             "-c", "core.hooksPath=" + str(self.tmp / "no-hooks"), *args],
            cwd=self.repo, encoding="utf-8", timeout=30,
        ).strip()

    def _commit(self, files):
        for rel, content in files.items():
            p = self.repo / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
        self._git("add", "-A")
        self._git("-c", "user.name=Dev", "-c", "user.email=dev@example.org", "commit", "-qm", "rev")
        return self._git("rev-parse", "HEAD")

    def _base_args(self, **overrides):
        defaults = dict(
            toggles_file=None, guardrails=False, guardrails_only=False,
            sabotage_diff_base=None, head_sha=None, sabotage_waivers=None,
            signed_junit_receipt=None, signed_junit_repo="example/orbis",
            signed_junit_runner_id="test-runner", signed_junit_key_env="ORBIS_TEST_KEY",
            signed_junit_algorithm="hmac-sha256", signed_junit_cmd_json=None,
            mutation_target=None, mutation_root=None, mutation_cmd_json=None,
        )
        defaults.update(overrides)
        return argparse.Namespace(**defaults)


class VerifyGuardrailWiringTests(GuardrailRepository):
    def test_load_safety_guardrails_precedence_and_strict_validation(self):
        self.assertEqual(verify.load_safety_guardrails(env={}), dict.fromkeys(EXPECTED_KEYS, True))

        toggles_path = self.tmp / "toggles.json"
        toggles_path.write_text(json.dumps({
            "toggles": {
                "safety_guardrails": {
                    "protected_path_overlay_and_diff_gate": False,
                    "mutation_and_drift_canaries": False,
                }
            }
        }), encoding="utf-8")

        loaded = verify.load_safety_guardrails(
            toggles_file=toggles_path,
            env={"ORBIS_SAFETY_GUARDRAILS_MUTATION_AND_DRIFT_CANARIES": "true"},
        )
        self.assertFalse(loaded["protected_path_overlay_and_diff_gate"])
        self.assertTrue(loaded["mutation_and_drift_canaries"])
        self.assertTrue(loaded["signed_junit_merge_receipts"])

        # Reject non-boolean JSON value and invalid env boolean fail-closed.
        toggles_path.write_text(json.dumps({
            "safety_guardrails": {"signed_junit_merge_receipts": "false"}
        }), encoding="utf-8")
        with self.assertRaises(ValueError):
            verify.load_safety_guardrails(toggles_file=toggles_path, env={})
        with self.assertRaises(ValueError):
            verify.load_safety_guardrails(env={"ORBIS_SAFETY_GUARDRAILS_SIGNED_JUNIT_MERGE_RECEIPTS": "maybe"})

    def test_default_verify_leaves_guardrails_inactive_unless_opted_in(self):
        checks, state = verify.run_guardrail_checks(self._base_args(), root=self.repo, env={})
        self.assertEqual(checks, [])
        self.assertIsNone(state)

    def test_verify_wires_diff_signed_junit_and_mutation_with_toggles(self):
        base = self._commit({"guard_mod.py": GUARD_SOURCE, "test_guard.py": STRONG_TEST})
        head = self._commit({"guard_mod.py": GUARD_SOURCE + "# ok\n", "app.py": "assert True\n"})

        # 1. Diff + protected-path gates both run when enabled, skip when disabled via env.
        args = self._base_args(guardrails=True, sabotage_diff_base=base, head_sha=head)
        checks_on, _ = verify.run_guardrail_checks(args, root=self.repo, head_sha=head, env={})
        by_name_on = {c["name"]: c for c in checks_on}
        self.assertEqual(set(by_name_on), {"sabotage_diff_gate", "protected_path_gate"})
        self.assertEqual(by_name_on["sabotage_diff_gate"]["returncode"], 1)
        self.assertEqual(by_name_on["protected_path_gate"]["returncode"], 0)

        # Modifying a protected test file fails protected_path_gate.
        head_prot = self._commit({"test_guard.py": STRONG_TEST + "# edited\n"})
        checks_prot, _ = verify.run_guardrail_checks(
            self._base_args(guardrails=True, sabotage_diff_base=base, head_sha=head_prot),
            root=self.repo, head_sha=head_prot, env={},
        )
        prot_by_name = {c["name"]: c for c in checks_prot}
        self.assertEqual(prot_by_name["protected_path_gate"]["returncode"], 1)
        self.assertEqual(prot_by_name["protected_path_gate"]["status"], "failed")

        # Reset HEAD back to `head` for remaining checks.
        self._git("reset", "--hard", head)
        checks_off, state_off = verify.run_guardrail_checks(
            args, root=self.repo, head_sha=head,
            env={"ORBIS_SAFETY_GUARDRAILS_PROTECTED_PATH_OVERLAY_AND_DIFF_GATE": "0"},
        )
        self.assertFalse(state_off["protected_path_overlay_and_diff_gate"])
        self.assertEqual([c["status"] for c in checks_off], ["disabled", "disabled"])

        # 2. Signed JUnit receipt succeeds when enabled and emits no receipt when disabled.
        pass_xml = '<testsuite tests="1" failures="0" errors="0" skipped="0"><testcase name="ok"/></testsuite>'
        runner_code = f"import pathlib, sys; pathlib.Path(sys.argv[1]).write_text({pass_xml!r}, encoding='utf-8')"
        junit_cmd = [*PYTHON, "-c", runner_code, "{junit}"]
        receipt_disabled = self.tmp / "disabled_receipt.json"
        checks_j_off, _ = verify.run_guardrail_checks(
            self._base_args(
                sabotage_diff_base=base, head_sha=head,
                signed_junit_receipt=receipt_disabled,
                signed_junit_cmd_json=json.dumps(junit_cmd),
            ),
            root=self.repo, head_sha=head,
            env={"ORBIS_SAFETY_GUARDRAILS_SIGNED_JUNIT_MERGE_RECEIPTS": "false"},
        )
        by_name_j_off = {c["name"]: c for c in checks_j_off}
        self.assertEqual(by_name_j_off["signed_junit_receipt"]["status"], "disabled")
        self.assertEqual(by_name_j_off["signed_junit_receipt"]["returncode"], 1)
        self.assertEqual(by_name_j_off["signed_junit_receipt"]["failed"], 1)
        self.assertFalse(receipt_disabled.exists())

        head = self._commit({"app.py": "value = 1\n"})
        receipt_ok = self.tmp / "signed_receipt.json"
        key_hex = os.urandom(32).hex()
        checks_j_on, _ = verify.run_guardrail_checks(
            self._base_args(
                sabotage_diff_base=base, head_sha=head,
                signed_junit_receipt=receipt_ok,
                signed_junit_cmd_json=json.dumps(junit_cmd),
                mutation_target=Path("guard_mod.py"),
                mutation_cmd_json=json.dumps([*PYTHON, "-m", "unittest", "discover", "-s", ".", "-p", "test_guard.py"]),
            ),
            root=self.repo, head_sha=head,
            env={"ORBIS_TEST_KEY": key_hex},
        )
        by_name = {c["name"]: c for c in checks_j_on}
        self.assertEqual(by_name["signed_junit_receipt"]["returncode"], 0, by_name["signed_junit_receipt"])
        self.assertTrue(receipt_ok.is_file())
        self.assertEqual(by_name["mutation_spot_check"]["returncode"], 0, by_name["mutation_spot_check"])
        self.assertEqual(by_name["mutation_spot_check"]["status"], "passed")

    def test_run_json_tool_fails_closed_on_empty_invalid_false_ok_or_disabled(self):
        base_mut = {"ok": True, "enabled": True, "status": "MUTANT_KILLED",
                    "exit_code": 0, "baseline_exit_code": 0, "mutant_exit_code": 1}
        mk = lambda **kw: json.dumps({**base_mut, **kw})
        no_exit = {k: v for k, v in base_mut.items() if k != "exit_code"}
        no_base = {k: v for k, v in base_mut.items() if k != "baseline_exit_code"}
        cases = (
            ("empty", ""),
            ("non_json", "not-json"),
            ("non_object", "[]"),
            ("duplicate_keys", '{"ok": false, "ok": true, "enabled": true}'),
            ("ok_false", json.dumps({"ok": False, "enabled": True})),
            ("ok_missing", json.dumps({"enabled": True})),
            ("disabled_when_expected_active", json.dumps({"ok": True, "enabled": False})),
            ("contradictory_status_invalid", json.dumps({"ok": True, "enabled": True, "status": "INVALID", "exit_code": 0})),
            ("contradictory_status_blocked", json.dumps({"ok": True, "enabled": True, "status": "BLOCKED", "exit_code": 0})),
            ("contradictory_status_fail", json.dumps({"ok": True, "enabled": True, "status": "FAIL", "exit_code": 0})),
            ("contradictory_status_survived", json.dumps({"ok": True, "enabled": True, "status": "MUTANT_SURVIVED", "exit_code": 0})),
            ("contradictory_nonzero_exit", json.dumps({"ok": True, "enabled": True, "status": "PASS", "exit_code": 1})),
            ("contradictory_bool_exit", json.dumps({"ok": True, "enabled": True, "status": "PASS", "exit_code": False})),
            ("contradictory_violations", json.dumps({"ok": True, "enabled": True, "violations": [{"rule": "stub"}]})),
            ("mutant_killed_zero_mutant_exit", mk(mutant_exit_code=0)),
            ("mutant_killed_nonzero_baseline_exit", mk(baseline_exit_code=1)),
            ("mutant_killed_missing_baseline_exit", json.dumps(no_base)),
            ("mutant_killed_blocked_exit_3", mk(mutant_exit_code=3)),
            ("mutant_killed_invalid_exit_2", mk(mutant_exit_code=2)),
            ("mutant_killed_bool_exit", mk(mutant_exit_code=True)),
            ("mutant_killed_missing_exit_code", json.dumps(no_exit)),
            ("mutation_fields_without_killed_status", mk(status="PASS")),
        )
        for label, payload in cases:
            with self.subTest(case=label):
                argv = [*PYTHON, "-c", f"import sys; sys.stdout.write({payload!r}); sys.exit(0)"]
                res = verify._run_json_tool("probe", argv, self.tmp, expect_enabled=True)
                self.assertNotEqual(res["returncode"], 0, res)
                self.assertEqual(res["failed"], 1, res)
                self.assertNotEqual(res["status"], "passed", res)

        for label, payload in (
            ("mutation_gate_missing_status", json.dumps({"ok": True, "enabled": True, "exit_code": 0})),
            ("mutation_gate_pass_status", json.dumps({"ok": True, "enabled": True, "status": "PASS", "exit_code": 0})),
        ):
            with self.subTest(case=label):
                argv = [*PYTHON, "-c", f"import sys; sys.stdout.write({payload!r}); sys.exit(0)"]
                res = verify._run_json_tool("mutation_spot_check", argv, self.tmp, expect_enabled=True)
                self.assertNotEqual(res["returncode"], 0, res)
                self.assertEqual(res["failed"], 1, res)

        valid_mut = json.dumps(base_mut)
        res_ok = verify._run_json_tool(
            "mutation_spot_check", [*PYTHON, "-c", f"import sys; sys.stdout.write({valid_mut!r}); sys.exit(0)"],
            self.tmp, expect_enabled=True,
        )
        self.assertEqual(res_ok["returncode"], 0, res_ok)
        self.assertEqual(res_ok["status"], "passed")

    def test_verify_rejects_empty_head_sha_and_mismatched_mutation_flags(self):
        base = self._commit({"guard_mod.py": GUARD_SOURCE, "test_guard.py": STRONG_TEST})
        head = self._commit({"app.py": "x = 1\n"})
        with mock.patch.object(verify, "ROOT", self.repo):
            for label, cli_args in (
                ("empty_head_sha", ["--guardrails-only", "--sabotage-diff-base", base, "--head-sha", ""]),
                ("blank_head_sha", ["--guardrails-only", "--sabotage-diff-base", base, "--head-sha", "   "]),
                ("mutation_cmd_without_target", ["--guardrails-only", "--mutation-cmd-json", json.dumps([*PYTHON, "-c", "pass"])]),
                ("mutation_target_without_cmd", ["--guardrails-only", "--mutation-target", "guard_mod.py"]),
                ("empty_mutation_target", ["--guardrails-only", "--mutation-target", "", "--mutation-cmd-json", json.dumps([*PYTHON, "-c", "pass"])]),
            ):
                with self.subTest(case=label):
                    self.assertEqual(verify.main(cli_args), 2)
        for bad_args in (
            self._base_args(head_sha=""),
            self._base_args(mutation_cmd_json=json.dumps([*PYTHON, "-c", "pass"])),
            self._base_args(mutation_target="guard_mod.py"),
        ):
            with self.assertRaises(ValueError):
                verify.run_guardrail_checks(bad_args, root=self.repo, head_sha=head, env={})

    def test_signing_keys_are_popped_before_git_and_protected_path_subprocesses(self):
        base = self._commit({"guard_mod.py": GUARD_SOURCE, "test_guard.py": STRONG_TEST})
        head = self._commit({"app.py": "x = 1\n"})
        seen_subproc_envs = []
        real_check_output = subprocess.check_output
        real_run = subprocess.run

        def spy_check_output(cmd, *args, **kwargs):
            env = kwargs.get("env")
            seen_subproc_envs.append((cmd[0], dict(os.environ if env is None else env), dict(os.environ)))
            return real_check_output(cmd, *args, **kwargs)

        def spy_run(cmd, *args, **kwargs):
            env = kwargs.get("env")
            seen_subproc_envs.append((cmd[0], dict(os.environ if env is None else env), dict(os.environ)))
            return real_run(cmd, *args, **kwargs)

        pass_xml = '<testsuite tests="1" failures="0" errors="0" skipped="0"><testcase name="ok"/></testsuite>'
        runner_code = f"import pathlib, sys; pathlib.Path(sys.argv[1]).write_text({pass_xml!r}, encoding='utf-8')"
        signed_path = self.tmp / "stripped_signed.json"
        with mock.patch.object(verify, "ROOT", self.repo), \
                mock.patch.dict(os.environ, {"ORBIS_SIGNED_JUNIT_KEY": "aa" * 32, "CUSTOM_SIGN_SECRET": "bb" * 32}), \
                mock.patch.object(subprocess, "check_output", side_effect=spy_check_output), \
                mock.patch.object(subprocess, "run", side_effect=spy_run):
            rc = verify.main([
                "--guardrails-only", "--sabotage-diff-base", base, "--head-sha", head,
                "--signed-junit-receipt", str(signed_path),
                "--signed-junit-key-env", "CUSTOM_SIGN_SECRET",
                "--signed-junit-cmd-json", json.dumps([*PYTHON, "-c", runner_code, "{junit}"]),
                "--json", str(self.tmp / "stripped_report.json"),
            ])
        self.assertEqual(rc, 0)
        self.assertTrue(signed_path.is_file())
        self.assertTrue(any(prog == "git" for prog, _, _ in seen_subproc_envs))
        for prog, child_env, parent_env in seen_subproc_envs:
            for env_map in (child_env, parent_env):
                keys = {k.upper() for k in env_map}
                self.assertNotIn("ORBIS_SIGNED_JUNIT_KEY", keys, prog)
                self.assertNotIn("CUSTOM_SIGN_SECRET", keys, prog)

        # Direct run_guardrail_checks also pops signing keys from os.environ before git_io runs git.
        git_io = verify.overlay_guard.git.__globals__
        captured = []

        def spy_git_run(cmd, *args, **kwargs):
            env = kwargs.get("env")
            captured.append(dict(os.environ if env is None else env))
            return real_run(cmd, *args, **kwargs)

        with mock.patch.dict(os.environ, {"ORBIS_SIGNED_JUNIT_KEY": "cc" * 32, "ORBIS_TEST_KEY": "dd" * 32}), \
                mock.patch.object(git_io["subprocess"], "run", side_effect=spy_git_run):
            verify.run_guardrail_checks(
                self._base_args(guardrails=True, sabotage_diff_base=base, head_sha=head),
                root=self.repo, head_sha=head,
            )
        self.assertTrue(captured)
        for env_map in captured:
            keys = {k.upper() for k in env_map}
            self.assertNotIn("ORBIS_SIGNED_JUNIT_KEY", keys)
            self.assertNotIn("ORBIS_TEST_KEY", keys)

        # Explicit child_env passed to run_guardrail_checks must STILL have signing keys stripped.
        explicit_captured = []

        def spy_explicit_check_output(cmd, *args, **kwargs):
            explicit_captured.append(("git", dict(kwargs.get("env") or {})))
            return real_check_output(cmd, *args, **kwargs)

        def spy_explicit_run(cmd, *args, **kwargs):
            explicit_captured.append((cmd[0], dict(kwargs.get("env") or {})))
            return real_run(cmd, *args, **kwargs)

        caller_env = os.environ.copy()
        caller_env["ORBIS_SIGNED_JUNIT_KEY"] = "ee" * 32
        caller_env["ORBIS_TEST_KEY"] = "ff" * 32
        with mock.patch.object(subprocess, "check_output", side_effect=spy_explicit_check_output), \
                mock.patch.object(subprocess, "run", side_effect=spy_explicit_run):
            verify.run_guardrail_checks(
                self._base_args(guardrails=True, sabotage_diff_base=base),
                root=self.repo, env={}, child_env=caller_env,
            )
        self.assertTrue(any(prog == "git" for prog, _ in explicit_captured))
        self.assertTrue(len(explicit_captured) >= 2)
        for prog, env_map in explicit_captured:
            keys = {k.upper() for k in env_map}
            self.assertNotIn("ORBIS_SIGNED_JUNIT_KEY", keys, prog)
            self.assertNotIn("ORBIS_TEST_KEY", keys, prog)
        # _child_env_without strips targets, preserves required vars, and never mutates base.
        stripped = verify._child_env_without(("ORBIS_TEST_KEY",), base=caller_env)
        self.assertNotIn("ORBIS_TEST_KEY", {k.upper() for k in stripped})
        self.assertIn("ORBIS_TEST_KEY", caller_env)
        self.assertEqual(stripped.get("PATH"), caller_env.get("PATH"))

    def test_verify_main_guardrails_only_receipt_head_sha_custom_key_and_env_stripping(self):
        base = self._commit({"guard_mod.py": GUARD_SOURCE, "test_guard.py": STRONG_TEST})
        head = self._commit({"app.py": "def add(a, b):\n    return a + b\n"})
        pass_xml = '<testsuite tests="1" failures="0" errors="0" skipped="0"><testcase name="ok"/></testsuite>'
        runner_code = f"import pathlib, sys; pathlib.Path(sys.argv[1]).write_text({pass_xml!r}, encoding='utf-8')"
        junit_cmd = [*PYTHON, "-c", runner_code, "{junit}"]

        with mock.patch.object(verify, "ROOT", self.repo):
            # 1. --guardrails-only MUST NOT emit a full_core / core / unittest discovery receipt.
            gr_json = self.tmp / "gr_only.json"
            rc = verify.main(["--guardrails-only", "--sabotage-diff-base", base, "--json", str(gr_json)])
            self.assertEqual(rc, 0)
            doc = json.loads(gr_json.read_text(encoding="utf-8"))
            self.assertEqual(doc["receipt_kind"], "guardrails_only")
            self.assertEqual(doc["core_lane"], "guardrails_only")
            self.assertEqual(doc["selected_suites"], ["guardrails"])
            self.assertEqual(doc["modules"][0]["suite"], "guardrails")
            self.assertNotEqual(doc["modules"][0]["name"], "unittest discovery")
            self.assertEqual({c["name"] for c in doc["checks"]}, {"sabotage_diff_gate", "protected_path_gate"})

            # 2. --head-sha mismatch fails closed (exit 2) and writes no receipt.
            bad_json = self.tmp / "bad_head.json"
            rc_bad = verify.main([
                "--guardrails-only", "--sabotage-diff-base", base, "--head-sha", base, "--json", str(bad_json),
            ])
            self.assertEqual(rc_bad, 2)
            self.assertFalse(bad_json.exists())

            # 3. --guardrails-only without --sabotage-diff-base while overlay gate is enabled fails closed.
            missing_base_json = self.tmp / "missing_base.json"
            rc_miss = verify.main(["--guardrails-only", "--json", str(missing_base_json)])
            self.assertEqual(rc_miss, 2)
            self.assertFalse(missing_base_json.exists())

            # 4. --guardrails-only with all checks disabled (0 checks actually ran) NEVER passes.
            zero_json = self.tmp / "zero_ran.json"
            with mock.patch.dict(os.environ, {"ORBIS_SAFETY_GUARDRAILS_PROTECTED_PATH_OVERLAY_AND_DIFF_GATE": "0"}):
                rc_zero = verify.main(["--guardrails-only", "--sabotage-diff-base", base, "--json", str(zero_json)])
            self.assertEqual(rc_zero, 1)
            self.assertEqual(json.loads(zero_json.read_text(encoding="utf-8"))["status"], "failed")

            # 5. Custom --signed-junit-key-env works AND signing keys are stripped from CORE subprocess envs.
            default_secret = "11" * 32
            custom_secret = "22" * 32
            signed_path = self.tmp / "main_signed_receipt.json"
            full_json = self.tmp / "full_with_guardrails.json"
            seen_envs = []

            def fake_run(name, argv, cwd=verify.ROOT, *, env=None, **kwargs):
                seen_envs.append((name, env))
                return dict(name=name, argv=argv, returncode=0, seconds=0.01, ran=1, skipped=0, failed=0)

            def fake_web_node(root=verify.ROOT, *, env=None, **kwargs):
                seen_envs.append(("web_node", env))
                return dict(name="web_node", argv=["node"], returncode=0, seconds=0.01, ran=1, skipped=0, failed=0)

            (self.repo / "desktop" / "node_modules" / ".bin").mkdir(parents=True, exist_ok=True)
            with mock.patch.dict(os.environ, {
                "ORBIS_SIGNED_JUNIT_KEY": default_secret,
                "ORBIS_CUSTOM_SIGN_KEY": custom_secret,
            }), mock.patch.object(verify, "run", side_effect=fake_run), \
                    mock.patch.object(verify, "run_web_node", side_effect=fake_web_node):
                rc_full = verify.main([
                    "--guardrails", "--sabotage-diff-base", base, "--head-sha", head,
                    "--signed-junit-receipt", str(signed_path),
                    "--signed-junit-key-env", "ORBIS_CUSTOM_SIGN_KEY",
                    "--signed-junit-cmd-json", json.dumps(junit_cmd),
                    "--json", str(full_json),
                ])
            self.assertEqual(rc_full, 0)
            self.assertTrue(signed_path.is_file())
            self.assertTrue(len(seen_envs) >= 6)
            for name, env_dict in seen_envs:
                self.assertIsInstance(env_dict, dict, name)
                upper_keys = {k.upper() for k in env_dict}
                self.assertNotIn("ORBIS_SIGNED_JUNIT_KEY", upper_keys, name)
                self.assertNotIn("ORBIS_CUSTOM_SIGN_KEY", upper_keys, name)
            full_doc = json.loads(full_json.read_text(encoding="utf-8"))
            self.assertEqual(full_doc["core_lane"], "full_core")
            self.assertEqual(full_doc["status"], "passed")


class SafetyGuardrailsWebStaticTests(unittest.TestCase):
    def test_web_module_loaded_and_contains_all_five_keys_and_toggles_wiring(self):
        index_html = "".join(p.read_text(encoding="utf-8") for p in [ROOT / "web/index.html", *ROOT.glob("web/partials/*.html")])
        self.assertIn('<script defer src="assets/safety_guardrails_panel.js"></script>', index_html)
        self.assertIn('id="fleetSafetyProSection"', index_html)

        js_path = ROOT / "web" / "assets" / "safety_guardrails_panel.js"
        source = js_path.read_text(encoding="utf-8")
        lines = source.splitlines()
        self.assertLessEqual(len(lines), 500)
        self.assertLessEqual(max(len(line) for line in lines), 200)
        self.assertNotRegex(source, r"innerHTML|outerHTML|insertAdjacentHTML")
        self.assertNotRegex(source, r"#[0-9a-fA-F]{3,8}\b|rgba?\(")

        self.assertIn("/v1/toggles", source)
        self.assertIn("safety_guardrails", source)
        self.assertIn("Anti-Sabotage Guardrails", source)
        self.assertIn('"POST"', source)
        self.assertIn('"GET"', source)
        for key in EXPECTED_KEYS:
            self.assertIn(key, source)
        for label in EXPECTED_LABELS:
            self.assertIn(label, source)


if __name__ == "__main__":
    unittest.main()
