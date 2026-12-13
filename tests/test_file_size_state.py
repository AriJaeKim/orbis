import copy
from datetime import timedelta
import unittest

from file_size_support import CAP, NOW, changed, grant, issue, ratchet, snapshot
from file_size.state import verify


class Transitions(unittest.TestCase):
    def test_advisory_and_strict_flip(self):
        base = snapshot(mode="advisory")
        verify(base, changed(base, 950), NOW)
        with self.assertRaisesRegex(ValueError, "hard limit"):
            verify(base, changed(base, 951), NOW)
        strict = snapshot()
        verify(base, strict, NOW)
        with self.assertRaises(ValueError):
            verify(strict, base, NOW)

    def test_touched_stale_and_partial_remediation(self):
        base = snapshot(500)
        with self.assertRaisesRegex(ValueError, "retire"):
            verify(base, changed(base, 501), NOW)
        base = issue(snapshot(650), grant())
        later = NOW + timedelta(days=20)
        first = changed(base, 640)
        first.active.clear()
        verify(base, first, later)
        verify(first, changed(first, 620), later)
        for n in [640, 641]:
            with self.assertRaises(ValueError):
                verify(first, changed(first, n), later)

    def test_initial_same_pr_and_renewal(self):
        base = snapshot()
        proposed = issue(changed(base, 650), grant())
        verify(base, proposed, NOW)
        renewal = grant(kind="renew")
        renewal.update(issued_at="2027-01-23T00:00:00+00:00", expires_at="2027-02-07T00:00:00+00:00")
        renewed = issue(copy.deepcopy(proposed), renewal)
        verify(proposed, renewed, NOW + timedelta(days=13))
        with self.assertRaises(ValueError):
            verify(proposed, issue(copy.deepcopy(renewed), renewal), NOW + timedelta(days=13))
        with self.assertRaises(ValueError):
            verify(base, renewed, NOW)

    def test_disallowed_issuance(self):
        for changes in [dict(allowance=51), dict(allowance=True), dict(pre_waiver_ceiling=601),
                        dict(expires_at="2027-01-25T00:00:00Z"), dict(kind="renew"),
                        dict(original_issued_at="2027-01-09T00:00:00Z"), dict(kind="unknown")]:
            base = snapshot()
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                verify(base, issue(changed(base, 630), {**grant(), **changes}), NOW)
        for lines, mode in [(599, "strict"), (600, "strict"), (651, "strict"), (620, "advisory")]:
            base = snapshot(mode=mode)
            with self.assertRaises(ValueError):
                verify(base, issue(changed(base, lines), grant()), NOW)
        for delta in [timedelta(hours=25), -timedelta(minutes=6)]:
            with self.assertRaises(ValueError):
                verify(snapshot(), issue(snapshot(630), grant()), NOW + delta)

    def test_waiver_revocation_and_ratchet(self):
        base = issue(snapshot(630), grant())
        revoked = copy.deepcopy(base)
        revoked.active.clear()
        with self.assertRaisesRegex(ValueError, "revocation"):
            verify(base, revoked, NOW)
        shrunk = changed(revoked, 580)
        with self.assertRaisesRegex(ValueError, "ratchet"):
            verify(base, shrunk, NOW)
        shrunk.history["a.py"].append(ratchet(580))
        verify(base, shrunk, NOW)
        with self.assertRaises(ValueError):
            verify(shrunk, changed(shrunk, 581), NOW)
        renewed = issue(changed(shrunk, 620), grant(580, "renew"))
        verify(shrunk, renewed, NOW)
        renewed.history["a.py"][0]["allowance"] = 3
        with self.assertRaises(ValueError):
            verify(shrunk, renewed, NOW)

    def test_retirement_preserves_history_without_ratchet(self):
        base = issue(snapshot(630), grant())
        for size in (0, CAP):
            retired = changed(base, size)
            retired.active.clear()
            retired.files.clear()
            retired.retired["a.py"] = "a.py"
            if not size:
                retired.tree.entries.clear()
                retired.caps.clear()
                retired.lines.clear()
            with self.subTest(size=size):
                verify(base, retired, NOW)
                retired.history.clear()
                with self.assertRaisesRegex(ValueError, "history"):
                    verify(base, retired, NOW)

    def test_atomic_main_import_and_followup(self):
        base = snapshot(550)
        main = issue(snapshot(630), grant())
        sync = issue(changed(base, 570), grant())
        later = NOW + timedelta(days=5)
        with self.assertRaisesRegex(ValueError, "compensating"):
            verify(base, sync, later, main=main)
        sync.history["a.py"].append(ratchet(550))
        verify(base, sync, later, main=main)
        renew = grant(600, "renew")
        issue(main, renew)
        second = issue(copy.deepcopy(sync), renew.copy())
        with self.assertRaisesRegex(ValueError, "compensating"):
            verify(sync, second, later, main=main)
        second.history["a.py"].append(ratchet(550))
        verify(sync, second, later, main=main)
        second.history["a.py"][2]["allowance"] = 49
        with self.assertRaises(ValueError):
            verify(sync, second, later, main=main)

    def test_no_new_or_mutated_baseline(self):
        with self.assertRaises(ValueError):
            verify(snapshot(mode=None), snapshot(), NOW)
        for field, value in [("initial_lines", 999), ("lineage_id", "x"), ("advisory_until", "2030-01-01")]:
            new = snapshot()
            new.files["a.py"][field] = value
            with self.assertRaises(ValueError):
                verify(snapshot(), new, NOW)

    def test_rename_and_retire(self):
        base = issue(snapshot(), grant())
        new = issue(snapshot(name="b.py"), grant(), "b.py")
        new.tree.renames_from = lambda _: {"b.py": "a.py"}
        verify(base, new, NOW)
        new.tree.renames_from = lambda _: {}
        with self.assertRaises(ValueError):
            verify(base, new, NOW)
        base = snapshot()
        result = changed(base, 490)
        result.files.clear()
        with self.assertRaisesRegex(ValueError, "tombstone"):
            verify(base, result, NOW)
        result.retired["a.py"] = "a.py"
        verify(base, result, NOW)
        with self.assertRaises(ValueError):
            verify(result, snapshot(490, mode=None), NOW)

    def test_rename_cannot_erase_destination_lineage(self):
        base = snapshot()
        other = snapshot(name="c.py", identity="c.py")
        for target, source in ((base.tree.entries, other.tree.entries), (base.tree.blobs, other.tree.blobs),
                               (base.files, other.files), (base.caps, other.caps), (base.lines, other.lines)):
            target.update(source)
        new = snapshot(identity="c.py")
        new.tree.renames_from = lambda _: {"a.py": "c.py"}
        with self.assertRaisesRegex(ValueError, "tombstone"):
            verify(base, new, NOW)
        new.retired["a.py"] = "a.py"
        verify(base, new, NOW)

    def test_controls(self):
        for p in ["tools/file_size_policy.json", "tools/file_size/new.py", ".github/workflows/ci.yml"]:
            new = snapshot()
            new.tree.entries[p] = "100644", "changed"
            with self.assertRaisesRegex(ValueError, "owner-only"):
                verify(snapshot(), new, NOW)
