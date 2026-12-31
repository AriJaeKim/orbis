"""Unit tests for the opt-in locked mobile verification suite (tools/verify_mobile.py)."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import verify_mobile  # noqa: E402
from tools import verify_suites  # noqa: E402


class VerifyMobileTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.mobile = self.root / "mobile"
        (self.mobile / "tests").mkdir(parents=True)
        (self.mobile / "package.json").write_text('{"name":"orbis-mobile"}\n', encoding="utf-8")
        (self.mobile / "package-lock.json").write_text('{"lockfileVersion":3}\n', encoding="utf-8")
        (self.mobile / "index.ts").write_text('import "./src/App";\n', encoding="utf-8")
        (self.mobile / "tests" / "a.test.ts").write_text("", encoding="utf-8")
        (self.mobile / "tests" / "b.test.ts").write_text("", encoding="utf-8")

    def _ok_runner(self, *, fail_step=None, test_out=None, write_bundle=True, mutate_file=None):
        seen = []

        def runner(step_name, argv, cwd, **kwargs):
            seen.append((step_name, list(argv), Path(cwd)))
            if mutate_file and step_name == "npm_ci":
                (self.mobile / mutate_file).write_text('{"mutated":true}\n', encoding="utf-8")
            if step_name == "android_export" and write_bundle and fail_step != "android_export":
                out_dir = Path(argv[argv.index("--output-dir") + 1])
                bundle = out_dir / "_expo" / "static" / "js" / "android" / "entry-abc.hbc"
                bundle.parent.mkdir(parents=True, exist_ok=True)
                bundle.write_bytes(b"hermes-bytecode")
            rc = 1 if step_name == fail_step else 0
            out = ""
            if step_name == "test":
                out = test_out if test_out is not None else (
                    "\u2139 tests 4\n\u2139 pass 4\n\u2139 fail 0\n\u2139 skipped 0\n"
                )
            return dict(name=step_name, argv=argv, returncode=rc, seconds=0.01,
                        ran=0, skipped=0, failed=rc), out

        return runner, seen

    def test_discovers_real_mobile_tests_and_keeps_core_unchanged(self):
        real = verify_mobile.mobile_node_tests(ROOT)
        self.assertGreaterEqual(len(real), 13)
        self.assertIn("tests/mobile.test.ts", real)
        self.assertNotIn("mobile", verify_suites.CORE)
        self.assertEqual(verify_suites.SUITES["mobile"], ("mobile",))

    def test_full_mobile_suite_passes_with_fresh_export_and_unchanged_manifests(self):
        runner, seen = self._ok_runner()
        result = verify_mobile.run_mobile_suite(self.root, emit=lambda _l: None, step_runner=runner)
        self.assertEqual(result["returncode"], 0, result)
        self.assertEqual((result["ran"], result["failed"], result["skipped"]), (4, 0, 0))
        self.assertEqual([s[0] for s in seen], ["npm_ci", "typecheck", "test", "android_export"])
        self.assertEqual(seen[0][1][1:2], ["ci"])
        self.assertEqual(seen[2][1][-2:], ["tests/a.test.ts", "tests/b.test.ts"])
        # Confirm no jest was introduced.
        self.assertNotIn("jest", " ".join(seen[2][1]).lower())
        # Confirm export output dir was created fresh and cleaned up after exit.
        export_dir = Path(seen[3][1][seen[3][1].index("--output-dir") + 1])
        self.assertFalse(export_dir.exists())

    def test_fails_closed_on_zero_discovered_tests(self):
        for p in (self.mobile / "tests").glob("*"):
            p.unlink()
        runner, seen = self._ok_runner()
        result = verify_mobile.run_mobile_suite(self.root, emit=lambda _l: None, step_runner=runner)
        self.assertEqual(result["returncode"], 1)
        self.assertEqual(result["failed_step"], "test_discovery")
        self.assertEqual(seen, [])

    def test_independent_failures_per_stage(self):
        for step in ("npm_ci", "typecheck", "test", "android_export"):
            with self.subTest(step=step):
                runner, seen = self._ok_runner(fail_step=step)
                result = verify_mobile.run_mobile_suite(self.root, emit=lambda _l: None, step_runner=runner)
                self.assertEqual(result["returncode"], 1)
                self.assertEqual(result["failed_step"], step)
                self.assertEqual(seen[-1][0], step)

    def test_fails_on_zero_or_all_skipped_node_tests(self):
        for out in (
            "# tests 2\n# pass 0\n# fail 0\n",
            "\u2139 tests 0\n\u2139 fail 0\n",
            "\u2139 tests 2\n\u2139 pass 0\n\u2139 fail 0\n\u2139 skipped 2\n",
        ):
            with self.subTest(out=out):
                runner, _ = self._ok_runner(test_out=out)
                result = verify_mobile.run_mobile_suite(self.root, emit=lambda _l: None, step_runner=runner)
                self.assertEqual(result["returncode"], 1)
                self.assertEqual(result["failed_step"], "test")

    def test_mobile_cli_runs_real_verifier_with_substitute_commands(self):
        from tools import verify
        launch = verify._launch
        commands = []

        def substitute(argv, cwd, *args, **kwargs):
            commands.append(argv)
            script = "pass"
            if "--test" in argv:
                script = r"print('# tests 3\n# pass 2\n# fail 0\n# skipped 1')"
            if "--output-dir" in argv:
                out = Path(argv[argv.index("--output-dir") + 1])
                script = (f"from pathlib import Path; p=Path({str(out)!r})/'android'/'entry.js'; "
                          "p.parent.mkdir(); p.write_bytes(b'js')")
            return launch([sys.executable, "-I", "-B", "-c", script], cwd, *args, **kwargs)

        with patch.object(verify, "ROOT", self.root), patch.object(verify, "_launch", substitute), \
                patch.object(verify, "git", return_value=b""):
            self.assertEqual(verify.main(["--suite", "mobile", "--json", str(self.root / "result.json")]), 0)
        self.assertEqual(len(commands), 4)

    def test_rejects_ios_only_export(self):
        bundle = self.root / "_expo/static/js/ios/entry.js"
        bundle.parent.mkdir(parents=True)
        bundle.write_bytes(b"ios")
        self.assertFalse(verify_mobile.has_android_bundle(self.root))

    def test_fails_on_missing_android_bundle(self):
        runner, _ = self._ok_runner(write_bundle=False)
        result = verify_mobile.run_mobile_suite(self.root, emit=lambda _l: None, step_runner=runner)
        self.assertEqual(result["returncode"], 1)
        self.assertEqual(result["failed_step"], "android_export")

    def test_fails_on_manifest_or_lockfile_diff(self):
        for filename in ("package.json", "package-lock.json"):
            with self.subTest(filename=filename), tempfile.TemporaryDirectory() as sub:
                root = Path(sub)
                mob = root / "mobile"
                (mob / "tests").mkdir(parents=True)
                (mob / "package.json").write_text('{"name":"orbis-mobile"}\n', encoding="utf-8")
                (mob / "package-lock.json").write_text('{"lockfileVersion":3}\n', encoding="utf-8")
                (mob / "index.ts").write_text('import "./src/App";\n', encoding="utf-8")
                (mob / "tests" / "a.test.ts").write_text("", encoding="utf-8")
                old_mob = self.mobile
                self.mobile = mob
                try:
                    runner, _ = self._ok_runner(mutate_file=filename)
                    result = verify_mobile.run_mobile_suite(root, emit=lambda _l: None, step_runner=runner)
                finally:
                    self.mobile = old_mob
                self.assertEqual(result["returncode"], 1)
                self.assertEqual(result["failed_step"], "manifest_diff")
                self.assertIn(filename, result["error"])

    def test_ansi_spec_counts_parsed(self):
        out = "\x1b[34m\u2139 tests 15\x1b[39m\n\x1b[32m\u2139 pass 14\x1b[39m\n\x1b[31m\u2139 fail 0\x1b[39m\n\x1b[33m\u2139 skipped 1\x1b[39m\n"
        self.assertEqual(verify_mobile.parse_node_test_counts(out), (15, 0, 1))


if __name__ == "__main__":
    unittest.main()
