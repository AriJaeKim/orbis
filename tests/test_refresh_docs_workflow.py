"""Run the refresh workflow's shell steps offline with a local Git remote."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = (ROOT / ".github/workflows/refresh-docs.yml").read_text(encoding="utf-8")
FILES = ("docs/ARCHITECTURE_MAP.md", "docs/FEATURE_CATALOG.md")
BRANCH = "automation/refresh-docs"
BASH = shutil.which("bash")
if os.name == "nt":
    # Avoid the Windows Store WSL launcher.
    BASH = shutil.which("bash", path=str(Path(shutil.which("git")).parents[1] / "bin"))


def script(step):
    block = WORKFLOW.split("      - name: " + step, 1)[1].split("      - name:", 1)[0]
    return textwrap.dedent(block.split("run: |\n", 1)[1])


class RefreshDocsTests(unittest.TestCase):
    def test_event_and_ratchet_scope(self):
        self.assertIn("push:\n    branches: [dev]", WORKFLOW)
        self.assertNotIn("paths-ignore:", WORKFLOW)
        self.assertIn("ref: ${{ github.sha }}", WORKFLOW)
        self.assertIn("fetch-depth: 0", WORKFLOW)
        self.assertIn("BEFORE: ${{ github.event.before }}", WORKFLOW)
        self.assertIn("pull-requests: write", WORKFLOW)
        for name in ("generate_architecture_map", "generate_feature_catalog", "unittest"):
            self.assertLess(WORKFLOW.index("WIRING_BASE_SHA="), WORKFLOW.index(name))


@unittest.skipUnless(BASH, "Bash required to run workflow steps")
class RefreshShellTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                        GIT_ALLOW_PROTOCOL="file", GITHUB_ENV="job.env",
                        GITHUB_REPOSITORY="example/repo", GITHUB_REPOSITORY_OWNER="example")
        self.git("init", "-b", "dev")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.org")
        self.git("commit", "--allow-empty", "-m", "before")
        self.env["BEFORE"] = self.git("rev-parse", "HEAD")
        (self.root / "docs").mkdir()
        for name in FILES:
            (self.root / name).write_bytes(b"original\n")
        self.git("add", "docs")
        self.git("commit", "-m", "after")
        self.env["GITHUB_SHA"] = self.git("rev-parse", "HEAD")
        self.git("init", "--bare", "remote.git")
        self.git("remote", "add", "origin", "./remote.git")
        self.git("push", "origin", "dev")
        self.git("checkout", "--detach")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, env=self.env,
                                       stderr=subprocess.PIPE, text=True).strip()

    def run_step(self, step, **env):
        stub = r"""
gh() {
  echo "$*" >> calls
  case "$1" in
    auth) return 0 ;;
    api) echo "$EXISTING" ;;
    pr) return "$CREATE_STATUS" ;;
    *) return 99 ;;
  esac
}
"""
        return subprocess.run([BASH, "-c", stub + script(step)], cwd=self.root,
                              env={**self.env, "EXISTING": "", "CREATE_STATUS": "0", **env},
                              capture_output=True, text=True, timeout=60)

    def test_only_a_distinct_pre_push_ancestor_is_exported(self):
        step = "Validate the wiring baseline"
        for bad in ("", "0" * 40, "f" * 40, "HEAD^", self.env["GITHUB_SHA"]):
            self.assertNotEqual(self.run_step(step, BEFORE=bad).returncode, 0, bad)
        self.assertFalse((self.root / "job.env").exists())
        result = self.run_step(step)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "job.env").read_text().strip(),
                         "WIRING_BASE_SHA=" + self.env["BEFORE"])

    def test_clean_and_missing_outputs(self):
        result = self.run_step("Publish")
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in FILES:
            path = self.root / name
            path.unlink()
            self.assertNotEqual(self.run_step("Publish").returncode, 0)
            path.write_bytes(b"original\n")
        self.assertFalse((self.root / "calls").exists())

    def test_recreated_file_and_changed_file_share_one_draft(self):
        self.git("rm", "--cached", FILES[0])
        self.git("commit", "-m", "remove map")
        self.git("push", "origin", "HEAD:dev")
        self.env["GITHUB_SHA"] = self.git("rev-parse", "HEAD")
        (self.root / "extra").touch()
        self.git("add", "extra")
        result = self.run_step("Publish")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("diff", "--name-only", "origin/dev", "origin/" + BRANCH), FILES[0])
        self.git("checkout", "--detach", "origin/dev")
        (self.root / FILES[0]).write_bytes(b"original\n")
        (self.root / FILES[1]).write_bytes(b"updated\n")
        result = self.run_step("Publish", EXISTING="https://example.org/pull/1")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = (self.root / "calls").read_text()
        self.assertEqual(calls.count("pr create --draft --base dev --head " + BRANCH), 1)
        self.assertIn("base=dev&head=example:" + BRANCH, calls)
        self.assertEqual(self.git("show", "origin/" + BRANCH + ":" + FILES[1]), "updated")
        self.assertEqual(self.git("rev-parse", "origin/dev"), self.env["GITHUB_SHA"])

    def test_rejected_push_and_pr_are_failures(self):
        (self.root / FILES[1]).write_bytes(b"changed\n")
        # A concurrent writer created the branch after checkout.
        self.git("--git-dir=remote.git", "update-ref", "refs/heads/" + BRANCH, self.env["BEFORE"])
        self.assertNotEqual(self.run_step("Publish").returncode, 0)
        self.assertNotIn("pr create", (self.root / "calls").read_text())
        self.git("fetch", "origin")
        self.git("checkout", "--detach", "origin/dev")
        (self.root / FILES[1]).write_bytes(b"changed\n")
        self.assertEqual(self.run_step("Publish", CREATE_STATUS="17").returncode, 17)
