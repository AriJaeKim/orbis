import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import verify_android_apk as apk  # noqa: E402

VERSION = (Path(__file__).resolve().parents[1] / "VERSION").read_text().strip()
GOOD = f"package: name='com.orbis.mobile' versionCode='16' versionName='{VERSION}' platformBuildVersionName='36'"
GOOD_MANIFEST = f"""<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.orbis.mobile"
    android:versionCode="17"
    android:versionName="{VERSION}">
    <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="36" />
    <uses-permission android:name="android.permission.INTERNET" />
    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
    <uses-permission-sdk-23 android:name="android.permission.USE_BIOMETRIC" />
    <application android:allowBackup="false" android:usesCleartextTraffic="true" />
</manifest>
"""
SIGNER = "Signer #1 certificate DN: CN=Orbis, O=Release"


class AndroidRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / "build.apk"
        self.output = self.root / "release"
        self.build()

    def build(self, **extra):
        with zipfile.ZipFile(self.source, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("classes.dex", b"dex\n035")
            z.writestr("AndroidManifest.xml", extra.pop("AndroidManifest.xml", b"manifest"))
            for name, data in extra.items():
                z.writestr(name, data)

    def test_expo_config(self):
        mobile = Path(__file__).resolve().parents[1] / "mobile"
        expo = json.loads((mobile / "app.json").read_text())["expo"]
        self.assertEqual(expo["android"]["package"], "com.orbis.mobile")
        self.assertEqual(expo["version"], VERSION)
        self.assertGreater(expo["android"]["versionCode"], 15)
        config = json.loads((mobile / "package.json").read_text())
        excluded = config["expo"]["autolinking"]["android"]["exclude"]
        self.assertTrue({"@expo/dom-webview", "react-native-webview"} <= set(excluded))

    def test_metadata(self):
        apk.check_metadata(GOOD)
        for bad in ["", GOOD.replace("16", "15"), GOOD.replace("16", "x"),
                    GOOD.replace("mobile", "other"), GOOD.replace(VERSION, "99.0.0")]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                apk.check_metadata(bad)

    @patch.object(apk.shutil, "which", return_value="apkanalyzer")
    @patch.object(apk.subprocess, "run")
    def test_expected_version_override(self, sdk, _which):
        manifest = GOOD_MANIFEST.replace(VERSION, "99.0.0").replace('versionCode="17"', 'versionCode="16"')
        sdk.side_effect = [
            subprocess.CompletedProcess([], 0, GOOD.replace(VERSION, "99.0.0")),
            subprocess.CompletedProcess([], 0, manifest),
        ]
        with patch("sys.argv", ["verify", str(self.source), "--expected-version", "99.0.0", "--expected-code", "16",
                                "--output-dir", str(self.output)]):
            apk.main()
        self.assertTrue((self.output / apk.NAME).is_file())

    @patch.object(apk.shutil, "which", return_value="sdk/bin/apkanalyzer.bat")
    @patch.object(apk.subprocess, "run")
    def test_windows_analyzer_uses_sdk_classpath(self, run, _which):
        path = Path("signed & staged.apk")
        apk.manifest_report(path)
        self.assertEqual(run.call_args.args[0], [
            "java", "-Dcom.android.sdklib.toolsdir=sdk", "-classpath", str(Path("sdk/lib/apkanalyzer-classpath.jar")),
            "com.android.tools.apk.analyzer.ApkAnalyzerCli", "manifest", "print", str(path)])

    @patch.object(apk, "verify")
    def test_cli_requires_expo_code_by_default(self, verify):
        with patch("sys.argv", ["verify", str(self.source)]):
            apk.main()
        self.assertEqual(verify.call_args.kwargs["expected_code"], apk.resolve_expo_release_inputs()[1])

    def test_stock_react_native(self):
        lib = "lib/arm64-v8a/libreactnative.so"
        stock = b"RCTWebView\x00ReactAccessibilityDelegate\x00android.webkit.WebView"
        self.build(**{lib: stock, "classes2.dex": stock})
        apk.check_contents(self.source)
        for marker in (b"react-native-webview", b"Landroid/webkit/WebView;"):
            with self.subTest(marker=marker), self.assertRaisesRegex(ValueError, "WebView"):
                self.build(**{lib: stock + marker})
                apk.check_contents(self.source)

    def test_webview_in_any_entry(self):
        for name, data in [("classes2.dex", b"Landroid/webkit/WebView;"),
                           ("assets/webVIEW/index.html", b""),
                           ("lib/arm64-v8a/lib.so", b"react-native-webview"),
                           ("assets/index.android.bundle", b"x" * 1048574 + b"@expo/dom-webview"),
                           ("AndroidManifest.xml", "WebView".encode("utf-16le")),
                           ("assets/autolinking.json", b"CustomWebView"),
                           ("classes2.dex", b"Lcom/reactnativecommunity/webview/RNCWebView;"),
                           ("classes2.dex", b"Lexpo/modules/webview/Example;"),
                           ("assets/pkg", b"com.reactnativecommunity.webview"),
                           ("assets/layout.xml", b"android.webkit.WebView"),
                           ("lib/arm64-v8a/libother.so", b"RCTWebView"),
                           ("resources.arsc", "expo.modules.webview".encode("utf-16be"))]:
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "WebView"):
                self.build(**{name: data})
                apk.check_contents(self.source)

    def test_missing_dex(self):
        with zipfile.ZipFile(self.source, "w") as z:
            z.writestr("AndroidManifest.xml", b"")
        with self.assertRaises(ValueError):
            apk.check_contents(self.source)

    def test_rejects_any_debug_signer_and_missing_dn(self):
        for report in ["", "Signer #1 certificate DN: ", SIGNER + "\nSigner #2 certificate DN: CN=Android Debug"]:
            with self.assertRaises(ValueError):
                apk.check_signers(report)

    @patch.object(apk.shutil, "which", return_value="apksigner")
    @patch.object(apk.subprocess, "run")
    def test_signature_failure_does_not_publish(self, sdk, _which):
        sdk.side_effect = [
            subprocess.CompletedProcess([], 0, GOOD),
            subprocess.CompletedProcess([], 0, GOOD_MANIFEST.replace('versionCode="17"', 'versionCode="16"')),
            subprocess.CalledProcessError(1, "apksigner"),
        ]
        with self.assertRaises(subprocess.CalledProcessError):
            apk.package(self.source, self.output, True)
        self.assertEqual(list(self.output.iterdir()), [])

    @patch.object(apk.shutil, "which", side_effect=lambda tool: tool)
    @patch.object(apk.subprocess, "run")
    def test_release_copy_and_checksums(self, sdk, _which):
        manifest = GOOD_MANIFEST.replace('versionCode="17"', 'versionCode="16"')
        sdk.side_effect = [subprocess.CompletedProcess([], 0, out) for out in (GOOD, manifest, SIGNER, GOOD, manifest)]
        for required in (True, False):
            apk.package(self.source, self.output, required)
            data = self.source.read_bytes()
            self.assertEqual((self.output / apk.NAME).read_bytes(), data)
            expected = hashlib.sha256(data).hexdigest() + "  Orbis-android.apk\n"
            self.assertEqual((self.output / "SHA256SUMS.txt").read_bytes(), expected.encode())
        self.assertEqual(sdk.call_count, 5)
        self.assertEqual(sdk.call_args_list[0].args[0][:3], ["aapt", "dump", "badging"])
        self.assertEqual(sdk.call_args_list[1].args[0][:3], ["apkanalyzer", "manifest", "print"])
        self.assertEqual(sdk.call_args_list[2].args[0][:3], ["apksigner", "verify", "--print-certs"])

    def test_manifest_xml_accepts_valid_profiles_and_rejects_violations(self):
        info = apk.check_manifest_xml(GOOD_MANIFEST, expected_version=VERSION, expected_code=17)
        self.assertEqual(info["package"], "com.orbis.mobile")
        self.assertEqual(info["versionCode"], 17)
        self.assertEqual(info["targetSdkVersion"], 36)
        https_xml = GOOD_MANIFEST.replace('usesCleartextTraffic="true"', 'usesCleartextTraffic="false"')
        apk.check_manifest_xml(https_xml, expected_version=VERSION, expected_code=17, profile="https-only")

        bad_cases = (
            ("code 16 for 17", GOOD_MANIFEST.replace('versionCode="17"', 'versionCode="16"')),
            ("wrong package fleetwatch", GOOD_MANIFEST.replace("com.orbis.mobile", "com.fleetwatch.app")),
            ("wrong versionName", GOOD_MANIFEST.replace(VERSION, "0.0.1")),
            ("lower targetSdk", GOOD_MANIFEST.replace('targetSdkVersion="36"', 'targetSdkVersion="34"')),
            ("flipped allowBackup", GOOD_MANIFEST.replace('allowBackup="false"', 'allowBackup="true"')),
            ("flipped cleartext", GOOD_MANIFEST.replace('usesCleartextTraffic="true"', 'usesCleartextTraffic="false"')),
            ("extra permission", GOOD_MANIFEST.replace(
                "<application", '<uses-permission android:name="android.permission.CAMERA" />\n    <application')),
            ("extra sdk23 permission", GOOD_MANIFEST.replace(
                "<application", '<uses-permission-sdk-23 android:name="android.permission.RECORD_AUDIO" />\n    <application')),
            ("missing INTERNET", GOOD_MANIFEST.replace('<uses-permission android:name="android.permission.INTERNET" />', "")),
            ("capped INTERNET", GOOD_MANIFEST.replace(
                'android.permission.INTERNET" />', 'android.permission.INTERNET" android:maxSdkVersion="32" />')),
            ("unreadable XML", "<manifest><broken"),
            ("empty XML", "   "),
        )
        for label, xml in bad_cases:
            with self.subTest(case=label), self.assertRaises(ValueError):
                apk.check_manifest_xml(xml, expected_version=VERSION, expected_code=17)

    @patch.object(apk.shutil, "which", return_value="apkanalyzer")
    @patch.object(apk.subprocess, "run")
    def test_manifest_rejection_blocks_staging_and_checksums(self, sdk, _which):
        badging = GOOD.replace("versionCode='16'", "versionCode='17'")
        bad_manifest = GOOD_MANIFEST.replace(
            "<application", '<uses-permission android:name="android.permission.READ_CONTACTS" />\n    <application')
        sdk.side_effect = [
            subprocess.CompletedProcess([], 0, badging),
            subprocess.CompletedProcess([], 0, bad_manifest),
        ]
        with self.assertRaisesRegex(ValueError, "READ_CONTACTS"):
            apk.package(self.source, self.output, expected_code=17)
        self.assertEqual(list(self.output.iterdir()), [])

    @patch.object(apk.shutil, "which", return_value="sdk/apksigner.bat")
    @patch.object(apk.subprocess, "run")
    def test_windows_signer_uses_sdk_jar(self, run, _which):
        apk.signer_report(self.source)
        self.assertEqual(run.call_args.args[0], ["java", "-jar", str(Path("sdk/lib/apksigner.jar")),
                                                 "verify", "--print-certs", str(self.source)])
