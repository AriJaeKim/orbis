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

    @patch.object(apk.subprocess, "run")
    def test_expected_version_override(self, sdk):
        sdk.return_value = subprocess.CompletedProcess([], 0, GOOD.replace(VERSION, "99.0.0"))
        with patch("sys.argv", ["verify", str(self.source), "--expected-version", "99.0.0",
                                "--output-dir", str(self.output)]):
            apk.main()
        self.assertTrue((self.output / apk.NAME).is_file())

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
        sdk.side_effect = [subprocess.CompletedProcess([], 0, GOOD), subprocess.CalledProcessError(1, "apksigner")]
        with self.assertRaises(subprocess.CalledProcessError):
            apk.package(self.source, self.output, True)
        self.assertEqual(list(self.output.iterdir()), [])

    @patch.object(apk.shutil, "which", return_value="apksigner")
    @patch.object(apk.subprocess, "run")
    def test_release_copy_and_checksums(self, sdk, _which):
        sdk.side_effect = [subprocess.CompletedProcess([], 0, out) for out in (GOOD, SIGNER, GOOD)]
        for required in (True, False):
            apk.package(self.source, self.output, required)
            data = self.source.read_bytes()
            self.assertEqual((self.output / apk.NAME).read_bytes(), data)
            expected = hashlib.sha256(data).hexdigest() + "  Orbis-android.apk\n"
            self.assertEqual((self.output / "SHA256SUMS.txt").read_bytes(), expected.encode())
        self.assertEqual(sdk.call_count, 3)
        self.assertEqual(sdk.call_args_list[0].args[0][:3], ["aapt", "dump", "badging"])
        self.assertEqual(sdk.call_args_list[1].args[0][:3], ["apksigner", "verify", "--print-certs"])

    @patch.object(apk.shutil, "which", return_value="sdk/apksigner.bat")
    @patch.object(apk.subprocess, "run")
    def test_windows_signer_uses_sdk_jar(self, run, _which):
        apk.signer_report(self.source)
        self.assertEqual(run.call_args.args[0], ["java", "-jar", str(Path("sdk/lib/apksigner.jar")),
                                                 "verify", "--print-certs", str(self.source)])
