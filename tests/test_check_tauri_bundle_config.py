"""Offline tests for tools/check_tauri_bundle_config.py (no cargo, npm, tauri or network).

    python -I -B -X utf8 tests/test_check_tauri_bundle_config.py
"""

import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import check_tauri_bundle_config as ctb  # noqa: E402

TOOL = ROOT / "tools" / "check_tauri_bundle_config.py"


class Fixture(unittest.TestCase):
    """A temp copy of the real desktop manifests that each test mutates."""

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="ctb-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        tauri = self.root / ctb.TAURI_DIR
        tauri.mkdir(parents=True)
        shutil.copy2(ROOT / ctb.PACKAGE_JSON, self.root / ctb.PACKAGE_JSON)
        for name in ("tauri.conf.json", "Cargo.toml"):
            shutil.copy2(ROOT / ctb.TAURI_DIR / name, tauri / name)
        for folder in ("icons", "capabilities"):
            shutil.copytree(ROOT / ctb.TAURI_DIR / folder, tauri / folder)

    def conf(self):
        return json.loads((self.root / ctb.TAURI_CONF).read_text(encoding="utf-8"))

    def write_conf(self, conf):
        (self.root / ctb.TAURI_CONF).write_text(json.dumps(conf), encoding="utf-8")

    def edit_text(self, rel, old, new):
        path = self.root / rel
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text)
        path.write_text(text.replace(old, new, 1), encoding="utf-8")

    def failing(self, report):
        return {c["check"]: c["problems"] for c in report["checks"] if not c["ok"]}

    def assert_fails(self, check, needle):
        report = ctb.run(self.root)
        self.assertFalse(report["ok"])
        failed = self.failing(report)
        self.assertIn(check, failed, failed)
        self.assertTrue(any(needle in p for p in failed[check]), failed[check])
        return failed


class RealRepoTests(unittest.TestCase):
    def test_real_repo_config_passes(self):
        report = ctb.run(ROOT)
        self.assertTrue(report["ok"], json.dumps(report, indent=2))
        self.assertEqual([c["check"] for c in report["checks"]], ["identity", "icons", "csp", "remote", "updater", "privacy"])
        self.assertEqual(report["config"], ctb.TAURI_CONF.as_posix())


class IdentityTests(Fixture):
    def test_fixture_copy_passes(self):
        self.assertTrue(ctb.run(self.root)["ok"])

    def test_version_mismatch_with_package_json(self):
        cur = self.conf()["version"]
        self.edit_text(ctb.PACKAGE_JSON, f'"version": "{cur}"', '"version": "9.9.9"')
        self.assert_fails("identity", "version mismatch")

    def test_version_mismatch_with_cargo_toml(self):
        cur = self.conf()["version"]
        self.edit_text(ctb.CARGO_TOML, f'version = "{cur}"', 'version = "9.9.9"')
        self.assert_fails("identity", "version mismatch")

    def test_non_semver_version(self):
        conf = self.conf()
        conf["version"] = "1.0"
        self.write_conf(conf)
        self.assert_fails("identity", "not semver")

    def test_version_may_point_at_package_json(self):
        conf = self.conf()
        conf["version"] = "../package.json"
        self.write_conf(conf)
        self.assertTrue(ctb.run(self.root)["ok"])

    def test_bad_and_placeholder_identifiers(self):
        for ident, needle in (("fleetwatch", "reverse-DNS"), ("app.fleet_watch.desktop", "reverse-DNS"),
                              ("com.tauri.dev", "placeholder"), ("app.fleetwatch.app", "macOS")):
            conf = self.conf()
            conf["identifier"] = ident
            self.write_conf(conf)
            self.assert_fails("identity", needle)

    def test_version_file_must_stay_inside_desktop(self):
        outside = self.root / "outside.json"
        outside.write_text(json.dumps({"version": "0.1.0"}), encoding="utf-8")
        for path in ("../../outside.json", str(outside)):
            conf = self.conf()
            conf["version"] = path
            self.write_conf(conf)
            self.assert_fails("identity", "is outside")

    def test_version_file_must_hold_an_object(self):
        (self.root / ctb.DESKTOP_DIR / "v.json").write_text("[1, 2]", encoding="utf-8")
        conf = self.conf()
        conf["version"] = "../v.json"
        self.write_conf(conf)
        self.assert_fails("identity", "must be an object, got list")

    def test_empty_product_name(self):
        conf = self.conf()
        conf["productName"] = "  "
        self.write_conf(conf)
        self.assert_fails("identity", "productName")


