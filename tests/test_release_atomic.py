"""Focused tests for the release build and verify commands."""

import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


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
