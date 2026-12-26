"""Offline Android metadata checks. No JDK or Android SDK discovery."""
import json
import runpy
import shutil
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "android" / "fw-app"
VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
ANDROID = "{http://schemas.android.com/apk/res/android}"
BUILDER = runpy.run_path(str(APP / "build_fw_apk.py"))


class AndroidVersionTests(unittest.TestCase):
    def test_builder_reads_and_validates_root_version(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
            root = Path(tmp)
            script = root / "android/fw-app/build_fw_apk.py"
            script.parent.mkdir(parents=True)
            shutil.copyfile(APP / script.name, script)
            version = root / "VERSION"
            version.write_text("7.8.9\n", encoding="utf-8")
            self.assertEqual(runpy.run_path(str(script))["VERSION_NAME"], "7.8.9")
            version.write_text("../invalid", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "VERSION"):
                runpy.run_path(str(script))

    def test_package_metadata(self):
        manifest = ET.parse(APP / "AndroidManifest.xml").getroot()
        self.assertEqual(manifest.get(ANDROID + "versionName"), VERSION)
        # 0.6.0 used code 14. Android refuses an update whose code is not higher.
        self.assertGreater(int(manifest.attrib[ANDROID + "versionCode"]), 14)

    def test_artifact_metadata(self):
        self.assertEqual(BUILDER["APK_NAME"], f"fleet-watch-{VERSION}.apk")
        self.assertEqual(BUILDER["UNSIGNED_NAME"], f"fleet-watch-{VERSION}-unsigned.apk")
        with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
            path = BUILDER["write_release_manifest"](tmp, BUILDER["APK_NAME"], "0" * 64, 1)
            metadata = json.loads(Path(path).read_text(encoding="utf-8"))
        self.assertEqual(metadata["version"], VERSION)
        self.assertEqual(metadata["apk"], BUILDER["APK_NAME"])

    def test_native_ui_uses_generated_version(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
            path = BUILDER["write_build_config"](tmp, "")
            config = Path(path).read_text(encoding="utf-8")
        self.assertIn(f'static final String VERSION_NAME = "{VERSION}";', config)
        main = (APP / "src/com/fleetwatch/app/MainActivity.java").read_text(encoding="utf-8")
        self.assertIn("APP_VERSION = BuildConfig.VERSION_NAME;", main)