class IconTests(Fixture):
    def test_missing_icon_fails(self):
        (self.root / ctb.TAURI_DIR / "icons" / "icon.ico").unlink()
        self.assert_fails("icons", "icons/icon.ico")

    def test_empty_icon_list_fails(self):
        conf = self.conf()
        conf["bundle"]["icon"] = []
        self.write_conf(conf)
        self.assert_fails("icons", "at least one")


    def test_icon_paths_must_stay_inside_tauri_dir(self):
        outside = self.root / "evil.png"
        outside.write_bytes(b"png")
        for icon in ("../../evil.png", str(outside)):
            conf = self.conf()
            conf["bundle"]["icon"] = ["icons/32x32.png", icon]
            self.write_conf(conf)
            self.assert_fails("icons", "is outside")


class CspTests(Fixture):
    def set_csp(self, csp):
        conf = self.conf()
        conf["app"]["security"]["csp"] = csp
        self.write_conf(conf)

    def test_unsafe_eval_fails(self):
        self.set_csp("default-src 'self'; script-src 'self' 'unsafe-eval'")
        self.assert_fails("csp", "'unsafe-eval'")

    def test_external_origins_fail(self):
        for source in ("https://cdn.example.com", "http://evil.test:8080", "wss://feed.example.com", "*", "https:"):
            self.set_csp(f"default-src 'self'; connect-src ipc: {source}")
            self.assert_fails("csp", source)

    def test_scheme_less_and_non_network_sources_fail(self):
        for source in ("evil.example.com", "*.evil.com", "evil.com:443", "ftp://evil.com",
                       "https://ipc.localhost.evil.com", "http://ipc.localhost:8080", "http://ipc.localhost@evil.com",
                       "'unsafe-hashes'", "'strict-dynamic'", "filesystem:"):
            self.set_csp(f"default-src 'self'; connect-src ipc: {source}")
            self.assert_fails("csp", source)

    def test_local_tauri_origins_pass(self):
        self.set_csp("default-src 'self'; connect-src ipc: http://ipc.localhost ipc://localhost; "
                     "img-src asset: http://asset.localhost asset.localhost data: blob:; "
                     "script-src 'self' 'nonce-abc123' 'sha256-AbC+/9='; frame-src 'none'; "
                     "style-src 'self' 'unsafe-inline' https://tauri.localhost tauri://localhost/x")
        self.assertTrue(ctb.run(self.root)["ok"], ctb.run(self.root))

    def test_media_protocol_is_allowed_for_images_and_players_only(self):
        sources = "orbis-media: http://orbis-media.localhost"
        self.set_csp(f"default-src 'self'; img-src 'self' {sources}; media-src {sources}")
        self.assertTrue(ctb.run(self.root)["ok"], ctb.run(self.root))
        for directive in ("default-src", "script-src", "connect-src", "frame-src"):
            for source in sources.split():
                self.set_csp(f"default-src 'self'; {directive} {source}" if directive != "default-src"
                             else f"default-src {source}")
                self.assert_fails("csp", source)

    def test_object_form_is_parsed(self):
        self.set_csp({"default-src": "'self'", "connect-src": ["ipc:", "https://api.example.com"]})
        self.assert_fails("csp", "https://api.example.com")

    def test_missing_csp_and_missing_default_src_fail(self):
        self.set_csp(None)
        self.assert_fails("csp", "missing")
        self.set_csp("script-src 'self'")
        self.assert_fails("csp", "default-src")


