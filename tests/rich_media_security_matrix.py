"""Rich media contracts. Run with unittest discover -s tests -p rich_media_security_matrix.py."""
import http.client
import json
import os
import re
import subprocess
import unittest
from urllib.parse import quote

if __package__:
    from .e2e.harness import LiveDaemonCase, ROOT
else:
    from e2e.harness import LiveDaemonCase, ROOT


PREPARE = "/v1/preview/html/prepare"
WORKSPACE = "workspace://matrix/"
CHUNK_BYTES = 4 * 1024 * 1024
SVG = b'<svg xmlns="http://www.w3.org/2000/svg"><script>void 0</script></svg>'
CSP = (
    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; "
    "img-src data: blob:; media-src data: blob:; font-src data:; connect-src 'none'; "
    "frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';"
)


class MediaEndpoints(LiveDaemonCase):
    def start(self):
        self.workspace = self.root / "workspace"
        self.workspace.mkdir()
        config = json.loads(self.config.read_text(encoding="utf-8"))
        config["workspace_roots"] = {"matrix": str(self.workspace)}
        self.config.write_text(json.dumps(config), encoding="utf-8")
        super().start()

    def local(self, path, status, *, method="GET", byte_range=None, download=False):
        # The shared harness's request() handles JSON only.
        url = "/v1/media/local?path=" + quote(WORKSPACE + path, safe="")
        if download:
            url += "&download=1"
        headers = {"Authorization": f"Bearer {self.token}"}
        if byte_range:
            headers["Range"] = byte_range
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            conn.request(method, url, headers=headers)
            response = conn.getresponse()
            self.assertEqual(response.status, status, f"{method} {url} {byte_range}")
            data = response.read()
            if method == "HEAD":
                self.assertEqual(data, b"")
            return response.headers, data
        finally:
            conn.close()

    def test_policy_precedes_author_content_and_replaces_every_author_policy(self):
        author = (
            '<MeTa HTTP-EQUIV=" Content-Security-Policy " content="default-src *">'
            "<BASE href='https://example.invalid/'>"
            "<meta content='connect-src *' http-equiv = 'content-security-policy'>"
        )
        content = '<script>void 0</script></head><body><p>hello</p></body></html>'
        prefix = "<!doctype html><html><head>"
        html = prefix + author + content
        (self.workspace / "page.HTML").write_text(html, encoding="utf-8")
        for payload in ({"html": html}, {"path": WORKSPACE + "page.HTML"}):
            with self.subTest(source=next(iter(payload))):
                result = self.post(PREPARE, payload)
                self.assertEqual(result["source"], html)
                self.assertEqual(result["sandbox"], "allow-scripts")
                self.assertEqual(result["csp"], CSP)
                meta = f'<meta http-equiv="Content-Security-Policy" content="{CSP}">'
                self.assertEqual(result["srcdoc"], prefix + meta + content)

    def test_prepare_refusals(self):
        for unit in ("vh", "dvh", "lvh", "svh"):
            with self.subTest(unit=unit):
                html = f'<html><body style="height: 100{unit}"></body></html>'
                result = self.request("POST", PREPARE, json.dumps({"html": html}), expected=400)
                self.assertEqual(result["error"]["code"], "viewport_height_not_allowed")
        result = self.request("POST", PREPARE, json.dumps({"html": "plain text"}), expected=400)
        self.assertEqual(result["error"]["code"], "invalid_html_document")

    def test_workspace_policy_for_html_and_media(self):
        outside = self.root / "outside"
        outside.mkdir()
        hidden = self.workspace / ".env"
        hidden.mkdir()
        for folder in (outside, hidden):
            (folder / "page.html").write_bytes(b"<html>page</html>")
            (folder / "clip.mp3").write_bytes(b"ID3audio")
        redirect = self.workspace / "redirect"
        if os.name == "nt":
            subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(redirect), str(outside)],
                           capture_output=True, check=True)
            self.addCleanup(redirect.rmdir)
        else:
            redirect.symlink_to(outside, target_is_directory=True)
            self.addCleanup(redirect.unlink)
        for directory in (".env", "../outside", "redirect"):
            with self.subTest(directory=directory):
                payload = json.dumps({"path": WORKSPACE + directory + "/page.html"})
                self.request("POST", PREPARE, payload, expected=403)
                for method in ("GET", "HEAD"):
                    self.local(directory + "/clip.mp3", 403, method=method)

    def test_mismatched_types(self):
        for name, content in (("clip.mp4", b"<html>clip</html>"), ("drawing.png", SVG),
                              ("paper.pdf", b"plain text"), ("song.mp3", b"plain text")):
            with self.subTest(name=name):
                (self.workspace / name).write_bytes(content)
                _, body = self.local(name, 415)
                self.assertEqual(json.loads(body)["error"]["code"], "unsupported_media_type")
                self.local(name, 415, method="HEAD")

    def test_svg_and_forced_download_headers(self):
        for name, content, download in (("drawing.svg", SVG, False), ("song.mp3", b"ID3audio", True)):
            (self.workspace / name).write_bytes(content)
            for method in ("GET", "HEAD"):
                with self.subTest(name=name, method=method):
                    headers, body = self.local(name, 200, method=method, download=download)
                    self.assertEqual(headers["Content-Security-Policy"], "default-src 'none'; sandbox")
                    self.assertEqual(headers["X-Content-Type-Options"], "nosniff")
                    self.assertEqual(int(headers["Content-Length"]), len(content))
                    if download:
                        self.assertEqual(headers.get_content_disposition(), "attachment")
                    else:
                        self.assertEqual(headers.get_content_type(), "image/svg+xml")
                    if method == "GET":
                        self.assertEqual(body, content)

    def test_bounded_ranges_and_probe(self):
        content = b"ID3" + bytes(range(256)) * (CHUNK_BYTES // 256 + 1)
        total = len(content)
        name = "song.MP3"
        (self.workspace / name).write_bytes(content)
        for method in ("GET", "HEAD"):
            for spec, first, size in (("0-1023", 0, 1024), ("17-", 17, CHUNK_BYTES)):
                with self.subTest(method=method, spec=spec):
                    headers, body = self.local(name, 206, method=method, byte_range="bytes=" + spec)
                    self.assertEqual(headers["Accept-Ranges"], "bytes")
                    self.assertEqual(headers["Content-Range"], f"bytes {first}-{first + size - 1}/{total}")
                    self.assertEqual(int(headers["Content-Length"]), size)
                    if method == "GET":
                        self.assertEqual(body, content[first:first + size])
            for spec in ("20-10", f"{total}-", "invalid"):
                with self.subTest(method=method, spec=spec):
                    headers, _ = self.local(name, 416, method=method, byte_range="bytes=" + spec)
                    self.assertEqual(headers["Content-Range"], f"bytes */{total}")
        probe = self.get("/v1/media/probe?path=" + quote(WORKSPACE + name, safe=""))
        self.assertLess(len(json.dumps(probe)), 1024)
        self.assertEqual(probe["bytes"], total)
        self.assertEqual(probe["mime"], "audio/mpeg")
        self.assertTrue(probe["range_supported"])
        # MediaProbeResponse omits None values on the wire. Never invent a zero.
        for key in ("width", "height", "duration_ms", "page_count"):
            self.assertIsNone(probe.get(key), key)


def source(path):
    return (ROOT / path).read_text(encoding="utf-8")


class PreviewContainment(unittest.TestCase):
    def test_web_and_desktop_iframes(self):
        web = source("web/assets/html_preview_card.js")
        sandbox = source("desktop/src/previewSandbox.ts")
        card = source("desktop/src/components/HtmlPreviewCard.tsx")
        self.assertIn('frame.setAttribute("sandbox", "allow-scripts")', web)
        self.assertIn('frame.setAttribute("referrerpolicy", "no-referrer")', web)
        self.assertIn('export const PREVIEW_SANDBOX = "allow-scripts";', sandbox)
        self.assertRegex(card, r'<iframe\b[^>]*sandbox=\{PREVIEW_SANDBOX\}[^>]*referrerPolicy="no-referrer"')
        for code, name in ((web, "policy"), (sandbox, "PREVIEW_CSP")):
            expression = code.split("const " + name + " =", 1)[1].split('";', 1)[0] + '"'
            self.assertEqual("".join(re.findall(r'"([^"]*)"', expression)), CSP)
        self.assertNotRegex(web + card, r"allow-(same-origin|top-navigation|popups|forms)")

    def test_host_frame_sources(self):
        host = source("rust/crates/fw-daemon/src/web_host_routes/web_ui/boot.rs")
        policy = host.split("const CSP:", 1)[1].split(");", 1)[0]
        self.assertNotIn("unsafe-inline", policy.split("script-src ", 1)[1].split(";", 1)[0])
        self.assertIn("script-src-attr 'none'", policy)
        preview = source("rust/crates/fw-daemon/src/preview_routes/html_prepare.rs")
        directives = preview.split("const CSP:", 1)[1].split(");", 1)[0]
        self.assertEqual("".join(re.findall(r'"([^"]*)"', directives)), CSP)
        self.assertIn("crate::preview_routes::html_prepare::CSP", host)
        self.assertIn("sandbox allow-scripts; frame-ancestors 'self'", host)
        tauri = json.loads(source("desktop/src-tauri/tauri.conf.json"))
        for csp in (policy, tauri["app"]["security"]["csp"]):
            self.assertEqual(re.findall(r"frame-src\s+([^;]+)", csp), ["'self'"])

    def test_protocol_restricts_origin_and_destination_before_fetch(self):
        code = source("desktop/src-tauri/src/media_protocol.rs").split("#[cfg(test)]")[0]
        origin = source("desktop/src-tauri/src/origin.rs").split("#[cfg(test)]")[0]
        self.assertIn('SCHEME: &str = "orbis-media";', code)
        self.assertIn('if !trusted(label, request) {', code)
        self.assertIn('return empty(403);', code.split("if !trusted(label, request) {")[1].split("}")[0])
        self.assertIn('if let Some(origin) = value("origin")', code)
        self.assertIn("return allowed_origin(origin);", code)
        self.assertIn("trusted_origin(origin, cfg!(debug_assertions) && tauri::is_dev())", origin)
        self.assertIn("origin == APP || (dev && origin == DEV)", origin)
        self.assertNotIn('"null"', code + origin)
        self.assertIn('value("sec-fetch-dest").is_some_and', code)
        self.assertRegex(code, r'!matches!\([^,]+,\s*"image"\s*\|\s*"video"\s*\|\s*"audio"\s*\)')
