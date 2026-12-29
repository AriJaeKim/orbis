"""Static and structural checks for the dependency and code scanning workflows."""

import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile
import textwrap
import unittest

try:
    import yaml
except ImportError:  # pragma: no cover - stdlib-only CI runners
    yaml = None


ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
OSV = WORKFLOWS / "osv-scanner.yml"
CODEQL = WORKFLOWS / "codeql.yml"
PINNED_ACTION_RE = re.compile(r"^[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+@[0-9a-f]{40}$")
IMAGE_RE = re.compile(
    r"(?m)^ +OSV_IMAGE: ghcr\.io/google/osv-scanner-action@sha256:[0-9a-f]{64}(?:\s+#.*)?$")
SCAN_PERMISSIONS = {"actions": "read", "contents": "read", "security-events": "write"}


def text_of(path):
    return path.read_text(encoding="utf-8")


def scan_script():
    block = text_of(OSV).split("        run: |\n", 1)[1]
    return textwrap.dedent(re.split(r"(?m)^ {0,9}\S", block, maxsplit=1)[0])


def tracked_lockfiles():
    output = subprocess.run(
        ["git", "ls-files", "-z"], cwd=ROOT, check=True, capture_output=True
    ).stdout.decode("utf-8")
    names = {"Cargo.lock", "package-lock.json", "yarn.lock", "pnpm-lock.yaml",
             "poetry.lock", "uv.lock", "Pipfile.lock", "requirements.txt"}
    return {path for path in output.split("\0") if path.rsplit("/", 1)[-1] in names}


class SecurityWorkflowTextTests(unittest.TestCase):
    """These run without PyYAML, as they do on the CI runners."""

    def test_utf8_without_bom_or_tabs(self):
        for path in (OSV, CODEQL):
            raw = path.read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), path.name)
            self.assertNotIn("\t", raw.decode("utf-8"), path.name)

    def test_triggers_permissions_and_concurrency(self):
        for path in (OSV, CODEQL):
            text = text_of(path)
            for trigger in ("push", "pull_request", "schedule", "workflow_dispatch"):
                self.assertRegex(text, rf"(?m)^  {trigger}:", f"{path.name}: {trigger}")
            self.assertEqual(text.count("    branches: [dev, main]\n"), 2, path.name)
            self.assertIn("\npermissions:\n  contents: read\n\n", text, path.name)
            self.assertIn(
                f"\nconcurrency:\n  group: {path.stem}-"
                "${{ github.event_name }}-${{ github.event.pull_request.number || github.ref }}\n"
                "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n",
                text, path.name,
            )
            self.assertNotRegex(text, r"(?m)^\s*pull_request_target:", path.name)
            self.assertNotIn("write-all", text, path.name)
            self.assertEqual(set(re.findall(r"([\w-]+): write\b", text)), {"security-events"})

    def test_actions_are_sha_pinned_and_checkouts_drop_credentials(self):
        for path in (OSV, CODEQL):
            text = text_of(path)
            refs = re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", text)
            self.assertTrue(refs, path.name)
            for ref in refs:
                self.assertRegex(ref, PINNED_ACTION_RE, f"{path.name}: {ref}")
            checkouts = sum(ref.startswith("actions/checkout@") for ref in refs)
            self.assertEqual(text.count("persist-credentials: false"), checkouts, path.name)

    def test_osv_does_not_filter_by_changed_paths(self):
        self.assertNotRegex(text_of(OSV), r"(?m)^\s*paths(?:-ignore)?:")

    def test_discovery_covers_every_committed_lockfile(self):
        expected = tracked_lockfiles()
        self.assertTrue(expected)
        command = next(line.strip() for line in scan_script().splitlines()
                       if line.strip().startswith("git ls-files "))
        args = shlex.split(command.split(" > ", 1)[0])
        self.assertEqual(args[:4], ["git", "ls-files", "-z", "--"])
        paths = subprocess.check_output(args, cwd=ROOT).decode("utf-8").split("\0")
        self.assertEqual(set(filter(None, paths)), expected)
        for path in expected:
            self.assertTrue((ROOT / path).is_file(), path)

    def test_osv_permissions_image_and_upload(self):
        text = text_of(OSV)
        self.assertRegex(text, IMAGE_RE)
        self.assertIn('"$OSV_IMAGE"', text)
        self.assertIn('"$GITHUB_WORKSPACE:/src:ro"', text)
        self.assertNotIn("continue-on-error", text)
        self.assertIn("steps.scan.outputs.completed == 'true'", text)
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", text)
        self.assertIn("FAIL_ON_VULN: ${{ github.event_name != 'push' }}", text)
        for path in (OSV, CODEQL):
            self.assertIn("    permissions:\n      actions: read\n      contents: read\n"
                          "      security-events: write\n", text_of(path))


