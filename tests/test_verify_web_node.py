"""Suite discovery and streaming counts for node:test and unittest."""
import importlib.util
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("fw_tools_verify", ROOT / "tools" / "verify.py")
verify = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(verify)


def summary(*lines):
    """A child process that prints test summary lines."""
    code = "".join(f"print({line!r});" for line in lines)
    return [sys.executable, "-X", "utf8", "-c", code]


class WebNodeSuites(unittest.TestCase):
    def test_every_node_test_file_is_selected(self):
        on_disk = sorted(p.relative_to(ROOT).as_posix() for p in (ROOT / "tests").rglob("*.test.*")
                         if "node_modules" not in p.parts)
        selected = verify.web_node_tests()
        self.assertEqual(selected, on_disk)
        self.assertIn("tests/fw_android/phone_settings.test.js", selected)
        self.assertIn("tests/audit_web_contracts.test.cjs", selected)
        self.assertTrue(all(Path(name).name.split(".")[-2] == "test" for name in selected))

    def test_spec_reporter_counts(self):
        result = verify.run("web_node", summary("\u2139 tests 5", "\u2139 pass 3", "\u2139 fail 1",
                                                "\u2139 skipped 1", "\u2139 todo 0"))
        self.assertEqual((result["ran"], result["failed"], result["skipped"]), (5, 1, 1))

    def test_tap_reporter_counts(self):
        result = verify.run("web_node", summary("# tests 4", "# pass 4", "# fail 0", "# skipped 0", "# todo 1"))
        self.assertEqual((result["ran"], result["failed"], result["skipped"], result["returncode"]), (4, 0, 1, 0))

    def test_a_run_with_no_tests_fails(self):
        result = verify.run("web_node", summary("\u2139 tests 0", "\u2139 fail 0"))
        self.assertEqual(result["returncode"], 1)
        self.assertEqual(result["failed"], 1)

    def test_ansi_colored_spec_summary_is_parsed(self):
        result = verify.run(
            "web_node",
            summary(
                "\x1b[34m\u2139 tests 6\x1b[39m",
                "\x1b[32m\u2139 pass 5\x1b[39m",
                "\x1b[31m\u2139 fail 0\x1b[39m",
                "\x1b[33m\u2139 skipped 1\x1b[39m",
                "\x1b[34m\u2139 todo 0\x1b[39m",
            ),
        )
        self.assertEqual((result["ran"], result["failed"], result["skipped"], result["returncode"]), (6, 0, 1, 0))

    def test_all_skipped_run_fails_closed(self):
        result = verify.run("web_node", summary("\u2139 tests 3", "\u2139 pass 0", "\u2139 fail 0", "\u2139 skipped 3"))
        self.assertEqual(result["returncode"], 1)
        self.assertEqual(result["failed"], 1)

    def test_empty_discovery_fails_closed_without_running_node(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tests").mkdir()
            (root / "tests" / "fake.test.dir").mkdir()
            self.assertEqual(verify.web_node_tests(root), [])
            result = verify.run_web_node(root)
            self.assertEqual((result["returncode"], result["ran"], result["failed"]), (1, 0, 1))


class UnittestSummaries(unittest.TestCase):
    def check_counts(self, total, result, *, skipped, failed, code):
        command = summary(f"Ran {total} tests in 0.001s", "", result)
        row = verify.run("python", command, emit=lambda line: None)
        self.assertEqual((row["ran"], row["skipped"], row["failed"], row["returncode"]),
                         (total, skipped, failed, code))

    def test_expected_failures_do_not_cancel_passing_tests(self):
        self.check_counts(2, "OK (expected failures=1)", skipped=1, failed=0, code=0)
        self.check_counts(4, "OK (skipped=1, expected failures=2)", skipped=3, failed=0, code=0)

    def test_colored_unittest_summaries_preserve_counts_and_verdicts(self):
        for result, skipped, failed in (
            ("\x1b[32mOK\x1b[0m", 0, 0),
            ("\x1b[32mOK\x1b[0m (expected failures=1)", 1, 0),
            ("\x1b[1;31mFAILED\x1b[0m (failures=1, expected failures=1)", 1, 1),
        ):
            with self.subTest(result=result):
                self.check_counts(3, result, skipped=skipped, failed=failed, code=failed)

    def test_no_passing_tests_still_fails_closed(self):
        self.check_counts(2, "OK (expected failures=2)", skipped=2, failed=1, code=1)

    def test_genuine_failures_are_counted_even_on_zero_exit(self):
        self.check_counts(4, "FAILED (failures=2, expected failures=1)", skipped=1, failed=2, code=1)
        self.check_counts(5, "FAILED (errors=1, expected failures=1, unexpected successes=1)",
                          skipped=1, failed=2, code=1)


if __name__ == "__main__":
    unittest.main()
