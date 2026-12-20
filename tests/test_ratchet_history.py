"""Release inventory proofs must remain specific to a file and an ancestor."""
import hashlib
import json
import os
from pathlib import Path
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import ratchet_history as history, wiring_ratchet as wiring
finally:
    sys.path.pop(0)


class AdoptionTests(unittest.TestCase):
    def test_only_the_published_commit_and_matching_inventory_qualify(self):
        self.assertEqual(len(history.ADOPTION_DIGESTS), 4)
        for path, digest in history.ADOPTION_DIGESTS.items():
            with self.subTest(path=path):
                initial = "a" * 64
                self.assertTrue(history.matches_pin("any", path, initial, initial))
                self.assertTrue(history.matches_pin(history.ADOPTION_COMMIT, path, digest, initial))
                self.assertFalse(history.matches_pin("b" * 40, path, digest, initial))
                self.assertFalse(history.matches_pin(history.ADOPTION_COMMIT, path + ".bak", digest, initial))
                self.assertFalse(history.matches_pin(history.ADOPTION_COMMIT, path, "b" * 64, initial))

    def test_a_missing_inventory_requires_the_pinned_blob_in_head_history(self):
        file = wiring.DEBT_BASELINE
        path = file.relative_to(ROOT).as_posix()
        adopted = {"service": {"Built / Unwired": ["old"]}}
        reduced = {}
        digest = hashlib.sha256(json.dumps(adopted, sort_keys=True).encode()).hexdigest()
        commit = history.ADOPTION_COMMIT
        with mock.patch.dict(history.ADOPTION_DIGESTS, {path: digest}), \
                mock.patch.dict(os.environ, {"WIRING_BASE_SHA": "base"}):
            def resolve(lines):
                with mock.patch.object(wiring.subprocess, "check_output", side_effect=lines):
                    return wiring.base_inventory(file, reduced, "a" * 64)
            self.assertEqual(resolve(["", commit, json.dumps(adopted)]), adopted)
            for responses in (["", ""], ["", commit, "{}"], ["", "b" * 40, json.dumps(adopted)]):
                with self.assertRaisesRegex(ValueError, "Missing base"):
                    resolve(responses)
            # A newer base inventory wins, including when it allows no debt.
            baseline = resolve([path, "{}"])
            self.assertEqual(baseline, reduced)
            with self.assertRaises(ValueError):
                wiring.check_shrink_only(adopted, baseline)


if __name__ == "__main__":
    unittest.main()