class RemoteTests(Fixture):
    def test_capability_remote_urls_fail(self):
        cap = self.root / ctb.TAURI_DIR / "capabilities" / "default.json"
        data = json.loads(cap.read_text(encoding="utf-8"))
        data["remote"] = {"urls": ["https://*.example.com"]}
        cap.write_text(json.dumps(data), encoding="utf-8")
        self.assert_fails("remote", "https://*.example.com")

    def test_inline_capability_remote_urls_fail(self):
        conf = self.conf()
        conf["app"]["security"]["capabilities"] = ["default", {"identifier": "web", "windows": ["main"],
                                                                "remote": {"urls": ["https://app.example.com"]},
                                                                "permissions": ["core:default"]}]
        self.write_conf(conf)
        self.assert_fails("remote", "app.security.capabilities[1]")

    def test_remote_window_url_fails_and_local_url_passes(self):
        for url, ok in (("https://app.example.com", False), ("//app.example.com", False),
                        ("index.html", True), ("tauri://localhost/index.html", True)):
            conf = self.conf()
            conf["app"]["windows"][0]["url"] = url
            self.write_conf(conf)
            if ok:
                self.assertTrue(ctb.run(self.root)["ok"], url)
            else:
                self.assert_fails("remote", url)


class UpdaterTests(Fixture):
    def test_external_updater_endpoint_fails(self):
        conf = self.conf()
        conf["plugins"] = {"updater": {"endpoints": ["https://releases.example.com/{{target}}/{{current_version}}"],
                                       "pubkey": "PLACEHOLDER"}}
        self.write_conf(conf)
        self.assert_fails("updater", "releases.example.com")

    def test_updater_artifacts_fail(self):
        conf = self.conf()
        conf["bundle"]["createUpdaterArtifacts"] = True
        self.write_conf(conf)
        self.assert_fails("updater", "createUpdaterArtifacts")

    def test_updater_dependency_and_permission_fail(self):
        self.edit_text(ctb.CARGO_TOML, "[dependencies]\n", '[dependencies]\ntauri-plugin-updater = "2"\n')
        cap = self.root / ctb.TAURI_DIR / "capabilities" / "default.json"
        data = json.loads(cap.read_text(encoding="utf-8"))
        data["permissions"].append("updater:default")
        cap.write_text(json.dumps(data), encoding="utf-8")
        failed = self.assert_fails("updater", "tauri-plugin-updater")
        self.assertTrue(any("updater:default" in p for p in failed["updater"]))


    def test_renamed_cargo_and_aliased_npm_updater_fail(self):
        self.edit_text(ctb.CARGO_TOML, "[dependencies]\n",
                       '[dependencies]\nupd = { package = "tauri-plugin-updater", version = "2" }\n')
        self.edit_text(ctb.PACKAGE_JSON, '"react": "^18.3.1",',
                       '"react": "^18.3.1",\n    "upd": "npm:@tauri-apps/plugin-updater@^2",')
        failed = self.assert_fails("updater", "upd (renamed tauri-plugin-updater)")
        self.assertTrue(any("upd (alias of @tauri-apps/plugin-updater)" in p for p in failed["updater"]), failed)

    def test_target_dependency_fails(self):
        with open(self.root / ctb.CARGO_TOML, "a", encoding="utf-8") as handle:
            handle.write('\n[target."cfg(windows)".dependencies]\ntauri-plugin-updater = "2"\n')
        self.assert_fails("updater", "tauri-plugin-updater")

    def test_toml_capability_file_is_scanned(self):
        (self.root / ctb.TAURI_DIR / "capabilities" / "extra.toml").write_text(
            'identifier = "extra"\nwindows = ["main"]\npermissions = ["updater:default"]\n', encoding="utf-8")
        self.assert_fails("updater", "capabilities/extra.toml grants updater:default")

    def test_inline_capability_permission_fails(self):
        conf = self.conf()
        conf["app"]["security"]["capabilities"] = [{"identifier": "inline", "windows": ["main"],
                                                    "permissions": [{"identifier": "updater:allow-check"}]}]
        self.write_conf(conf)
        self.assert_fails("updater", "updater:allow-check")

    def test_json5_capability_fails_closed(self):
        (self.root / ctb.TAURI_DIR / "capabilities" / "x.json5").write_text("{}", encoding="utf-8")
        report = ctb.run(self.root)
        self.assertFalse(report["ok"])
        self.assertEqual(report["checks"][0]["check"], "load")


