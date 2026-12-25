"""Static and structural checks for .github/workflows/release.yml."""

from datetime import datetime, timezone
import os
from pathlib import Path
import re
import sys
import tempfile
import unittest

try:
    import yaml
except ImportError:  # pragma: no cover - stdlib-only CI runners
    yaml = None


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
if sys.version_info >= (3, 11):
    import check_release_docs as gate
WORKFLOW_PATH = ROOT / ".github" / "workflows" / "release.yml"
PREVIEW_WORKFLOW_PATH = ROOT / ".github" / "workflows" / "preview-builds.yml"
PINNED_ACTION_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}$")
EXPECTED_JOBS = ("docs", "linux", "windows", "macos", "android-apk", "ios-ipa", "publish-release")
EXPECTED_PREVIEW_JOBS = (
    "android-apk-preview",
    "ios-ipa-preview",
    "macos-dmg-preview",
    "publish-preview",
)


class ReleaseWorkflowTests(unittest.TestCase):
    def test_exists_utf8_no_bom_and_strict_yaml(self):
        self.assertTrue(WORKFLOW_PATH.is_file(), f"Missing {WORKFLOW_PATH}")
        raw = WORKFLOW_PATH.read_bytes()
        self.assertGreater(len(raw.strip()), 0)
        self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), "release.yml must not start with a UTF-8 BOM")
        text = raw.decode("utf-8", errors="strict")
        self.assertNotIn("\t", text, "release.yml must not contain tab indentation")

        if yaml is not None:
            doc = yaml.safe_load(text)
            self.assertIsInstance(doc, dict)
            # YAML 1.1 parsers load bare `on:` as boolean True.
            triggers = doc.get("on") if "on" in doc else doc.get(True)
            self.assertIsInstance(triggers, dict)
            self.assertIn("v*", triggers["push"]["tags"])
            self.assertIn("tag", triggers["workflow_dispatch"]["inputs"])

            self.assertEqual(doc.get("permissions"), {"contents": "read"})

            jobs = doc.get("jobs", {})
            self.assertEqual(set(jobs.keys()), set(EXPECTED_JOBS))
            for build in jobs["publish-release"]["needs"]:
                self.assertEqual(jobs[build]["needs"], "docs")
            self.assertEqual(jobs["linux"]["runs-on"], "ubuntu-latest")
            self.assertEqual(jobs["windows"]["runs-on"], "windows-latest")
            self.assertEqual(jobs["macos"]["runs-on"], "macos-latest")
            self.assertEqual(jobs["android-apk"]["runs-on"], "ubuntu-latest")
            self.assertEqual(jobs["ios-ipa"]["runs-on"], "macos-latest")
            self.assertEqual(jobs["publish-release"]["runs-on"], "ubuntu-latest")
            self.assertEqual(jobs["publish-release"].get("permissions"), {"contents": "write"})
            self.assertEqual(
                set(jobs["publish-release"]["needs"]),
                {"linux", "windows", "macos", "android-apk", "ios-ipa"},
            )

            for job_name, job in jobs.items():
                if job_name != "publish-release":
                    self.assertNotIn("permissions", job, f"{job_name} should inherit read-only permissions")
                for step in job.get("steps", []):
                    uses = step.get("uses")
                    if uses:
                        self.assertRegex(
                            uses,
                            PINNED_ACTION_RE,
                            f"Action in job {job_name} must be pinned to a 40-char commit SHA: {uses}",
                        )
                        if uses.startswith("actions/checkout@"):
                            self.assertIs(
                                step.get("with", {}).get("persist-credentials"),
                                False,
                                f"Checkout in {job_name} must set persist-credentials: false",
                            )
                    run_script = step.get("run", "")
                    self.assertNotIn(
                        "${{ inputs.",
                        run_script,
                        f"Job {job_name} must pass workflow_dispatch inputs via env, not inline shell interpolation",
                    )

    def test_all_uses_lines_are_sha_pinned_stdlib(self):
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        uses_refs = re.findall(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)", text, re.MULTILINE)
        self.assertGreaterEqual(len(uses_refs), 10)
        for ref in uses_refs:
            self.assertRegex(ref, PINNED_ACTION_RE, f"Unpinned action reference: {ref}")

    def test_portable_locked_release_builds(self):
        for workspace in ("rust", "desktop/src-tauri"):
            self.assertTrue((ROOT / workspace / "Cargo.lock").is_file(), workspace)

        workflows = list((ROOT / ".github/workflows").glob("*.y*ml"))
        paths = workflows + [ROOT / "tools/release-cargo.cjs"]
        for directory, dirs, files in os.walk(ROOT):
            dirs[:] = [d for d in dirs if d not in {"target", "node_modules", ".git"}]
            base = Path(directory)
            if "Cargo.toml" in files:
                paths.append(base / "Cargo.toml")
            if base.name == ".cargo":
                paths.extend(base / name for name in ("config.toml", "config") if name in files)
        for path in paths:
            # Includes split TOML flags like ["-C", "target-cpu=native"].
            self.assertNotRegex(path.read_text(encoding="utf-8"),
                                r"(?i)target-cpu\s*=\s*native\b", str(path))

        for path, native, desktop in ((WORKFLOW_PATH, 3, 3), (PREVIEW_WORKFLOW_PATH, 0, 1)):
            text = re.sub(r"\\\n\s*", " ", path.read_text(encoding="utf-8"))
            self.assertEqual(text.count("cargo install cargo-auditable --version '=0.7.8' --locked"),
                             desktop)
            self.assertEqual(text.count("node tools/release-cargo.cjs build"), native)
            self.assertEqual(text.count("npm run tauri -- build"), desktop)
            for line in text.splitlines():
                command = line.partition("#")[0]
                self.assertNotRegex(command, r"\bcargo\s+(?:auditable\s+)?build\b")
                if "node tools/release-cargo.cjs build" in command:
                    self.assertIn("--release", command.split())
                    self.assertIn("--locked", command.split())
                if "npm run tauri -- build" in command:
                    runner = "cmd" if "msi,nsis" in command else "cjs"
                    self.assertIn(f'--runner "$GITHUB_WORKSPACE/tools/release-cargo.{runner}" -- --locked',
                                  command)

    def test_platform_build_commands_and_safety_invariants(self):
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("-p fw-daemon -p fw-cli -p fw-hooks -p fw-mcp", text)
        self.assertIn("fw-daemon", text)
        self.assertIn("fleet-watch", text)
        self.assertIn("fw-hook-shim", text)
        self.assertIn("fw-mcp", text)
        self.assertIn("--bundles deb,appimage", text)
        self.assertIn("--bundles msi,nsis", text)
        self.assertIn("--bundles dmg", text)
        self.assertIn("android/fw-app/build_fw_apk.py --unsigned", text)
        self.assertIn("ios/FleetWatchApp/project.yml", text)
        self.assertIn("xcodegen generate", text)
        self.assertIn("xcodebuild archive", text)
        self.assertIn("CODE_SIGNING_ALLOWED=NO", text)
        self.assertIn("SHA256SUMS.txt", text)
        self.assertIn("github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')", text)
        for stable_alias in (
            "Orbis-android.apk",
            "Orbis-ios-unsigned.ipa",
            "Orbis-macos-arm64.dmg",
            "Orbis-windows-x64-setup.exe",
            "Orbis-linux-x86_64.AppImage",
        ):
            self.assertIn(stable_alias, text, f"Missing stable alias {stable_alias} in release.yml")
            self.assertIn(f"{stable_alias}.sha256", text, f"Missing checksum for {stable_alias} in release.yml")

    def test_preview_workflow_exists_sha_pinned_and_safe(self):
        self.assertTrue(PREVIEW_WORKFLOW_PATH.is_file(), f"Missing {PREVIEW_WORKFLOW_PATH}")
        raw = PREVIEW_WORKFLOW_PATH.read_bytes()
        self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), "preview-builds.yml must not start with a UTF-8 BOM")
        text = raw.decode("utf-8", errors="strict")
        self.assertNotIn("\t", text, "preview-builds.yml must not contain tab indentation")

        uses_refs = re.findall(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)", text, re.MULTILINE)
        self.assertGreaterEqual(len(uses_refs), 10)
        for ref in uses_refs:
            self.assertRegex(ref, PINNED_ACTION_RE, f"Unpinned action reference in preview-builds.yml: {ref}")

        for preview_asset in (
            "Orbis-android-preview.apk",
            "Orbis-ios-unsigned-preview.ipa",
            "Orbis-macos-arm64-preview.dmg",
            "SHA256SUMS-preview.txt",
        ):
            self.assertIn(preview_asset, text, f"Missing preview asset {preview_asset}")

        # Stdlib-only structural and security assertions (always run even without PyYAML).
        self.assertRegex(text, r"(?m)^permissions:\r?\n  contents: read\r?$")
        write_perm_matches = re.findall(r"contents:\s*write", text)
        self.assertEqual(len(write_perm_matches), 1, "Only publish-preview may request contents: write")
        checkout_count = len(re.findall(r"uses:\s*actions/checkout@", text))
        persist_false_count = len(re.findall(r"persist-credentials:\s*false", text))
        self.assertEqual(checkout_count, persist_false_count, "Every checkout must set persist-credentials: false")
        self.assertIn("github.ref == 'refs/heads/main'", text)
        self.assertIn("needs.android-apk-preview.result == 'success'", text)
        self.assertIn("needs.ios-ipa-preview.result == 'success'", text)
        self.assertIn("needs.macos-dmg-preview.result == 'success'", text)
        self.assertRegex(text, r"group:\s*preview-publish\r?\n\s*cancel-in-progress:\s*false")
        self.assertIn("tag_name: preview", text)
        self.assertIn("prerelease: true", text)
        self.assertIn("make_latest: false", text)
        for run_block in re.findall(r"run:\s*\|\r?\n((?:[ \t]+.*\r?\n?)*)", text):
            self.assertNotIn("${{ inputs.", run_block, "Never inline workflow_dispatch inputs into run scripts")

        if yaml is not None:
            doc = yaml.safe_load(text)
            self.assertIsInstance(doc, dict)
            triggers = doc.get("on") if "on" in doc else doc.get(True)
            self.assertIn("main", triggers["push"]["branches"])
            self.assertIn("platforms", triggers["workflow_dispatch"]["inputs"])
            self.assertEqual(doc.get("permissions"), {"contents": "read"})

            jobs = doc.get("jobs", {})
            self.assertEqual(set(jobs.keys()), set(EXPECTED_PREVIEW_JOBS))
            self.assertEqual(jobs["publish-preview"].get("permissions"), {"contents": "write"})
            for job_name, job in jobs.items():
                if job_name != "publish-preview":
                    self.assertNotIn("permissions", job, f"{job_name} should inherit read-only permissions")
                for step in job.get("steps", []):
                    uses = step.get("uses")
                    if uses and uses.startswith("actions/checkout@"):
                        self.assertIs(step.get("with", {}).get("persist-credentials"), False)
                    run_script = step.get("run", "")
                    self.assertNotIn("${{ inputs.", run_script)


