"""Focused tests for the release build and verify commands."""

import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import tracemalloc
import unittest
from unittest.mock import patch
import zipfile


ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("release", ROOT / "tools" / "release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseAtomicTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = self.root / "package"
        self.out = self.root / "releases"
        self.seed = self.root / "test.seed"
        for name in release.BINARIES:
            path = self.package / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"fixture for {name}\n", encoding="utf-8")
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
        self.assert_command(0, "keygen", "--out", str(self.seed), "--write-pub", "--replace-pub")
        self.manifest = self.out / "manifest.json"

    def assert_command(self, expected, *args):
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = release.main(args)
        log = stdout.getvalue() + stderr.getvalue()
        self.assertEqual(result, expected, log)
        return log

    def build(self, version, *from_versions, expected=0):
        args = ["build", "--out", str(self.out), "--key", str(self.seed), "--version", version, "--artifacts", str(self.package), "--commit", "a" * 40]
        for previous in from_versions:
            args.extend(("--from", previous))
        return self.assert_command(expected, *args)

    def test_archive_requires_oss_documents_and_excludes_unlisted_files(self):
        (self.package / "local-settings.json").write_text("{}", encoding="utf-8")
        self.build("1.0.0")
        entries = release.zip_entries(self.out / "fleet-watch-1.0.0.zip")
        self.assertEqual(set(entries), {*release.BINARIES, release.UU.GOLDEN_FILE, *release.RELEASE_DOCS, "VERSION", "update_key.pub"})
        for name in ("LICENSE", "NOTICE"):
            self.assertEqual(entries[name][1], (ROOT / name).read_bytes())
            with self.subTest(missing=name):
                (self.package / name).unlink()
                self.assertIn(name, self.build("2.0.0", expected=1))
                (self.package / name).write_bytes((ROOT / name).read_bytes())

    def publish_two_versions(self):
        self.build("1.0.0")
        self.build("2.0.0", "1.0.0")
        self.assert_command(0, "verify", "--out", str(self.out))

    def sign_manifest(self, doc):
        seed = release.read_seed(str(self.seed))
        doc["signature"] = release.ED.to_hex(release.ED.sign(seed, release.UU.manifest_signing_bytes(doc)))
        self.manifest.write_bytes(release.UU.canonical_json(doc))

    def test_invalid_previous_manifest_is_never_inherited_or_overwritten(self):
        self.publish_two_versions()
        raw = self.manifest.read_bytes()
        doc = json.loads(raw)
        for label, bad in (
            ("minimum", json.dumps(dict(doc, min_supported="1.0.0")).encode()),
            ("missing history", json.dumps(dict(doc, patches=[])).encode()),
            ("duplicate", b'{"latest":"0.0.1",' + raw[1:]),
            ("truncated", raw[:-10]), ("corrupted", b"\xff"), ("empty", b""), ("array", b"[]"),
            ("oversize", raw + b" " * release.UU.MAX_MANIFEST_BYTES),
        ):
            with self.subTest(label=label):
                self.manifest.write_bytes(bad)
                self.assertIn("manifest", self.build("3.0.0", expected=1))
                self.assertEqual(self.manifest.read_bytes(), bad)
                self.assertFalse((self.out / "fleet-watch-3.0.0.zip").exists())

    def test_manifest_read_error_is_not_an_initial_release(self):
        self.build("1.0.0")
        original = self.manifest.read_bytes()
        real_open = open

        def denied(path, *args, **kwargs):
            if Path(path) == self.manifest:
                raise PermissionError("history unavailable")
            return real_open(path, *args, **kwargs)

        with patch("builtins.open", side_effect=denied):
            self.assertIn("history unavailable", self.build("2.0.0", expected=1))
        self.assertEqual(self.manifest.read_bytes(), original)

    def test_signed_history_requires_matching_profile_and_valid_entries(self):
        self.publish_two_versions()
        doc = json.loads(self.manifest.read_bytes())
        for changes in (dict(profile={"id": "headless"}), dict(previous_full=[]),
                        dict(previous_full={"1.0.0": doc["full"]}), dict(patches=[{}])):
            with self.subTest(changes=changes):
                self.sign_manifest(dict(doc, **changes))
                self.build("3.0.0", expected=1)
        self.sign_manifest(dict(doc, min_supported="1.0.0"))
        self.build("3.0.0")
        self.assertEqual(json.loads(self.manifest.read_bytes())["min_supported"], "1.0.0")

    def test_missing_retained_patch_blocks_build_instead_of_dropping_history(self):
        self.publish_two_versions()
        self.build("2.0.0")
        original = self.manifest.read_bytes()
        entry, = json.loads(original)["patches"]
        (self.out / entry["file"]).unlink()
        self.assertIn(entry["file"], self.build("3.0.0", expected=1))
        self.assertEqual(self.manifest.read_bytes(), original)

    def test_patch_base_must_match_signed_bytes_even_with_same_version_and_size(self):
        binary = self.package / "fleet-watch"
        binary.write_bytes(b"A" * 100)
        self.build("1.0.0")
        base = self.out / "fleet-watch-1.0.0.zip"
        published = base.read_bytes()
        binary.write_bytes(b"B" * 100)
        sidecar = release.zip_entries(base)[release.UU.GOLDEN_FILE][1]
        other = release.build_full_zip(self.root, "1.0.0", self.package, "full", sidecar)
        substituted = Path(other).read_bytes()
        self.assertEqual(len(substituted), len(published))
        for latest in ("1.0.0", "2.0.0"):
            with self.subTest(latest=latest):
                if latest == "2.0.0":
                    base.write_bytes(published)
                    self.build(latest)
                original = self.manifest.read_bytes()
                base.write_bytes(substituted)
                self.assertIn("patch base", self.build("3.0.0", "1.0.0", expected=1))
                self.assertEqual(self.manifest.read_bytes(), original)
                self.assertFalse((self.out / "patch-1.0.0-to-3.0.0.zip").exists())
        base.write_bytes(published)
        self.build("3.0.0", "1.0.0")
        with zipfile.ZipFile(self.out / "patch-1.0.0-to-3.0.0.zip") as patch_zip:
            self.assertEqual(patch_zip.read("fleet-watch"), binary.read_bytes())

    def test_patch_base_streaming_preserves_patch_and_bounds_memory(self):
        self.out.mkdir()
        previous = self.out / release.archive_filename("1.0.0")
        current = self.out / release.archive_filename("2.0.0")
        block = bytes(range(256)) * 256
        for path, version, extra in ((previous, b"1.0.0\n", "removed"), (current, b"2.0.0\n", "added")):
            with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("fleet-watch/VERSION", version)
                archive.writestr("fleet-watch/" + extra, b"payload")
                with archive.open("fleet-watch/unchanged", "w") as member:
                    for _ in range(512):  # 32 MiB uncompressed
                        member.write(block)

        base = release.file_entry(previous)
        entries = release.zip_entries(current)
        # Exclude fixture setup and the new release's intentionally retained payloads.
        if not tracemalloc.is_tracing():
            tracemalloc.start()
            self.addCleanup(tracemalloc.stop)
        baseline, _ = tracemalloc.get_traced_memory()
        tracemalloc.reset_peak()
        dest, changed, deleted = release.build_patch(
            self.out, self.root, "1.0.0", "2.0.0", entries, base)
        _, peak = tracemalloc.get_traced_memory()
        self.assertLess(peak - baseline, 1024 * 1024)
        self.assertEqual(changed, ["VERSION", "added"])
        self.assertEqual(deleted, ["removed"])
        expected = {"VERSION": b"2.0.0\n", "added": b"payload"}
        with zipfile.ZipFile(dest) as archive:
            self.assertEqual(archive.namelist(), [release.UU.PATCH_JSON, *expected])
            self.assertEqual({name: archive.read(name) for name in expected}, expected)
            self.assertEqual(json.loads(archive.read(release.UU.PATCH_JSON)), {
                "schema": 1, "from": "1.0.0", "to": "2.0.0", "deleted": ["removed"],
                "files": {name: hashlib.sha256(data).hexdigest() for name, data in expected.items()},
            })

    def test_legacy_history_cannot_retain_a_patch_to_an_unidentified_rebuild(self):
        self.build("1.0.0")
        binary = self.package / "fleet-watch"
        binary.write_bytes(b"published version two")
        self.build("2.0.0", "1.0.0")
        self.build("3.0.0")
        legacy = json.loads(self.manifest.read_bytes())
        del legacy["previous_full"]
        self.sign_manifest(legacy)
        old_target = self.out / "fleet-watch-2.0.0.zip"
        old_target.unlink()
        patch_path = self.out / legacy["patches"][0]["file"]
        with zipfile.ZipFile(patch_path) as patch_zip:
            self.assertEqual(patch_zip.read("fleet-watch"), binary.read_bytes())
        before = {path.name: path.read_bytes() for path in self.out.iterdir()}
        binary.write_bytes(b"different version two")
        self.assertIn("signed full archive identity", self.build("2.0.0", expected=1))
        self.assertEqual({path.name: path.read_bytes() for path in self.out.iterdir()}, before)
        self.assert_command(0, "verify", "--out", str(self.out))

    def test_legacy_history_cannot_rebuild_the_source_of_a_retained_patch(self):
        self.publish_two_versions()
        legacy = json.loads(self.manifest.read_bytes())
        del legacy["previous_full"]
        self.sign_manifest(legacy)
        self.assertEqual(legacy["patches"][0]["from"], "1.0.0")
        (self.out / "fleet-watch-1.0.0.zip").unlink()
        before = {path.name: path.read_bytes() for path in self.out.iterdir()}
        (self.package / "fleet-watch").write_bytes(b"different version one")
        self.assertIn("signed full archive identity", self.build("1.0.0", expected=1))
        self.assertEqual({path.name: path.read_bytes() for path in self.out.iterdir()}, before)
        self.assert_command(0, "verify", "--out", str(self.out))

    def test_unsigned_historical_base_cannot_be_used_for_a_patch(self):
        self.build("1.0.0")
        self.build("2.0.0")
        legacy = json.loads(self.manifest.read_bytes())
        del legacy["previous_full"]
        self.sign_manifest(legacy)
        self.assertIn("no signed manifest identity", self.build("3.0.0", "1.0.0", expected=1))
        self.build("3.0.0", "2.0.0")

    def test_empty_executables_block_packaging(self):
        for name in release.BINARIES:
            with self.subTest(binary=name):
                path = self.package / name
                image = path.read_bytes()
                path.write_bytes(b"")
                self.assertIn(name, self.build("1.0.0", expected=1))
                self.assertEqual(list(self.out.iterdir()), [])
                path.write_bytes(image)

    def test_empty_executables_fail_verification_even_with_valid_signatures(self):
        self.build("1.0.0")
        doc = json.loads(self.manifest.read_bytes())
        archive = self.out / doc["full"]["file"]
        entries = release.zip_entries(archive)
        for name in ("fleet-watch", "fw-mcp", "fw-hook-shim"):
            with self.subTest(binary=name):
                with zipfile.ZipFile(archive, "w") as z:
                    for rel, (_, data, info) in entries.items():
                        z.writestr(info, b"" if rel == name else data)
                self.sign_manifest(dict(doc, full=release.file_entry(archive)))
                self.assertIn("empty " + name, self.assert_command(1, "verify", "--out", str(self.out)))

    def test_signed_patch_cannot_install_an_empty_executable(self):
        self.build("1.0.0")
        (self.package / "fw-mcp").write_bytes(b"new executable")
        self.build("2.0.0", "1.0.0")
        doc = json.loads(self.manifest.read_bytes())
        entry, = doc["patches"]
        archive = self.out / entry["file"]
        with zipfile.ZipFile(archive) as z:
            files = {name: z.read(name) for name in z.namelist()}
        patch_doc = json.loads(files[release.UU.PATCH_JSON])
        files["fw-mcp"] = b""
        patch_doc["files"]["fw-mcp"] = release.UU.sha256_bytes(b"")
        files[release.UU.PATCH_JSON] = json.dumps(patch_doc).encode()
        with zipfile.ZipFile(archive, "w") as z:
            for name, data in files.items():
                z.writestr(name, data)
        entry.update(release.file_entry(archive))
        self.sign_manifest(doc)
        self.assertIn("empty executable fw-mcp", self.assert_command(1, "verify", "--out", str(self.out)))

    def test_numeric_prerelease_identifiers_must_match_native_versions(self):
        self.build("1.3.0-rc.01", expected=1)
        self.build("1.3.0-rc.1")
        self.assert_command(0, "verify", "--out", str(self.out))
        doc = json.loads(self.manifest.read_bytes())
        self.sign_manifest(dict(doc, min_supported="1.2.0-rc.01"))
        self.assertIn("min_supported", self.assert_command(1, "verify", "--out", str(self.out)))
        for bad in ("1.3.0-00", "1.3.0-rc.18446744073709551616", "1.3.0-rc.01.test"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                release.UU.version_key(bad)
        self.assertLess(release.UU.cmp_version("1.3.0-rc.0", "1.3.0-rc.1"), 0)
        self.assertLess(release.UU.cmp_version("1.3.0-rc.1", "1.3.0-rc.01a"), 0)

    def test_missing_later_patch_base_preserves_signed_manifest_and_archives(self):
        self.publish_two_versions()
        manifest = self.manifest.read_bytes()
        published = json.loads(manifest)
        entries = [published["full"], *published["patches"]]
        (self.package / "fleet-watch").write_text("changed package bytes\n", encoding="utf-8")

        log = self.build("2.0.0", "1.0.0", "1.1.0", expected=1)

        self.assertIn("no previous full zip", log)
        self.assertEqual(self.manifest.read_bytes(), manifest)
        for entry in entries:
            with self.subTest(archive=entry["file"]):
                data = (self.out / entry["file"]).read_bytes()
                self.assertEqual(hashlib.sha256(data).hexdigest(), entry["sha256"])
        self.assert_command(0, "verify", "--out", str(self.out))

    def test_changed_same_version_cannot_reuse_a_published_archive_name(self):
        self.publish_two_versions()
        old_release = {path.name: path.read_bytes() for path in self.out.iterdir()}
        (self.package / "fleet-watch").write_text("changed package bytes\n", encoding="utf-8")

        log = self.build("2.0.0", "1.0.0", expected=1)

        self.assertIn("refusing to change the identity", log)
        self.assertEqual({path.name: path.read_bytes() for path in self.out.iterdir()}, old_release)
        self.assert_command(0, "verify", "--out", str(self.out))

    def test_missing_published_archive_name_still_has_a_signed_identity(self):
        self.publish_two_versions()
        manifest = self.manifest.read_bytes()
        full = self.out / json.loads(manifest)["full"]["file"]
        full.unlink()
        (self.package / "fleet-watch").write_text("changed package bytes\n", encoding="utf-8")

        log = self.build("2.0.0", "1.0.0", expected=1)

        self.assertIn("refusing to change the identity", log)
        self.assertEqual(self.manifest.read_bytes(), manifest)
        self.assertFalse(full.exists())

    def test_corrupt_retained_patch_blocks_promotion_of_new_archives(self):
        self.publish_two_versions()
        manifest = self.manifest.read_bytes()
        old_patch = self.out / json.loads(manifest)["patches"][0]["file"]
        old_patch.write_bytes(b"truncated archive")
        old_files = set(self.out.iterdir())

        log = self.build("3.0.0", "1.0.0", "2.0.0", expected=1)

        self.assertIn("the staged release does not verify", log)
        self.assertIn(old_patch.name, log)
        self.assertEqual(self.manifest.read_bytes(), manifest)
        self.assertEqual(set(self.out.iterdir()), old_files)

    def test_unchanged_rebuild_can_reuse_archives_and_add_a_patch(self):
        self.build("1.0.0")
        self.build("1.1.0")
        self.build("2.0.0", "1.0.0")
        original = json.loads(self.manifest.read_bytes())

        self.build("2.0.0", "1.0.0", "1.1.0")

        published = json.loads(self.manifest.read_bytes())
        self.assertEqual(published["full"], original["full"])
        self.assertEqual(published["patches"][0], original["patches"][0])
        self.assertEqual([entry["from"] for entry in published["patches"]], ["1.0.0", "1.1.0"])
        self.assert_command(0, "verify", "--out", str(self.out))

    def test_failed_manifest_promotion_leaves_previous_release_valid_and_can_retry(self):
        self.publish_two_versions()
        previous = self.manifest.read_bytes()
        replace = release.os.replace

        def block_manifest_replacement(source, dest):
            if Path(dest) == self.manifest:
                self.assertEqual(self.manifest.read_bytes(), previous)
                self.assertTrue((self.out / "fleet-watch-3.0.0.zip").is_file())
                self.assertTrue((self.out / "patch-2.0.0-to-3.0.0.zip").is_file())
                raise PermissionError("manifest is in use")
            return replace(source, dest)

        with patch.object(release.os, "replace", side_effect=block_manifest_replacement):
            log = self.build("3.0.0", "2.0.0", expected=1)

        self.assertIn("manifest is in use", log)
        self.assertEqual(self.manifest.read_bytes(), previous)
        self.assert_command(0, "verify", "--out", str(self.out))

        self.build("3.0.0", "2.0.0")
        published = json.loads(self.manifest.read_bytes())
        self.assertEqual(published["latest"], "3.0.0")
        self.assertEqual(published["patches"][0], json.loads(previous)["patches"][0])
        self.assert_command(0, "verify", "--out", str(self.out))
