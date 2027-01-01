"""Tests for the dashboard packed into the Android app and the rules for using it."""
from __future__ import annotations

import ast
import base64
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import unittest
import zipfile
from html.parser import HTMLParser
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tests import test_fw_android_app as fw  # noqa: E402

import web_shell  # noqa: E402  (test_fw_android_app adds android/fw-app to the path)

WEB_UI_RS = ROOT / "rust" / "crates" / "fw-daemon" / "src" / "web_host_routes" / "web_ui"
FIXTURE = ROOT / "tests" / "fixtures" / "web_shell"
JAVA = fw.FW_APP / "src" / "com" / "fleetwatch" / "app"
JAVA_TEST = fw.FW_APP / "test" / "com" / "fleetwatch" / "app" / "WebShellTest.java"


class BootScripts(HTMLParser):
    def __init__(self):
        super().__init__()
        self.scripts = []
        self.template_depth = 0
        self.in_script = False

    def handle_starttag(self, tag, attrs):
        if tag == "template":
            self.template_depth += 1
        elif tag == "script" and not self.template_depth:
            self.scripts.append((dict(attrs), ""))
            self.in_script = True

    def handle_data(self, data):
        if self.in_script:
            attrs, body = self.scripts[-1]
            self.scripts[-1] = (attrs, body + data)

    def handle_endtag(self, tag):
        if tag == "template":
            self.template_depth -= 1
        elif tag == "script":
            self.in_script = False