@unittest.skipUnless(sys.version_info >= (3, 11), "requires tomllib")
class SecurityGateTests(unittest.TestCase):
    def fixture(self, *names):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for name in names:
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes((ROOT / name).read_bytes())
        return root

    def security_errors(self, name, old, new):
        root = self.fixture("VERSION", "SECURITY.md", gate.SECURITY_TXT)
        path = root / name
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text)
        path.write_text(text.replace(old, new), encoding="utf-8")
        return "\n".join(gate.check_security(root))

    def test_repository_passes(self):
        self.assertEqual(gate.check_security(), [])
        self.assertEqual(gate.check_workflow_pins(), [])

    def test_missing_files(self):
        errors = "\n".join(gate.check_security(self.fixture("VERSION")))
        self.assertIn("SECURITY.md: missing", errors)
        self.assertIn("security.txt: missing", errors)

    def test_expired_security_txt(self):
        later = datetime(2100, 1, 1, tzinfo=timezone.utc)
        self.assertIn("expired", "\n".join(gate.check_security(now=later)))

    def test_bad_security_txt_fields(self):
        cases = (
            ("Expires: ", "X-Expires: ", "missing Expires"),
            ("Expires: ", "Expires: soon ", "not an RFC 3339"),
            ("Preferred-Languages: en", "", "missing Preferred-Languages"),
            ("Contact: https://", "Contact: mailto:", "must be an https URL"),
        )
        for old, new, expected in cases:
            with self.subTest(expected=expected):
                self.assertIn(expected, self.security_errors(gate.SECURITY_TXT, old, new))

    def test_stale_security_policy(self):
        version = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
        series = ".".join(version.split(".")[:2]) + ".x"
        cases = (
            (f"`{series}`", "`0.1.x`", "not listed as supported"),
            ("## Safe harbor", "## Other", "missing safe harbor"),
            ("90-day", "30-day", "disclosure window"),
        )
        for old, new, expected in cases:
            with self.subTest(expected=expected):
                self.assertIn(expected, self.security_errors("SECURITY.md", old, new))

    def test_unpinned_actions_in_any_workflow(self):
        root = self.fixture()
        folder = root / ".github" / "workflows"
        folder.mkdir(parents=True)
        sha = "a" * 40
        (folder / "ok.yml").write_text(
            f"      - uses: actions/checkout@{sha}  # v1\n"
            f"      - uses: actions/cache/restore@{sha}\n"
            "      - uses: ./local-action\n"
            "      # - uses: actions/checkout@v4\n", encoding="utf-8")
        self.assertEqual(gate.check_workflow_pins(root), [])
        (folder / "bad.yaml").write_text(
            "      - uses: actions/checkout@v4\n"
            "      - { uses: 'actions/setup-node@main' }\n"
            "        uses: docker://alpine:3\n", encoding="utf-8")
        errors = gate.check_workflow_pins(root)
        self.assertEqual(len(errors), 3, errors)
        self.assertIn("bad.yaml:1:", errors[0])


if __name__ == "__main__":
    unittest.main()
