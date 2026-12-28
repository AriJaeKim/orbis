"""Offline tests for tools/tauri_release_package.py (no cargo, npm, tauri, signing key, window or network).

    python -I -B -X utf8 -m unittest discover -s tests -t . -p "test_tauri_release_package.py"
"""

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import check_tauri_bundle_config as ctb  # noqa: E402
import tauri_release_package as trp  # noqa: E402

COMMIT = "0123456789abcdef0123456789abcdef01234567"
ARTIFACTS = {"nsis/Fleet Watch_0.1.0_x64-setup.exe": b"nsis-installer-bytes",
             "msi/Fleet Watch_0.1.0_x64_en-US.msi": b"msi-installer-bytes",
             "fleet-watch-desktop.exe": b"raw-binary"}


def run_cli(*argv):
    out = io.StringIO()
    with redirect_stdout(out):
        code = trp.main(list(argv))
    return code, out.getvalue()


class Fixture(unittest.TestCase):
    """A temp copy of the real desktop manifests plus a fake built-artifacts tree."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="trp-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = self.tmp / "repo"
        tauri = self.root / ctb.TAURI_DIR
        tauri.mkdir(parents=True)
        shutil.copy2(ROOT / ctb.PACKAGE_JSON, self.root / ctb.PACKAGE_JSON)
        for name in ("tauri.conf.json", "Cargo.toml"):
            shutil.copy2(ROOT / ctb.TAURI_DIR / name, tauri / name)
        for folder in ("icons", "capabilities"):
            shutil.copytree(ROOT / ctb.TAURI_DIR / folder, tauri / folder)
        self.bundle = self.tmp / "bundle"
        for rel, data in ARTIFACTS.items():
            path = self.bundle / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        self.stage_dir = self.tmp / "stage"
        patcher = mock.patch.dict(os.environ, {}, clear=False)
        patcher.start()
        self.addCleanup(patcher.stop)
        os.environ.pop(trp.SOURCE_DATE_EPOCH_ENV, None)

    def conf(self):
        return json.loads((self.root / ctb.TAURI_CONF).read_text(encoding="utf-8"))

    def write_conf(self, conf):
        (self.root / ctb.TAURI_CONF).write_text(json.dumps(conf), encoding="utf-8")

    def release_problems(self):
        report, _ = trp.validate(self.root)
        self.assertFalse(report["ok"])
        return [p for c in report["checks"] if not c["ok"] for p in c["problems"]]

    def staged(self, **kw):
        kw.setdefault("commit", COMMIT)
        return trp.stage(self.root, self.stage_dir, self.bundle, **kw)


class ValidateTests(Fixture):
    def test_real_repo_config_passes(self):
        report, conf = trp.validate(ROOT)
        self.assertTrue(report["ok"], json.dumps(report, indent=2))
        self.assertEqual(report["checks"][-1]["check"], "release")
        self.assertIsInstance(conf, dict)

    def test_fixture_passes_and_reuses_bundle_gate_checks(self):
        report, _ = trp.validate(self.root)
        self.assertTrue(report["ok"])
        self.assertEqual([c["check"] for c in report["checks"]],
                         ["identity", "icons", "csp", "remote", "updater", "privacy", "release"])

    def test_non_neutral_product_name(self):
        for name in ("Tauri App", "My App", "Demo", "Fleet Watch Test"):
            conf = self.conf()
            conf["productName"] = name
            self.write_conf(conf)
            self.assertTrue(any("productName" in p and "commercial-neutral" in p for p in self.release_problems()), name)

    def test_neutral_name_with_marker_substring_passes(self):
        conf = self.conf()
        conf["productName"] = "Fleet Watch Contest"  # contains "test" only inside a word
        conf["app"]["windows"][0]["title"] = "Fleet Watch Contest"
        self.write_conf(conf)
        self.assertTrue(trp.validate(self.root)[0]["ok"])

    def test_non_neutral_window_title(self):
        conf = self.conf()
        conf["app"]["windows"][0]["title"] = "tauri-app"
        self.write_conf(conf)
        self.assertTrue(any("app.windows[0].title" in p for p in self.release_problems()))

    def test_bundle_targets_must_build_nsis_and_msi(self):
        for targets, missing in ((["nsis"], "msi"), (["msi"], "nsis"), ("deb", "msi, nsis"), ([], "msi, nsis")):
            conf = self.conf()
            conf["bundle"]["targets"] = targets
            self.write_conf(conf)
            self.assertTrue(any(f"does not build {missing}" in p for p in self.release_problems()), targets)

    def test_explicit_nsis_and_msi_list_passes(self):
        conf = self.conf()
        conf["bundle"]["targets"] = ["msi", "nsis"]
        conf["bundle"]["windows"] = {"nsis": {"installMode": "perMachine"}, "wix": {"language": "en-US"}}
        self.write_conf(conf)
        self.assertTrue(trp.validate(self.root)[0]["ok"])

    def test_bundle_windows_sections_must_be_objects(self):
        conf = self.conf()
        conf["bundle"]["windows"] = {"nsis": "yes"}
        self.write_conf(conf)
        self.assertTrue(any("bundle.windows.nsis must be an object" in p for p in self.release_problems()))
        conf["bundle"]["windows"] = []
        self.write_conf(conf)
        self.assertTrue(any("bundle.windows must be an object" in p for p in self.release_problems()))

    def test_inactive_bundle_fails(self):
        conf = self.conf()
        conf["bundle"]["active"] = False
        self.write_conf(conf)
        self.assertIn("bundle.active must be true", self.release_problems())

    def test_dev_csp_must_not_ship(self):
        conf = self.conf()
        conf["app"]["security"]["devCsp"] = "default-src 'self' http://localhost:1420"
        self.write_conf(conf)
        self.assertTrue(any("devCsp" in p for p in self.release_problems()))

    def test_unsafe_eval_fails(self):
        conf = self.conf()
        conf["app"]["security"]["csp"] += "; script-src 'self' 'unsafe-eval'"
        self.write_conf(conf)
        self.assertTrue(any("unsafe-eval" in p for p in self.release_problems()))

    def test_version_mismatch_fails_via_bundle_gate(self):
        cur = self.conf()["version"]
        path = self.root / ctb.PACKAGE_JSON
        path.write_text(path.read_text(encoding="utf-8").replace(f'"version": "{cur}"', '"version": "9.9.9"', 1),
                        encoding="utf-8")
        self.assertTrue(any("version mismatch" in p for p in self.release_problems()))

    def test_unreadable_config_fails_closed(self):
        (self.root / ctb.TAURI_CONF).write_text("{not json", encoding="utf-8")
        report, conf = trp.validate(self.root)
        self.assertFalse(report["ok"])
        self.assertIsNone(conf)

    def test_check_cli(self):
        self.assertEqual(run_cli("--root", str(self.root), "--check")[0], 0)
        code, out = run_cli("--root", str(self.root), "--check", "--json")
        self.assertEqual(code, 0)
        self.assertTrue(json.loads(out)["ok"])
        conf = self.conf()
        conf["bundle"]["targets"] = ["nsis"]
        self.write_conf(conf)
        code, out = run_cli("--root", str(self.root), "--check")
        self.assertEqual(code, 1)
        self.assertIn("RESULT: FAIL", out)


class StageTests(Fixture):
    def test_sorted_installer_checksums_and_tamper_detection(self):
        self.staged()
        sums = self.stage_dir / "SHA256SUMS.txt"
        expected = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n"
                           for name, data in sorted(ARTIFACTS.items()))
        self.assertEqual(sums.read_bytes(), expected.encode())
        sums.write_bytes(b"changed")
        self.assertIn("SHA256SUMS.txt mismatch", trp.verify(self.stage_dir))

    def test_stage_writes_manifest_with_hashes_and_metadata(self):
        text = self.staged(source_date_epoch="1700000000")
        manifest = json.loads((self.stage_dir / trp.MANIFEST_NAME).read_text(encoding="utf-8"))
        self.assertEqual(text, (self.stage_dir / trp.MANIFEST_NAME).read_text(encoding="utf-8"))
        self.assertEqual(manifest["version"], self.conf()["version"])
        self.assertEqual(manifest["product"], "Orbis")
        self.assertEqual(manifest["identifier"], "app.fleetwatch.desktop")
        self.assertEqual(manifest["target"], trp.DEFAULT_TARGET)
        self.assertEqual(manifest["signing"], {"required": False, "status": "unsigned"})
        self.assertEqual(manifest["build"], {"commit": COMMIT, "source_date_epoch": 1700000000})
        self.assertEqual([f["path"] for f in manifest["files"]], sorted(ARTIFACTS))
        for entry in manifest["files"]:
            data = ARTIFACTS[entry["path"]]
            self.assertEqual(entry["size"], len(data))
            self.assertEqual(entry["sha256"], hashlib.sha256(data).hexdigest())
            self.assertEqual((self.stage_dir / entry["path"]).read_bytes(), data)

    def test_stage_is_deterministic(self):
        first = self.staged()
        other = self.tmp / "stage2"
        second = trp.stage(self.root, other, self.bundle, commit=COMMIT)
        self.assertEqual(first, second)
        self.assertEqual(first, trp.stage(self.root, other, None, commit=COMMIT))  # in-place restage

    def test_manifest_is_redacted(self):
        text = self.staged()
        for needle in (str(self.tmp), str(self.tmp).replace("\\", "/"), os.environ.get("USERNAME", "\0"),
                       os.environ.get("COMPUTERNAME", "\0")):
            if needle and needle != "\0":
                self.assertNotIn(needle, text)
        self.assertIsNone(json.loads(trp.stage(self.root, self.stage_dir, None))["build"]["commit"])

    def test_serialize_refuses_absolute_paths_and_keys(self):
        for bad in ("C:\\Users\\example\\x", "/home/example/x", "-----BEGIN RSA PRIVATE KEY-----"):
            with self.assertRaises(trp.ReleaseError):
                trp.serialize({"x": bad})

    def test_source_date_epoch_from_env(self):
        os.environ[trp.SOURCE_DATE_EPOCH_ENV] = "42"
        self.assertEqual(json.loads(self.staged())["build"]["source_date_epoch"], 42)
        os.environ[trp.SOURCE_DATE_EPOCH_ENV] = "yesterday"
        with self.assertRaises(trp.ReleaseError):
            trp.stage(self.root, self.tmp / "s3", self.bundle)

    def test_dry_run_writes_nothing(self):
        text = trp.stage(self.root, self.stage_dir, self.bundle, commit=COMMIT, dry_run=True)
        self.assertFalse(self.stage_dir.exists())
        self.assertEqual(len(json.loads(text)["files"]), len(ARTIFACTS))
        code, out = run_cli("--root", str(self.root), "--stage-dir", str(self.stage_dir),
                            "--artifacts-dir", str(self.bundle), "--dry-run", "--commit", COMMIT)
        self.assertEqual(code, 0)
        self.assertEqual(out, text)
        self.assertFalse(self.stage_dir.exists())

    def test_bad_config_blocks_staging(self):
        conf = self.conf()
        conf["app"]["security"]["devCsp"] = "default-src *"
        self.write_conf(conf)
        with self.assertRaisesRegex(trp.ReleaseError, "config validation failed"):
            self.staged()
        self.assertFalse(self.stage_dir.exists())

    def test_bad_target_and_commit(self):
        for kw in ({"target": "x86_64-unknown-linux-gnu"}, {"target": "../../evil"}, {"commit": "abc"},
                   {"commit": COMMIT.upper()}):
            with self.assertRaises(trp.ReleaseError, msg=kw):
                trp.stage(self.root, self.tmp / "s", self.bundle, dry_run=True, **{"commit": COMMIT, **kw})
        self.assertEqual(json.loads(self.staged(target="aarch64-pc-windows-msvc"))["target"], "aarch64-pc-windows-msvc")

    def test_nested_installers_do_not_satisfy_bundle_requirements(self):
        for folder, suffix in (("nsis/", ".exe"), ("msi/", ".msi")):
            entries = [("extra/" + name if name.startswith(folder) else name, len(data))
                       for name, data in ARTIFACTS.items()]
            with self.subTest(folder=folder), self.assertRaisesRegex(trp.ReleaseError, "missing installer types: " + suffix):
                trp._require_installers(entries)

    def test_raw_binary_or_empty_setup_cannot_replace_nsis(self):
        setup = next((self.bundle / "nsis").glob("*.exe"))
        setup.write_bytes(b"")
        with self.assertRaisesRegex(trp.ReleaseError, "missing installer types: .exe"):
            self.staged()
        setup.rename(self.bundle / "nsis" / "app.exe")
        (self.bundle / "nsis" / "app.exe").write_bytes(b"raw")
        with self.assertRaisesRegex(trp.ReleaseError, "missing installer types: .exe"):
            self.staged()

    def test_unexpected_or_missing_artifacts(self):
        (self.bundle / "notes.txt").write_text("x", encoding="utf-8")
        with self.assertRaisesRegex(trp.ReleaseError, "unexpected files"):
            self.staged(dry_run=True)
        (self.bundle / "notes.txt").unlink()
        for rel in [r for r in ARTIFACTS if r.endswith(".msi")]:
            (self.bundle / rel).unlink()
        with self.assertRaisesRegex(trp.ReleaseError, "missing installer types: .msi"):
            self.staged(dry_run=True)
        shutil.rmtree(self.bundle)
        self.bundle.mkdir()
        with self.assertRaisesRegex(trp.ReleaseError, "no release artifacts"):
            self.staged(dry_run=True)

    def test_non_empty_stage_dir_refused_with_artifacts_dir(self):
        self.stage_dir.mkdir()
        (self.stage_dir / "old.exe").write_bytes(b"old")
        with self.assertRaisesRegex(trp.ReleaseError, "new or empty"):
            self.staged()

    def test_symlink_in_artifacts_refused(self):
        target = self.tmp / "outside.exe"
        target.write_bytes(b"x")
        try:
            os.symlink(target, self.bundle / "link.exe")
        except (OSError, NotImplementedError):
            self.skipTest("symlinks unavailable")
        with self.assertRaisesRegex(trp.ReleaseError, "symlink"):
            self.staged(dry_run=True)

    def test_stage_cli_and_usage_errors(self):
        code, out = run_cli("--root", str(self.root), "--stage-dir", str(self.stage_dir),
                            "--artifacts-dir", str(self.bundle), "--commit", COMMIT)
        self.assertEqual(code, 0, out)
        self.assertIn("RESULT: PASS", out)
        code, out = run_cli("--root", str(self.root), "--stage-dir", str(self.tmp / "x"),
                            "--artifacts-dir", str(self.tmp / "nope"))
        self.assertEqual(code, 1)
        with redirect_stdout(io.StringIO()), mock.patch("sys.stderr", io.StringIO()):
            for argv in ([], ["--dry-run", "--check"], ["--verify-dir", "x", "--artifacts-dir", "y"]):
                with self.assertRaises(SystemExit) as ctx:
                    trp.main(["--root", str(self.root), *argv])
                self.assertEqual(ctx.exception.code, 2, argv)


class VerifyTests(Fixture):
    def setUp(self):
        super().setUp()
        self.staged()
        self.manifest_path = self.stage_dir / trp.MANIFEST_NAME

    def manifest(self):
        return json.loads(self.manifest_path.read_text(encoding="utf-8"))

    def write_manifest(self, manifest):
        self.manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

    def assert_problem(self, needle):
        problems = trp.verify(self.stage_dir)
        self.assertTrue(any(needle in p for p in problems), problems)

    def test_manifest_requires_both_tauri_installer_paths(self):
        original = self.manifest()
        for folder, suffix in (("nsis/", ".exe"), ("msi/", ".msi")):
            files = [entry for entry in original["files"] if not entry["path"].startswith(folder)]
            self.write_manifest({**original, "files": files})
            self.assert_problem("missing installer types: " + suffix)

    def test_clean_stage_verifies(self):
        self.assertEqual(trp.verify(self.stage_dir), [])
        code, out = run_cli("--verify-dir", str(self.stage_dir))
        self.assertEqual(code, 0)
        self.assertIn("RESULT: PASS", out)

    def test_missing_file(self):
        (self.stage_dir / "fleet-watch-desktop.exe").unlink()
        self.assert_problem("missing file: fleet-watch-desktop.exe")
        self.assertEqual(run_cli("--verify-dir", str(self.stage_dir))[0], 1)

    def test_extra_file(self):
        (self.stage_dir / "msi" / "extra.exe").write_bytes(b"evil")
        self.assert_problem("unexpected file: msi/extra.exe")

    def test_hash_and_size_mismatch(self):
        (self.stage_dir / "fleet-watch-desktop.exe").write_bytes(b"raw-binarx")  # same size
        self.assert_problem("sha256 mismatch: fleet-watch-desktop.exe")
        (self.stage_dir / "fleet-watch-desktop.exe").write_bytes(b"longer-binary")
        self.assert_problem("size mismatch: fleet-watch-desktop.exe")

    def test_malformed_or_missing_manifest(self):
        self.manifest_path.write_text("{oops", encoding="utf-8")
        self.assert_problem("malformed")
        self.manifest_path.write_text("[]", encoding="utf-8")
        self.assert_problem("must be a JSON object")
        self.manifest_path.unlink()
        self.assert_problem("missing")

    def test_schema_violations(self):
        original = self.manifest_path.read_text(encoding="utf-8")
        cases = {
            "keys differ": lambda m: m.pop("signing"),
            "not supported": lambda m: m.update(manifest_version=99),
            "not semver": lambda m: m.update(version="1.0"),
            "target triple": lambda m: m.update(target="bad"),
            "non-empty array": lambda m: m.update(files=[]),
            "must have exactly": lambda m: m["files"][0].update(extra=1),
            "size is not": lambda m: m["files"][0].update(size=-1),
            "sha256 is not": lambda m: m["files"][0].update(sha256="ABC"),
            "duplicate path": lambda m: m["files"].append(dict(m["files"][0])),
        }
        for needle, mutate in cases.items():
            manifest = json.loads(original)
            mutate(manifest)
            self.write_manifest(manifest)
            self.assert_problem(needle)

    def test_traversal_and_absolute_paths(self):
        for bad in ("../outside.exe", "/etc/passwd.exe", "C:/x.exe", "nsis\\x.exe", "a/./b.exe", "a//b.exe",
                    trp.MANIFEST_NAME):
            manifest = self.manifest()
            manifest["files"][0]["path"] = bad
            self.write_manifest(manifest)
            problems = trp.verify(self.stage_dir)
            self.assertTrue(problems and ("unsafe path" in problems[0] or "not allowed" in problems[0]), (bad, problems))

    def test_symlink_in_stage_dir(self):
        target = self.tmp / "outside.exe"
        target.write_bytes(b"x")
        try:
            os.symlink(target, self.stage_dir / "link.exe")
        except (OSError, NotImplementedError):
            self.skipTest("symlinks unavailable")
        self.assert_problem("symlink")

    def test_link_detected_without_symlink_privilege(self):
        link = self.stage_dir / "fleet-watch-desktop.exe"
        real = trp._is_link
        with mock.patch.object(trp, "_is_link", side_effect=lambda p: Path(p) == link or real(p)):
            self.assert_problem("symlink or junction not allowed: fleet-watch-desktop.exe")
        with mock.patch.object(trp, "_is_link", side_effect=lambda p: Path(p) == self.manifest_path or real(p)):
            self.assert_problem("missing or not a regular file")

    def test_verify_dir_not_a_directory(self):
        self.assertTrue(trp.verify(self.tmp / "missing"))

    def test_verify_rejects_forged_signing_build_product_and_redaction(self):
        original = self.manifest_path.read_text(encoding="utf-8")
        cases = {
            "signing must be unsigned": lambda m: m.update(signing={"required": True, "status": "signed"}),
            "manifest product": lambda m: m.update(product=123),
            "manifest identifier": lambda m: m.update(identifier=""),
            "Windows target triple": lambda m: m.update(target="x86_64-unknown-linux-gnu"),
            "build metadata keys": lambda m: m.update(build="junk"),
            "build.commit": lambda m: m["build"].update(commit="not-a-sha"),
            "build.source_date_epoch": lambda m: m["build"].update(source_date_epoch=True),
            "absolute path": lambda m: m.update(product="C:/Users/example/app"),
            "private key": lambda m: m.update(product="-----BEGIN PRIVATE KEY-----"),
        }
        for needle, mutate in cases.items():
            manifest = json.loads(original)
            mutate(manifest)
            self.write_manifest(manifest)
            self.assert_problem(needle)

    def test_verify_rejects_disallowed_suffix_and_missing_installer_type(self):
        original = self.manifest_path.read_text(encoding="utf-8")
        evil = self.stage_dir / "evil.ps1"
        evil.write_bytes(b"echo bad\n")
        manifest = json.loads(original)
        manifest["files"].append({
            "path": "evil.ps1",
            "size": evil.stat().st_size,
            "sha256": trp.sha256_file(evil),
        })
        self.write_manifest(manifest)
        self.assert_problem("not an allowed release artifact type")
        evil.unlink()

        manifest = json.loads(original)
        manifest["files"] = [e for e in manifest["files"] if not e["path"].endswith(".msi")]
        self.write_manifest(manifest)
        self.assert_problem("missing installer types: .msi")

    def test_verify_rejects_duplicate_json_keys(self):
        raw = self.manifest_path.read_text(encoding="utf-8")
        dup = raw[:-2] + ',\n  "version": "9.9.9"\n}\n'
        self.manifest_path.write_text(dup, encoding="utf-8")
        self.assert_problem("duplicate JSON key: version")

    def test_non_ascii_digit_source_date_epoch_fails_closed(self):
        with self.assertRaises(trp.ReleaseError):
            trp._source_date_epoch("\u00b2")
        with self.assertRaises(trp.ReleaseError):
            trp._source_date_epoch(True)


if __name__ == "__main__":
    unittest.main()
