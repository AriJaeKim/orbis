"""Resource and native view wiring checks for the zero-Gradle Android shell."""
import json
import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FW_APP = ROOT / "android" / "fw-app"
MAIN = FW_APP / "src" / "com" / "fleetwatch" / "app" / "MainActivity.java"


class AndroidShellTests(unittest.TestCase):
    def test_obsidian_shell_palette(self) -> None:
        fixture = ROOT / "tests" / "fixtures" / "android_palette.json"
        palette = json.loads(fixture.read_text(encoding="utf-8"))["orbis"]["dark"]
        self.assertEqual(palette, {
            "canvas": "#080A0E", "surface": "#12151A", "border": "#1E2228", "accent": "#7DC9FC",
        })
        resources = ET.parse(FW_APP / "res" / "values" / "styles.xml")
        main = MAIN.read_text(encoding="utf-8")
        for role, resource, constant in (
            ("canvas", "orbis_canvas_bg", "CANVAS_BG_COLOR"),
            ("surface", "orbis_surface", "CARD_BG_COLOR"),
            ("border", "orbis_border", "CARD_BORDER_COLOR"),
            ("accent", "orbis_accent", "ACCENT"),
        ):
            self.assertEqual(resources.findtext(f"color[@name='{resource}']"), palette[role])
            self.assertIn(f"int {constant} = 0xFF{palette[role][1:]};", main)
        theme = resources.find("style[@name='Theme.FleetWatch']")
        for attr in ("windowBackground", "statusBarColor", "navigationBarColor"):
            self.assertEqual(theme.findtext(f"item[@name='android:{attr}']"), "@color/orbis_canvas_bg")
        self.assertIn("webView.setBackgroundColor(CANVAS_BG_COLOR)", main)

    def test_grouped_settings_and_floating_actions(self) -> None:
        main = MAIN.read_text(encoding="utf-8")
        start = main.index("private void showSettingsDialog()")
        sub = main.index("private void showFloatingDialog()", start)
        bridge = main.index("private final PhoneSettingsBridge", sub)
        top, floating = main[start:sub], main[sub:bridge]
        self.assertEqual(re.findall(r'sheet\.(\w+)\(', top), [
            "heading", "action", "action", "divider", "action", "divider", "heading", "action", "dialog",
        ])
        for item in ('heading("Connection")', '"Server URL", this::showUrlDialog',
                     '"Reload", this::reloadPage', '"Floating & PiP', "this::showFloatingDialog",
                     'heading("App Update · v" + APP_VERSION)', '"Update APK", this::triggerApkUpdate'):
            self.assertIn(item, top)
        self.assertIn("this::showSettingsDialog, this::showUrlDialog", main[bridge:])
        self.assertIn('"Floating & PiP", this::showSettingsDialog', floating)
        bubbles, pip = floating.split("if (isPipSupported())")
        self.assertIn("if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)", bubbles)
        self.assertEqual(bubbles.count("sheet.action("), 6)
        for callback in ("this::floatAsBubble", "this::openOrRequestBubbleSettings",
                         "configureBubbles(true)", "setAutoBubbleOnLeaveEnabled(next)",
                         "configureBubbles(false)", "this::testMessageBubble"):
            self.assertIn(callback, bubbles)
        self.assertEqual(pip.count("sheet.action("), 2)
        self.assertIn("this::enterPipMode", pip)
        self.assertIn("setPipEnabled(next)", pip)
        for section in (top, floating):
            self.assertIn("showDialogTracked(sheet.dialog())", section)

    def test_compact_failover_and_recovery_actions(self) -> None:
        main = MAIN.read_text(encoding="utf-8")
        banner = main[main.index("failoverBanner = new"):main.index("content.addView(webView")]
        self.assertIn("BANNER_HEIGHT_DP = 36;", main)
        self.assertIn("CARD_BORDER_DP = 1;", main)
        self.assertIn("strip.setBackgroundColor(CARD_BG_COLOR)", banner)
        self.assertIn("failoverBanner.setBackgroundColor(CARD_BORDER_COLOR)", banner)
        self.assertIn("dp(BANNER_HEIGHT_DP) - dp(CARD_BORDER_DP)", banner)
        self.assertIn('cardText("×", TITLE_TEXT_SP, CARD_DETAIL_COLOR)', banner)
        self.assertIn("remove(KEY_PRIMARY)", banner)
        overlay = main[main.index("private View buildErrorOverlay()"):main.index("private void showVpnError")]
        self.assertEqual(re.findall(r"card.addView\((\w+)\)", overlay),
                         ["errorTitle", "errorDetail", "errorAction", "links"])
        self.assertIn("links.setOrientation(LinearLayout.HORIZONTAL)", overlay)
        self.assertIn('addErrorLink(links, "Server", v -> showUrlDialog())', overlay)
        self.assertIn('addErrorLink(links, "Settings", v -> showSettingsDialog())', overlay)
        self.assertIn('addErrorLink(links, "Switch Back", v -> probeServers(true, false))', overlay)
        state = main[main.index("private void showFailoverBanner()"):main.index("private boolean transportAllowed(")]
        self.assertIn("String primary = primaryServer()", state)
        self.assertIn("int visibility = primary.isEmpty() ? View.GONE : View.VISIBLE", state)
        for view in ("failoverBanner", "switchBack"):
            self.assertIn(f"{view}.setVisibility(visibility)", state)
