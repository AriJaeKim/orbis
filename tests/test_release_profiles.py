"""Focused unit tests for release profiles and footprint metadata in tools/release.py."""

import contextlib
import importlib.util
import io
import json
import os
import subprocess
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
        identity = release.UU.canonical_json(dict(clean=True, commit_sha="a"*40,
                                                  protocol=1, target="x86_64-unknown-linux-gnu"))
        (self.package / release.UU.BUILD_RECORD).write_bytes(identity)
        for binary in release.UU.GOLDEN_BINS:
            (self.package / binary).write_bytes(binary.encode() + release.UU.FRAME_START + identity + release.UU.FRAME_END)
        for doc in release.RELEASE_DOCS:
            (self.package / doc).parent.mkdir(parents=True, exist_ok=True)
            (self.package / doc).write_bytes((ROOT / doc).read_bytes())
        # The fixture package is not a git checkout. tests/test_release_gates.py covers the gates.
        release_gates = patch.object(release, "check_release")
        release_gates.start()
        self.addCleanup(release_gates.stop)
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
        self.assertEqual(headless["binaries"], ["fleet-watch", "fw-daemon", "fw-mcp", "fw-golden", "fw-golden-worker"])
        self.assertEqual(headless["footprint"]["reference_before_golden"]["uncompressed_mb"], 14.2)
        self.assertEqual(headless["footprint"]["reference_before_golden"]["exact_core_mb"], 14.21)
        self.assertEqual(headless["footprint"]["reference_before_golden"]["zip_mb"], 5.5)
        self.assertEqual(headless["footprint"]["addons_total_mb"], 0.0)
        self.assertEqual(headless["footprint"]["reference_before_golden"]["total_with_addons_mb"], 14.2)
        self.assertEqual(headless["footprint"]["recommended_min_ram"], "128 MB")
        self.assertEqual(
            headless["footprint"]["reference_before_golden"]["binary_sizes_mb"],
            {"fw-daemon": 8.27, "fleet-watch": 2.49, "fw-mcp": 3.45},
        )
        self.assertEqual(headless["footprint"]["addons_mb"], {})

        barebones = manifest["profiles"]["barebones"]
        self.assertEqual(barebones["label"], "Barebones")
        self.assertEqual(barebones["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "fw-golden", "fw-golden-worker"])
        self.assertEqual(barebones["footprint"]["reference_before_golden"]["uncompressed_mb"], 16.6)
        self.assertEqual(barebones["footprint"]["reference_before_golden"]["exact_core_mb"], 16.58)
        self.assertEqual(barebones["footprint"]["reference_before_golden"]["zip_mb"], 6.4)
        self.assertEqual(barebones["footprint"]["addons_total_mb"], 3.34)
        self.assertEqual(barebones["footprint"]["reference_before_golden"]["total_with_addons_mb"], 19.9)
        self.assertEqual(barebones["footprint"]["recommended_min_ram"], "256 MB")
        self.assertEqual(barebones["footprint"]["addons_mb"], {"web-ui": 3.34})

        essential = manifest["profiles"]["essential"]
        self.assertEqual(essential["label"], "Pared Down (Essential)")
        self.assertEqual(essential["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "fw-golden", "fw-golden-worker"])
        self.assertEqual(essential["footprint"]["reference_before_golden"]["uncompressed_mb"], 16.6)
        self.assertEqual(essential["footprint"]["reference_before_golden"]["exact_core_mb"], 16.58)
        self.assertEqual(essential["footprint"]["reference_before_golden"]["zip_mb"], 6.4)
        self.assertEqual(essential["footprint"]["addons_total_mb"], 3.46)
        self.assertEqual(essential["footprint"]["reference_before_golden"]["total_with_addons_mb"], 20.0)
        self.assertEqual(essential["footprint"]["recommended_min_ram"], "256-512 MB")
        self.assertEqual(essential["footprint"]["addons_mb"], {"web-ui": 3.34, "android-apk": 0.12})

        full = manifest["profiles"]["full"]
        self.assertEqual(full["label"], "Full")
        self.assertEqual(full["binaries"], ["fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "fw-golden", "fw-golden-worker"])
        self.assertEqual(full["footprint"]["reference_before_golden"]["uncompressed_mb"], 16.6)
        self.assertEqual(full["footprint"]["reference_before_golden"]["exact_core_mb"], 16.58)
        self.assertEqual(full["footprint"]["reference_before_golden"]["zip_mb"], 6.4)
        self.assertEqual(full["footprint"]["addons_total_mb"], 6.91)
        self.assertEqual(full["footprint"]["reference_before_golden"]["total_with_addons_mb"], 23.5)
        self.assertEqual(full["footprint"]["recommended_min_ram"], "512 MB")
        self.assertEqual(
            full["footprint"]["addons_mb"],
            {"web-ui": 3.34, "android-apk": 0.12, "desktop-tauri": 3.45},
        )

        # Arithmetic consistency: binary_sizes_mb covers exact core zip binaries; addons_mb covers separate add-ons.
        for name, spec in manifest["profiles"].items():
            with self.subTest(arithmetic=name):
                fp = spec["footprint"]
                self.assertEqual(fp["binary_sizes_bytes"], dict.fromkeys(spec["binaries"]))
                reference = fp["reference_before_golden"]
                core_sum = round(sum(reference["binary_sizes_mb"].values()), 2)
                addons_sum = round(sum(fp["addons_mb"].values()), 2)
                self.assertEqual(core_sum, reference["exact_core_mb"])
                self.assertEqual(round(core_sum, 1), reference["uncompressed_mb"])
                self.assertEqual(addons_sum, fp["addons_total_mb"])
                self.assertEqual(round(core_sum + addons_sum, 1), reference["total_with_addons_mb"])
                self.assertEqual(set(reference["binary_sizes_mb"]) | {"fw-golden", "fw-golden-worker"}, set(spec["binaries"]))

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
            "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "a" * 40,
        )
        _, mismatch_err = self.run_cli(
            1, "build", "--out", str(self.root / "mismatch"), "--key", str(self.seed),
            "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "b" * 40,
        )
        self.assertIn("commit", mismatch_err)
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
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "a" * 40,
        )
        zip_path = out_dir / "fleet-watch-headless-1.0.0.zip"
        self.assertTrue(zip_path.is_file())
        entries = release.zip_entries(zip_path)
        self.assertNotIn("fw-hook-shim", entries)
        self.assertEqual(
            set(entries),
            {"fleet-watch", "fw-daemon", "fw-mcp", "fw-golden", "fw-golden-worker", release.UU.GOLDEN_FILE, *release.RELEASE_DOCS, "VERSION", "update_key.pub"},
        )
        manifest_path = out_dir / "manifest-headless.json"
        self.assertFalse((out_dir / "manifest.json").exists())
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest["profile"]["id"], "headless")
        self.assertEqual(manifest["profile"]["footprint"]["reference_before_golden"]["uncompressed_mb"], 14.2)
        self.run_cli(0, "verify", "--out", str(out_dir), "--profile", "headless")

        # Remove fw-hook-shim from artifacts: headless still succeeds, barebones/essential/full fail.
        (self.package / "fw-hook-shim").unlink()
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(out_dir),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package), "--commit", "a" * 40,
        )
        manifest_v2 = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest_v2["patches"][0]["file"], "patch-headless-1.0.0-to-2.0.0.zip")
        self.run_cli(0, "verify", "--out", str(out_dir), "--profile", "headless")

        for profile in ("barebones", "essential", "full"):
            with self.subTest(missing_hook_shim_for=profile):
                fail_out = self.root / f"fail-{profile}"
                _, err = self.run_cli(
                    1, "build", "--profile", profile, "--out", str(fail_out),
                    "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "a" * 40,
                )
                self.assertIn("fw-hook-shim", err)

    def test_full_and_headless_coexist_in_same_output_dir_without_clobbering(self):
        # Build full v1.0.0 and v2.0.0 (with patch) into self.out.
        self.run_cli(
            0, "build", "--profile", "full", "--out", str(self.out),
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "a" * 40,
        )
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "full", "--out", str(self.out),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package), "--commit", "a" * 40,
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
            "--key", str(self.seed), "--version", "1.0.0", "--artifacts", str(self.package), "--commit", "a" * 40,
        )
        (self.package / "fleet-watch").write_text("v2\n", encoding="utf-8")
        self.run_cli(
            0, "build", "--profile", "headless", "--out", str(self.out),
            "--key", str(self.seed), "--version", "2.0.0", "--from", "1.0.0",
            "--artifacts", str(self.package), "--commit", "a" * 40,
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

        identity = release.UU.canonical_json(dict(clean=True, commit_sha="a"*40,
                                                  protocol=1, target="x86_64-pc-windows-msvc"))
        (win_pkg / release.UU.BUILD_RECORD).write_bytes(identity)
        for binary in release.UU.GOLDEN_BINS:
            (win_pkg / (binary + ".exe")).write_bytes(binary.encode() + release.UU.FRAME_START + identity + release.UU.FRAME_END)
        for profile in ("headless", "barebones", "essential", "full"):
            with self.subTest(profile=profile):
                out_dir = self.root / f"win-{profile}"
                self.run_cli(
                    0, "build", "--profile", profile, "--out", str(out_dir),
                    "--key", str(self.seed), "--version", "0.1.0", "--artifacts", str(win_pkg), "--commit", "a" * 40,
                )
                manifest = json.loads((out_dir / release.manifest_filename(profile)).read_text(encoding="utf-8"))
                self.assertEqual(manifest["profile"]["id"], profile)
                expected_zip = release.archive_filename("0.1.0", profile)
                self.assertEqual(manifest["full"]["file"], expected_zip)
                entries = release.zip_entries(out_dir / expected_zip)
                fp = manifest["profile"]["footprint"]
                self.assertEqual(fp["zip_bytes"], (out_dir / expected_zip).stat().st_size)
                expected_bins = {f"{b}.exe" for b in manifest["profile"]["binaries"]}
                for name, size in fp["binary_sizes_bytes"].items():
                    self.assertEqual(size, len(entries[name + ".exe"][1]))
                for b in expected_bins:
                    self.assertIn(b, entries)
                if profile == "headless":
                    self.assertNotIn("fw-hook-shim.exe", entries)
                self.run_cli(0, "verify", "--out", str(out_dir), "--profile", profile)

    def test_golden_frames_and_sidecar_reject_drift_without_executing_binaries(self):
        uu = release.UU
        seed = release.read_seed(str(self.seed))
        pub = uu.ED.public_key(seed)
        files = {name: (self.package / name).read_bytes() for name in uu.GOLDEN_BINS}
        raw = uu.sign_golden(self.package, "full", seed, pub, expected_commit="a" * 40)
        files[uu.GOLDEN_FILE] = raw
        uu.verify_golden(files, "full", pub)
        with self.assertRaises(uu.Refused):
            uu.sign_golden(self.package, "full", seed, pub, expected_commit="b" * 40)
        with self.assertRaises(uu.Refused):
            uu.sign_golden(self.package, "full", seed, pub, expected_commit="not-a-sha")
        bad_id = uu.canonical_json(dict(clean=True, commit_sha="a" * 40, protocol=1, target="riscv64-unknown-linux-gnu"))
        bad_pkg = self.root / "bad-target-pkg"
        bad_pkg.mkdir()
        (bad_pkg / uu.BUILD_RECORD).write_bytes(bad_id)
        for binary in uu.GOLDEN_BINS:
            (bad_pkg / binary).write_bytes(binary.encode() + uu.FRAME_START + bad_id + uu.FRAME_END)
        with self.assertRaises(uu.Refused):
            uu.sign_golden(bad_pkg, "full", seed, pub, "a" * 40)
        image = files["fw-golden-worker"]
        for mutated in [b"", image + image, image[:-1], image.replace(b"a"*40, b"b"*40),
                        image.replace(b"true", b"false"), image.replace(b"{", b"{ "),
                        image.replace(b"{", b'{"other":0,')]:
            (self.package / "fw-golden-worker").write_bytes(mutated)
            with self.assertRaises(uu.Refused):
                uu.sign_golden(self.package, "full", seed, pub, "a" * 40)
        for key, changed in [("fw-daemon", files["fw-daemon"] + b"!"),
                             ("fw-golden", files["fw-golden-worker"]),
                             (uu.GOLDEN_FILE, raw + b" "), (uu.GOLDEN_FILE, b"{}")]:
            with self.assertRaises(uu.Refused):
                uu.verify_golden({**files, key: changed}, "full", pub)

    @contextlib.contextmanager
    def native_build(self, targets):
        uu = release.UU
        repo = self.root / "repo"
        repo.mkdir()
        seed = release.read_seed(str(self.seed))
        with contextlib.chdir(repo), patch.dict(os.environ, RUNNER_TEMP=str(self.root),
                RELEASE_TAG="v1", ORBIS_GOLDEN_RELEASE_SEED=uu.ED.to_hex(seed)), \
                patch.object(uu, "load_public_key", return_value=uu.ED.public_key(seed)):
            subprocess.check_call(["git", "init", "-q"])
            Path("src").mkdir()
            Path("src/lib.rs").write_bytes(b"fixture")
            for name in uu.NOTICE_FILES:
                doc = Path(name)
                doc.parent.mkdir(parents=True, exist_ok=True)
                doc.write_text(f"notice fixture for {name}\n", encoding="utf-8")
            subprocess.check_call(["git", "add", "src", *uu.NOTICE_FILES])
            subprocess.check_call(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.com",
                                   "-c", "commit.gpgsign=false", "commit", "-qm", "fixture"])
            os.environ["GITHUB_SHA"] = subprocess.check_output(["git", "rev-parse", "HEAD"]).decode().strip()
            uu.clean_export(targets)
            stages = []
            for target in targets:
                build = self.root / "orbis-native-target" / target
                stage = Path("staging") / ("fleet-watch-v1-" + uu.NATIVE_TARGETS[target])
                stage.mkdir(parents=True)
                stages.append(stage)
                identity = (build / uu.BUILD_RECORD).read_bytes()
                (stage / uu.BUILD_RECORD).write_bytes(identity)
                (build / "release").mkdir()
                for name in release.BINARIES:
                    file = name + (".exe" if "-windows-" in target else "")
                    image = name.encode() + uu.FRAME_START + identity + uu.FRAME_END
                    (build / "release" / file).write_bytes(image)
                    (stage / file).write_bytes(image)
                for name in uu.NOTICE_FILES:
                    dest = stage / name
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    dest.write_bytes(Path(name).read_bytes())
            yield stages

    def test_native_archives_use_staged_bytes_and_exclude_build_control(self):
        import tarfile
        import zipfile
        uu = release.UU
        with self.native_build(["x86_64-pc-windows-msvc", "aarch64-apple-darwin"]) as stages:
            uu.sign_native()
            for stage, suffix in zip(stages, [".zip", ".tar.gz"]):
                archive = Path("release-out") / (stage.name + suffix)
                with (zipfile.ZipFile(archive) if suffix == ".zip" else tarfile.open(archive)) as z:
                    names = z.namelist() if suffix == ".zip" else z.getnames()
                    self.assertIn(stage.name + "/" + uu.GOLDEN_FILE, names)
                    self.assertNotIn(stage.name + "/" + uu.BUILD_RECORD, names)
                    for rel in uu.NOTICE_FILES:
                        member = stage.name + "/" + rel
                        self.assertIn(member, names)
                        archived = z.read(member) if suffix == ".zip" else z.extractfile(member).read()
                        self.assertEqual(archived, Path(rel).read_bytes())
                self.assertEqual(Path(str(archive) + ".sha256").read_text().split()[0], uu.sha256_file(archive))

    def test_native_archives_reject_missing_or_altered_notice_files(self):
        uu = release.UU
        apache = "docs/licenses/Apache-2.0-security-guidance.txt"
        self.assertIn(apache, uu.NOTICE_FILES)
        self.assertIn(apache, release.RELEASE_DOCS)
        for mode in ("missing", "altered"):
            for target in ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"):
                with self.subTest(mode=mode, target=target), tempfile.TemporaryDirectory() as sub:
                    old_root = self.root
                    self.root = Path(sub)
                    try:
                        with self.native_build([target]) as (stage,):
                            target_file = stage / apache
                            if mode == "missing":
                                target_file.unlink()
                            else:
                                target_file.write_bytes(target_file.read_bytes() + b"\ntampered\n")
                            with self.assertRaises(uu.Refused):
                                uu.sign_native()
                            self.assertFalse((Path("release-out")).exists() and list(Path("release-out").iterdir()))
                    finally:
                        self.root = old_root

    def test_native_disk_full_leaves_no_partial_outputs_and_signing_can_retry(self):
        import errno
        import tarfile
        import zipfile
        uu = release.UU
        with self.native_build(["x86_64-pc-windows-msvc", "aarch64-apple-darwin"]) as stages:
            seed = os.environ["ORBIS_GOLDEN_RELEASE_SEED"]
            for cls, method in ((zipfile.ZipFile, "write"), (tarfile.TarFile, "add"), (Path, "write_text")):
                original = getattr(cls, method)

                def disk_full(obj, *args, **kwargs):
                    original(obj, *args, **kwargs)
                    raise OSError(errno.ENOSPC, "disk full")

                with self.subTest(method=method), patch.object(cls, method, disk_full):
                    os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
                    with self.assertRaises(OSError) as error:
                        uu.sign_native()
                    self.assertEqual(error.exception.errno, errno.ENOSPC)
                    self.assertEqual(list(Path("release-out").iterdir()), [])
                    for stage in stages:
                        self.assertFalse((stage / uu.GOLDEN_FILE).exists())
                        self.assertEqual({p.name for p in stage.iterdir() if p.is_dir()}, {"docs"})
                        self.assertEqual({p.relative_to(stage).as_posix() for p in (stage / "docs").rglob("*")},
                                         {"docs/licenses", "docs/licenses/Apache-2.0-security-guidance.txt"})

            os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
            uu.sign_native()
            self.assertEqual(len(list(Path("release-out").iterdir())), 4)
            for stage in stages:
                self.assertTrue((stage / uu.GOLDEN_FILE).is_file())

    def test_native_cleanup_failure_rolls_back_published_outputs_and_allows_retry(self):
        uu = release.UU
        with self.native_build(["x86_64-pc-windows-msvc"]) as (stage,):
            dest = Path("release-out") / (stage.name + ".zip")
            checksum = dest.with_name(dest.name + ".sha256")
            sidecar = stage / uu.GOLDEN_FILE
            seed = os.environ["ORBIS_GOLDEN_RELEASE_SEED"]
            cleanup = tempfile.TemporaryDirectory.cleanup

            def fail_cleanup(directory):
                cleanup(directory)
                if Path(directory.name).parent.resolve() == parent.resolve():
                    self.assertTrue(all(p.is_file() for p in (dest, checksum, sidecar)))
                    raise OSError("temporary cleanup failed")

            for parent in (stage, dest.parent):
                with self.subTest(parent=parent), patch.object(tempfile.TemporaryDirectory, "cleanup", fail_cleanup):
                    os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
                    with self.assertRaisesRegex(OSError, "temporary cleanup failed"):
                        uu.sign_native()
                    self.assertFalse(sidecar.exists())
                    self.assertEqual(list(dest.parent.iterdir()), [])
            os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
            uu.sign_native()
            self.assertTrue(sidecar.is_file())
            self.assertEqual(checksum.read_text().split()[0], uu.sha256_file(dest))

    def test_native_promotion_rolls_back_only_its_own_outputs(self):
        uu = release.UU
        with self.native_build(["x86_64-pc-windows-msvc"]) as (stage,):
            dest = Path("release-out") / (stage.name + ".zip")
            dest.parent.mkdir()
            dest.write_bytes(b"existing release")
            with self.assertRaises(FileExistsError):
                uu.sign_native()
            self.assertEqual(dest.read_bytes(), b"existing release")
            self.assertEqual(list(dest.parent.iterdir()), [dest])
            self.assertFalse((stage / uu.GOLDEN_FILE).exists())

    def test_native_readback_catches_executable_truncated_after_input_check(self):
        uu = release.UU
        with self.native_build(["x86_64-pc-windows-msvc"]) as (stage,):
            sign = uu.sign_images

            def truncate(*args):
                sidecar = sign(*args)
                (stage / "fleet-watch.exe").write_bytes(b"")
                return sidecar

            with patch.object(uu, "sign_images", side_effect=truncate):
                with self.assertRaisesRegex(uu.Refused, "archived executable"):
                    uu.sign_native()
            self.assertEqual(list(Path("release-out").iterdir()), [])
            self.assertFalse((stage / uu.GOLDEN_FILE).exists())

    def test_native_refuses_unverified_builds_before_signing(self):
        uu = release.UU
        target = "x86_64-unknown-linux-gnu"
        with self.native_build([target]) as (stage,), patch.object(uu.ED, "sign") as sign:
            record = stage / uu.BUILD_RECORD
            raw = record.read_bytes()
            doc = uu.golden_identity(raw)
            seed = os.environ["ORBIS_GOLDEN_RELEASE_SEED"]
            def reject():
                os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
                with self.assertRaises(uu.Refused):
                    uu.sign_native()
                sign.assert_not_called()
                self.assertFalse((stage / uu.GOLDEN_FILE).exists())

            for path, bad in [
                (record, target.encode()), (record, raw + b"\n"), (record, b"x" * (uu.MAX_FRAME_BYTES + 1)),
                (record, uu.canonical_json(dict(doc, clean=False))),
                (record, uu.canonical_json(dict(doc, commit_sha="b"*40))),
                (record, uu.canonical_json(dict(doc, target="aarch64-apple-darwin"))),
                (self.root / "orbis-native-target" / target / uu.BUILD_RECORD, b"{}"),
                (Path("src/lib.rs"), b"dirty"), (self.root / "orbis-native/src/lib.rs", b"modified"),
                (stage / "fw-golden", b"swapped" + uu.FRAME_START + raw + uu.FRAME_END),
            ]:
                with self.subTest(path=path):
                    original = path.read_bytes()
                    path.write_bytes(bad)
                    reject()
                    path.write_bytes(original)
            record.unlink()
            reject()
            record.mkdir()
            reject()

    def test_native_rejects_linked_stage_and_build_record(self):
        uu = release.UU
        with self.native_build(["x86_64-unknown-linux-gnu"]) as (stage,):
            seed = os.environ["ORBIS_GOLDEN_RELEASE_SEED"]
            for path in [stage, stage / uu.BUILD_RECORD]:
                original = path.rename(self.root / path.name)
                if os.name == "nt":
                    import _winapi
                    _winapi.CreateJunction(str(original if original.is_dir() else self.root / "package"),
                                           str(path.absolute()))
                else:
                    path.symlink_to(original, target_is_directory=original.is_dir())
                os.environ["ORBIS_GOLDEN_RELEASE_SEED"] = seed
                with self.assertRaises(uu.Refused):
                    uu.sign_native()
                if os.name == "nt":
                    path.rmdir()
                else:
                    path.unlink()
                original.rename(path)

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
