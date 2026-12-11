"""Focused unit tests for release profiles and footprint metadata in tools/release.py."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("release", ROOT / "tools" / "release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

EMOJI_RE = re.compile(r"[\U0001F300-\U0001FAFF\u2600-\u27BF]")


class ReleaseProfileTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = self.root / "package"
        self.out = self.root / "releases"
        self.seed = self.root / "test.seed"
        self.package.mkdir(parents=True, exist_ok=True)
        for name in release.BINARIES:
            (self.package / name).write_text(f"fixture for {name}\n", encoding="utf-8")
        for doc in release.RELEASE_DOCS:
            (self.package / doc).write_bytes((ROOT / doc).read_bytes())
        package_paths = patch.multiple(
            release,
            PKG=str(self.package),
            PUBKEY_FILE=str(self.package / "update_key.pub"),
            LICENSE_PUBKEY_FILE=str(self.package / "license_key.pub"),
        )
        package_paths.start()
        self.addCleanup(package_paths.stop)
        self.run_cli(0, "keygen", "--out", str(self.seed), "--write-pub", "--replace-pub")

    def run_cli(self, expected, *args):
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = release.main(list(args))
        output = stdout.getvalue() + stderr.getvalue()
        self.assertEqual(rc, expected, output)
        return stdout.getvalue(), stderr.getvalue()

    def test_profiles_manifest_covers_all_four_profiles_and_footprints(self):
        manifest = release.profiles_manifest()
        self.assertEqual(manifest["schema"], 1)
        self.assertEqual(manifest["default"], "full")
        self.assertEqual(list(manifest["profiles"].keys()), ["headless", "barebones", "essential", "full"])

        headless = manifest["profiles"]["headless"]
        self.assertEqual(headless["label"], "Headless Server")
        self.assertEqual(headless["binaries"], ["fleet-watch", "fw-daemon", "fw-mcp"])
        self.assertEqual(headless["footprint"]["uncompressed_mb"], 14.2)
        self.assertEqual(headless["footprint"]["exact_core_mb"], 14.21)
        self.assertEqual(headless["footprint"]["zip_mb"], 5.5)
        self.assertEqual(headless["footprint"]["addons_total_mb"], 0.0)
        self.assertEqual(headless["footprint"]["total_with_addons_mb"], 14.2)
        self.assertEqual(headless["footprint"]["recommended_min_ram"], "128 MB")
        self.assertEqual(
            headless["footprint"]["binary_sizes_mb"],
            {"fw-daemon": 8.27, "fleet-watch": 2.49, "fw-mcp": 3.45},
        )
        self.assertEqual(headless["footprint"]["addons_mb"], {})

        barebones = manifest["profiles"]["barebones"]
        self.assertEqual(barebones["label"], "Barebones")
        self.assertEqual(barebones["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp"])
        self.assertEqual(barebones["footprint"]["uncompressed_mb"], 16.6)
        self.assertEqual(barebones["footprint"]["exact_core_mb"], 16.58)
        self.assertEqual(barebones["footprint"]["zip_mb"], 6.4)
        self.assertEqual(barebones["footprint"]["addons_total_mb"], 3.34)
        self.assertEqual(barebones["footprint"]["total_with_addons_mb"], 19.9)
        self.assertEqual(barebones["footprint"]["recommended_min_ram"], "256 MB")
        self.assertEqual(barebones["footprint"]["addons_mb"], {"web-ui": 3.34})

        essential = manifest["profiles"]["essential"]
        self.assertEqual(essential["label"], "Pared Down (Essential)")
        self.assertEqual(essential["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp"])
        self.assertEqual(essential["footprint"]["uncompressed_mb"], 16.6)
        self.assertEqual(essential["footprint"]["exact_core_mb"], 16.58)
        self.assertEqual(essential["footprint"]["zip_mb"], 6.4)
        self.assertEqual(essential["footprint"]["addons_total_mb"], 3.46)
        self.assertEqual(essential["footprint"]["total_with_addons_mb"], 20.0)
        self.assertEqual(essential["footprint"]["recommended_min_ram"], "256-512 MB")
        self.assertEqual(essential["footprint"]["addons_mb"], {"web-ui": 3.34, "android-apk": 0.12})

        full = manifest["profiles"]["full"]
        self.assertEqual(full["label"], "Full")
        self.assertEqual(full["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp"])
        self.assertEqual(full["footprint"]["uncompressed_mb"], 16.6)
        self.assertEqual(full["footprint"]["exact_core_mb"], 16.58)
        self.assertEqual(full["footprint"]["zip_mb"], 6.4)
        self.assertEqual(full["footprint"]["addons_total_mb"], 6.91)
        self.assertEqual(full["footprint"]["total_with_addons_mb"], 23.5)
        self.assertEqual(full["footprint"]["recommended_min_ram"], "512 MB")
        self.assertEqual(
            full["footprint"]["addons_mb"],
            {"web-ui": 3.34, "android-apk": 0.12, "desktop-tauri": 3.45},
        )

        # Arithmetic consistency: binary_sizes_mb covers exact core zip binaries; addons_mb covers separate add-ons.
        for name, spec in manifest["profiles"].items():
            with self.subTest(arithmetic=name):
                fp = spec["footprint"]
                core_sum = round(sum(fp["binary_sizes_mb"].values()), 2)
                addons_sum = round(sum(fp["addons_mb"].values()), 2)
                self.assertEqual(core_sum, fp["exact_core_mb"])
                self.assertEqual(round(core_sum, 1), fp["uncompressed_mb"])
                self.assertEqual(addons_sum, fp["addons_total_mb"])
                self.assertEqual(round(core_sum + addons_sum, 1), fp["total_with_addons_mb"])
                self.assertEqual(set(fp["binary_sizes_mb"]), set(spec["binaries"]))

    def test_manifest_filename_mapping(self):
        self.assertEqual(release.manifest_filename("full"), "manifest.json")
        self.assertEqual(release.manifest_filename("headless"), "manifest-headless.json")
        self.assertEqual(release.manifest_filename("barebones"), "manifest-barebones.json")
        self.assertEqual(release.manifest_filename("essential"), "manifest-essential.json")

    def test_profiles_cli_json_and_text_output(self):
        out_all, _ = self.run_cli(0, "profiles", "--json")
        parsed_all = json.loads(out_all)
        self.assertEqual(set(parsed_all["profiles"]), {"headless", "barebones", "essential", "full"})

        for name in ("headless", "barebones", "essential", "full"):
            with self.subTest(profile=name):
                out_one, _ = self.run_cli(0, "profiles", "--profile", name, "--json")
                parsed_one = json.loads(out_one)
                self.assertEqual(parsed_one["id"], name)
                text_out, _ = self.run_cli(0, "profiles", "--profile", name)
                self.assertIn(parsed_one["label"], text_out)
                self.assertIn(parsed_one["footprint"]["recommended_min_ram"], text_out)

    def test_build_default_matches_full_and_preserves_legacy_archive_name(self):
        self.run_cli(
            0, "build", "--out", str(self.out), "--key", str(self.seed),
            "--version", "1.0.0", "--artifacts", str(self.package),
        )
        manifest = json.loads((self.out / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["full"]["file"], "fleet-watch-1.0.0.zip")
        self.assertEqual(manifest["profile"]["id"], "full")
        self.assertEqual(manifest["profile"]["footprint"]["recommended_min_ram"], "512 MB")
        entries = release.zip_entries(self.out / "fleet-watch-1.0.0.zip")
        for binary in release.BINARIES:
            self.assertIn(binary, entries)
        self.run_cli(0, "verify", "--out", str(self.out))

    def test_headless_profile_excludes_hook_shim_and_builds_without_it(self):
        out_dir = self.root / "releases-headless"
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(out_dir),
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package),
        )
        zip_path = out_dir / "fleet-watch-headless-1.0.0.zip"
        self.assertTrue(zip_path.is_file())
        entries = release.zip_entries(zip_path)
        self.assertNotIn("fw-hook-shim", entries)
        self.assertEqual(
            set(entries),
            {"fleet-watch", "fw-daemon", "fw-mcp", *release.RELEASE_DOCS, "VERSION", "update_key.pub"},
        )
        manifest_path = out_dir / "manifest-headless.json"
        self.assertFalse((out_dir / "manifest.json").exists())
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest["profile"]["id"], "headless")
        self.assertEqual(manifest["profile"]["footprint"]["uncompressed_mb"], 14.2)
        self.run_cli(0, "verify", "--out", str(out_dir), "--profile", "headless")

        # Remove fw-hook-shim from artifacts: headless still succeeds, barebones/essential/full fail.
        (self.package / "fw-hook-shim").unlink()
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(out_dir),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package),
        )
        manifest_v2 = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest_v2["patches"][0]["file"], "patch-headless-1.0.0-to-2.0.0.zip")
        self.run_cli(0, "verify", "--out", str(out_dir), "--profile", "headless")

        for profile in ("barebones", "essential", "full"):
            with self.subTest(missing_hook_shim_for=profile):
                fail_out = self.root / f"fail-{profile}"
                _, err = self.run_cli(
                    1, "build", "--profile", profile, "--out", str(fail_out),
                    "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package),
                )
                self.assertIn("fw-hook-shim", err)

    def test_full_and_headless_coexist_in_same_output_dir_without_clobbering(self):
        # Build full v1.0.0 and v2.0.0 (with patch) into self.out.
        self.run_cli(
            0, "build", "--profile", "full", "--out", str(self.out),
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package),
        )
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "full", "--out", str(self.out),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package),
        )
        full_manifest_path = self.out / "manifest.json"
        full_manifest_bytes = full_manifest_path.read_bytes()
        full_manifest = json.loads(full_manifest_bytes)
        self.assertEqual(full_manifest["profile"]["id"], "full")
        self.assertEqual(full_manifest["full"]["file"], "fleet-watch-2.0.0.zip")
        self.assertEqual(full_manifest["patches"][0]["file"], "patch-1.0.0-to-2.0.0.zip")

        # Build headless v1.0.0 and v2.0.0 into the SAME self.out directory.
        (self.package / "fleet-watch").write_text("fixture for fleet-watch\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(self.out),
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package),
        )
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(self.out),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package),
        )

        # Full's manifest.json and patch entries must remain byte-for-byte untouched.
        self.assertEqual(full_manifest_path.read_bytes(), full_manifest_bytes)
        headless_manifest_path = self.out / "manifest-headless.json"
        self.assertTrue(headless_manifest_path.is_file())
        headless_manifest = json.loads(headless_manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(headless_manifest["profile"]["id"], "headless")
        self.assertEqual(headless_manifest["full"]["file"], "fleet-watch-headless-2.0.0.zip")
        self.assertEqual(headless_manifest["patches"][0]["file"], "patch-headless-1.0.0-to-2.0.0.zip")

        full_entries = release.zip_entries(self.out / "fleet-watch-2.0.0.zip")
        headless_entries = release.zip_entries(self.out / "fleet-watch-headless-2.0.0.zip")
        self.assertIn("fw-hook-shim", full_entries)
        self.assertNotIn("fw-hook-shim", headless_entries)

        # Both manifests verify cleanly in the same directory.
        self.run_cli(0, "verify", "--out", str(self.out))
        self.run_cli(0, "verify", "--out", str(self.out), "--profile", "full")
        self.run_cli(0, "verify", "--out", str(self.out), "--profile", "headless")

    def test_all_four_profiles_build_and_verify_with_windows_exe_suffix(self):
        win_pkg = self.root / "win-pkg"
        win_pkg.mkdir(parents=True, exist_ok=True)
        for name in release.BINARIES:
            (win_pkg / f"{name}.exe").write_text(f"exe fixture for {name}\n", encoding="utf-8")

        for profile in ("headless", "barebones", "essential", "full"):
            with self.subTest(profile=profile):
                out_dir = self.root / f"win-{profile}"
                self.run_cli(
                    0, "build", "--profile", profile, "--out", str(out_dir),
                    "--key", str(self.seed), "--version", "0.1.0", "--artifacts", str(win_pkg),
                )
                manifest = json.loads((out_dir / release.manifest_filename(profile)).read_text(encoding="utf-8"))
                self.assertEqual(manifest["profile"]["id"], profile)
                expected_zip = release.archive_filename("0.1.0", profile)
                self.assertEqual(manifest["full"]["file"], expected_zip)
                entries = release.zip_entries(out_dir / expected_zip)
                expected_bins = {f"{b}.exe" for b in release.RELEASE_PROFILES[profile]["binaries"]}
                for b in expected_bins:
                    self.assertIn(b, entries)
                if profile == "headless":
                    self.assertNotIn("fw-hook-shim.exe", entries)
                self.run_cli(0, "verify", "--out", str(out_dir), "--profile", profile)

    def test_unknown_profile_rejected(self):
        with self.assertRaises(release.Stop):
            release.get_profile("nonexistent")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            with self.assertRaises(SystemExit) as ctx:
                release.main([
                    "build", "--profile", "nonexistent", "--out", str(self.out),
                    "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package),
                ])
        self.assertEqual(ctx.exception.code, 2)

    def test_docs_contain_footprints_table_without_emojis_or_private_paths(self):
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        setup = (ROOT / "docs" / "SETUP.md").read_text(encoding="utf-8")
        thanks = (ROOT / "THANKS.md").read_text(encoding="utf-8")

        self.assertIn("docs/assets/fleet-watch-logo.png", readme)
        self.assertIn("Alan Barasch", thanks)

        for label, text in (("README.md", readme), ("docs/SETUP.md", setup)):
            with self.subTest(doc=label):
                self.assertIsNone(EMOJI_RE.search(text), f"Unexpected emoji in {label}")
                for marker in (
                    "Core archive binaries",
                    "Separately installed / optional add-ons",
                    "Headless Server",
                    "Barebones",
                    "Pared Down (Essential)",
                    "Full",
                    "8.27 MB",
                    "2.49 MB",
                    "3.45 MB",
                    "2.37 MB",
                    "3.34 MB",
                    "0.12 MB",
                    "14.2 MB",
                    "14.21 MB",
                    "16.6 MB",
                    "16.58 MB",
                    "19.9 MB",
                    "20.0 MB",
                    "23.5 MB",
                    "128 MB",
                    "256 MB",
                    "256-512 MB",
                    "512 MB",
                    "WebView2",
                    "Bonsai/Qwen",
                ):
                    self.assertIn(marker, text, f"Missing {marker!r} in {label}")


if __name__ == "__main__":
    unittest.main()
