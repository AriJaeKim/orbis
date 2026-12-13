from datetime import timedelta
import unittest

from file_size_support import NOW, changed, grant, issue, ratchet, snapshot
from file_size.release_check import release
from file_size.state import verify


class Release(unittest.TestCase):
    def test_valid_dev_waiver_transfers(self):
        main = snapshot()
        dev = issue(snapshot(630), grant())
        release(dev, main, changed(dev, 650), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling"):
            release(dev, main, changed(dev, 651), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling"):
            release(dev, snapshot(570), dev, NOW)

    def test_transfer_requires_compatible_main_base(self):
        dev = issue(snapshot(630), grant())
        with self.assertRaisesRegex(ValueError, "strict ceiling 570"):
            release(dev, snapshot(570), changed(dev, 610), NOW)
        release(dev, snapshot(600), dev, NOW)

    def test_release_honors_both_active_ceilings(self):
        main = issue(snapshot(610), grant(allowance=10))
        dev = issue(changed(main, 640), grant(kind="renew"))
        with self.assertRaisesRegex(ValueError, "strict ceiling 610"):
            release(dev, main, dev, NOW)
        release(dev, main, changed(dev, 610), NOW)
        release(dev, snapshot(), changed(dev, 630), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling 560"):
            release(dev, snapshot(560), dev, NOW)

    def test_expired_debt_on_both_parents(self):
        dev = issue(snapshot(630), grant())
        later = NOW + timedelta(days=15)
        release(dev, dev, dev, later)
        with self.assertRaises(ValueError):
            release(dev, snapshot(), dev, later)

    def test_main_strict_in_place_rename_and_rewrite(self):
        for path, renamed in [("a.py", False), ("b.py", True), ("b.py", False)]:
            main = snapshot(550)
            dev = snapshot(name=path)
            if renamed:
                dev.tree.renames_from = lambda base: {path: "a.py"} if base is main.tree else {}
            with self.assertRaisesRegex(ValueError, "strict ceiling"):
                release(dev, main, dev, NOW)
            dev.files[path]["mode"] = "advisory"
            with self.assertRaisesRegex(ValueError, "downgrade"):
                release(dev, main, dev, NOW)

    def test_retired_lineage_after_rename_and_rewrite(self):
        dev = snapshot(name="c.py")
        main = snapshot(480, name="b.py", mode=None)
        main.retired["a.py"] = "b.py"
        with self.assertRaisesRegex(ValueError, "retired"):
            release(dev, main, dev, NOW)

    def test_retired_identity_survives_divergent_paths(self):
        main = snapshot(480, mode=None)
        dev = snapshot(480, name="b.py", mode=None)
        main.retired["a.py"] = "a.py"
        dev.retired["a.py"] = "b.py"
        main.history["a.py"] = [grant()]
        dev.history["b.py"] = [grant()]
        release(dev, main, dev, NOW)
        dev.history.clear()
        with self.assertRaisesRegex(ValueError, "history"):
            release(dev, main, dev, NOW)

    def test_active_main_lineage_owns_journal_at_reused_tombstone(self):
        main = issue(snapshot(identity="B"), grant())
        main.retired = {"A": "a.py"}
        base = snapshot(480, name="y.py", mode=None)
        base.retired = {"A": "x.py", "B": "y.py"}
        dev = snapshot(480, name="y.py", mode=None)
        dev.retired = base.retired.copy()
        dev.history["y.py"] = [grant()]
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        dev.history = {"x.py": [grant()]}
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=main)
        with self.assertRaisesRegex(ValueError, "erased main history"):
            release(dev, main, dev, NOW)

    def test_double_retirement_journal_belongs_to_last_owner(self):
        live = issue(snapshot(identity="B"), grant())
        live.retired = {"A": "a.py"}
        main = changed(live, 480)
        main.active.clear()
        main.files.clear()
        main.retired["B"] = "a.py"
        for owner in ({}, {"a.py": "A"}):
            main.retired_owners = owner
            with self.subTest(owner=owner), self.assertRaisesRegex(ValueError, "retired owner"):
                verify(live, main, NOW)
        main.retired_owners = {"a.py": "B"}
        verify(live, main, NOW)
        base = snapshot(480, name="y.py", mode=None)
        base.retired = {"A": "x.py", "B": "y.py"}
        dev = snapshot(480, name="y.py", mode=None)
        dev.retired = base.retired.copy()
        for order in (("A", "B"), ("B", "A")):
            main.retired = dict.fromkeys(order, "a.py")
            dev.history = {"y.py": [grant()]}
            verify(base, dev, NOW, main=main)
            release(dev, main, dev, NOW)
            dev.history = {"x.py": [grant()]}
            with self.assertRaisesRegex(ValueError, "invalid retired history"):
                verify(base, dev, NOW, main=main)
            with self.assertRaisesRegex(ValueError, "erased main history"):
                release(dev, main, dev, NOW)

    def test_rename_after_retirement_moves_history_only(self):
        main = snapshot(480, mode=None)
        main.retired["a.py"] = "a.py"
        main.history["a.py"] = [grant()]
        dev = snapshot(480, name="b.py", mode=None)
        dev.retired = main.retired.copy()
        dev.history["b.py"] = [grant()]
        dev.tree.renames_from = lambda base: {"b.py": "a.py"} if base is main.tree else {}
        verify(main, dev, NOW)
        release(dev, main, dev, NOW)
        dev.history.clear()
        with self.assertRaisesRegex(ValueError, "erased main history"):
            release(dev, main, dev, NOW)

    def test_retired_import_follows_verified_rename_and_existing_history(self):
        main = issue(snapshot(630), grant())
        issue(main, grant(kind="renew"))
        base = snapshot(480, name="b.py", mode=None)
        base.tree.renames_from = lambda tree: {"b.py": "a.py"} if tree is main.tree else {}
        base.retired["a.py"] = "a.py"
        base.history["b.py"] = [grant()]
        dev = snapshot(480, name="b.py", mode=None)
        dev.tree.renames_from = base.tree.renames_from
        dev.retired = base.retired.copy()
        dev.history["b.py"] = [grant(), grant(kind="renew")]
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        dev.history["b.py"][0]["allowance"] -= 1
        with self.assertRaisesRegex(ValueError, "retired history"):
            verify(base, dev, NOW, main=main)

    def test_same_path_different_lineage_cannot_supply_waiver(self):
        main = issue(snapshot(identity="other.py"), grant())
        dev = snapshot()
        dev.history["a.py"] = [grant()]
        with self.assertRaisesRegex(ValueError, "requires active strict entry"):
            verify(snapshot(), dev, NOW, main=main)

    def test_retired_dev_imports_only_verified_main_history(self):
        main = issue(snapshot(630), grant())
        issue(main, grant(kind="renew"))
        base = snapshot(480, name="b.py", mode=None)
        base.retired["a.py"] = "b.py"
        dev = snapshot(480, name="b.py", mode=None)
        dev.retired = base.retired.copy()
        dev.history["b.py"] = [grant(), grant(kind="renew")]
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        for source in (None, issue(snapshot(identity="other.py"), grant())):
            with self.subTest(source=source), self.assertRaises(ValueError):
                verify(base, dev, NOW, main=source)
        dev.active["b.py"] = dev.history["b.py"][-1]
        with self.assertRaises(ValueError):
            verify(base, dev, NOW, main=main)
        dev.active.clear()
        for events in ([grant()], [grant(), grant(kind="renew", allowance=10)],
                       [grant(), grant(kind="renew"), ratchet(480)]):
            dev.history["b.py"] = events
            with self.subTest(events=events), self.assertRaises(ValueError):
                verify(base, dev, NOW, main=main)

    def test_no_resurrection_or_erasure(self):
        dev = snapshot()
        with self.assertRaisesRegex(ValueError, "resurrected"):
            release(dev, snapshot(480, mode=None), dev, NOW)
        with self.assertRaisesRegex(ValueError, "history"):
            release(dev, issue(snapshot(), grant()), dev, NOW)
        release(dev, snapshot(480, mode=None), dev, NOW, main_has_state=False)

    def test_control_and_state_byte_parity(self):
        dev = snapshot()
        for p in ["tools/file_size/__main__.py", "tools/file_size_baseline.json",
                  ".github/workflows/file-size-gate.yml", "tools/file_size_waivers.json"]:
            candidate = snapshot()
            candidate.tree.entries[p] = ("100644", b"drift")
            with self.assertRaisesRegex(ValueError, "mismatch"):
                release(dev, dev, candidate, NOW)

    def test_reconciliation(self):
        dev = snapshot()
        deleted = changed(dev, 0)
        deleted.tree.entries.clear()
        deleted.caps.clear()
        for candidate in [deleted, changed(dev, 499)]:
            with self.assertRaisesRegex(ValueError, "reconcile"):
                release(dev, dev, candidate, NOW)
        dev = issue(snapshot(630), grant())
        with self.assertRaisesRegex(ValueError, "ratchet"):
            release(dev, snapshot(), changed(dev, 580), NOW)
        dev.history["a.py"].append(ratchet(580))
        release(dev, snapshot(), changed(dev, 580), NOW)

    def test_retired_path_uses_category_cap(self):
        dev = snapshot(490, mode=None)
        with self.assertRaisesRegex(ValueError, "category cap"):
            release(dev, dev, changed(dev, 510), NOW)
