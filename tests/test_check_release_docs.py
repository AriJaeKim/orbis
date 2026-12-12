"""Release documentation gate integration tests with a minimal workspace."""

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
if sys.version_info >= (3, 11):
    import check_release_docs as gate


@unittest.skipUnless(sys.version_info >= (3, 11), "requires tomllib")
class ReleaseDocsTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.write("VERSION", "1.2.3")
        self.write("rust/Cargo.toml", '[workspace]\nmembers=["cli"]\n[workspace.package]\nversion="1.2.3"')
        self.write("rust/cli/Cargo.toml", "[package]\nversion.workspace=true")
        self.write("desktop/src-tauri/Cargo.toml", '[package]\nversion="1.2.3"')
        self.write("desktop/src-tauri/tauri.conf.json", '{"version":"1.2.3"}')
        for folder in ("desktop", "mobile"):
            self.write(folder + "/package.json", '{"version":"1.2.3"}')
            self.write(folder + "/package-lock.json",
                       '{"version":"1.2.3","packages":{"":{"version":"1.2.3"}}}')
        self.write("mobile/app.json", '{"expo":{"version":"1.2.3"}}')
        self.write("README.md", "# Orbis\n![version](https://example.org/badge/v1.2.3-native)")
        self.write("docs/ARCHITECTURE.md", "# Orbis v1.2.3 architecture")
        self.write("CHANGELOG.md", "## [1.2.3] - 2026-01-01\n- Fixed startup.")

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def test_release(self):
        self.assertEqual(gate.check(self.root, True, "v1.2.3"), [])
        self.assertTrue(gate.check(self.root, True, "v1.2.2"))

    def test_version_mismatch(self):
        self.write("rust/cli/Cargo.toml", '[package]\nversion="1.2.2"')
        self.assertIn("Cargo.toml", gate.check(self.root)[0])

    def test_missing_or_empty_notes(self):
        self.write("CHANGELOG.md", "## 1.2.3\n### Added\n<!-- pending -->\n## 1.2.2\n- Old")
        self.assertIn("CHANGELOG", gate.check(self.root)[0])

    def test_dev_only(self):
        self.write("CHANGELOG.md", "## [Unreleased]\n- Improved startup.")
        self.assertEqual(gate.check(self.root), [])
        self.assertTrue(gate.check(self.root, True))

    def test_broken_link(self):
        self.write("docs/design.md", "[missing](gone.md)")
        self.assertIn("gone.md", gate.check(self.root)[0])

    def test_stale_design(self):
        self.write("docs/design.md", "# Fleet Watch\nCurrent release: v1.0.0")
        self.assertEqual(len(gate.check(self.root)), 2)

    def test_custom_core_pair(self):
        self.write("docs/custom-core-template.md", "# Custom core")
        self.assertTrue(gate.check(self.root))
        self.write("docs/custom-core.schema.json", "[]")
        self.assertTrue(gate.check(self.root))
        self.write("docs/custom-core.schema.json", '{"type":"object"}')
        self.assertEqual(gate.check(self.root), [])
