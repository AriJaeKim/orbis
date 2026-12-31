"""Release documentation gate integration tests with a minimal workspace."""

from pathlib import Path
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from io import StringIO
from unittest.mock import patch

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
        self._write_native("1.2.3", 17, 8)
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

    @patch.object(gate, "_default_git", side_effect=["", "true", "", "true"])
    def test_release(self, _git):
        self.assertEqual(gate.check(self.root, True, "v1.2.3"), [])
        self.assertTrue(gate.check(self.root, True, "v1.2.2"))

    def test_missing_native_files_fail_even_without_strict(self):
        for name in (gate.NATIVE_ANDROID_MANIFEST, gate.NATIVE_IOS_PROJECT, gate.NATIVE_IOS_PLIST):
            (self.root / name).unlink()
        self.assertEqual(len(gate.check(self.root)), 3)

    def test_version_mismatch(self):
        self.write("rust/cli/Cargo.toml", '[package]\nversion="1.2.2"')
        self.assertIn("Cargo.toml", gate.check(self.root)[0])

    def test_missing_or_empty_notes(self):
        self.write("CHANGELOG.md", "## 1.2.3\n### Added\n<!-- pending -->\n## 1.2.2\n- Old")
        self.assertIn("CHANGELOG", gate.check(self.root)[0])

    @patch.object(gate, "_default_git", side_effect=["", "true"])
    def test_dev_only(self, _git):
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

    def _write_native(self, version, android_code, ios_code,
                      short_ver="$(MARKETING_VERSION)", bundle_ver="$(CURRENT_PROJECT_VERSION)"):
        self.write(
            gate.NATIVE_ANDROID_MANIFEST,
            f'<manifest xmlns:android="http://schemas.android.com/apk/res/android"'
            f' package="com.fleetwatch.app" android:versionCode="{android_code}"'
            f' android:versionName="{version}" />',
        )
        self.write(
            gate.NATIVE_IOS_PROJECT,
            f'settings:\n  base:\n    MARKETING_VERSION: "{version}"\n    CURRENT_PROJECT_VERSION: "{ios_code}"\n',
        )
        self.write(
            gate.NATIVE_IOS_PLIST,
            '<?xml version="1.0" encoding="UTF-8"?>\n'
            '<plist version="1.0"><dict>'
            f'<key>CFBundleShortVersionString</key><string>{short_ver}</string>'
            f'<key>CFBundleVersion</key><string>{bundle_ver}</string>'
            '</dict></plist>\n',
        )

    def test_native_version_parity_and_monotonic_counters(self):
        def fake_git(base_manifest, base_project, tags):
            def run(*args):
                if args == ("tag", "--list", "v*"):
                    return "\n".join(tags) + "\n"
                if args == ("show", f"v0.8.0:{gate.NATIVE_ANDROID_MANIFEST}"):
                    return base_manifest
                if args == ("show", f"v0.8.0:{gate.NATIVE_IOS_PROJECT}"):
                    return base_project
                if args == ("rev-parse", "--is-shallow-repository"):
                    return "false"
                raise AssertionError(f"unexpected git args: {args}")
            return run

        base_manifest = (
            '<manifest xmlns:android="http://schemas.android.com/apk/res/android"'
            ' package="com.fleetwatch.app" android:versionCode="16" android:versionName="0.8.0" />'
        )
        base_project = (
            'settings:\n  base:\n    MARKETING_VERSION: "0.8.0"\n    CURRENT_PROJECT_VERSION: "7"\n'
        )
        # Keep Expo counter independent (e.g., 99) while native advances 16/7 -> 17/8.
        self.write("mobile/app.json", '{"expo":{"version":"0.8.1","android":{"versionCode":99}}}')
        self.write("VERSION", "0.8.1")
        self._write_native("0.8.1", 17, 8)
        # Rerunning v0.8.1 excludes v0.8.1 and selects v0.8.0 again.
        self.assertEqual(
            gate.check_native_versions(
                self.root, "0.8.1", strict=True, candidate_tag="v0.8.1",
                git_runner=fake_git(base_manifest, base_project, ["v0.7.0", "v0.8.0", "v0.8.1"]),
            ),
            [],
        )
        # Reusing or lowering either counter fails.
        for a_code, i_code in ((16, 8), (15, 8), (17, 7), (17, 6)):
            with self.subTest(android=a_code, ios=i_code):
                self._write_native("0.8.1", a_code, i_code)
                errs = gate.check_native_versions(
                    self.root, "0.8.1", strict=True, candidate_tag="v0.8.1",
                    git_runner=fake_git(base_manifest, base_project, ["v0.8.0", "v0.8.1"]),
                )
                self.assertTrue(errs)
        # Changing marketing version fails.
        self._write_native("0.8.0", 17, 8)
        self.assertTrue(gate.check_native_versions(self.root, "0.8.1"))
        # Breaking either Info.plist binding fails.
        self._write_native("0.8.1", 17, 8, short_ver="0.8.1")
        self.assertIn("CFBundleShortVersionString", "\n".join(gate.check_native_versions(self.root, "0.8.1")))
        self._write_native("0.8.1", 17, 8, bundle_ver="8")
        self.assertIn("CFBundleVersion", "\n".join(gate.check_native_versions(self.root, "0.8.1")))
        # Missing baseline blocks strict release.
        self._write_native("0.8.1", 17, 8)
        errs = gate.check_native_versions(
            self.root, "0.8.1", strict=True, candidate_tag="v0.8.1",
            git_runner=fake_git(base_manifest, base_project, ["v0.8.1"]),
        )
        self.assertIn("baseline tag is missing", "\n".join(errs))

    def test_shallow_without_tag_still_checks_native_inputs(self):
        def shallow(*args):
            return {("tag", "--list", "v*"): "", ("rev-parse", "--is-shallow-repository"): "true"}[args]

        self._write_native("1.2.3", 17, 8)
        with redirect_stderr(StringIO()) as warning:
            self.assertEqual(gate.check_native_versions(self.root, strict=True, git_runner=shallow), [])
        self.assertIn("shallow checkout", warning.getvalue())
        manifest = self.root / gate.NATIVE_ANDROID_MANIFEST
        self.write(gate.NATIVE_ANDROID_MANIFEST, manifest.read_text().replace(' android:versionName="1.2.3"', ''))
        errors = gate.check_native_versions(self.root, strict=True, git_runner=shallow)
        self.assertIn("versionName", str(errors))

    def test_explicit_missing_baseline_is_fatal(self):
        self._write_native("1.2.3", 17, 8)
        def missing(*args):
            self.assertEqual(args[0], "show")
            raise OSError("missing ref")
        errors = gate.check_native_versions(self.root, baseline_ref="v1.2.2", git_runner=missing)
        self.assertIn("unreadable", str(errors))

    def test_numeric_prerelease_order(self):
        tags = ["v1.2.3-rc.2", "v1.2.3-rc.10"]
        self.assertEqual(gate.select_preceding_tag(tags, "v1.2.3"), tags[1])
        self.assertEqual(gate.select_preceding_tag(tags, tags[1]), tags[0])

    def test_repo_native_versions_pass_against_preceding_tag(self):
        repo_root = Path(__file__).resolve().parents[1]
        self.assertEqual(gate.check_native_versions(repo_root, strict=True), [])
