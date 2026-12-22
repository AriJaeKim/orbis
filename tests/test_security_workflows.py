"""Static and structural checks for the dependency and code scanning workflows."""

from pathlib import Path
import re
import subprocess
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
LOCKFILE_ARG_RE = re.compile(r"--lockfile=(\S+)")
SCAN_PERMISSIONS = {"actions": "read", "contents": "read", "security-events": "write"}


def text_of(path):
    return path.read_text(encoding="utf-8")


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
            self.assertRegex(text, r"(?m)^concurrency:\n  group: \S+", path.name)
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

    def test_every_scan_covers_every_committed_lockfile(self):
        expected = tracked_lockfiles()
        self.assertTrue(expected)
        scans = text_of(OSV).split("scan-args: |-")[1:]
        targets = [LOCKFILE_ARG_RE.findall(block.split("\n      - ")[0]) for block in scans]
        targets = [found for found in targets if found]
        self.assertEqual(len(targets), 3, "base, pull request and full scans")
        for found in targets:
            self.assertEqual(set(found), expected)
            for lockfile in found:
                self.assertTrue((ROOT / lockfile).is_file(), lockfile)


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
        self.assertEqual(triggers["push"]["paths"], triggers["pull_request"]["paths"])
        for pattern in ("**/Cargo.lock", "**/Cargo.toml", "**/package-lock.json",
                        "**/package.json", ".github/workflows/osv-scanner.yml"):
            self.assertIn(pattern, triggers["pull_request"]["paths"])
        self.assertEqual(set(document["jobs"]), {"pull-request", "full"})
        for job in document["jobs"].values():
            self.assertEqual(job["permissions"], SCAN_PERMISSIONS)

    def test_osv_pull_requests_compare_with_the_base(self):
        document, _ = self.load(OSV)
        steps = {step.get("name"): step for step in document["jobs"]["pull-request"]["steps"]}
        report = steps["Report new advisories"]["with"]["scan-args"]
        self.assertIn("--old=old-results.json", report)
        self.assertIn("--new=new-results.json", report)
        self.assertIn("--fail-on-vuln=true", report)
        self.assertIn("head.repo.full_name == github.repository",
                      steps["Upload to code scanning"]["if"])

    def test_codeql(self):
        document, triggers = self.load(CODEQL)
        self.assertEqual(document["permissions"], {"contents": "read"})
        self.assertEqual(set(triggers), {"push", "pull_request", "schedule", "workflow_dispatch"})
        job = document["jobs"]["analyze"]
        self.assertEqual(job["permissions"], SCAN_PERMISSIONS)
        self.assertEqual(job["strategy"]["matrix"]["language"],
                         ["javascript-typescript", "python", "rust"])


if __name__ == "__main__":
    unittest.main()