BASH = (Path(os.environ["ProgramFiles"]) / "Git/bin/bash.exe" if os.name == "nt"
        else shutil.which("bash"))


@unittest.skipUnless(BASH and Path(BASH).is_file(), "Bash is required for the OSV step")
class OsvScanTests(unittest.TestCase):
    def run_scan(self, **overrides):
        # Run the actual step in an empty directory with offline Git and Docker fixtures.
        fixture = r"""
git() {
  if [[ $1 == checkout ]]; then revision=${!#}; return; fi
  [[ $1 == ls-files ]] || exit 90
  if [[ $DISCOVERY != 0 ]]; then return "$DISCOVERY"; fi
  if [[ $revision == 'HEAD^1' ]]; then return 0; fi
  printf '%s\0' Cargo.lock 'nested dir/package-lock.json'
}
docker() {
  printf '<%s>' "$@"
  echo
  if [[ $* == *'/root/osv-scanner'* ]]; then return "$SCANNER"; fi
  return "$REPORTER"
}
revision=merge
"""
        env = dict(os.environ, RUNNER_TEMP=".", GITHUB_WORKSPACE=".", GITHUB_OUTPUT="outputs",
                   GITHUB_EVENT_NAME="pull_request", GITHUB_SHA="merge", OSV_IMAGE="fixture",
                   FAIL_ON_VULN="true", DISCOVERY="0", SCANNER="0", REPORTER="0")
        env.update(overrides)
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run([BASH, "-s"], input=fixture + scan_script(), cwd=directory,
                                    env=env, text=True, capture_output=True, timeout=30)
            outputs = Path(directory, "outputs")
            completed = outputs.is_file() and outputs.read_text().strip() == "completed=true"
            old = Path(directory, "osv/old.json")
            return result, completed, old.read_text().strip() if old.exists() else None

    def test_pull_request_compares_empty_base_and_new_lockfiles(self):
        result, completed, old = self.run_scan(SCANNER="1", REPORTER="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertTrue(completed)
        self.assertEqual(old, '{"results":[]}')
        self.assertIn("<--lockfile=Cargo.lock><--lockfile=nested dir/package-lock.json>", result.stdout)
        self.assertIn("<--old=/out/old.json>", result.stdout)
        self.assertIn("<--new=/out/new.json>", result.stdout)
        self.assertIn("<--fail-on-vuln=true>", result.stdout)

    def test_push_reports_without_comparing(self):
        result, completed, old = self.run_scan(GITHUB_EVENT_NAME="push", FAIL_ON_VULN="false")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(completed)
        self.assertIsNone(old)
        self.assertNotIn("--old=", result.stdout)
        self.assertIn("<--fail-on-vuln=false>", result.stdout)

    def test_discovery_scanner_and_reporter_errors_stop_upload(self):
        for stage in ("DISCOVERY", "SCANNER", "REPORTER"):
            with self.subTest(stage=stage):
                result, completed, _ = self.run_scan(**{stage: "127"})
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(completed)
                if stage == "DISCOVERY":
                    self.assertNotIn("/root/osv-", result.stdout)


@unittest.skipIf(yaml is None, "PyYAML is not installed")
class SecurityWorkflowStructureTests(unittest.TestCase):
    def load(self, path):
        document = yaml.safe_load(text_of(path))
        # YAML 1.1 parsers load bare `on:` as boolean True.
        return document, document.get("on", document.get(True))

    def test_osv_scanner(self):
        document, triggers = self.load(OSV)
        self.assertEqual(document["permissions"], {"contents": "read"})
        self.assertEqual(set(triggers), {"push", "pull_request", "schedule", "workflow_dispatch"})
        for event in ("push", "pull_request"):
            self.assertEqual(triggers[event], {"branches": ["dev", "main"]})
        job = document["jobs"]["scan"]
        self.assertEqual(job["permissions"], SCAN_PERMISSIONS)
        self.assertEqual(job["steps"][0]["with"]["fetch-depth"], 2)
        self.assertEqual(job["steps"][1]["run"].strip(), scan_script().strip())

    def test_codeql(self):
        document, triggers = self.load(CODEQL)
        self.assertEqual(document["permissions"], {"contents": "read"})
        self.assertEqual(set(triggers), {"push", "pull_request", "schedule", "workflow_dispatch"})
        job = document["jobs"]["analyze"]
        self.assertEqual(job["permissions"], SCAN_PERMISSIONS)
        languages = job["strategy"]["matrix"]["language"]
        self.assertIn("github.event_name == 'pull_request'", languages)
        self.assertIn('["actions", "javascript-typescript", "python"]', languages)
        self.assertIn('["actions", "javascript-typescript", "python", "rust"]', languages)


if __name__ == "__main__":
    unittest.main()