class MalformedSectionTests(Fixture):
    """Wrong-typed sections fail their check cleanly: valid --json report, exit 1, no traceback."""

    def cli_json(self):
        out = io.StringIO()
        with redirect_stdout(out):
            code = ctb.main(["--root", str(self.root), "--json"])
        return code, json.loads(out.getvalue())

    def assert_clean_fail(self, check, needle):
        code, report = self.cli_json()
        self.assertEqual(code, 1)
        self.assertIs(report["ok"], False)
        failed = {c["check"]: c["problems"] for c in report["checks"] if not c["ok"]}
        self.assertIn(check, failed, report)
        self.assertTrue(any(needle in p for p in failed[check]), failed[check])

    def test_wrong_typed_conf_sections(self):
        original = self.conf()
        for key, value, check, needle in (
                ("app", [], "csp", "tauri.conf.json app must be an object, got list"),
                ("app", "x", "remote", "tauri.conf.json app must be an object, got str"),
                ("bundle", [], "icons", "bundle must be an object, got list"),
                ("bundle", 7, "privacy", "bundle must be an object, got int"),
                ("plugins", ["updater"], "updater", "plugins must be an object, got list"),
                ("plugins", None, "updater", "plugins must be an object, got null")):
            conf = dict(original)
            conf[key] = value
            self.write_conf(conf)
            self.assert_clean_fail(check, needle)

    def test_wrong_typed_security_and_capabilities(self):
        original = self.conf()
        conf = json.loads(json.dumps(original))
        conf["app"]["security"] = "strict"
        self.write_conf(conf)
        self.assert_clean_fail("csp", "app.security must be an object, got str")
        conf = json.loads(json.dumps(original))
        conf["app"]["security"]["capabilities"] = {"default": True}
        self.write_conf(conf)
        self.assert_clean_fail("updater", "capabilities must be an array, got dict")
        conf = json.loads(json.dumps(original))
        conf["app"]["security"]["capabilities"] = [7]
        self.write_conf(conf)
        self.assert_clean_fail("remote", "capabilities[0] must be an object, got int")

    def test_wrong_typed_capability_file(self):
        cap = self.root / ctb.TAURI_DIR / "capabilities" / "default.json"
        cap.write_text('["core:default"]', encoding="utf-8")
        self.assert_clean_fail("updater", "capabilities/default.json[0] must be an object, got str")
        cap.write_text('{"identifier": "default", "permissions": "updater:default"}', encoding="utf-8")
        self.assert_clean_fail("updater", "permissions must be an array, got str")

    def test_wrong_typed_cargo_package_and_npm_dependencies(self):
        self.edit_text(ctb.CARGO_TOML, '[package]\nname = "fleet-watch-desktop"', 'package = "x"\n[pkg]\nname = "x"')
        self.assert_clean_fail("identity", "Cargo.toml package must be an object, got str")
        self.assert_clean_fail("privacy", "Cargo.toml package must be an object, got str")

    def test_wrong_typed_npm_dependencies(self):
        self.edit_text(ctb.PACKAGE_JSON, '"devDependencies": {', '"devDependencies": [], "x": {')
        self.assert_clean_fail("updater", "package.json devDependencies must be an object, got list")


class PrivacyTests(Fixture):
    def test_telemetry_marker_fails(self):
        conf = self.conf()
        conf["plugins"] = {"sentry": {"dsn": "PLACEHOLDER"}}
        self.write_conf(conf)
        self.assert_fails("privacy", "sentry")

    def test_non_mit_license_and_publish_fail(self):
        self.edit_text(ctb.PACKAGE_JSON, '"license": "MIT"', '"license": "UNLICENSED"')
        self.edit_text(ctb.CARGO_TOML, "publish = false", "")
        failed = self.assert_fails("privacy", "'UNLICENSED'")
        self.assertTrue(any("publish = false" in p for p in failed["privacy"]))


