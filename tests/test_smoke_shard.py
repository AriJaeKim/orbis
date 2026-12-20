"""Smoke inventory, shard coverage and CLI failures."""
from contextlib import redirect_stderr
import io
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import run_smoke_shard as smoke
finally:
    sys.path.pop(0)


class SmokeShards(unittest.TestCase):
    def test_inventory(self):
        tests = ROOT / "tests"
        expected = {p.relative_to(tests).as_posix() for p in tests.rglob("test_*.py")}
        pure = smoke.select("pure", "1/1")
        native = smoke.select("native", "1/1")
        self.assertCountEqual(pure + native, expected)
        self.assertCountEqual(smoke.select("all", "1/1"), expected)

    def test_partition(self):
        for group in ("pure", "native", "all"):
            with self.subTest(group=group):
                shards = [smoke.select(group, f"{i}/3") for i in range(1, 4)]
                self.assertCountEqual(sum(shards, []), smoke.select(group, "1/1"))
                sizes = list(map(len, shards))
                self.assertLessEqual(max(sizes) - min(sizes), 1)

    def test_windows_build_requirements(self):
        self.assertIn("test_store_registry.py", smoke.select("native", "1/3"))
        self.assertIn("test_contract_openapi.py", smoke.select("native", "1/3"))
        for name in ("test_live_daemon_regression.py", "e2e/test_daemon_seams.py", "e2e/test_lifecycle_mailbox_e2e.py"):
            self.assertIn(name, smoke.select("native", "2/3"))
        for name in ("test_release_license.py", "test_rust_parity.py"):
            self.assertIn(name, smoke.select("native", "3/3"))

    def test_invalid_or_empty(self):
        for shard in ("", "1", "0/3", "4/3", "1/0", "-1/2", "1/2/3", "999/999"):
            with self.subTest(shard=shard), redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    smoke.main(["--group", "native", "--shard", shard, "--list"])
                self.assertNotEqual(error.exception.code, 0)

    def test_unclassified_even_outside_selected_group(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in smoke.PURE + smoke.NATIVE + ("test_extra.py",):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).touch()
            with self.assertRaisesRegex(ValueError, "unclassified.*test_extra"):
                smoke.select("native", "1/3", root)
