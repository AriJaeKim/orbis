"""Opt-in verifier suites: their commands, and that a requested suite always runs."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from .test_verify_suites import CORE, HEAD, success
    from .test_verify_web_node import verify
else:
    from test_verify_suites import CORE, HEAD, success
    from test_verify_web_node import verify

suites = verify.suites
OPT_IN = {
    "mobile": ["mobile"],
    "clippy": ["rust_clippy", "desktop_clippy"],
    "typecheck": ["desktop_typecheck"],
    "android": ["android"],
    "quality": ["quality_rules", "quality_sources"],
}


class OptInCommands(unittest.TestCase):
    def setUp(self):
        self.commands = suites.opt_in_commands(["python", "-I", "-B", "-X", "utf8"], "npm", "origin/dev")

    def test_every_command_is_selectable_outside_core(self):
        listed = {name for suite in OPT_IN if suite != "mobile" for name in suites.SUITES[suite]}
        self.assertEqual(listed, set(self.commands))
        self.assertFalse(listed & set(suites.CORE))
        self.assertLessEqual(listed, suites.NON_TESTS)

    def test_commands(self):
        for name, line in (
            ("rust_clippy", "cargo clippy --manifest-path rust/Cargo.toml --workspace --locked"
                            " --all-targets -- -D warnings"),
            ("desktop_clippy", "cargo clippy --manifest-path desktop/src-tauri/Cargo.toml --locked"
                               " --all-targets -- -D warnings"),
            ("desktop_typecheck", "npm --prefix desktop run typecheck"),
            ("android", "python -I -B -X utf8 android/fw-app/build_fw_apk.py --unsigned"),
        ):
            with self.subTest(name=name):
                self.assertEqual(" ".join(self.commands[name]), line)
        self.assertIn("tools/ai_lint/cli.py", self.commands["quality_rules"])
        self.assertIn("tools/lint_sources.mjs", self.commands["quality_sources"])

    def test_clippy_shares_the_cargo_worker(self):
        self.assertLessEqual(set(suites.SUITES["clippy"]), set(suites.CARGO_GROUP))


class OptInSelection(unittest.TestCase):
    """verify.main end to end: what was asked for is what runs and what the receipt lists."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.path = self.root / "receipt.json"
        (self.root / "tests").mkdir()
        (self.root / "tests" / "sample.test.js").touch()
        for filename in (".bin/vitest", "jsdom/package.json", "typescript/bin/tsc"):
            path = self.root / "desktop" / "node_modules" / filename
            path.parent.mkdir(parents=True)
            path.touch()
        self.enterContext(patch.object(verify, "ROOT", self.root))
        self.enterContext(patch.object(
            verify, "git", side_effect=lambda command, *args: HEAD.encode() if command == "rev-parse" else b""))
        self.enterContext(patch.object(verify, "run", success))
        self.enterContext(patch.object(verify.verify_mobile, "run_mobile_suite",
                                       lambda root, **kwargs: success("mobile", [], root)))
        self.enterContext(patch.object(verify.verify_rust, "workspace",
                                       return_value=({"rust/lib/": "lib"}, {"lib": set()})))
        self.changed = self.enterContext(patch.object(
            verify.verify_rust, "changed_paths", return_value={"tools/sample.py"}))

    def invoke(self, *args):
        out = StringIO()
        with redirect_stdout(out), redirect_stderr(out):
            code = verify.main([*args, "--json", str(self.path)])
        self.assertEqual(code, 0, out.getvalue())
        report = json.loads(self.path.read_bytes())
        self.assertEqual(report["status"], "passed")
        return report

    def ran(self, report):
        self.assertEqual(report["core_lane"], "focused")
        return [check["name"] for check in report["checks"]]

    def test_change_filtering_keeps_each_opt_in_suite(self):
        for suite, checks in OPT_IN.items():
            with self.subTest(suite=suite):
                report = self.invoke("--suite", suite, "--base-sha", "topic")
                self.assertEqual(self.ran(report), ["docs", "python", *checks])
                self.assertEqual(report["selected_suites"], ["docs", "python", suite])
                self.assertEqual(report["impact"]["selected_suites"], ["docs", "python", *checks])

    def test_quality_compares_against_the_requested_base(self):
        report = self.invoke("--suite", "quality", "--base-sha", "topic")
        for check in report["checks"][-2:]:
            self.assertEqual(check["argv"][-3:], ["--base-sha", "topic", "--jsonl"])

    def test_core_mixed_with_opt_in_keeps_both(self):
        for suite, checks in OPT_IN.items():
            with self.subTest(suite=suite):
                report = self.invoke("--suite", f"core,{suite}")
                self.assertEqual(self.ran(report), [*CORE, *checks])
                self.assertIn(suite, report["selected_suites"])

    def test_core_mixed_with_opt_in_survives_change_filtering(self):
        report = self.invoke("--suite", "core,clippy", "--base-sha", "topic")
        self.assertEqual(self.ran(report), [*CORE, *OPT_IN["clippy"]])

    def test_full_and_fail_open_runs_keep_opt_in_suites(self):
        for label, flags, paths in (
            ("--full", ["--full"], {"tools/sample.py"}),
            ("no changes", ["--base-sha", "topic"], set()),
            ("unmapped path", ["--base-sha", "topic"], {"unknown.txt"}),
        ):
            with self.subTest(label=label):
                self.changed.return_value = paths
                report = self.invoke("--suite", "quality", *flags)
                self.assertTrue(report["impact"]["full"])
                self.assertEqual(self.ran(report), [*CORE, *OPT_IN["quality"]])

    def test_filtering_without_opt_in_suites_adds_none(self):
        self.assertEqual(self.ran(self.invoke("--base-sha", "topic")), ["docs", "python"])


if __name__ == "__main__":
    unittest.main()
