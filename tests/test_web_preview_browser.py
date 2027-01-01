"""Optional headless Chrome check for the dashboard and preview CSP boundary."""
from __future__ import annotations

import json
import os
import unittest
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
DAEMON = ROOT / "rust/crates/fw-daemon/src"
UI = DAEMON / "web_host_routes/web_ui"


def policy(path):
    source = path.read_text(encoding="utf-8").split("const CSP: &str = concat!(", 1)[1].split(");", 1)[0]
    return "".join(json.loads(line.strip().rstrip(",")) for line in source.splitlines() if line.strip())


class PreviewBrowserTests(unittest.TestCase):
    def test_only_the_sandbox_can_execute_inline_charts(self):
        try:
            from playwright.sync_api import sync_playwright
        except ImportError:
            self.skipTest("requires Playwright and Chromium")
        dashboard = policy(UI / "boot.rs")
        preview = policy(DAEMON / "preview_routes/html_prepare.rs") + " sandbox allow-scripts; frame-ancestors 'self'"
        chart = "<p>waiting</p><script>document.querySelector('p').textContent = 'drawn ' + self.origin</script>"
        shell = '<main></main><script>window.inlineRan = true</script><script src="/assets/html_preview_card.js"></script>'

        def serve(route):
            path = urlsplit(route.request.url).path
            if path in ("/", "/assets/preview-frame.html"):
                body = shell if path == "/" else (UI / "preview-frame.html").read_text(encoding="utf-8")
                route.fulfill(content_type="text/html", body=body,
                              headers={"Content-Security-Policy": dashboard if path == "/" else preview})
            elif path in ("/assets/html_preview_card.js", "/assets/generated/v1-routes.js"):
                route.fulfill(content_type="application/javascript", path=ROOT / "web" / path[1:])
            elif path == "/v1/preview/html/prepare":
                route.fulfill(status=501)
            elif path == "/v1/preview/html/validate":
                route.fulfill(json={"ok": True})
            else:
                route.abort()

        with sync_playwright() as pw:
            executable = os.getenv("CHROME_BIN", pw.chromium.executable_path)
            if not Path(executable).is_file():
                self.skipTest("set CHROME_BIN to a Chromium executable")
            browser = pw.chromium.launch(executable_path=executable)
            page = browser.new_page()
            page.route("**/*", serve)
            page.goto("https://orbis.test/")
            self.assertFalse(page.evaluate("Boolean(window.inlineRan)"))
            page.evaluate("html => fwHtmlPreview.render(document.querySelector('main'), {html})", chart)
            outer = page.locator("iframe[src]")
            outer.wait_for(timeout=5000)
            self.assertEqual(outer.get_attribute("sandbox"), "allow-scripts")
            self.assertTrue(outer.get_attribute("src").startswith("/assets/preview-frame.html#"))
            document = page.frame_locator("iframe").frame_locator("iframe")
            self.assertEqual(document.locator("p").inner_text(timeout=5000), "drawn null")
            self.assertIsNone(outer.evaluate("frame => frame.contentDocument"))
            browser.close()
