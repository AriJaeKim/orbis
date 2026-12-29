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
LOCKFILE_LOOP_RE = re.compile(r"for lockfile in \\\n(.*?)\n\s*do\n", re.DOTALL)
IMAGE_RE = re.compile(
    r"(?m)^  OSV_IMAGE: ghcr\.io/google/osv-scanner-action@sha256:[0-9a-f]{64}(?:\s+#.*)?$")
STATUS_GUARD = "if (( status != 0 && status != 1 )); then"
SCAN_PERMISSIONS = {"actions": "read", "contents": "read", "security-events": "write"}


def text_of(path):
    return path.read_text(encoding="utf-8")


def steps_of(path):
    """Map each named step to its text, without needing a YAML parser."""
    steps = {}
    for block in re.split(r"(?m)^(?=      - |  [\w-]+:$|  # )", text_of(path)):
        name = re.match(r"      - name: (.+)\n", block)
        if name:
            steps.setdefault(name.group(1), []).append(block)
    return steps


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

    def test_every_scan_covers_every_committed_lockfile(self):
        expected = tracked_lockfiles()
        self.assertTrue(expected)
        loops = LOCKFILE_LOOP_RE.findall(text_of(OSV))
        self.assertEqual(len(loops), 3, "base, pull request and full scans")
        for loop in loops:
            found = loop.replace("\\", " ").split()
            self.assertEqual(set(found), expected)
            for lockfile in found:
                self.assertTrue((ROOT / lockfile).is_file(), lockfile)

    def test_osv_runs_the_digest_pinned_image(self):
        text = text_of(OSV)
        self.assertRegex(text, IMAGE_RE)
        self.assertEqual(text.count("docker run "), 5)
        self.assertEqual(text.count('"$OSV_IMAGE"'), 5)
        self.assertNotIn("google/osv-scanner-action/", text)
        self.assertNotRegex(text, r"--output=|--gh-annotations")

    def test_only_exit_codes_0_and_1_are_accepted(self):
        text = text_of(OSV)
        self.assertNotIn("continue-on-error", text)
        self.assertEqual(text.count("|| status=$?"), 5)
        self.assertEqual(text.count(STATUS_GUARD), 5)
        steps = steps_of(OSV)
        for name in ("Scan the base", "Scan the pull request", "Scan lockfiles",
                     "Report new advisories", "Report advisories"):
            (step,) = steps[name]
            guard = step[step.index(STATUS_GUARD):]
            self.assertRegex(guard, r'^[^\n]+\n\s+echo "::error::[^\n]+\n\s+exit 1\n\s+fi\n')
        for name in ("Report new advisories", "Report advisories"):
            self.assertIn('exit "$status"', steps[name][0])
        uploads = steps["Upload to code scanning"]
        self.assertEqual(len(uploads), 2)
        for upload in uploads:
            self.assertIn("steps.report.outputs.completed == 'true'", upload)
            self.assertIn("category: osv-scanner\n", upload)

    def test_base_scan_skips_lockfiles_the_base_lacks(self):
        (step,) = steps_of(OSV)["Scan the base"]
        self.assertIn('if [[ -f "$lockfile" ]]; then lockfiles+=', step)
        self.assertRegex(step, r"if \(\( \$\{#lockfiles\[@\]\} == 0 \)\); then\n"
                               r"\s+echo '\{\"results\":\[\]\}' > [^\n]+old-results\.json\"\n"
                               r"\s+exit 0\n")

    def test_fork_uploads_are_skipped_and_job_permissions_are_minimal(self):
        pull_request_upload, full_upload = steps_of(OSV)["Upload to code scanning"]
        guard = "github.event.pull_request.head.repo.full_name == github.repository"
        self.assertIn(guard, pull_request_upload)
        self.assertNotIn(guard, full_upload)
        block = ("    permissions:\n      actions: read\n      contents: read\n"
                 "      security-events: write\n")
        self.assertEqual(text_of(OSV).count(block), 2)
        self.assertEqual(text_of(CODEQL).count(block), 1)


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
        self.assertEqual(set(document["jobs"]), {"pull-request", "full"})
        for job in document["jobs"].values():
            self.assertEqual(job["permissions"], SCAN_PERMISSIONS)

    def test_osv_pull_requests_compare_with_the_base(self):
        document, _ = self.load(OSV)
        steps = {step.get("name"): step for step in document["jobs"]["pull-request"]["steps"]}
        report = steps["Report new advisories"]["run"]
        self.assertIn("--old=/out/old-results.json", report)
        self.assertIn("--new=/out/new-results.json", report)
        self.assertIn("--fail-on-vuln=true", report)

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