class WebShellBuildTests(unittest.TestCase):
    def test_blake3_known_answers(self) -> None:
        # First 32 bytes from the official BLAKE3 test vectors; input byte i is i % 251.
        vectors = {
            0: "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
            1: "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213",
            1023: "10108970eeda3eb932baac1428c7a2163b0e924c9a9e25b35bba72b28f70bd11",
            1024: "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7",
            1025: "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444",
            2048: "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a",
            2049: "5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030",
            3072: "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2",
            3073: "7124b49501012f81cc7f11ca069ec9226cecb8a2c850cfe644e327d22d3e1cd3",
            31744: "62b6960e1a44bcc1eb1a611a8d6235b6b4b78f32e7abc4fb4c6cdcce94895c47",
        }
        for size, digest in vectors.items():
            with self.subTest(size=size):
                self.assertEqual(web_shell.blake3_hex(bytes(i % 251 for i in range(size))), digest)

    def test_fixture_matches_the_manifest_the_daemon_test_checks(self) -> None:
        files = web_shell.build_shell(FIXTURE / "web")
        self.assertEqual(files["manifest.json"], (FIXTURE / "expected-manifest.json").read_bytes())
        self.assertEqual(sorted(files), ["assets/bundles/dashboard.css", "assets/bundles/tour.js",
                                         "assets/peer_nodes.js", "assets/styles/projects-overhaul.css",
                                         "index.html", "manifest.json"])

    def test_dashboard_manifest_hashes_every_packed_file(self) -> None:
        files = web_shell.build_shell(ROOT / "web")
        manifest = json.loads(files["manifest.json"])
        self.assertEqual(manifest["schema_version"], 1)
        self.assertEqual(manifest["index_sha256"], hashlib.sha256(files["index.html"]).hexdigest())
        self.assertEqual({"/" + name for name in files} - {"/index.html", "/manifest.json"}, set(manifest["assets"]))
        # The daemon's manifest names exactly the assets built into it.
        embedded = []
        for name in ("embedded_assets.rs", "embedded_bundles.rs"):
            table = (WEB_UI_RS / name).read_text(encoding="utf-8").split("&[EmbeddedAsset] = &[")[-1]
            table = table.split("&[(&str, &str, &[u8])] = &[")[-1].split("\n];")[0]
            embedded += re.findall(r'\(\s*"([^"]+)",\s*\w+,', table)
        self.assertGreater(len(embedded), 100)
        self.assertEqual(sorted(manifest["assets"]), sorted("/assets/" + path for path in embedded))
        lines = [f"/ {manifest['index_sha256']}\n"]
        lines += [f"{path} {digest}\n" for path, digest in sorted(manifest["assets"].items())]
        self.assertEqual(manifest["bundle_hash"], hashlib.sha256("".join(lines).encode()).hexdigest())
        self.assertGreater(files["index.html"].count(b"?v="), 0)
        for name, data in files.items():
            if name.startswith("assets/bundles/"):
                self.assertEqual(web_shell.bundle_parts(Path(name).suffix, data), [], name)
        # The page's own links to bundles, lazy scripts included, carry the packed hash.
        page = files["index.html"].decode("utf-8")
        self.assertIn('<style id="fwBootStyle">', page)
        self.assertNotIn('href="/assets/bundles/boot.css"', page)
        # The boot entry imports the route table. The manifest and the two
        # state reads are separate from these three immutable shell resources.
        markup = re.sub(r"<template data-fw-runtime>.*?</template>", "", page, flags=re.S)
        self.assertNotRegex(markup, r'<link [^>]*rel="(?:stylesheet|preload|modulepreload)"')
        self.assertNotRegex(page, r"(?i)\son[a-z]+\s*=")
        parser = BootScripts()
        parser.feed(page)
        parser.close()
        scripts = sorted(parser.scripts, key=lambda pair: "src" in pair[0])
        self.assertEqual(len(scripts), 3)
        self.assertEqual([tag for tag, _ in scripts[:2]], [{"type": "application/ld+json"}, {"type": "importmap"}])
        key = base64.b64encode(hashlib.sha256(scripts[1][1].replace("\r\n", "\n").encode()).digest()).decode()
        policy = (WEB_UI_RS / "boot.rs").read_text(encoding="utf-8")
        self.assertIn(f"script-src 'self' 'sha256-{key}';", policy)
        self.assertEqual(set(scripts[2][0]), {"defer", "src"})
        self.assertRegex(scripts[2][0]["src"], r'^/assets/bundles/boot-appearance\.js\?v=[0-9a-f]{16}$')
        self.assertFalse(scripts[2][1])
        boot = ("index.html", "assets/bundles/boot-appearance.js", "assets/generated/v1-routes.js")
        self.assertLessEqual(sum(len(files[name]) for name in boot), 420 * 1024)
        lazy = re.findall(r'<link [^>]*rel="lazy-script" href="(/assets/[^"?]+)\?v=([0-9a-f]+)"', page)
        self.assertEqual(len(lazy), page.count('rel="lazy-script" href='))
        self.assertGreater(len(lazy), 0)
        for path, digest in lazy:
            self.assertEqual(manifest["assets"][path], digest)

    def test_changed_reserved_and_unusable_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            web = Path(tmp)
            (web / "assets").mkdir()
            (web / "index.html").write_bytes(b'<script src="/assets/a.js"></script>')
            with self.assertRaisesRegex(ValueError, "No dashboard assets"):
                web_shell.build_shell(web)
            (web / "assets" / "a.js").write_bytes(b"one")
            first = json.loads(web_shell.build_shell(web)["manifest.json"])
            (web / "assets" / "manifest.json").write_bytes(b"{}")
            (web / "assets" / "notes.txt").write_bytes(b"not served")
            self.assertEqual(json.loads(web_shell.build_shell(web)["manifest.json"]), first)
            (web / "assets" / "a.js").write_bytes(b"two")
            second = json.loads(web_shell.build_shell(web)["manifest.json"])
            for key in ("index_sha256", "assets", "bundle_hash"):
                self.assertNotEqual(first[key], second[key])
            (web / "assets" / "a b.js").write_bytes(b"x")
            with self.assertRaisesRegex(ValueError, "cannot serve"):
                web_shell.build_shell(web)

    def test_bundle_parts_are_joined_like_the_daemon(self) -> None:
        files = web_shell.build_shell(FIXTURE / "web")
        self.assertEqual(files["assets/bundles/tour.js"], b"(() => {\r\n})();\n")
        self.assertEqual(files["assets/bundles/dashboard.css"], b"a{}\nb{}\na{}\n")
        self.assertRegex(files["index.html"], rb'rel="lazy-script" href="/assets/bundles/tour\.js\?v=')
        for suffix, source, parts in (
            (".js", b"let a;\n", []), (".js", b" //#part a.js\n", []), (".js", b"//#part \n", []),
            (".js", b"\xff\n//#part a.js\n", []), (".js", b"//#part  a.js \r\ncode\n//#part b.js", ["a.js", "b.js"]),
            (".js", b"//#part a.js\x1c", ["a.js\x1c"]), (".css", b"//#part a.css", []),
            (".css", b"/*#part a.css", []), (".css", b"/*#part a.css */ \n/*#part b.css*/", ["a.css", "b.css"]),
        ):
            with self.subTest(source=source):
                self.assertEqual(web_shell.bundle_parts(suffix, source), parts)

    def test_unservable_bundles_stop_the_build(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            web = Path(tmp)
            (web / "assets" / "bundles" / "app").mkdir(parents=True)
            (web / "index.html").write_bytes(b"<html></html>")
            (web / "assets" / "bundles" / "app" / "01.js").write_bytes(b"x" * 60)
            (web / "assets" / "bundles" / "app" / "01.css").write_bytes(b"a{}")
            (web / "assets" / "plain.js").write_bytes(b"//#part app/01.js\n")
            bundle = web / "assets" / "bundles" / "app.js"
            line = b"//#part app/01.js\n"
            for source, message in (
                (b"//#part app/gone.js\n", "Not a regular file"), (b"//#part ../../index.html\n", "refuses"),
                (b"//#part app/01.css\n", "refuses"), (line * 257, "Too many"),
            ):
                bundle.write_bytes(source)
                with self.subTest(source=source[:30]), self.assertRaisesRegex(ValueError, message):
                    web_shell.build_shell(web)
            bundle.write_bytes(line * 2)
            files = web_shell.build_shell(web)
            self.assertEqual(files["assets/bundles/app.js"], b"x" * 120)
            # Only files directly in bundles/ can list parts, and parts are not served alone.
            self.assertEqual(files["assets/plain.js"], line)
            self.assertNotIn("assets/bundles/app/01.js", files)
            with mock.patch.object(web_shell, "MAX_FILE_BYTES", 100):
                with self.assertRaisesRegex(ValueError, "Larger than the daemon serves"):
                    web_shell.build_shell(web)

    def test_page_stays_unversioned_when_versions_pass_the_size_limit(self) -> None:
        page = b'<script src="/assets/a.js"></script>'
        with tempfile.TemporaryDirectory() as tmp:
            web = Path(tmp)
            (web / "assets").mkdir()
            (web / "assets" / "a.js").write_bytes(b"one")
            (web / "index.html").write_bytes(page)
            versioned = web_shell.build_shell(web)["index.html"]
            self.assertIn(b"a.js?v=", versioned)
            for limit, expected in ((len(versioned), versioned), (len(versioned) - 1, page), (len(page), page)):
                with self.subTest(limit=limit), mock.patch.object(web_shell, "MAX_FILE_BYTES", limit):
                    files = web_shell.build_shell(web)
                    self.assertEqual(files["index.html"], expected)
                    self.assertEqual(json.loads(files["manifest.json"])["index_sha256"],
                                     hashlib.sha256(expected).hexdigest())
            with mock.patch.object(web_shell, "MAX_FILE_BYTES", len(page) - 1):
                with self.assertRaisesRegex(ValueError, "Larger than the daemon serves"):
                    web_shell.build_shell(web)

    def test_module_stays_python39(self) -> None:
        ast.parse(Path(web_shell.__file__).read_text(encoding="utf-8"), feature_version=(3, 9))


class WebShellPackagingTests(unittest.TestCase):
    def setUp(self) -> None:
        # The fake SDK from the signing tests.
        self.sdk = fw.FwAndroidBuildSigningTests("test_default_url_validation")
        self.sdk.setUp()
        self.addCleanup(self.sdk.doCleanups)
        self.apk = self.sdk.here / "build" / fw.BFA.UNSIGNED_NAME

    def test_unsigned_apk_contains_the_shell(self) -> None:
        code, out, err, _ = self.sdk.invoke_build(["--unsigned"])
        self.assertEqual(code, 0, err)
        self.assertIn("PACKED web-shell files=6", out)
        with zipfile.ZipFile(self.apk) as apk:
            packed = {name[len("assets/web-shell/"):]: apk.read(name)
                      for name in apk.namelist() if name.startswith("assets/")}
        self.assertEqual(packed, web_shell.build_shell(FIXTURE / "web"))

    def test_missing_dashboard_stops_the_build(self) -> None:
        (self.sdk.tmp / "web" / "index.html").unlink()
        code, _, err, _ = self.sdk.invoke_build(["--unsigned"])
        self.assertEqual(code, 1)
        self.assertIn("Cannot pack the dashboard", err)
        self.assertFalse(self.apk.exists())


@unittest.skipIf(fw.JDK is None, "JDK 11+ unavailable; JVM web shell tests skipped")
class WebShellJavaTests(unittest.TestCase):
    def test_local_serving_rules(self) -> None:
        assert fw.JDK is not None
        javac, java = fw.JDK
        with tempfile.TemporaryDirectory(prefix="fw-web-shell-") as tmp:
            sources = [JAVA / "ApkUpdateVerifier.java", JAVA / "BubblePage.java", JAVA / "WebShell.java", JAVA_TEST]
            built = subprocess.run(
                [javac, "--release", "11", "-encoding", "UTF-8", "-Xlint:all", "-Werror", "-d", tmp, *map(str, sources)],
                capture_output=True, text=True, timeout=60, creationflags=fw.NO_WINDOW)
            self.assertEqual(built.returncode, 0, built.stdout + built.stderr)
            ran = subprocess.run([java, "-cp", tmp, "com.fleetwatch.app.WebShellTest"],
                                 capture_output=True, text=True, timeout=60, creationflags=fw.NO_WINDOW)
            self.assertEqual((ran.returncode, ran.stdout.strip()), (0, "OK"), ran.stderr)

    def test_dashboard_webview_uses_the_shell_after_the_vpn_check(self) -> None:
        main = (JAVA / "MainActivity.java").read_text(encoding="utf-8")
        body = main[main.index("shouldInterceptRequest("):main.index("shouldOverrideUrlLoading(")]
        self.assertLess(body.index("HTTP_FORBIDDEN"),
                        body.index("webShell.intercept(saved, request)"))


if __name__ == "__main__":
    unittest.main()
