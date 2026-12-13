from datetime import timedelta
import unittest

from file_size_support import NOW, changed, grant, issue, ratchet, snapshot
from file_size.release_check import release


class Release(unittest.TestCase):
    def test_valid_dev_waiver_transfers(self):
        main = snapshot()
        dev = issue(snapshot(630), grant())
        release(dev, main, changed(dev, 650), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling"):
            release(dev, main, changed(dev, 651), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling"):
            release(dev, snapshot(570), dev, NOW)

    def test_release_honors_both_active_ceilings(self):
        main = issue(snapshot(610), grant(allowance=10))
        dev = issue(changed(main, 640), grant(kind="renew"))
        with self.assertRaisesRegex(ValueError, "strict ceiling 610"):
            release(dev, main, dev, NOW)
        release(dev, main, changed(dev, 610), NOW)
        release(dev, snapshot(), changed(dev, 630), NOW)
        with self.assertRaisesRegex(ValueError, "strict ceiling 610"):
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