class CliTests(Fixture):
    def cli(self, *args):
        out = io.StringIO()
        with redirect_stdout(out):
            code = ctb.main(["--root", str(self.root), *args])
        return code, out.getvalue()

    def test_pass_exit_zero_text_and_json(self):
        code, text = self.cli()
        self.assertEqual(code, 0)
        self.assertIn("RESULT: PASS", text)
        code, raw = self.cli("--json")
        self.assertEqual(code, 0)
        self.assertIs(json.loads(raw)["ok"], True)

    def test_fail_exit_one(self):
        cur = self.conf()["version"]
        self.edit_text(ctb.PACKAGE_JSON, f'"version": "{cur}"', '"version": "9.9.9"')
        code, text = self.cli()
        self.assertEqual(code, 1)
        self.assertIn("RESULT: FAIL", text)
        code, raw = self.cli("--json")
        self.assertEqual(code, 1)
        self.assertIs(json.loads(raw)["ok"], False)

    def test_unreadable_config_fails_closed(self):
        (self.root / ctb.TAURI_CONF).write_text("{not json", encoding="utf-8")
        code, raw = self.cli("--json")
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(raw)["checks"][0]["check"], "load")

    def test_subprocess_exit_codes(self):
        ok = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(TOOL), "--root", str(self.root)],
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        (self.root / ctb.TAURI_DIR / "icons" / "32x32.png").unlink()
        bad = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(TOOL), "--root", str(self.root), "--json"],
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertIs(json.loads(bad.stdout)["ok"], False)

    def test_non_list_updater_endpoints_fails_cleanly_without_crashing(self):
        conf_path = self.root / ctb.TAURI_CONF
        for bad_val in (5, True, "https://evil.example"):
            with self.subTest(endpoints=bad_val):
                data = json.loads(conf_path.read_text(encoding="utf-8"))
                data.setdefault("plugins", {})["updater"] = {"endpoints": bad_val}
                conf_path.write_text(json.dumps(data), encoding="utf-8")
                code, raw = self.cli("--json")
                self.assertEqual(code, 1)
                report = json.loads(raw)
                self.assertIs(report["ok"], False)
                self.assertFalse(next(c for c in report["checks"] if c["check"] == "updater")["ok"])

    def test_recursive_capabilities_and_list_forms_are_scanned(self):
        sub = self.root / ctb.TAURI_DIR / "capabilities" / "extra"
        sub.mkdir(parents=True, exist_ok=True)
        (sub / "up.json").write_text(json.dumps({
            "identifier": "extra", "permissions": ["updater:default"], "remote": {"urls": ["https://evil.com"]},
        }), encoding="utf-8")
        report = ctb.run(self.root)
        self.assertFalse(report["ok"])
        self.assertFalse(next(c for c in report["checks"] if c["check"] == "updater")["ok"])
        self.assertFalse(next(c for c in report["checks"] if c["check"] == "remote")["ok"])
        (sub / "up.json").unlink()
        (sub / "named_list.json").write_text(json.dumps({"capabilities": [{
            "identifier": "nl", "permissions": ["updater:allow-check"], "remote": {"urls": ["https://evil.com"]},
        }]}), encoding="utf-8")
        report2 = ctb.run(self.root)
        self.assertFalse(report2["ok"])
        self.assertFalse(next(c for c in report2["checks"] if c["check"] == "updater")["ok"])
        self.assertFalse(next(c for c in report2["checks"] if c["check"] == "remote")["ok"])
        (sub / "named_list.json").unlink()
        nested = self.root / ctb.TAURI_DIR / "capabilities" / "schemas" / "sub"
        nested.mkdir(parents=True, exist_ok=True)
        (nested / "evil.json").write_text(json.dumps({
            "identifier": "ev", "permissions": ["updater:default"],
        }), encoding="utf-8")
        report3 = ctb.run(self.root)
        self.assertFalse(report3["ok"])
        self.assertFalse(next(c for c in report3["checks"] if c["check"] == "updater")["ok"])

    def test_remote_frontend_dist_is_rejected(self):
        conf_path = self.root / ctb.TAURI_CONF
        data = json.loads(conf_path.read_text(encoding="utf-8"))
        data.setdefault("build", {})["frontendDist"] = "https://evil.com"
        conf_path.write_text(json.dumps(data), encoding="utf-8")
        report = ctb.run(self.root)
        self.assertFalse(report["ok"])
        remote = next(c for c in report["checks"] if c["check"] == "remote")
        self.assertFalse(remote["ok"])
        self.assertTrue(any("frontendDist" in p for p in remote["problems"]))


if __name__ == "__main__":
    unittest.main()
