"""Changed-path selection with actual Git state and Cargo dependency metadata."""
from argparse import Namespace
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from .test_verify_web_node import verify
else:
    from test_verify_web_node import verify

rust = verify.verify_rust
ARGS = Namespace(changed_only=True, base_sha=None, full=False)


class Impact(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.graph = rust.workspace(rust.ROOT)

    def plan(self, *paths):
        with patch.object(rust, "workspace", return_value=self.graph), \
                patch.object(rust, "changed_paths", return_value=set(paths)):
            return rust.impact(ARGS, rust.ROOT, verify.suites.CORE)

    def test_leaf_and_reverse_closure(self):
        leaf = self.plan("rust/crates/fw-daemon/src/lib.rs")
        self.assertEqual(leaf["selected_crates"], ["fw-core", "fw-daemon"])
        nested = self.plan("rust/crates/fw-daemon/src/sub/module.rs")
        self.assertEqual(nested["selected_crates"], leaf["selected_crates"])
        integration = self.plan("rust/crates/fw-daemon/tests/example.rs")
        self.assertEqual(integration["selected_crates"], ["fw-daemon"])
        self.assertEqual(leaf["selected_suites"], ["rust", "python", "web_node"])
        shared = self.plan("rust/crates/fw-core/src/lib.rs")
        self.assertEqual(shared["selected_crates"], [
            "fw-auth", "fw-cli", "fw-core", "fw-daemon", "fw-hooks", "fw-http-proto",
            "fw-mcp", "fw-meters", "fw-ml-onnx"])
        self.assertIn("desktop_rust", shared["selected_suites"])
        self.assertFalse(shared["full"])

    def test_web_and_desktop_inputs(self):
        web = self.plan("web/assets/app.js")
        self.assertEqual(web["selected_crates"], ["fw-daemon"])
        self.assertIn("web_node", web["selected_suites"])
        self.assertIn("desktop_frontend", web["selected_suites"])
        node = self.plan("tests/example.test.cjs")
        self.assertCountEqual(node["selected_suites"], ["python", "web_node"])
        desktop = self.plan("desktop/src/App.tsx")
        self.assertIn("desktop_frontend", desktop["selected_suites"])
        self.assertIn("desktop_rust", desktop["skipped_suites"])
        self.assertEqual(desktop["selected_crates"], [])
        native = self.plan("desktop/src-tauri/src/deep_link.rs")
        self.assertIn("desktop_rust", native["selected_suites"])
        self.assertIn("desktop_frontend", native["selected_suites"])

    def test_document_consumers(self):
        catalog = self.plan("docs/FEATURE_CATALOG.md")
        self.assertCountEqual(catalog["selected_suites"], ["docs", "python", "web_node"])
        hooks = self.plan("docs/HOOKS_AUTOCLEAR.md")
        self.assertEqual(hooks["selected_crates"], ["fw-core"])
        self.assertCountEqual(hooks["selected_suites"], ["docs", "python", "rust"])

    def test_tool_links(self):
        for path in ("tools/check_docs_links.py", "tools/removed.py"):
            with self.subTest(path=path):
                self.assertCountEqual(self.plan(path)["selected_suites"], ["docs", "python"])

    def test_lint_tools(self):
        for path in ("tools/ai_lint/baseline.json", "tools/ai_lint/cli.py"):
            with self.subTest(path=path):
                self.assertCountEqual(self.plan(path)["selected_suites"], ["docs", "python"])
        self.assertCountEqual(self.plan("tools/lint_sources.mjs")["selected_suites"], ["python", "web_node"])

    def test_fallback_is_workspace_wide(self):
        for path in ("rust/Cargo.toml", "rust/Cargo.lock", "rust/crates/fw-core/Cargo.toml",
                     "desktop/src-tauri/Cargo.lock", "rust/.cargo/config.toml",
                     ".github/workflows/tests.yml", "unknown.py", "rust/new/src/lib.rs",
                     "tests/fixtures/status_ready/cases.json", "tests/fixtures/ci_heal/case.json",
                     "tests/support/web_page.cjs", "tests/fixtures/input.py", "tests/fixtures/a.test.js",
                     "tools/verify_android_apk.py", "tools/signed_junit_receipt.py",
                     "tools/protected_path_overlay.py", "tools/mutation_checks.py",
                     "tools/verify_future.py", "tools/scc_future.py",
                     "tests/helper.js", "tools/verify.py", "tools/verify_suites.py",
                     "tools/verify_rust.py", "tools/checkout_imports.py", "tools/scc_ratchet.py",
                     "tools/scc_graph.py", "tools/run_smoke_shard.py"):
            with self.subTest(path=path):
                result = self.plan("tests/test_one.py", path)
                self.assertTrue(result["full"])
                self.assertIn(path, result["reason"])
                self.assertEqual(result["skipped_suites"], [])
                self.assertEqual(result["skipped_crates"], [])
        self.assertTrue(self.plan()["full"])

    def test_unavailable_inputs_fail_open_to_all_checks(self):
        with patch.object(rust, "workspace", side_effect=ValueError("bad graph")):
            plan = rust.impact(ARGS, rust.ROOT, verify.suites.CORE)
            self.assertTrue(plan["full"])
            self.assertEqual(plan["selected_crates"], ["--workspace"])
        with patch.object(rust, "workspace", return_value=self.graph), \
                patch.object(rust, "changed_paths", side_effect=subprocess.CalledProcessError(1, "git")):
            self.assertTrue(rust.impact(ARGS, rust.ROOT)["full"])

    def test_package_conflicts_are_rejected_before_planning(self):
        for flags in (["-p", "fw-core", "--changed-only"], ["--package", "fw-core", "--base-sha", "HEAD"],
                      ["-p", "fw-core", "--full"]):
            with self.subTest(flags=flags), patch.object(rust, "impact") as plan, redirect_stderr(StringIO()):
                with self.assertRaises(SystemExit) as error:
                    rust.main(flags)
                self.assertEqual(error.exception.code, 2)
                plan.assert_not_called()

    def test_rust_wrapper_executes_only_affected_packages(self):
        output = StringIO()
        with patch.object(rust, "workspace", return_value=self.graph), \
                patch.object(rust, "changed_paths", side_effect=[
                    {"tests/test_one.py"}, {"rust/crates/fw-meters/src/lib.rs"}]), \
                patch.object(subprocess, "run") as run, redirect_stdout(output):
            run.return_value.returncode = 0
            self.assertEqual(rust.main(["--changed-only"]), 0)
            run.assert_not_called()
            self.assertEqual(rust.main(["--base-sha", "HEAD"]), 0)
            self.assertEqual(run.call_args_list[0].args[0][-2:], ["tools/scc_ratchet.py", "--check"])
            self.assertEqual(run.call_args.args[0],
                             ["cargo", "test", "-p", "fw-core", "-p", "fw-daemon", "-p", "fw-meters", "--locked"])
        plans = [json.loads(line.removeprefix("Impact ")) for line in output.getvalue().splitlines()
                 if line.startswith("Impact ")]
        self.assertEqual(plans[0]["skipped_suites"], ["rust"])
        self.assertEqual(plans[1]["selected_crates"], ["fw-core", "fw-daemon", "fw-meters"])

    def test_git_combines_commits_renames_index_dirty_and_untracked(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                return subprocess.check_output(["git", "-c", "user.name=Test", "-c",
                    "user.email=test@example.org", "-c", "commit.gpgsign=false", *args], cwd=root)

            git("init", "-q")
            for name in ("old.py", "dirty.py", "index.py"):
                (root / name).write_text("base\n")
            git("add", ".")
            git("commit", "-qm", "base")
            git("mv", "old.py", "new name.js")
            git("commit", "-qm", "move")
            (root / "dirty.py").write_text("unstaged\n")
            (root / "index.py").write_text("index\n")
            git("add", "index.py")
            (root / "index.py").write_text("base\n")
            (root / "new file.py").touch()
            self.assertEqual(rust.changed_paths(root, "HEAD~1"),
                             {"old.py", "new name.js", "dirty.py", "index.py", "new file.py"})
