"""Determinism, drift and anchor checks for the generated daemon reference."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import generate_error_codes as docs
finally:
    sys.path.pop(0)


class ErrorCodeTests(unittest.TestCase):
    def test_reference_and_anchors_are_current(self):
        subprocess.run([sys.executable, "-I", "-B", "-X", "utf8",
                        "tools/generate_error_codes.py", "--check"], cwd=ROOT, check=True)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.src = self.root / "rust/crates/fw-daemon/src"
        self.src.mkdir(parents=True)
        self.file = self.src / "routes.rs"
        self.file.write_text("""
            // error(403, "comment")
            const INDEX: &str = "FW_WEB_INDEX_HTML";
            fn handler() {
                let _ = std::env::var_os("ORBIS_MODE");
                error(400, "bad_input");
                error_with_allow(
                    405, "method_not_allowed", None);
                error(400, "bad_input");
                error_with_retry_after(429, "busy", 1);
            }
            #[cfg(test)] mod tests { fn test() { error(500, "test_only"); } }
        """, encoding="utf-8")

    def test_reads_production_literals_only(self):
        (self.src / "tests.rs").write_text('error(404, "fixture");', encoding="utf-8")
        errors, env = docs.scan(self.root)
        self.assertEqual(errors, {"bad_input": {"400"}, "method_not_allowed": {"405"},
                                  "busy": {"429"}})
        self.assertEqual(sorted(env), ["FW_WEB_INDEX_HTML", "ORBIS_MODE"])
        self.assertEqual(docs.render(self.root).count("bad_input"), 1)

    def test_environment_drift_and_missing_anchor_fail_without_rewriting(self):
        output = self.root / docs.OUTPUT
        output.parent.mkdir()
        old = docs.render(self.root).encode()
        output.write_bytes(old)
        (self.root / "README.md").write_text("[errors](docs/ERROR_CODES.md#missing)", encoding="utf-8")
        self.file.write_text(self.file.read_text().replace("ORBIS_MODE", "ORBIS_OTHER"), encoding="utf-8")
        failures = docs.check(self.root, docs.render(self.root))
        self.assertTrue(any("stale" in failure for failure in failures))
        self.assertTrue(any("anchor #missing" in failure for failure in failures))
        self.assertEqual(output.read_bytes(), old)

    def test_malformed_env_name_is_rejected(self):
        self.file.write_text(self.file.read_text().replace("ORBIS_MODE", "ORBIS_bad"), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "malformed environment"):
            docs.scan(self.root)
