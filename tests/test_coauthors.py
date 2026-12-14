"""Exercise the PR guard against real Git trailer parsing and commit ranges."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

GUARD = Path(__file__).resolve().parents[1] / "tools" / "check_coauthors.py"
BAD = "Co-authored-by: Automation <orbis-automation@users.noreply.github.com>"
GOOD = "Co-authored-by: Ariel <213836805+AriJaeKim@users.noreply.github.com>"


class CoauthorTests(unittest.TestCase):
    def setUp(self):
        repo = tempfile.TemporaryDirectory()
        self.addCleanup(repo.cleanup)
        self.repo = repo.name
        self.git("init", "-q")
        self.base = self.commit(BAD)

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
             "-c", "commit.gpgsign=false", *args], cwd=self.repo, text=True).strip()

    def commit(self, body):
        self.git("commit", "--allow-empty", "-qm", "Change", "-m", body)
        return self.git("rev-parse", "HEAD")

    def check(self, head, expected):
        result = subprocess.run(
            [sys.executable, "-I", str(GUARD), "--base-sha", self.base, "--head-sha", head],
            cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(result.returncode, expected, result.stderr)
        return result.stderr

    def test_allowed_and_excluded_commits(self):
        self.commit(f"Example:\n{BAD}\n\nThis is explanatory prose.")
        allowed = [GOOD.upper(), "Co-authored-by: Contributor <person@example.org>"]
        allowed.extend(f"Co-authored-by: AI <noreply@{vendor}.com>"
                       for vendor in ("anthropic", "openai", "google"))
        head = self.commit("\n".join(allowed))
        self.commit(BAD)
        self.check(head, 0)

    def test_reports_every_offending_commit_in_range(self):
        first = self.commit(f"{GOOD}\n{BAD}\n{GOOD}")
        second = self.commit(BAD.upper())
        head = self.commit(GOOD)
        errors = self.check(head, 1)
        self.assertIn(first, errors)
        self.assertIn(second, errors)
        self.assertNotIn(self.base, errors)
        self.assertNotIn(head, errors)
