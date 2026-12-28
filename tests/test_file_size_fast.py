"""Unit tests for --base-sha changed-files-only fast path and --full fallback."""
import contextlib
from datetime import datetime, timezone
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from file_size_support import CAP, CEILING, NOW, POLICY_DATA, ROOT, snapshot
from file_size.constants import BASELINE, POLICY, WAIVERS
from file_size.fast_check import fast_verify
from file_size.git_io import Tree, canonical, git


def _commit_all(message):
    git("-c", "core.autocrlf=false", "add", "-A")
    git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q", "-m", message)
    return git("rev-parse", "HEAD").decode().strip()


class FastPathTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(contextlib.chdir(temp.name))
        git("init", "--quiet")
        Path("tools").mkdir()
        Path(POLICY).write_bytes(canonical(POLICY_DATA))
        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={})))
        Path(WAIVERS).write_bytes(canonical(dict(active={}, history={})))

    def write(self, rel, text):
        target = Path(rel)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8", newline="\n")

    def run_cli(self, *args):
        cmd = [
            sys.executable, "-I", "-B", "-X", "utf8", "-c",
            "import sys,runpy; sys.path.insert(0,sys.argv.pop(1)); "
            "runpy.run_module('file_size',run_name='__main__')",
            str(ROOT / "tools"), *args,
        ]
        return subprocess.run(cmd, capture_output=True, text=True)

    def test_added_files_pass_and_enforce_caps(self):
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        self.write("b.py", "y = 2\n" * 10)
        _commit_all("add small")
        checked = fast_verify(base, "HEAD", NOW)
        self.assertEqual(checked, 2)

        self.write("too_big.py", "z = 3\n" * (CAP + 1))
        _commit_all("add oversized")
        with self.assertRaisesRegex(ValueError, "exceeds"):
            fast_verify(base, "HEAD", NOW)

    def test_added_file_long_line_and_unknown_extension(self):
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        self.write("bad_line.py", "a = '" + "x" * 210 + "'\n")
        _commit_all("add long line")
        with self.assertRaisesRegex(ValueError, "chars"):
            fast_verify(base, "HEAD", NOW)

        Path("bad_line.py").unlink()
        self.write("mystery.unknownext", "hello\n")
        _commit_all("add unknown ext")
        with self.assertRaisesRegex(ValueError, "unknown extension"):
            fast_verify(base, "HEAD", NOW)

    def test_modified_file_and_baseline_retirement(self):
        self.write("legacy.py", "x = 1\n" * CEILING)
        baseline = dict(files=snapshot(lines=CEILING, name="legacy.py", identity="legacy.py").files,
                        retired_lineages={})
        Path(BASELINE).write_bytes(canonical(baseline))
        base = _commit_all("base with legacy")

        # Strict legacy file cannot grow past ceiling.
        self.write("legacy.py", "x = 1\n" * (CEILING + 1))
        _commit_all("grow legacy")
        with self.assertRaisesRegex(ValueError, "exceeds strict limit"):
            fast_verify(base, "HEAD", NOW)

        # Shrinking under cap requires retiring baseline + tombstone.
        self.write("legacy.py", "x = 1\n" * 10)
        _commit_all("shrink without retire")
        with self.assertRaisesRegex(ValueError, "retire stale baseline"):
            fast_verify(base, "HEAD", NOW)

        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={"legacy.py": "legacy.py"})))
        _commit_all("retire legacy")
        self.assertEqual(fast_verify(base, "HEAD", NOW), 1)

    def test_deleted_regular_and_baseline_files(self):
        self.write("keep.py", "x = 1\n")
        self.write("drop.py", "y = 2\n")
        self.write("legacy.py", "z = 3\n" * CEILING)
        baseline = dict(files=snapshot(lines=CEILING, name="legacy.py", identity="legacy.py").files,
                        retired_lineages={})
        Path(BASELINE).write_bytes(canonical(baseline))
        base = _commit_all("base")

        # Deleting a normal non-baseline file passes.
        Path("drop.py").unlink()
        _commit_all("delete normal")
        self.assertEqual(fast_verify(base, "HEAD", NOW), 2)

        # Deleting a baseline file without retirement fails.
        Path("legacy.py").unlink()
        _commit_all("delete legacy without retire")
        with self.assertRaisesRegex(ValueError, "retire stale baseline"):
            fast_verify(base, "HEAD", NOW)

        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={"legacy.py": "legacy.py"})))
        _commit_all("retire deleted legacy")
        self.assertEqual(fast_verify(base, "HEAD", NOW), 1)

    def test_renamed_files(self):
        self.write("src.py", "x = 1\n" * 20)
        base = _commit_all("base")

        Path("src.py").rename("dst.py")
        _commit_all("rename py")
        self.assertEqual(fast_verify(base, "HEAD", NOW), 1)

        # Moving a capped file to an excluded extension is rejected.
        Path("dst.py").rename("dst.txt")
        _commit_all("move to excluded")
        with self.assertRaisesRegex(ValueError, "moved capped source to excluded"):
            fast_verify(base, "HEAD", NOW)

    def test_local_untracked_and_dirty_worktree_files(self):
        self.write(".gitignore", "ignored_dir/\n")
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        # Ignored untracked files are skipped even if oversized.
        self.write("ignored_dir/huge.py", "x = 1\n" * (CAP + 50))
        self.assertEqual(fast_verify(base, None, NOW), 1)

        # Valid untracked file in a new directory passes.
        self.write("newpkg/ok.py", "x = 1\n" * 5)
        self.assertEqual(fast_verify(base, None, NOW), 2)

        # Oversized untracked file fails locally, but is ignored when --candidate-tree is explicit.
        self.write("newpkg/too_big.py", "x = 1\n" * (CAP + 1))
        with self.assertRaisesRegex(ValueError, "exceeds"):
            fast_verify(base, None, NOW)
        self.assertEqual(fast_verify(base, "HEAD", NOW), 1)
        Path("newpkg/too_big.py").unlink()

        # Dirty working-tree modification with anti-cramming violation fails locally.
        self.write("a.py", "x = '" + "a" * 205 + "'\n")
        with self.assertRaisesRegex(ValueError, "chars"):
            fast_verify(base, None, NOW)

    def test_fast_path_skips_untouched_blobs_and_full_flag_works(self):
        self.write("untouched.py", "u = 1\n")
        self.write("edited.py", "e = 1\n")
        base = _commit_all("base")

        self.write("edited.py", "e = 2\n")
        _commit_all("edit one")

        read_calls = []
        orig_read_blobs = Tree.read_blobs

        def spy_read_blobs(tree_self, names):
            read_calls.extend(names)
            return orig_read_blobs(tree_self, names)

        with patch.object(Tree, "read_blobs", spy_read_blobs):
            checked = fast_verify(base, "HEAD", NOW)
        self.assertEqual(checked, 2)
        self.assertNotIn("untouched.py", read_calls)

        # CLI --base-sha (fast path) and --base-sha --full both pass with identical output format.
        fast_res = self.run_cli("--base-sha", base)
        self.assertEqual(fast_res.returncode, 0, fast_res.stderr)
        self.assertIn("PASS: checked 2 capped files", fast_res.stdout)

        full_res = self.run_cli("--base-sha", base, "--full")
        self.assertEqual(full_res.returncode, 0, full_res.stderr)
        self.assertIn("PASS: checked 2 capped files", full_res.stdout)

    def test_targeted_reachability_catches_promoted_test(self):
        self.write("tests/helper.js", "const x = 1;\n" * (CAP + 1))
        base = _commit_all("base")

        self.write("app.js", 'import "./tests/helper.js";\n')
        _commit_all("promote test")
        with self.assertRaisesRegex(ValueError, "exceeds"):
            fast_verify(base, "HEAD", NOW)


if __name__ == "__main__":
    unittest.main()
