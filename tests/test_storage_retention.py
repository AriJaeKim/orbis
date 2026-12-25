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

    def test_evidence_vetoes_whole_entry(self):
        for index, name in enumerate(("verification.sha256", "SHA256SUMS", "build-receipt.json")):
            with self.subTest(name=name):
                standalone = self.file(SCRATCH / name)
                nested = self.file(SCRATCH / f"tree-{index}" / "nested" / name)
                sibling = self.file(nested.parent.parent / "data")
                self.age(nested.parent, 40)
                self.age(sibling.parent, 40)
                self.assertEqual(self.prune()["planned"], [])
                self.assertTrue(all(p.exists() for p in (standalone, nested, sibling)))

    @unittest.skipUnless(os.name == "nt", "Windows junction")
    def test_junction_inside_old_tree(self):
        target = self.file("outside/data")
        item = self.file(SCRATCH / "tree" / "file")
        link = item.parent / "alias"
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(link), str(target.parent)],
                       stdout=subprocess.PIPE, check=True)
        self.addCleanup(link.rmdir)
        self.age(target.parent, 40)
        self.age(item.parent, 40)
        report = self.prune()
        self.assertEqual(report["skipped"], 1)
        self.assertFalse(report["planned"])
        self.assertTrue(item.exists() and target.exists())

    def test_parent_segments_rejected_before_apply(self):
        item = self.file(SCRATCH / "old")
        unsafe = self.home / "sub" / ".."
        for home, state in ((unsafe, None), (self.home, unsafe)):
            with self.assertRaises(ValueError):
                retention.prune(home, state_dir=state, apply=True, now_ns=NOW)
        self.assertTrue(item.exists())

    def cli(self, *args):
        with patch.object(Path, "home", return_value=self.home), patch.object(retention.time, "time_ns", return_value=NOW):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                code = retention.main(args)
        return code, json.loads(out.getvalue())

    def test_cli_apply_state_dir(self):
        default = self.file(RECEIPTS / "default.json")
        scratch = self.file(SCRATCH / "old")
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp).resolve()
            receipt = self.file(state / "gates/receipts/job.json")
            code, report = self.cli("--state-dir", str(state), "--apply")
            self.assertEqual(code, 0)
            self.assertIn(receipt.as_posix(), report["removed"])
            self.assertTrue(default.exists())
            self.assertFalse(receipt.exists() or scratch.exists())

    @unittest.skipUnless(os.name == "nt", "Windows junction")
    def test_real_state_bypasses_junction_without_allowing_link(self):
        state = self.home / "real-state"
        receipt = self.file(state / "gates/receipts/job.json")
        link = self.home / RECEIPTS.parent.parent
        link.parent.mkdir(parents=True)
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(link), str(state)],
                       stdout=subprocess.PIPE, check=True)
        self.addCleanup(link.rmdir)
        self.assertTrue(self.prune()["errors"])
        self.assertEqual(self.cli("--apply", "--state-dir", str(link))[0], 1)
        self.assertTrue(receipt.exists())
        self.assertEqual(self.cli("--apply", "--state-dir", str(state))[0], 0)
        self.assertFalse(receipt.exists())

    def test_cli_error(self):
        state = self.file("invalid-state")
        code, report = self.cli("--apply", "--state-dir", str(state))
        self.assertEqual(code, 1)
        self.assertTrue(report["errors"])

    @unittest.skipUnless(retention.USE_DIR_FD, "requires descriptor-relative deletion")
    def test_parent_link_swap_before_remove(self):
        item = self.file(SCRATCH / "tree" / "file")
        self.age(item.parent, 40)
        files = retention._snapshot(self.home, item.parent)
        moved = self.home / "outside"
        item.parent.rename(moved)
        item.parent.symlink_to(moved, target_is_directory=True)
        with self.assertRaises(OSError):
            retention._remove(self.home, files)
        self.assertTrue((moved / "file").exists())

    def test_cli_default(self):
        item = self.file(SCRATCH / "old", 3000)
        with patch.object(Path, "home", return_value=self.home), contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(retention.main([]), 0)
        self.assertFalse(json.loads(out.getvalue())["apply"])
        self.assertTrue(item.exists())

    def test_receipt_and_gate_sidecar_evaluated_as_single_unit(self):
        # Straddling cutoff (old receipt + fresh sidecar): neither deleted, no orphan sidecar.
        r1 = self.file(RECEIPTS / "straddle-a.json", 31)
        s1 = self.file(RECEIPTS / "straddle-a.json.gate.json", 29)
        # Straddling cutoff (fresh receipt + old sidecar): neither deleted.
        r2 = self.file(RECEIPTS / "straddle-b.json", 29)
        s2 = self.file(RECEIPTS / "straddle-b.json.gate.json", 31)
        # Both older than cutoff: both pruned together as one unit.
        r3 = self.file(RECEIPTS / "expired.json", 35)
        s3 = self.file(RECEIPTS / "expired.json.gate.json", 31)
        # Existing orphan sidecar older than cutoff: still pruned.
        orphan = self.file(RECEIPTS / "orphan.json.gate.json", 40)

        plan = self.prune(apply=False)
        expected = [
            (RECEIPTS / "expired.json").as_posix(),
            (RECEIPTS / "expired.json.gate.json").as_posix(),
            (RECEIPTS / "orphan.json.gate.json").as_posix(),
        ]
        self.assertEqual(plan["planned"], expected)
        self.assertEqual(plan["planned_bytes"], 9)

        applied = self.prune(apply=True)
        self.assertEqual(applied["errors"], [])
        self.assertEqual(applied["removed"], expected)
        for kept in (r1, s1, r2, s2):
            self.assertTrue(kept.exists(), kept.name)
        for gone in (r3, s3, orphan):
            self.assertFalse(gone.exists(), gone.name)

    def test_receipt_sidecar_safety_vetoes_whole_pair(self):
        target = self.file("outside-sidecar")
        receipt = self.file(RECEIPTS / "linked.json", 40)
        sidecar = self.home / RECEIPTS / "linked.json.gate.json"
        os.link(target, sidecar)
        self.age(sidecar, 40)
        report = self.prune(apply=True)
        self.assertEqual(report["planned"], [])
        self.assertEqual(report["removed"], [])
        self.assertTrue(receipt.exists() and sidecar.exists() and target.exists())

    def test_receipt_snapshot_runs_before_companion_check_and_uses_dir_fd(self):
        self.file(RECEIPTS / "solo.json", 40)
        events = []
        orig_snapshot = retention._snapshot_receipt_unit
        orig_companion = retention._companion_missing

        def traced_snapshot(*args, **kwargs):
            events.append("snapshot")
            return orig_snapshot(*args, **kwargs)

        def traced_companion(*args, **kwargs):
            events.append("companion")
            return orig_companion(*args, **kwargs)

        with patch.object(retention, "_snapshot_receipt_unit", traced_snapshot), \
             patch.object(retention, "_companion_missing", traced_companion):
            report = self.prune(apply=True)
        self.assertEqual(report["errors"], [])
        self.assertEqual(events, ["snapshot", "snapshot", "companion"])

        solo = self.file(RECEIPTS / "fdcheck.json", 40)
        stat_calls = []

        @contextlib.contextmanager
        def fake_dir_fd(path):
            self.assertEqual(path, solo.parent)
            yield 123

        def fake_stat(name, *, dir_fd=None, follow_symlinks=True):
            stat_calls.append((name, dir_fd, follow_symlinks))
            raise FileNotFoundError(name)

        with patch.object(retention, "_directory_fd", fake_dir_fd), \
             patch.object(os, "stat", fake_stat):
            self.assertTrue(retention._companion_missing([solo]))
        self.assertEqual(stat_calls, [("fdcheck.json.gate.json", 123, False)])

    def test_receipt_groups_normcase_and_repeated_gate_suffixes(self):
        with patch.object(os.path, "normcase", side_effect=str.lower):
            entries = [
                self.home / RECEIPTS / "JOB.json",
                self.home / RECEIPTS / "job.json.gate.json",
                self.home / RECEIPTS / "job.json.gate.json.gate.json",
            ]
            groups = retention._receipt_groups(entries)
            self.assertEqual(len(groups), 1)
            self.assertEqual(groups[0], entries)

        fresh_base = self.file(RECEIPTS / "nested.json", 5)
        old_s1 = self.file(RECEIPTS / "nested.json.gate.json", 40)
        old_s2 = self.file(RECEIPTS / "nested.json.gate.json.gate.json", 40)
        self.assertEqual(self.prune(apply=True)["planned"], [])
        for path in (fresh_base, old_s1, old_s2):
            self.assertTrue(path.exists())

        self.age(fresh_base, 40)
        order = []
        orig_unlink = os.unlink

        def record_unlink(path, *args, **kwargs):
            order.append(Path(path).name)
            return orig_unlink(path, *args, **kwargs)

        with patch.object(os, "unlink", record_unlink):
            report = self.prune(apply=True)
        self.assertEqual(report["errors"], [])
        self.assertEqual(order, [
            "nested.json.gate.json.gate.json",
            "nested.json.gate.json",
            "nested.json",
        ])

    def test_receipt_partial_unlink_records_removed_and_actual_failing_path(self):
        receipt = self.file(RECEIPTS / "half.json", 40)
        sidecar = self.file(RECEIPTS / "half.json.gate.json", 40)
        orig_unlink = os.unlink

        def fail_on_receipt(path, *args, **kwargs):
            if Path(path).name == "half.json":
                raise PermissionError("locked")
            return orig_unlink(path, *args, **kwargs)

        with patch.object(os, "unlink", fail_on_receipt):
            report = self.prune(apply=True)
        self.assertEqual(report["removed"], [(RECEIPTS / "half.json.gate.json").as_posix()])
        self.assertEqual(report["errors"], [[(RECEIPTS / "half.json").as_posix(), "PermissionError"]])
        self.assertFalse(sidecar.exists())
        self.assertTrue(receipt.exists())

        sidecar2 = self.file(RECEIPTS / "failfirst.json.gate.json", 40)
        receipt2 = self.file(RECEIPTS / "failfirst.json", 40)

        def fail_on_sidecar(path, *args, **kwargs):
            if Path(path).name == "failfirst.json.gate.json":
                raise PermissionError("locked")
            return orig_unlink(path, *args, **kwargs)

        with patch.object(os, "unlink", fail_on_sidecar):
            report2 = self.prune(apply=True)
        self.assertNotIn((RECEIPTS / "failfirst.json.gate.json").as_posix(), report2["removed"])
        self.assertIn([(RECEIPTS / "failfirst.json.gate.json").as_posix(), "PermissionError"], report2["errors"])
        self.assertTrue(sidecar2.exists() and receipt2.exists())
