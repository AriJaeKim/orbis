"""Static contract and hygiene tests for the minimal iOS SwiftUI WKWebView app (ios/FleetWatchApp/)."""
from __future__ import annotations

import json
import plistlib
import re
import struct
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tests.support.web_page import dashboard_source  # noqa: E402

IOS_DIR = ROOT / "ios"
IOS_APP = IOS_DIR / "FleetWatchApp"
EXPECTED_FILES = (
    IOS_APP / "project.yml",
    IOS_APP / "Info.plist",
    IOS_APP / "Assets.xcassets" / "Contents.json",
    IOS_APP / "Assets.xcassets" / "AppIcon.appiconset" / "Contents.json",
    IOS_APP / "Sources" / "FleetWatchApp.swift",
    IOS_APP / "Sources" / "ContentView.swift",
    IOS_APP / "Sources" / "WebView.swift",
    IOS_DIR / "README.md",
)


class IosFleetWatchAppContractTests(unittest.TestCase):
    def test_expected_files_exist_with_lf_line_endings(self) -> None:
        for path in EXPECTED_FILES:
            with self.subTest(path=str(path.relative_to(ROOT))):
                self.assertTrue(path.is_file(), f"Missing expected iOS file: {path}")
                data = path.read_bytes()
                self.assertNotIn(b"\r", data, f"CRLF found in {path}")
                self.assertTrue(data.endswith(b"\n"), f"Missing trailing newline in {path}")

    def test_xcodegen_project_spec_contract(self) -> None:
        spec = (IOS_APP / "project.yml").read_text(encoding="utf-8")
        self.assertIn("com.fleetwatch.ios", spec)
        self.assertIn('iOS: "16.0"', spec)
        self.assertIn("Info.plist", spec)
        self.assertIn("Sources", spec)
        self.assertIn("Assets.xcassets", spec)
        self.assertIn("ASSETCATALOG_COMPILER_APPICON_NAME: AppIcon", spec)

    def test_bundle_versions_follow_orbis_release(self) -> None:
        version = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
        spec = (IOS_APP / "project.yml").read_text(encoding="utf-8")
        self.assertEqual(re.findall(r'^ +MARKETING_VERSION: "([^"]+)"$', spec, re.M), [version])
        builds = re.findall(r'^ +CURRENT_PROJECT_VERSION: "([0-9]+)"$', spec, re.M)
        self.assertEqual(len(builds), 1)
        self.assertGreater(int(builds[0]), 6)  # 0.7.0 used build 6.
        plist = plistlib.loads((IOS_APP / "Info.plist").read_bytes())
        self.assertEqual(plist["CFBundleShortVersionString"], "$(MARKETING_VERSION)")
        self.assertEqual(plist["CFBundleVersion"], "$(CURRENT_PROJECT_VERSION)")

    def test_remote_guide_distinguishes_ios_app_from_offline_sample(self) -> None:
        guide = (ROOT / "docs" / "REMOTE.md").read_text(encoding="utf-8")
        self.assertIn("../ios/FleetWatchApp/", guide)
        self.assertIn("FWDashboardSample.swift", guide)
        self.assertNotIn("would require an app project", " ".join(guide.split()))

    def test_app_icon_asset_catalog_and_opaque_1024_png(self) -> None:
        icon_set = IOS_APP / "Assets.xcassets" / "AppIcon.appiconset"
        contents = json.loads((icon_set / "Contents.json").read_text(encoding="utf-8"))
        images = contents.get("images") or []
        self.assertTrue(
            any(
                img.get("filename") == "AppIcon-1024.png"
                and img.get("platform") == "ios"
                and img.get("size") == "1024x1024"
                for img in images
            ),
            contents,
        )
        raw = (icon_set / "AppIcon-1024.png").read_bytes()
        self.assertTrue(raw.startswith(b"\x89PNG\r\n\x1a\n"))
        self.assertEqual(raw[12:16], b"IHDR")
        width, height, bit_depth, color_type = struct.unpack(">IIBB", raw[16:26])
        self.assertEqual((width, height), (1024, 1024))
        self.assertEqual(bit_depth, 8)
        self.assertEqual(color_type, 2, "iOS AppIcon-1024.png must be opaque RGB (no alpha channel)")

    def test_info_plist_parses_and_enforces_ats(self) -> None:
        with (IOS_APP / "Info.plist").open("rb") as handle:
            plist = plistlib.load(handle)
        self.assertEqual(plist["CFBundleDisplayName"], "Fleet Watch")
        self.assertEqual(plist["UIUserInterfaceStyle"], "Dark")
        self.assertTrue(plist["LSRequiresIPhoneOS"])
        ats = plist["NSAppTransportSecurity"]
        self.assertFalse(ats["NSAllowsArbitraryLoads"])
        self.assertTrue(ats["NSAllowsLocalNetworking"])

    def test_swift_sources_implement_webview_theme_and_settings_controls(self) -> None:
        app_swift = (IOS_APP / "Sources" / "FleetWatchApp.swift").read_text(encoding="utf-8")
        content_swift = (IOS_APP / "Sources" / "ContentView.swift").read_text(encoding="utf-8")
        webview_swift = (IOS_APP / "Sources" / "WebView.swift").read_text(encoding="utf-8")

        self.assertIn("@main", app_swift)
        self.assertIn("ContentView()", app_swift)

        self.assertIn("#131314", webview_swift)
        self.assertIn("UIViewRepresentable", webview_swift)
        self.assertIn("WKWebView", webview_swift)
        self.assertIn("allowsBackForwardNavigationGestures = true", webview_swift)
        self.assertIn("contentInsetAdjustmentBehavior", webview_swift)
        self.assertIn("func webViewWebContentProcessDidTerminate(_ webView: WKWebView)", webview_swift)
        self.assertIn("RetryWindow", webview_swift)

        self.assertIn("Server URL", content_swift)
        self.assertIn("Reload Page", content_swift)
        self.assertIn("Check Updates", content_swift)
        self.assertIn(".sheet(isPresented:", content_swift)

    def test_native_gear_steps_aside_while_web_settings_sheet_is_open(self) -> None:
        # The native gear sits above the WKWebView, so web z-index cannot stop it covering
        # the web Settings sheet's Close button; the page must tell the shell instead.
        content_swift = (IOS_APP / "Sources" / "ContentView.swift").read_text(encoding="utf-8")
        webview_swift = (IOS_APP / "Sources" / "WebView.swift").read_text(encoding="utf-8")
        index_html = dashboard_source()

        self.assertIn('static let chromeMessageName = "fwChrome"', webview_swift)
        self.assertIn("WeakScriptMessageHandler(target: context.coordinator)", webview_swift)
        self.assertIn("removeScriptMessageHandler", webview_swift)
        self.assertIn("ServerURLValidator.isSameOrigin(trusted, origin)", webview_swift)
        self.assertIn("if !webController.webSettingsOpen {\n                settingsTriggerButton", content_swift)

        self.assertIn("window.webkit.messageHandlers.fwChrome", index_html)
        self.assertIn("postMessage({ settingsOpen: open })", index_html)

    def test_ios_readme_documents_three_step_build_and_sideload(self) -> None:
        readme = (IOS_DIR / "README.md").read_text(encoding="utf-8")
        self.assertIn("xcodegen generate", readme)
        self.assertIn("com.fleetwatch.ios", readme)
        self.assertIn("1. **", readme)
        self.assertIn("2. **", readme)
        self.assertIn("3. **", readme)


if __name__ == "__main__":
    unittest.main()
