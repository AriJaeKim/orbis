"""Offline retention tests. Never run against the operator's state."""
import contextlib
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tools import storage_retention as retention
from tools.storage_retention import BACKUPS, NS_PER_DAY, RECEIPTS, SCRATCH

NOW = 20_000 * NS_PER_DAY


class StorageRetention(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()

    def prune(self, apply=True):
        return retention.prune(self.home, now_ns=NOW, apply=apply)

    def age(self, path, days):
        stamp = NOW - days * NS_PER_DAY
        os.utime(path, ns=(stamp, stamp))
        return path

    def file(self, rel, days=40):
        path = self.home / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"old")
        return self.age(path, days)

    def tag(self, name, days):
        for file in retention.ROLLBACK_FILES:
            self.file(BACKUPS / name / file)
        return self.age(self.home / BACKUPS / name, days)

    def test_empty(self):
        self.assertEqual(self.prune()["errors"], [])
        self.assertEqual(list(self.home.iterdir()), [])

    def test_strict_age_and_dry_run(self):
        for folder, days in [(SCRATCH, 7), (RECEIPTS, 30)]:
            self.file(folder / "old.json", days + 1)
            self.file(folder / "edge.json", days)
            self.file(folder / "new.json", days - 1)
        plan = self.prune(False)
        self.assertEqual(plan["planned_bytes"], 6)
        self.assertEqual(plan["removed"], [])
        self.assertEqual(self.prune()["removed"], plan["planned"])
        for folder in (SCRATCH, RECEIPTS):
            self.assertEqual(sorted(p.name for p in (self.home / folder).iterdir()), ["edge.json", "new.json"])
        self.assertEqual(self.prune()["planned"], [])

    def test_receipts_flat_json_only(self):
        self.file(RECEIPTS / "job.json.gate.json")
        self.file(RECEIPTS / "job.txt")
        self.file(RECEIPTS / "job.tmp.json")
        self.file(RECEIPTS / "nested.json" / "job.json")
        self.age(self.home / RECEIPTS / "nested.json", 40)
        self.assertEqual(self.prune()["removed"], [(RECEIPTS / "job.json.gate.json").as_posix()])

    def test_scratch_whole_subtree(self):
        for name, child, days in [("old", "data", 10), ("mixed", "data", 1), ("busy", "x.lock", 40)]:
            self.file(SCRATCH / name / child, days)
            self.age(self.home / SCRATCH / name, 10)
        self.assertEqual(self.prune()["removed"], [(SCRATCH / "old").as_posix()])

    def test_tags_by_mtime_then_name(self):
        for name, days in [("z", 8), ("a", 1), ("b", 2), ("c", 2), ("d", 2)]:
            self.tag(name, days)
        self.assertEqual(len(self.prune(False)["planned"]), 2)
        self.assertEqual(len(self.prune()["removed"]), 2)
        self.assertEqual(sorted(p.name for p in (self.home / BACKUPS).iterdir()), ["a", "c", "d"])

    def test_incomplete_and_busy_tags_do_not_displace_good_ones(self):
        for name in "abc":
            self.tag(name, 10)
        self.file(BACKUPS / "partial-copy" / "rollback-sha.txt")
        self.tag("busy", 1)
        self.file(BACKUPS / "busy" / "copy.tmp")
        self.tag("update.tmp", 1)
        self.tag("empty", 1)
        (self.home / BACKUPS / "empty" / "fw-daemon-dev.exe").write_bytes(b"")
        self.assertFalse(self.prune()["planned"])

    def test_hardlink(self):
        target = self.file("outside")
        folder = self.home / SCRATCH
        folder.mkdir(parents=True)
        os.link(target, folder / "alias")
        self.assertFalse(self.prune()["planned"])
        self.assertTrue(target.exists())

    def test_link_metadata_vetoes_subtree(self):
        item = self.file(SCRATCH / "tree" / "file")
        self.age(item.parent, 40)
        original = os.lstat

        def linked(path, *args, **kwargs):
            info = original(path, *args, **kwargs)
            if Path(path) == item:
                return os.stat_result((stat.S_IFLNK,) + tuple(info)[1:])
            return info

        with patch.object(os, "lstat", linked):
            self.assertFalse(self.prune()["planned"])
        self.assertTrue(item.exists())

    def test_symlink_in_old_tree(self):
        target = self.file("outside")
        item = self.file(SCRATCH / "tree" / "file")
        try:
            (item.parent / "link").symlink_to(target)
        except OSError as exc:
            self.skipTest(str(exc))
        self.age(item.parent, 40)
        self.assertFalse(self.prune()["planned"])
        self.assertTrue(item.exists() and target.exists())

    @unittest.skipUnless(os.name == "nt", "Windows junction")
    def test_junction_ancestor(self):
        target = self.file("outside/scratch/data")
        link = self.home / ".fleet-watch"
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(link), str(target.parent.parent)],
                       stdout=subprocess.PIPE, check=True)
        self.addCleanup(link.rmdir)
        self.assertTrue(self.prune()["errors"])
        self.assertTrue(target.exists())

    def test_change_before_apply(self):
        path = self.file(SCRATCH / "changed")
        snapshot = retention._snapshot

        def changed(*args, **kwargs):
            result = snapshot(*args, **kwargs)
            path.write_bytes(b"fresh data")
            return result

        with patch.object(retention, "_snapshot", changed):
            self.assertTrue(self.prune()["errors"])
        self.assertEqual(path.read_bytes(), b"fresh data")

    def test_cli_default(self):
        item = self.file(SCRATCH / "old", 3000)
        with patch.object(Path, "home", return_value=self.home), contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(retention.main([]), 0)
        self.assertFalse(json.loads(out.getvalue())["apply"])
        self.assertTrue(item.exists())
